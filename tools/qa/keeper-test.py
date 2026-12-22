#!/usr/bin/env python3
"""Hold the QA box's keeper to ending only its own box's processes, and none when unsure.

Nothing here sends a signal other than 0.
"""

import json
import os
import subprocess
import sys
import tempfile
import time
from dataclasses import replace
from pathlib import Path

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import hold  # noqa: E402
from keeper import Choice, NotProven, choose, send  # noqa: E402
from processes import ALLOWED, GONE, REFUSED, Machine, Process  # noqa: E402

UID = 501
BOX_STARTED_US = 1_000

KEEPER = Process(10, 1_000, UID, "keeper")
SUPERVISOR = Process(20, 900, UID, "qa")
CANARY = Process(21, 950, UID, "canary")
OWNER = Process(22, 100, UID, "agent")
WITNESSES = [SUPERVISOR, CANARY, OWNER]
DAEMON = Process(30, 1_100, UID, "zeno-daemon")
SHELL = Process(31, 1_200, UID, "zsh")
EVERYDAY = Process(40, 50, UID, "zeno-daemon")
LATER_EDITOR = Process(41, 2_000, UID, "editor")
SAFARI_TAB = Process(42, 2_000, UID, "WebContent")


class FakeMachine:
    """A Mac with a box on it. `sandbox_on` is whether the box's profile really applied."""

    def __init__(self, sandbox_on=True, gone=(), **changed):
        self.me, self.uid = KEEPER.pid, UID
        everything = [KEEPER, *WITNESSES, DAEMON, SHELL, EVERYDAY, LATER_EDITOR, SAFARI_TAB]
        self.alive = {process.pid: process for process in everything if process not in gone}
        self.boxed = {KEEPER.pid, DAEMON.pid, SHELL.pid} if sandbox_on else set()
        self.in_a_sandbox = self.boxed | {SAFARI_TAB.pid}
        self.signalable = set(self.boxed) if sandbox_on else set(self.alive)
        for name, value in changed.items():
            setattr(self, name, value)

    def processes(self):
        return list(self.alive.values())

    def process(self, pid):
        return self.alive.get(pid)

    def sandboxed(self, pid):
        return pid in self.in_a_sandbox

    def may_signal(self, pid):
        if pid not in self.alive:
            return GONE
        return ALLOWED if pid in self.signalable else REFUSED


def nothing_chosen(what, machine, witnesses=WITNESSES, says=""):
    choice = choose(machine, witnesses, BOX_STARTED_US)
    assert choice.end == [] and choice.unproven, f"{what}: {choice}"
    assert says in choice.unproven, f"{what}: {choice.unproven}"


def test_a_box_that_holds_gives_up_its_own_processes_alone():
    choice = choose(FakeMachine(), WITNESSES, BOX_STARTED_US)
    assert not choice.unproven, choice
    assert choice.end == [DAEMON, SHELL], choice
    assert (choice.unsure, choice.left) == ([], [SAFARI_TAB]), choice


def test_a_keeper_in_no_sandbox_chooses_nothing():
    nothing_chosen("no sandbox", FakeMachine(sandbox_on=False), says="in no sandbox")


def test_a_sandbox_that_allows_every_signal_chooses_nothing():
    everyone = {*FakeMachine().alive}
    nothing_chosen("a profile that allows signals", FakeMachine(signalable=everyone), says="outside the box")
    one_too_many = FakeMachine().signalable | {CANARY.pid}
    nothing_chosen("one witness it may signal", FakeMachine(signalable=one_too_many), says="outside the box")


def test_too_few_live_witnesses_choose_nothing():
    nothing_chosen("two dead", FakeMachine(gone=[SUPERVISOR, CANARY]), says="only 1 of")
    nothing_chosen("all dead", FakeMachine(gone=WITNESSES), says="only 0 of")
    nothing_chosen("none named", FakeMachine(), witnesses=[], says="only 0 of")
    nothing_chosen("one named twice", FakeMachine(), witnesses=[CANARY, CANARY], says="only 1 of")
    assert choose(FakeMachine(gone=[SUPERVISOR]), WITNESSES, BOX_STARTED_US).end == [DAEMON, SHELL]


