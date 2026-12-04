"""What Codex's install, differs and refresh helpers share: where Codex keeps its copy of Muster's
plugin, which `muster` marketplace it has registered, and running Codex's commands within a time
limit. Written for the Python 3.9 macOS ships."""

import json
import os
import shlex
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
PLUGIN_LIST = ["codex", "plugin", "list", "--json"]


def shell_line(words):
    """`words` as one line a person can paste into a shell, whatever the paths in it hold."""
    return " ".join(shlex.quote(word) for word in words)


class Trouble(Exception):
    """Something that stops a helper, said in a line for the person."""


class StepFailed(Trouble):
    """One of Codex's commands, and why it did not do its work."""

    def __init__(self, words, reason):
        self.line = shell_line(words)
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
    if in_muster_versions(root):
        return True
    if str(root).endswith(("Contents/Resources/extras", "Contents/Resources/extras/harnesses/codex")):
        return True
    return resolved(root / "harnesses/codex") == resolved(HERE)


def in_muster_versions(root):
    """Whether `root` lies where Muster keeps a version, under `$MUSTER_HOME/daemon/`."""
    home = os.environ.get("MUSTER_HOME")
    if not home:
        return False
    versions = Path(home) / "daemon"
    return any(under in root.parents for under in (versions, resolved(versions)))


def a_muster_version(root):
    """Whether `root` is where Muster registered a version's marketplace: exactly
    `$MUSTER_HOME/daemon/<version>/extras`, or that version's `extras/harnesses/codex`."""
    home = os.environ.get("MUSTER_HOME")
    if not home:
        return False
    versions = Path(home) / "daemon"
    for extras in (root, root.parent.parent):
        if extras.name == "extras" and extras.parent.parent in (versions, resolved(versions)):
            return extras == root or root == extras / "harnesses/codex"
    return False


def plugin_commands(replace):
    commands = []
    if replace:
        commands.append(["codex", "plugin", "marketplace", "remove", MARKETPLACE])
    commands.append(["codex", "plugin", "marketplace", "add", str(HERE)])
    commands.append(["codex", "plugin", "add", PLUGIN_ID])
    return commands


def muster_marketplace(steps):
    """The root Codex has registered for its `muster` marketplace, None when it has none. When
    Codex cannot list its marketplaces because that root is one an earlier Muster left and no
    longer holds a marketplace, as after updating Muster in place, the root its error names.
    Raises StepFailed when the listing fails for any other reason."""
    status, out, err = steps.run(LISTING)
    if status == 0:
        return registered(out)
    said = err.decode(errors="replace").strip()
    # Only a root Muster can account for: a directory an earlier Muster left, or a version of
    # Muster since removed, by its exact path. Any other missing path, such as Codex's own copy of a Git
    # marketplace, is not this helper's to replace.
    for root in unlistable_roots(said):
        if (root.is_dir() and is_stale(root)) or (not root.exists() and a_muster_version(root)):
            return root
    raise StepFailed(LISTING, f"exit status: {status}: {said}")


def unlistable_roots(said):
    """Each path Codex's listing error may name as the `muster` marketplace's root, as Codex 0.173
    words it ("- `muster` at <root>: <reason>"). The reason may hold `: ` too, so every prefix
    ending before one is a candidate, shortest first."""
    lead = f"- `{MARKETPLACE}` at "
    for line in said.splitlines():
        if not line.startswith(lead):
            continue
        rest = line[len(lead):]
        at = rest.find(": ")
        while at >= 0:
            yield Path(rest[:at])
            at = rest.find(": ", at + 1)


def out_of_date(steps, copy):
    """Whether a refresh has work to do: `copy` differs, or Codex's `muster` marketplace is one an
    earlier Muster left. Updating Muster in place can leave that marketplace unlistable whatever
    the copy holds, and only a refresh replaces it. A listing that fails for another reason says
    nothing about the copy."""
    if differs(copy):
        return True
    try:
        root = muster_marketplace(steps)
    except StepFailed:
        return False
    return root is not None and is_stale(root)


def plugin_enabled(steps):
    """Whether Codex leaves Muster's plugin on, as its `plugin list` says: True or False, or None
    when Codex cannot say. A plugin Codex does not list as installed is not turned off."""
    status, out, _ = steps.run(PLUGIN_LIST)
    if status != 0:
        return None
    try:
        installed = json.loads(out).get("installed")
    except (ValueError, AttributeError):
        return None
    if not isinstance(installed, list):
        return None
    for plugin in installed:
        if isinstance(plugin, dict) and plugin.get("pluginId") == PLUGIN_ID:
            enabled = plugin.get("enabled")
            return enabled if isinstance(enabled, bool) else None
    return True


def say_stopped(trouble):
    print(trouble, file=sys.stderr)
    sys.exit(2)
