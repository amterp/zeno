"""What the differs and refresh helpers share: where Antigravity keeps its copy of Muster's
plugin, and whether that copy is this directory's."""

import json
import os
import subprocess
import sys
from pathlib import Path

NAME = "muster"
# The directory as Muster names it, so that a refresh installs from the path an install does.
HERE = os.environ.get("MUSTER_HARNESS_DIR") or Path(__file__).resolve().parent.parent
PLUGIN = Path(HERE) / "plugin"
STEP_SECONDS = 10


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
        ran = subprocess.run(words, capture_output=True, timeout=STEP_SECONDS)
    except subprocess.TimeoutExpired:
        raise Trouble(f"`{line}` failed (it timed out after {STEP_SECONDS} seconds and was stopped)")
    except OSError as error:
        raise Trouble(f"`{line}` failed ({error})")
    if ran.returncode != 0:
        said = ran.stderr.decode(errors="replace").strip()
        raise Trouble(f"`{line}` failed (exit status: {ran.returncode}: {said})")
    return ran.stdout


def installed(root):
    """Antigravity's own account of Muster's plugin: (its copy, whether it is enabled), or None
    when Antigravity lists no plugin of that name."""
    listing = run(["agy", "plugin", "list", "--json"])
    try:
        entries = json.loads(listing)
    except ValueError as error:
        raise Trouble(f"invalid Antigravity plugin listing: {error}")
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
