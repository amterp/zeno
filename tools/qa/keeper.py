"""Chooses which processes belong to a QA box, and signals those, for the keeper that ends them.

The keeper runs inside the box, where the kernel lets it signal only what the box started. Every
process of the person's would pass that test if the sandbox were not on, so nothing is chosen until
the sandbox has been shown to hold, and each process has to pass a second test that rests on no
signal.
"""

from dataclasses import dataclass, field, replace

from processes import ALLOWED, GONE, REFUSED

# Processes outside the box that have to refuse the keeper before it may choose anything.
WITNESSES_NEEDED = 2


@dataclass(frozen=True)
class Choice:
    """What one sweep found. `unproven` says why the sandbox was not shown to hold, and is empty
    only when `choose` has just shown that it does."""
    unproven: str = "nobody has checked"
    end: list = field(default_factory=list)
    # What the keeper may signal, but which fails the second test. It may be the box's, so a box with
    # any of these has not ended.
    unsure: list = field(default_factory=list)
    # Sandboxed and newer than the box, but refused: another box's, or an app's own.
    left: list = field(default_factory=list)

    def only(self, processes):
        """This choice, of `processes` alone."""
        return replace(self, end=[process for process in self.end if process in processes])


def why_unproven(machine, witnesses):
    """Why this process cannot be shown to be in a sandbox that keeps it from `witnesses`, or ""."""
    if not machine.sandboxed(machine.me):
        return "the kernel says the keeper is in no sandbox"
    refusing = set()
    for witness in witnesses:
        if witness.uid != machine.uid or witness.pid == machine.me:
            # Another user's process refuses with no sandbox at all.
            return f"process {witness.pid} proves nothing, since it is not another process of this user"
        if machine.process(witness.pid) != witness:
            continue  # It has ended, and its pid may be somebody else's by now.
        answer = machine.may_signal(witness.pid)
        if answer == ALLOWED:
            return f"the keeper may signal process {witness.pid}, which is outside the box"
        # Looked up again, so that the refusal is known to be this process's.
        if answer == REFUSED and machine.process(witness.pid) == witness:
            refusing.add(witness)
    if len(refusing) < WITNESSES_NEEDED:
        return f"only {len(refusing)} of the {WITNESSES_NEEDED} processes needed outside the box are alive and refuse"
    return ""


def choose(machine, witnesses, box_started_us):
    """The box's processes. Changes nothing."""
    unproven = why_unproven(machine, witnesses)
    if unproven:
        return Choice(unproven=unproven)
    end, unsure, left = [], [], []
    for process in machine.processes():
        if process.pid == machine.me or process in witnesses:
            continue
        answer = machine.may_signal(process.pid)
        if answer == GONE:
            continue
        signalable = answer == ALLOWED
        ours_by_age = machine.sandboxed(process.pid) and process.started_us >= box_started_us
        if signalable and ours_by_age:
            end.append(process)
        elif signalable:
            unsure.append(process)
        elif ours_by_age:
            left.append(process)
    return Choice(unproven="", end=end, unsure=unsure, left=left)


class NotProven(Exception):
    pass


def send(machine, choice, number, kill):
    """Send signal `number`, with `kill`, to what `choose` has just chosen, and to nothing else."""
    if choice.unproven or not machine.sandboxed(machine.me):
        raise NotProven(choice.unproven or "the kernel says the keeper is in no sandbox")
    for process in choice.end:
        if process.pid <= 1 or process.pid == machine.me:
            raise NotProven(f"process {process.pid} is never the box's to end")
        if machine.process(process.pid) != process:
            continue  # It has ended, and its pid may be somebody else's by now.
        try:
            kill(process.pid, number)
        except (ProcessLookupError, PermissionError):
            pass  # It has ended since, or the next sweep finds it still there.
