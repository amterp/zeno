"""What Codex's install, differs and refresh helpers share: where Codex keeps its copy of Muster's
plugin, which `muster` marketplace it has registered, and running Codex's commands within a time
limit. Written for the Python 3.9 macOS ships."""

import json
import os
import signal
import subprocess
import sys
import time
from pathlib import Path

MARKETPLACE = "muster"
PLUGIN_ID = "muster-codex@muster"
# The directory as Muster names it, unresolved: Codex records the path it is given, and
# `~/.muster/extras` outlives the version it points at.
HERE = Path(os.environ.get("MUSTER_HARNESS_DIR") or Path(__file__).resolve().parent.parent)
PLUGIN = HERE / "plugin"
LISTING = ["codex", "plugin", "marketplace", "list", "--json"]


class Trouble(Exception):
    """Something that stops a helper, said in a line for the person."""


class StepFailed(Trouble):
    """One of Codex's commands, and why it did not do its work."""

    def __init__(self, words, reason):
        self.line = " ".join(words)
        super().__init__(f"`{self.line}` failed ({reason})")


class Steps:
    """Codex's commands for one helper run, each stopped after `step_seconds`, and all of them by
    the time Muster's own limit for the helper is near. A step runs in a process group of its own
    so that stopping it stops what it started; Muster stopping this helper would not reach that
    group, so the helper must finish first."""

    MARGIN_SECONDS = 5

    def __init__(self, step_seconds, helper_seconds):
        self.step_seconds = step_seconds
        self.deadline = time.monotonic() + helper_seconds - self.MARGIN_SECONDS

    def run(self, words):
        """What `words` printed, as (exit status, stdout, stderr). Raises StepFailed when it
        could not be run or ran out of time."""
        limit = min(self.step_seconds, self.deadline - time.monotonic())
        if limit <= 0:
            raise StepFailed(words, "it was not run: the helper ran out of time before it")
        try:
            step = subprocess.Popen(
                words,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                start_new_session=True,
            )
        except OSError as error:
            raise StepFailed(words, f"it could not be run: {error}")
        try:
            out, err = step.communicate(timeout=limit)
        except subprocess.TimeoutExpired:
            stop_group(step)
            raise StepFailed(words, f"it timed out after {round(limit)} seconds and was stopped")
        return step.returncode, out, err

    def require(self, words):
        """Like `run`, for a step whose failure stops the helper: its stdout when it succeeded."""
        status, out, err = self.run(words)
        if status != 0:
            said = err.decode(errors="replace").strip()
            raise StepFailed(words, f"exit status: {status}: {said}")
        return out


def stop_group(step):
    """Kills `step`'s process group, reaps the step, then kills the group again every 10 ms until
    nothing is left in it, for at most a second: a child mid-fork when the first signal arrived
    can leave one behind (as Muster's own run_within does)."""
    try:
        os.killpg(step.pid, signal.SIGKILL)
    except ProcessLookupError:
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
        time.sleep(0.01)


def codex_home():
    explicit = os.environ.get("CODEX_HOME")
    if explicit:
        return Path(explicit)
    home = os.environ.get("HOME")
    return Path(home) / ".codex" if home else None


def copy_now(home):
    """The copy Codex runs: the newest directory under its cache for the plugin, since Codex names
    a local plugin's version itself. None when it has none."""
    cache = home / "plugins/cache/muster/muster-codex"
    try:
        versions = [entry for entry in cache.iterdir() if entry.is_dir()]
    except OSError:
        return None
    return max(versions, key=lambda entry: entry.stat().st_mtime, default=None)


def differs(copy):
    """Whether a file the plugin ships is missing from `copy` or not the same there. Markdown is
    left out: Codex asks for hooks to be trusted again only when they change, so a refresh over a
    README would cost a review for nothing."""
    for path in sorted(PLUGIN.rglob("*")):
        if not path.is_file() or path.suffix == ".md":
            continue
        try:
            theirs = (copy / path.relative_to(PLUGIN)).read_bytes()
        except OSError:
            return True
        if theirs != path.read_bytes():
            return True
    return False


