"""The first process in a QA box: starts the box's programs and keeps an account of what runs there.

It runs inside the sandbox, because the kernel lets a process signal only what its own sandbox
launch started. `box.py` starts it, as `hold.py BOX`.
"""

import json
import os
import subprocess
import sys
import time
from pathlib import Path

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from keeper import choose, why_unproven  # noqa: E402
from processes import Machine, Process  # noqa: E402

SWEEP_EVERY_S = 0.5


class Keeper:
    def __init__(self, box, machine):
        self.box, self.machine = box, machine
        # Read once, before anything else runs in the box that could rewrite it.
        self.plan = json.loads((box / "box.json").read_text())
        self.witnesses = [Process(*witness) for witness in self.plan["witnesses"]]
        self.owner = Process(*self.plan["owner"])
        self.me = machine.process(machine.me)

    def log(self, line):
        with (self.box / "keeper.log").open("a") as log:
            log.write(f"{time.strftime('%H:%M:%S')} {line}\n")

    def report(self, state, why="", choice=None):
        """Replace `keeper.json`, which is all that anyone outside the box learns from the keeper."""
        report = {
            "keeper": self.me.fields(),
            "state": state,
            "why": why,
            "processes": [process.fields() for process in choice.end] if choice else [],
            "left": [[process.fields(), reason] for process, reason in choice.left] if choice else [],
            "at_s": time.time(),
        }
        fresh = self.box / "keeper.json.new"
        fresh.write_text(json.dumps(report))
        fresh.replace(self.box / "keeper.json")

    def why_end(self):
        if (self.box / "end").exists():
            return "asked to"
        if self.machine.process(self.owner.pid) != self.owner:
            return "its owner has gone"
        if time.time() >= self.plan["ends_at_s"]:
            return "its time is up"
        return ""

    def run(self):
        unproven = why_unproven(self.machine, self.witnesses)
        if unproven:
            self.log(f"started nothing: {unproven}")
            self.report("unproven", unproven)
            return 1
        out = (self.box / "programs.out").open("ab")
        for program in self.plan["programs"]:
            subprocess.Popen(program, stdin=subprocess.DEVNULL, stdout=out, stderr=out, start_new_session=True)
        while True:
            reap()
            choice = choose(self.machine, self.witnesses, self.me.started_us)
            why = self.why_end()
            if why or choice.unproven:
                break
            self.report("holding", choice=choice)
            time.sleep(SWEEP_EVERY_S)
        self.log(f"ending: {why or choice.unproven}")
        self.report("unproven" if choice.unproven else "ending", choice.unproven or why, choice)
        return 1 if choice.unproven else 0


def reap():
    """Forget the programs that have exited, so that they do not stay behind as zombies."""
    try:
        while os.waitpid(-1, os.WNOHANG)[0]:
            pass
    except ChildProcessError:
        pass


if __name__ == "__main__":
    sys.exit(Keeper(Path(sys.argv[1]), Machine()).run())
