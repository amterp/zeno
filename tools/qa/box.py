"""Makes a QA box: a directory, a sandbox around whatever runs in it, and the keeper that ends it."""

import json
import os
import pwd
import re
import shutil
import stat
import subprocess
import sys
import time
from contextlib import contextmanager, suppress
from pathlib import Path

from processes import Machine, Process, uptime_s

TOOLS = Path(__file__).resolve().parent
# Short, because a socket's path has to fit in 104 bytes.
BOXES = Path("/private/tmp/zqa")
CANARIES = 2
KEEPER_ANSWERS_WITHIN_S = 30
READ_WITHIN_S = 0.3
# What a keeper says while it is still at work.
RUNNING = ("starting", "holding", "ending")
# The only states in which nothing of the box can be running. The keeper's last list is what it saw
# last, so a box whose keeper went before it was done may hold more than that.
OVER = ("never started", "not started", "ended")
NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9-]{0,23}")
# The most of one file that is read from a box.
READ_AT_MOST_BYTES = 64 << 20
# Past any of these the keeper kills the box: they stop a runaway program, not a busy Zeno.
# `free_disk_bytes` is what has to stay free on the whole volume.
LIMITS = {"processes": 400, "memory_bytes": 4 << 30, "disk_bytes": 6 << 30, "free_disk_bytes": 5 << 30}


class BoxError(Exception):
    pass


def boxes_dir():
    """The directory the boxes are in, refused if another user could have put something there."""
    BOXES.mkdir(mode=0o700, exist_ok=True)
    found = BOXES.lstat()
    if not stat.S_ISDIR(found.st_mode) or found.st_uid != os.getuid() or found.st_mode & 0o077:
        raise BoxError(f"{BOXES} is not a directory that only you can use")
    return BOXES


CS_DARWIN_USER_TEMP_DIR = 65537  # From <unistd.h>.
ACCOUNT_TEMP = Path(os.confstr(CS_DARWIN_USER_TEMP_DIR)).resolve()


