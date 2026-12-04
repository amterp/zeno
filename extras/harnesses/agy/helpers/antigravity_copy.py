"""What the differs and refresh helpers share: where Antigravity keeps its copy of Muster's
plugin, and whether that copy is this directory's."""

import json
import os
import shutil
import signal
import subprocess
import sys
from pathlib import Path

NAME = "muster"
# The directory as Muster names it, so that a refresh installs from the path an install does.
HERE = os.environ.get("MUSTER_HARNESS_DIR") or Path(__file__).resolve().parent.parent
PLUGIN = Path(HERE) / "plugin"
# Under the ten seconds Muster gives a differs helper, so a step that hangs is stopped here, with
# what it started, and said, rather than the whole helper being stopped by Muster.
STEP_SECONDS = 8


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
    line = " ".join(words)
    try:
        step = subprocess.Popen(words, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    except OSError as error:
        raise Trouble(f"`{line}` failed ({error})")
    try:
        out, err = step.communicate(timeout=STEP_SECONDS)
    except subprocess.TimeoutExpired:
        timed_out = f"`{line}` failed (it timed out after {STEP_SECONDS} seconds and was stopped)"
        stop_everything(timed_out)
        step.kill()
        raise Trouble(timed_out)
    if step.returncode != 0:
        said = err.decode(errors="replace").strip()
        raise Trouble(f"`{line}` failed (exit status: {step.returncode}: {said})")
    return out


def stop_everything(reason):
    """Ends this helper with everything it started, a step's own children included, when it
    leads its process group, as it does when Muster runs it. Run any other way, it may share its
    group with whatever ran it, and only the step itself is stopped."""
    if os.getpgrp() != os.getpid():
        return
    print(reason, file=sys.stderr, flush=True)
    os.killpg(0, signal.SIGKILL)


def copy_now(root):
    """Antigravity's copy of Muster's plugin, or None when it keeps none. Where Antigravity
    installs it, without asking Antigravity; anywhere else Antigravity lists it, by asking."""
    copy = copy_in(root, root / NAME)
    if copy is not None:
        return copy
    if shutil.which("agy") is None:
        return None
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
