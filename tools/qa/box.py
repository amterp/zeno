"""Makes a QA box: a directory, a sandbox around whatever runs in it, and the keeper that ends it."""

import json
import os
import pwd
import shutil
import stat
import subprocess
import sys
import time
from pathlib import Path

from processes import Machine, Process

TOOLS = Path(__file__).resolve().parent
# Short, because a socket's path has to fit in 104 bytes.
BOXES = Path("/private/tmp/zqa")
CANARIES = 2
KEEPER_ANSWERS_WITHIN_S = 15
# Past any of these the keeper kills the box: they stop a runaway program, not a busy Zeno.
LIMITS = {"processes": 400, "memory_bytes": 4 << 30, "disk_bytes": 6 << 30}


class BoxError(Exception):
    pass


def boxes_dir():
    """The directory the boxes are in, refused if another user could have put something there."""
    BOXES.mkdir(mode=0o700, exist_ok=True)
    found = BOXES.lstat()
    if not stat.S_ISDIR(found.st_mode) or found.st_uid != os.getuid() or found.st_mode & 0o077:
        raise BoxError(f"{BOXES} is not a directory that only you can use")
    return BOXES


class Box:
    def __init__(self, name):
        self.name = name
        self.dir = BOXES / name

    @classmethod
    def make(cls, name):
        box = cls(name)
        if not name.replace("-", "").isalnum() or len(name) > 24:
            raise BoxError(f"{name!r} is no name for a box: use at most 24 letters, digits and hyphens")
        boxes_dir()
        try:
            box.dir.mkdir(mode=0o700)
        except FileExistsError:
            raise BoxError(f"there is a box named {name} already, in {box.dir}") from None
        for part in ("home", "tmp", "zeno-home", "bin"):
            (box.dir / part).mkdir()
        return box

    def environment(self):
        """Built from nothing, so that no token, agent socket or live Zeno of the caller's gets in."""
        return {
            "HOME": f"{self.dir}/home",
            "TMPDIR": f"{self.dir}/tmp",
            "ZENO_HOME": f"{self.dir}/zeno-home",
            "PATH": f"{self.dir}/bin:/usr/bin:/bin:/usr/sbin:/sbin",
            "SHELL": "/bin/zsh",
            "USER": "qa",
            "LOGNAME": "qa",
            "LANG": "en_US.UTF-8",
            "ZQA_BOX": self.name,
        }

    def sandboxed(self, command):
        """`command`, run in a new sandbox that lets it use this box alone."""
        parameters = {
            "BOX": self.dir,
            "TOOLS": TOOLS,
            "PYTHON": Path(sys.base_prefix).resolve(),
            "REAL_HOME": Path(pwd.getpwuid(os.getuid()).pw_dir).resolve(),
        }
        defined = [part for name, value in parameters.items() for part in ("-D", f"{name}={value}")]
        return ["/usr/bin/sandbox-exec", "-f", str(TOOLS / "box.sb"), *defined, *map(str, command)]

    def start(self, programs, owner_pid, for_s, limits=LIMITS, about=None):
        """Run `programs` in the box until `owner_pid` exits or `for_s` passes. Raises, with nothing
        started, when the sandbox cannot be shown to hold. `about` is kept in the box's plan."""
        machine = Machine()
        owner = machine.process(owner_pid)
        if not owner or owner.uid != machine.uid:
            raise BoxError(f"no process {owner_pid} of yours to end the box with")
        # The canaries read a pipe whose other end only the keeper holds, so they go when it does.
        reads, writes = os.pipe()
        canaries = [
            subprocess.Popen([f"zqa-canary-{self.name}"], executable="/bin/cat", stdin=reads,
                             stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
            for _ in range(CANARIES)
        ]
        os.close(reads)
        witnesses = [owner, *(machine.process(canary.pid) for canary in canaries)]
        (self.dir / "box.json").write_text(json.dumps({
            **(about or {}),
            "owner": owner.fields(),
            "witnesses": [witness.fields() for witness in witnesses if witness],
            "limits": limits,
            "ends_at_s": time.time() + for_s,
            "programs": [list(map(str, program)) for program in programs],
        }, indent=2))
        with (self.dir / "keeper.out").open("wb") as out:
            keeper = subprocess.Popen(
                self.sandboxed([Path(sys.executable).resolve(), "-B", TOOLS / "hold.py", self.dir]),
                cwd=self.dir, env=self.environment(), stdin=subprocess.DEVNULL, stdout=out, stderr=out,
                pass_fds=(writes,), start_new_session=True)
        os.close(writes)
        report = wait_for(lambda: self.report() or (keeper.poll() is not None and {}), KEEPER_ANSWERS_WITHIN_S)
        if not report:
            said = (self.dir / "keeper.out").read_text(errors="replace").strip()
            raise BoxError(f"the box's keeper did not start: {said or 'it said nothing'}")
        if report["state"] == "unproven":
            raise BoxError(f"started nothing, because the sandbox was not shown to hold: {report['why']}")
        return keeper

    def remove(self):
        """Delete the box's directory. Refused while anything the keeper last listed is alive."""
        alive = self.alive()
        if alive:
            raise BoxError(f"{self.name} still runs {', '.join(f'{found.name} ({found.pid})' for found in alive)}")
        shutil.rmtree(self.dir)

    def alive(self):
        """The keeper and the processes it last listed that are still running."""
        report, machine = self.report(), Machine()
        known = [Process(*fields) for fields in [report["keeper"], *report["processes"]]] if report else []
        return [process for process in known if machine.process(process.pid) == process]

    @classmethod
    def all(cls):
        """Every box there is a directory of, ended or not."""
        found = sorted(boxes_dir().iterdir())
        return [cls(path.name) for path in found if path.is_dir() and not path.name.startswith(".")]

    def plan(self):
        """What the box was started with, or None when it never was."""
        try:
            return json.loads((self.dir / "box.json").read_text())
        except FileNotFoundError:
            return None

    def state(self):
        """In a word: what the keeper last said, unless the keeper has gone without ending the box."""
        report = self.report()
        if not report:
            return "never started"
        if report["state"] in ("holding", "ending"):
            keeper = Process(*report["keeper"])
            if Machine().process(keeper.pid) != keeper:
                return "orphaned" if self.alive() else "lost its keeper"
        return report["state"]

    def end(self, within_s=30):
        """Ask the keeper to end the box, and wait. The state it reached."""
        (self.dir / "end").touch()
        wait_for(lambda: self.state() not in ("holding", "ending"), within_s)
        # The keeper says "ended" and then exits itself.
        wait_for(lambda: not self.alive(), 2)
        return self.state()

    def report(self):
        """What the keeper last said, or None before it has said anything."""
        try:
            return json.loads((self.dir / "keeper.json").read_text())
        except FileNotFoundError:
            return None


def why_not():
    """Why no box can be started here, or ""."""
    if sys.platform != "darwin":
        return "a QA box needs macOS"
    try:
        tried = subprocess.run(["/usr/bin/sandbox-exec", "-p", "(version 1)(allow default)", "/usr/bin/true"],
                               capture_output=True, text=True)
    except FileNotFoundError:
        return "this macOS has no sandbox-exec"
    # Inside another sandbox, such as a coding agent's, macOS refuses to start one.
    return "" if tried.returncode == 0 else f"sandbox-exec refuses here: {tried.stderr.strip()}"


def wait_for(ready, within_s):
    """The first answer of `ready()` that is not None or False, or None when `within_s` passes."""
    until = time.monotonic() + within_s
    while time.monotonic() < until:
        answer = ready()
        if answer is not None and answer is not False:
            return answer
        time.sleep(0.05)
    return None