def registered(listing):
    """The root Codex records for its `muster` marketplace in `listing`, None when it has none.
    Raises StepFailed for a listing this cannot read."""
    try:
        value = json.loads(listing)
    except ValueError as error:
        raise StepFailed(LISTING, f"its listing was not JSON: {error}")
    marketplaces = value.get("marketplaces") if isinstance(value, dict) else None
    if not isinstance(marketplaces, list):
        raise StepFailed(LISTING, "its listing had no marketplaces array")
    for entry in marketplaces:
        if isinstance(entry, dict) and entry.get("name") == MARKETPLACE:
            root = entry.get("root")
            return Path(root) if isinstance(root, str) else None
    return None


def resolved(path):
    try:
        return path.resolve(strict=True)
    except OSError:
        return path


def is_ours(root):
    return root == HERE or root == resolved(HERE)


def is_stale(root):
    """Whether a registered `muster` marketplace is one an earlier Muster install left, which this
    install replaces: gone, kept where Muster keeps a version (under `$MUSTER_HOME/daemon/`, or in
    an app bundle), or the `extras` this directory sits in, as Muster registered it before its
    harnesses were directories. Codex records a marketplace by its resolved path and refuses to
    add a second `muster`, so one of these would stop every later install. A marketplace added
    from anywhere else, such as another checkout, is somebody's choice and stays."""
    if is_ours(root):
        return False
    if not root.exists():
        return True
    home = os.environ.get("MUSTER_HOME")
    if home:
        versions = Path(home) / "daemon"
        for under in (versions, resolved(versions)):
            if under in root.parents:
                return True
    if str(root).endswith(("Contents/Resources/extras", "Contents/Resources/extras/harnesses/codex")):
        return True
    return resolved(root / "harnesses/codex") == resolved(HERE)


def plugin_commands(replace):
    commands = []
    if replace:
        commands.append(["codex", "plugin", "marketplace", "remove", MARKETPLACE])
    commands.append(["codex", "plugin", "marketplace", "add", str(HERE)])
    commands.append(["codex", "plugin", "add", PLUGIN_ID])
    return commands


TABLE = f'[plugins."{PLUGIN_ID}"]'


def plugin_disabled(home):
    """Whether Codex's config.toml turns Muster's plugin off. `codex plugin add` turns it back on
    (Codex 0.173), so a refresh writes this back after adding the plugin again."""
    try:
        text = (home / "config.toml").read_text()
    except OSError:
        return False
    return enabled(text.splitlines()) is False


def enabled(lines):
    """What the plugin's table in `lines` says `enabled` is, or None when it says nothing. Reads
    the one table Codex writes for a plugin, not TOML at large."""
    inside = False
    for line in lines:
        stripped = line.strip()
        if stripped.startswith("["):
            inside = stripped == TABLE
            continue
        key, _, value = stripped.partition("=")
        if inside and key.strip() == "enabled":
            value = value.split("#")[0].strip()
            return {"true": True, "false": False}.get(value)
    return None


def disable_again(home):
    """Sets the plugin's `enabled` back to false in Codex's config.toml, written whole and moved
    into place, through a link to it where there is one."""
    config = (home / "config.toml").resolve()
    lines = config.read_text().splitlines(keepends=True)
    inside = False
    done = False
    for index, line in enumerate(lines):
        stripped = line.strip()
        if stripped.startswith("["):
            inside = stripped == TABLE
            continue
        if inside and stripped.partition("=")[0].strip() == "enabled":
            lines[index] = "enabled = false\n"
            done = True
            break
    if not done:
        if lines and not lines[-1].endswith("\n"):
            lines[-1] += "\n"
        lines.append(f"\n{TABLE}\nenabled = false\n")
    temporary = config.with_name(f".{config.name}.muster-{os.getpid()}")
    temporary.write_text("".join(lines))
    os.replace(temporary, config)


def say_stopped(trouble):
    print(trouble, file=sys.stderr)
    sys.exit(2)