class Box:
    def __init__(self, name):
        # A name becomes a path that is deleted, so nothing else may be one.
        if not NAME.fullmatch(name):
            raise BoxError(f"{name!r} is no name for a box: use at most 24 letters, digits and hyphens")
        self.name = name
        self.dir = BOXES / name
        # What the keeper and those outside tell each other, where nothing in the box can reach it.
        self.told = BOXES / ".state" / name

    @classmethod
    def make(cls, name):
        box = cls(name)
        boxes_dir()
        try:
            box.dir.mkdir(mode=0o700)
        except FileExistsError:
            raise BoxError(f"there is a box named {name} already, in {box.dir}") from None
        for part in ("home", "tmp", "zeno-home", "bin"):
            (box.dir / part).mkdir()
        box.told.mkdir(parents=True)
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

    def sandboxed(self, command, more=""):
        """`command`, run in a new sandbox that lets it use this box alone. `more` adds to the profile."""
        parameters = {
            "BOX": self.dir,
            "TOOLS": TOOLS,
            "PYTHON": Path(sys.base_prefix).resolve(),
            "ACCOUNT_TEMP": ACCOUNT_TEMP,
            "REAL_HOME": Path(pwd.getpwuid(os.getuid()).pw_dir).resolve(),
        }
        defined = [part for name, value in parameters.items() for part in ("-D", f"{name}={value}")]
        return ["/usr/bin/sandbox-exec", "-p", (TOOLS / "box.sb").read_text() + more, *defined, *map(str, command)]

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
        plan = self.told / "plan.json"
        plan.write_text(json.dumps({
            **(about or {}),
            "owner": owner.fields(),
            "witnesses": [witness.fields() for witness in witnesses if witness],
            "limits": limits,
            "ends_at_uptime_s": uptime_s() + for_s,
            "ends_at_s": time.time() + for_s,
            "programs": [list(map(str, program)) for program in programs],
        }, indent=2))
        # macOS asks the sandbox when a file is opened and not when it is written, so the keeper can
        # use these where it could not open them, and no program it starts is given them.
        with (plan.open("rb") as told, (self.told / "status.json").open("wb") as status,
              (self.told / "control").open("a+b") as control, (self.told / "keeper.log").open("ab") as log):
            command = [Path(sys.executable).resolve(), "-B", TOOLS / "hold.py", self.dir, status.fileno(), control.fileno()]
            keeper = subprocess.Popen(
                self.sandboxed(command), cwd=self.dir, env=self.environment(), stdin=told, stdout=log, stderr=log,
                pass_fds=(writes, status.fileno(), control.fileno()), start_new_session=True)
        os.close(writes)

        def answer():
            gone = keeper.poll() is not None
            return self.settled() or (gone and {})

        report = wait_for(answer, KEEPER_ANSWERS_WITHIN_S)
        if report is None:
            self.ask_to_end()
            raise BoxError(f"the box's keeper has not answered in {KEEPER_ANSWERS_WITHIN_S} s, and is asked to end the box")
        if not report:
            said = (self.told / "keeper.log").read_text(errors="replace").strip()
            if not self.report():  # It says "starting" before it starts anything.
                (self.told / "status.json").unlink()
            raise BoxError(f"the box's keeper did not start: {said or 'it said nothing'}")
        if report["state"] == "not started":
            raise BoxError(f"started nothing, because the sandbox was not shown to hold: {report['why']}")
        if report["state"] != "holding":
            raise BoxError(f"the box is {report['state']}, because {report['why']}")
        return keeper

    def settled(self):
        """What the keeper said once it had finished starting the box, or finished ending it."""
        report = self.report()
        return report if report and report["state"] not in ("starting", "ending") else None

    def remove(self, anyway=False):
        """Delete the box's directory. Refused while anything known to be the box's is alive, and unless
        the box is known to be over. `anyway` says that somebody has looked."""
        if not self.told.is_dir() or self.dir.is_symlink() or not self.dir.is_dir():
            raise BoxError(f"{self.dir} is not a box")
        alive = self.alive()
        if alive:
            raise BoxError(f"{self.name} still runs {', '.join(f'{found.name} ({found.pid})' for found in alive)}")
        state = self.state()
        if state not in OVER and not anyway:
            raise BoxError(f"{self.name} may still run something, because it is {state}")
        shutil.rmtree(self.dir)
        shutil.rmtree(self.told, ignore_errors=True)

    def alive(self):
        """What is known to be the box's and still running: the keeper, what it last listed, and whatever
        runs a program that is in the box. There may be more unless `state` is one of `OVER`."""
        report, machine = self.report(), Machine()
        known = [Process(*fields) for fields in [report["keeper"], *report["processes"], *report["unsure"]]] if report else []
        listed = [process for process in known if machine.process(process.pid) == process]
        return listed + [process for process in self.at_home(machine) if process not in listed]

    def at_home(self, machine):
        """The processes that run a program from the box's directory, in its sandbox or not."""
        return [process for process in machine.processes() if machine.program(process.pid).startswith(f"{self.dir}/")]

    def escaped(self):
        """Processes of the box that no sandbox holds."""
        machine = Machine()
        return [process for process in self.alive() if not machine.sandboxed(process.pid)]

    def runs(self, program):
        """Whether the keeper lists a process that runs `program`, a path in the box."""
        report, machine = self.report(), Machine()
        return bool(report) and any(machine.program(pid) == f"{self.dir}/{program}" for pid, *_ in report["processes"])

    def read(self, path):
        """The end of a file in the box, or None when there is no such file. Read without following
        a link, since a program in the box can put a link to anything there."""
        with self.opened(path, os.O_NONBLOCK) as file:
            if file is None or not is_plain(file):
                return None
            size = os.fstat(file).st_size
            os.lseek(file, max(0, size - READ_AT_MOST_BYTES), os.SEEK_SET)
            with open(file, "rb", closefd=False) as contents:
                return contents.read(READ_AT_MOST_BYTES)

    def write(self, path, contents):
        """Write a file in the box, without following a link."""
        with self.opened(path, os.O_WRONLY | os.O_CREAT | os.O_NONBLOCK) as file:
            if file is None or not is_plain(file):
                raise BoxError(f"{path} cannot be written in {self.name}")
            os.ftruncate(file, 0)
            with open(file, "wb", closefd=False) as written:
                written.write(contents)

    def newest(self, directory, suffix=""):
        """The path of the file last written in a directory of the box, or None."""
        with self.opened(directory, os.O_DIRECTORY) as inside:
            if inside is None:
                return None
            files = {}
            for name in os.listdir(inside):
                with suppress(OSError):  # Gone since it was listed.
                    found = os.stat(name, dir_fd=inside, follow_symlinks=False)
                    if name.endswith(suffix) and stat.S_ISREG(found.st_mode):
                        files[name] = found.st_mtime_ns
        return f"{directory}/{max(files, key=files.get)}" if files else None

    @contextmanager
    def opened(self, path, flags):
        """A descriptor of something in the box, or None. No part of the path may be a link."""
        found = []
        try:
            found.append(os.open(self.dir, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW))
            *parents, last = path.split("/")
            if ".." in (*parents, last):
                raise FileNotFoundError(path)
            for parent in parents:
                found.append(os.open(parent, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=found[-1]))
            found.append(os.open(last, os.O_NOFOLLOW | flags, 0o644, dir_fd=found[-1]))
            opened = found[-1]
        except OSError:
            opened = None
        try:
            yield opened
        finally:
            for descriptor in found:
                os.close(descriptor)

    @classmethod
    def all(cls):
        """Every box there is a directory of, ended or not."""
        found = sorted(boxes_dir().iterdir())
        return [cls(path.name) for path in found if path.is_dir() and NAME.fullmatch(path.name)]

    def plan(self):
        """What the box was started with, or None when it never was."""
        try:
            return json.loads((self.told / "plan.json").read_text())
        except FileNotFoundError:
            return None

    def state(self):
        """In a word: what the keeper last said, unless something says otherwise from outside."""
        report = self.report()
        if not report:
            return "unknown" if (self.told / "status.json").exists() else "never started"
        if report["state"] == "starting" and not self.alive():
            return "unknown"  # Its keeper went before it could list what it had started.
        if report["state"] in RUNNING:
            keeper = Process(*report["keeper"])
            if Machine().process(keeper.pid) != keeper:
                return "orphaned" if self.alive() else "lost its keeper"
        if report["state"] in OVER and self.at_home(Machine()):
            return "left running"
        return report["state"]

    def end(self, within_s=30):
        """Ask the keeper to end the box, and wait. The state it reached."""
        self.ask_to_end()
        wait_for(lambda: self.state() not in (*RUNNING, "unknown"), within_s)
        # The keeper says "ended" and then exits itself.
        wait_for(lambda: not self.alive(), 2)
        return self.state()

    def ask_to_end(self):
        (self.told / "control").write_text("end\n")

    def report(self):
        """What the keeper last said, or None when there is nothing or it cannot be read."""
        def read():
            try:
                first, ended, _ = (self.told / "status.json").read_text().partition("\n")
                return json.loads(first) if ended else None
            except (OSError, ValueError):
                return None  # Read while the keeper was writing it, or never written.
        return wait_for(read, READ_WITHIN_S) if (self.told / "status.json").exists() else None


def is_plain(file):
    """Whether a descriptor is of a file with one name, and so not of one that is also elsewhere."""
    found = os.fstat(file)
    return stat.S_ISREG(found.st_mode) and found.st_nlink == 1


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