def test_a_witness_that_would_refuse_anyway_proves_nothing():
    root = replace(CANARY, uid=0)
    machine = FakeMachine()
    machine.alive[root.pid] = root
    nothing_chosen("root's process", machine, witnesses=[SUPERVISOR, root], says="proves nothing")
    nothing_chosen("the keeper itself", FakeMachine(), witnesses=[SUPERVISOR, KEEPER], says="proves nothing")


def test_a_witness_whose_pid_was_used_again_is_dead():
    machine = FakeMachine(gone=[OWNER])
    machine.alive[CANARY.pid] = replace(CANARY, started_us=5_000)
    nothing_chosen("a reused pid", machine, says="only 1 of")


def test_a_process_that_passes_one_test_only_is_reported_and_left():
    allowed = FakeMachine().signalable
    for what, pid in ("unsandboxed", LATER_EDITOR.pid), ("older than the box", EVERYDAY.pid):
        machine = FakeMachine(signalable=allowed | {pid})
        machine.in_a_sandbox = machine.in_a_sandbox | {EVERYDAY.pid}
        choice = choose(machine, WITNESSES, BOX_STARTED_US)
        assert choice.end == [DAEMON, SHELL], f"{what}: {choice}"
        assert [process.pid for process in choice.unsure] == [pid], f"{what}: {choice}"


def test_a_refusal_counts_only_while_the_witness_is_still_that_process():
    machine = FakeMachine(gone=[SUPERVISOR])
    refused = machine.may_signal

    def may_signal(pid):
        machine.alive[CANARY.pid] = replace(CANARY, started_us=5_000)
        return refused(pid)

    machine.may_signal = may_signal
    nothing_chosen("a pid used again just after the question", machine, says="only 1 of")


def ending(machine, on_sweep=lambda machine, sweep: None, status=None, stubborn=()):
    """What a keeper told to end does: its exit status, the signals it would have sent, its last
    report and the number of sweeps. No signal is sent. `on_sweep` changes the machine meanwhile."""
    signals, sweeps, listed = [], [], machine.processes

    def processes():
        sweeps.append(1)
        on_sweep(machine, len(sweeps))
        return listed()

    def kill(pid, number):
        signals.append((pid, number))
        if pid not in stubborn:
            del machine.alive[pid]

    machine.processes, machine.memory_bytes = processes, lambda pid: 0
    plan = {"witnesses": [witness.fields() for witness in WITNESSES], "owner": OWNER.fields()}
    with tempfile.TemporaryFile() as kept, tempfile.TemporaryDirectory() as box:
        keeper = hold.Keeper(Path(box), machine, plan, status or kept.fileno(), None, kill)
        keeper.log = lambda line: None
        exited = keeper.end("asked to", 0)
        kept.seek(0)
        said = kept.readline()
    return exited, signals, json.loads(said) if said else None, len(sweeps)


def test_a_box_has_ended_only_after_three_empty_sweeps_in_a_row():
    late = replace(SHELL, pid=32)

    def on_sweep(machine, sweep):
        if sweep == 3:  # Missed by the second sweep, which was empty.
            machine.alive[late.pid] = late
            machine.signalable |= {late.pid}
            machine.in_a_sandbox |= {late.pid}

    exited, signals, report, sweeps = ending(FakeMachine(), on_sweep)
    assert exited == 0 and report["state"] == "ended" and sweeps == 6, (report, sweeps)
    assert [pid for pid, _ in signals] == [DAEMON.pid, SHELL.pid, late.pid], signals


def test_a_box_with_something_it_is_unsure_of_is_stuck_and_never_ended():
    older = replace(SHELL, started_us=1)  # As if the clock had been set back before it started.
    machine = FakeMachine()
    machine.alive[SHELL.pid] = older
    hold.GIVE_UP_AFTER_S, before = 0.3, hold.GIVE_UP_AFTER_S
    try:
        exited, signals, report, _ = ending(machine)
    finally:
        hold.GIVE_UP_AFTER_S = before
    assert exited == 1 and report["state"] == "stuck", report
    assert report["unsure"] == [older.fields()] and {pid for pid, _ in signals} == {DAEMON.pid}, (report, signals)


