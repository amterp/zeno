"""What the differs and refresh helpers share: where Antigravity keeps its copy of Muster's
plugin, and whether that copy is this directory's."""

import json
import os
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path

NAME = "muster"
# The directory as Muster names it, so that a refresh installs from the path an install does.
HERE = os.environ.get("MUSTER_HARNESS_DIR") or Path(__file__).resolve().parent.parent
PLUGIN = Path(HERE) / "plugin"
# Under the ten seconds Muster gives a differs helper, so a step that hangs is stopped here, with
# what it started, and said, rather than the whole helper being stopped by Muster.
STEP_SECONDS = 8
# When every step must have ended: before the shortest limit Muster gives a helper using this
# module, differs's ten seconds, since a step runs in a process group of its own, which Muster
# stopping this helper would not reach. A refresh, with a minute, sets its own.
deadline = time.monotonic() + 9


class Trouble(Exception):
    """Something that stops a helper, said in a line for the person."""


def plugins_root():
    home = os.environ.get("HOME")
    return Path(home) / ".gemini/config/plugins" if home else None


def copy_in(root, installed):
    """`installed` as a real directory strictly inside `root`, or None: Antigravity's copy of a
    plugin is always one of its plugins directory's own."""
    if not installed.is_absolute():
        return None
    try:
        root = root.resolve(strict=True)
        installed = installed.resolve(strict=True)
    except OSError:
        return None
    if installed != root and root in installed.parents and installed.is_dir():
        return installed
    return None


def differs(copy):
    """Whether any file the plugin ships is missing from `copy` or not the same there."""
    for path in sorted(PLUGIN.rglob("*")):
        if not path.is_file():
            continue
        try:
            theirs = (copy / path.relative_to(PLUGIN)).read_bytes()
        except OSError:
            return True
        if theirs != path.read_bytes():
            return True
    return False


def run(words):
    """What `words` printed, run in a process group of its own and stopped with everything it
    started once it runs past its limit."""
    line = " ".join(words)
    limit = min(STEP_SECONDS, deadline - time.monotonic())
    if limit <= 0:
        raise Trouble(f"`{line}` was not run: the helper ran out of time before it")
    try:
        step = subprocess.Popen(
            words,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            start_new_session=True,
        )
    except OSError as error:
        raise Trouble(f"`{line}` failed ({error})")
    try:
        out, err = step.communicate(timeout=limit)
    except subprocess.TimeoutExpired:
        stop_group(step)
        raise Trouble(f"`{line}` failed (it timed out after {round(limit)} seconds and was stopped)")
    if step.returncode != 0:
        said = err.decode(errors="replace").strip()
        raise Trouble(f"`{line}` failed (exit status: {step.returncode}: {said})")
    return out


def stop_group(step):
    """Kills `step`'s process group, reaps the step, then kills the group again every 10 ms until
    nothing is left in it, for at most a second: a child mid-fork when the first signal arrived
    can leave one behind (as Muster's own run_within does)."""
    # macOS answers EPERM rather than ESRCH for a group whose members have all exited but are not
    # yet reaped, which happens once the step's children are left to launchd.
    try:
        os.killpg(step.pid, signal.SIGKILL)
    except (ProcessLookupError, PermissionError):
        pass
    step.wait()
    for stream in (step.stdout, step.stderr):
        stream.close()
    give_up = time.monotonic() + 1
    while time.monotonic() < give_up:
        try:
            os.killpg(step.pid, signal.SIGKILL)
        except ProcessLookupError:
            return
        except PermissionError:
            pass
        time.sleep(0.01)


def copy_now(root):
    """Antigravity's copy of Muster's plugin, or None when it keeps none: the one it lists, as
    `refresh` replaces, so that a check and a refresh read the same copy. Only with no `agy` to
    ask, where Antigravity installs one."""
    if shutil.which("agy") is None:
        return copy_in(root, root / NAME)
    found = installed(root)
    return found[0] if found else None


def installed(root):
    """Antigravity's own account of Muster's plugin: (its copy, whether it is enabled), or None
    when Antigravity lists no plugin of that name."""
    listing = run(["agy", "plugin", "list", "--json"])
    try:
        entries = json.loads(listing)
    except ValueError as error:
        raise Trouble(f"invalid Antigravity plugin listing: {error}")
    if not isinstance(entries, list):
        raise Trouble("invalid Antigravity plugin listing: not a list of plugins")
    found = None
    for entry in entries:
        name = entry.get("name") if isinstance(entry, dict) else None
        if not isinstance(name, str):
            raise Trouble("Antigravity listed a plugin without a name")
        if name != NAME:
            continue
        if found is not None:
            raise Trouble("Antigravity listed the Muster plugin twice.")
        path = entry.get("path")
        if not isinstance(path, str):
            raise Trouble("Antigravity listed Muster without a path")
        copy = copy_in(root, Path(path))
        if copy is None:
            raise Trouble(
                "Antigravity listed Muster outside its plugins directory or at an invalid path"
            )
        enabled = entry.get("enabled")
        if not isinstance(enabled, bool):
            raise Trouble("Antigravity did not say whether Muster is enabled")
        found = (copy, enabled)
    return found


def fail(trouble):
    print(trouble, file=sys.stderr)
    sys.exit(2)
