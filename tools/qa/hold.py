"""The first process in a QA box: starts the box's programs, watches them, and ends them.

It runs inside the sandbox, because the kernel lets a process signal only what its own sandbox
launch started. `box.py` starts it, as `hold.py BOX`. If the sandbox cannot be shown to hold, it
starts nothing and ends nothing.
"""

import json
import os
import resource
import signal
import subprocess
import sys
import time
from pathlib import Path

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from keeper import Choice, NotProven, choose, send, why_unproven  # noqa: E402
from processes import Machine, Process  # noqa: E402

SWEEP_EVERY_S = 0.5
MEASURE_DISK_EVERY_S = 3
# How long programs have to end when asked, before they are killed, and how long that may take.
GRACE_S = 3
GIVE_UP_AFTER_S = 20
# Processes this user may always start outside the box, however many a program in it starts.
PROCESSES_KEPT_FREE = 700


class Keeper:
    def __init__(self, box, machine):
        self.box, self.machine = box, machine
        # Read once, before anything else runs in the box that could rewrite it.
        self.plan = json.loads((box / "box.json").read_text())
        self.witnesses = [Process(*witness) for witness in self.plan["witnesses"]]
        self.owner = Process(*self.plan["owner"])
        self.me = machine.process(machine.me)
        self.disk_bytes, self.disk_measured = 0, float("-inf")
        self.last_proven = Choice()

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
            "memory_bytes": sum(self.machine.memory_bytes(process.pid) for process in choice.end) if choice else 0,
            "disk_bytes": self.disk_bytes,
            "at_s": time.time(),
        }
        fresh = self.box / "keeper.json.new"
        fresh.write_text(json.dumps(report))
        fresh.replace(self.box / "keeper.json")
        return report

    def run(self):
        unproven = why_unproven(self.machine, self.witnesses)
        if unproven:
            self.log(f"started nothing: {unproven}")
            self.report("unproven", unproven)
            return 1
        most, _ = resource.getrlimit(resource.RLIMIT_NPROC)
        resource.setrlimit(resource.RLIMIT_NPROC, (most - PROCESSES_KEPT_FREE,) * 2)
        out = (self.box / "programs.out").open("ab")
        for program in self.plan["programs"]:
            subprocess.Popen(program, stdin=subprocess.DEVNULL, stdout=out, stderr=out, start_new_session=True)
        while True:
            reap()
            choice = self.choose()
            if choice.unproven:
                return self.left_alone(choice)
            report = self.report("holding", choice=choice)
            over = self.over(report)
            why = over or self.why_end()
            if why:
                return self.end(why, 0 if over else GRACE_S)
            time.sleep(SWEEP_EVERY_S)

    def choose(self):
        choice = choose(self.machine, self.witnesses, self.me.started_us)
        if not choice.unproven:
            self.last_proven = choice
        return choice

    def why_end(self):
        if (self.box / "end").exists():
            return "asked to"
        if self.machine.process(self.owner.pid) != self.owner:
            return "its owner has gone"
        if time.time() >= self.plan["ends_at_s"]:
            return "its time is up"
        return ""

    def over(self, report):
        """Which of the box's limits it has passed, or ""."""
        if time.monotonic() - self.disk_measured >= MEASURE_DISK_EVERY_S:
            self.disk_bytes, self.disk_measured = disk_bytes(self.box), time.monotonic()
        limits = self.plan["limits"]
        for name, used in (("processes", len(report["processes"])), ("memory_bytes", report["memory_bytes"]),
                           ("disk_bytes", self.disk_bytes)):
            if used > limits[name]:
                return f"it passed its limit on {name}: {used}, where {limits[name]} is the most"
        return ""

    def end(self, why, grace_s):
        """End everything in the box, asking first unless there is no time to."""
        self.log(f"ending, because {why}")
        began, asked = time.monotonic(), set()
        while True:
            reap()
            choice = self.choose()
            if choice.unproven:
                return self.left_alone(choice)
            if not choice.end:
                self.log("ended everything")
                self.report("ended", why, choice)
                return 0
            taken_s = time.monotonic() - began
            if taken_s > GIVE_UP_AFTER_S:
                self.log(f"gave up with {len(choice.end)} processes left")
                self.report("stuck", why, choice)
                return 1
            self.report("ending", why, choice)
            try:
                if taken_s < grace_s:
                    unasked = [process for process in choice.end if process not in asked]
                    send(self.machine, choice.only(unasked), signal.SIGTERM, os.kill)
                    asked.update(unasked)
                    time.sleep(0.1)
                else:
                    send(self.machine, choice, signal.SIGKILL, os.kill)
            except NotProven as refused:
                self.log(f"sent no signal: {refused}")

    def left_alone(self, choice):
        self.log(f"ENDED NOTHING, and leaves the box as it is: {choice.unproven}")
        # What it last knew to be the box's, for whoever has to deal with it.
        self.report("unproven", choice.unproven, self.last_proven)
        return 1


def disk_bytes(directory):
    total = 0
    for parent, _, files in os.walk(directory):
        for name in files:
            try:
                total += os.lstat(os.path.join(parent, name)).st_blocks * 512
            except OSError:
                pass  # Gone since it was listed.
    return total


def reap():
    """Forget the programs that have exited, so that they do not stay behind as zombies."""
    try:
        while os.waitpid(-1, os.WNOHANG)[0]:
            pass
    except ChildProcessError:
        pass


if __name__ == "__main__":
    sys.exit(Keeper(Path(sys.argv[1]), Machine()).run())