def test_a_status_that_cannot_be_written_does_not_stop_the_ending():
    with open("/dev/null", "rb") as unwritable:
        exited, signals, _, _ = ending(FakeMachine(), status=unwritable.fileno())
    assert exited == 0 and [pid for pid, _ in signals] == [DAEMON.pid, SHELL.pid], signals


def test_disk_use_is_added_up_across_sweeps():
    with tempfile.TemporaryDirectory() as directory:
        for number in range(20):
            (Path(directory) / f"d{number}").mkdir()
            (Path(directory) / f"d{number}/file").write_bytes(b"x" * 8192)
        disk = hold.DiskUse(directory)
        disk.measure(0)
        assert disk.bytes == 0
        disk.measure(10)
        assert disk.bytes >= 20 * 8192, disk.bytes
        measured = disk.bytes
        disk.measure(10)
        assert disk.bytes == measured, "a second round counted something twice"


def sent(machine, choice, **changed):
    """What `send` would signal, or why it refused. No signal is sent."""
    for name, value in changed.items():
        setattr(machine, name, value)
    signals = []
    try:
        send(machine, choice, 15, lambda pid, number: signals.append((pid, number)))
    except NotProven as refused:
        assert signals == [], signals
        return str(refused)
    return signals


def test_only_what_was_chosen_behind_a_proof_is_signaled():
    machine = FakeMachine()
    choice = choose(machine, WITNESSES, BOX_STARTED_US)
    assert sent(machine, choice) == [(DAEMON.pid, 15), (SHELL.pid, 15)]

    unsandboxed = FakeMachine(sandbox_on=False)
    assert "no sandbox" in sent(unsandboxed, choose(unsandboxed, WITNESSES, BOX_STARTED_US))
    assert "nobody has checked" in sent(FakeMachine(), Choice(end=[EVERYDAY]))
    assert "no sandbox" in sent(FakeMachine(), choice, in_a_sandbox={DAEMON.pid, SHELL.pid})
    for never in KEEPER, replace(DAEMON, pid=1), replace(DAEMON, pid=0), replace(DAEMON, pid=-1):
        assert "never the box's" in sent(FakeMachine(), replace(choice, end=[never])), never


def test_a_pid_used_again_since_the_sweep_is_not_signaled():
    machine = FakeMachine()
    choice = choose(machine, WITNESSES, BOX_STARTED_US)
    machine.alive[DAEMON.pid] = replace(LATER_EDITOR, pid=DAEMON.pid)
    del machine.alive[SHELL.pid]
    assert sent(machine, choice) == []


def test_on_this_mac_a_keeper_in_no_sandbox_chooses_nothing():
    """The real decision about the real processes here, which this process may all signal."""
    machine = Machine()
    sleepers = [subprocess.Popen(["/bin/sleep", "60"]) for _ in range(2)]
    try:
        witnesses = [machine.process(sleeper.pid) for sleeper in sleepers]
        assert all(witnesses), witnesses
        assert machine.may_signal(sleepers[0].pid) == ALLOWED
        choice = choose(machine, witnesses, 0)
        assert choice.end == [] and choice.unproven, choice
        # Even if the kernel were wrong about the sandbox, the witnesses give it away.
        machine.sandboxed = lambda pid: True
        choice = choose(machine, witnesses, 0)
        assert choice.end == [] and "outside the box" in choice.unproven, choice
    finally:
        for sleeper in sleepers:
            sleeper.kill()
            sleeper.wait()


def test_a_process_that_has_exited_is_gone_before_its_parent_reaps_it():
    machine = Machine()
    exited = subprocess.Popen(["/usr/bin/true"])
    try:
        until = time.monotonic() + 10
        while machine.process(exited.pid) and time.monotonic() < until:
            time.sleep(0.01)
        os.kill(exited.pid, 0)  # Still there to be reaped, or this raises.
        assert machine.may_signal(exited.pid) == GONE
    finally:
        exited.wait()


def main():
    tests = [test for name, test in globals().items() if name.startswith("test_")]
    if sys.platform != "darwin":
        print("qa keeper: skipped, a QA box needs macOS")
        return
    for test in tests:
        test()
    print(f"qa keeper: {len(tests)} tests passed")


if __name__ == "__main__":
    main()
