"""What Codex's install, differs and refresh helpers share: where Codex keeps its copy of Zeno's
plugin, which `zeno` marketplace it has registered, and running Codex's commands within a time
limit. Written for the Python 3.9 macOS ships."""

import json
import os
import shlex
import signal
import subprocess
import sys
import time
from pathlib import Path

MARKETPLACE = "zeno"
PLUGIN_ID = "zeno-codex@zeno"
# The directory as Zeno names it, unresolved: Codex records the path it is given, and
# `~/.zeno/extras` outlives the version it points at.
HERE = Path(os.environ.get("ZENO_HARNESS_DIR") or Path(__file__).resolve().parent.parent)
PLUGIN = HERE / "plugin"
LISTING = ["codex", "plugin", "marketplace", "list", "--json"]
PLUGIN_LIST = ["codex", "plugin", "list", "--json"]


def resolved(path):
    try:
        return path.resolve(strict=True)
    except OSError:
        return path


def stable_dir():
    """The stable path to this harness directory through Zeno's `extras` link when it points
    here, else `HERE` itself."""
    zeno_home = os.environ.get("ZENO_HOME")
    if not zeno_home:
        home = os.environ.get("HOME")
        if home:
            zeno_home = str(Path(home) / ".zeno")
    if zeno_home:
        candidate = Path(zeno_home) / "extras" / "harnesses" / HERE.name
        if candidate.exists() and resolved(candidate) == resolved(HERE):
            return candidate
    return HERE


SOURCE = stable_dir()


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


class StepTimedOut(StepFailed):
    """One of Codex's commands that did not finish in time."""

    def waiting(self):
        """This, with what the person can do about it."""
        return Trouble(
            "Codex itself is waiting, probably on the network, and a refresh may work later: "
            f"{self}"
        )


class Steps:
    """Codex's commands for one helper run, each stopped after `step_seconds`, and all of them by
    the time Zeno's own limit for the helper is near. A step runs in a process group of its own
    so that stopping it stops what it started; Zeno stopping this helper would not reach that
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
            raise StepTimedOut(words, "it was not run: the helper ran out of time before it")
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
            raise StepTimedOut(words, f"it timed out after {round(limit)} seconds and was stopped")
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
    can leave one behind (as Zeno's own run_within does)."""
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
    cache = home / "plugins/cache/zeno/zeno-codex"
    try:
        versions = [entry for entry in cache.iterdir() if entry.is_dir()]
    except OSError:
        return None
    return max(versions, key=lambda entry: entry.stat().st_mtime, default=None)


def differs(copy):
    """Whether a file the plugin ships is missing from `copy` or not the same there. Markdown is
    left out, except the skills the agent reads: a refresh can make Codex ask for its hooks to be
    trusted again, which a README alone is not worth."""
    for path in sorted(PLUGIN.rglob("*")):
        relative = path.relative_to(PLUGIN)
        if not path.is_file() or (path.suffix == ".md" and relative.parts[0] != "skills"):
            continue
        try:
            theirs = (copy / relative).read_bytes()
        except OSError:
            return True
        if theirs != path.read_bytes():
            return True
    return False


def registered(listing):
    """The root Codex records for its `zeno` marketplace in `listing`, None when it has none.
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


def is_ours(root):
    return root == SOURCE or root == HERE or resolved(root) == resolved(HERE)


def plugin_commands(replace):
    commands = []
    if replace:
        commands.append(["codex", "plugin", "marketplace", "remove", MARKETPLACE])
    commands.append(["codex", "plugin", "marketplace", "add", str(SOURCE)])
    commands.append(["codex", "plugin", "add", PLUGIN_ID])
    return commands


def zeno_marketplace(steps):
    """The root Codex has registered for its `zeno` marketplace, None when it has none. Raises
    StepFailed, with Codex's reason, when Codex cannot list its marketplaces."""
    return registered(steps.require(LISTING))


def unlistable(failed):
    """`failed`, a listing Codex could not give, with what the person can do about it."""
    return Trouble(
        f"{failed}. Codex cannot list its marketplaces, so Zeno leaves its registration alone. "
        "If Codex's reason names the `zeno` marketplace, its root no longer holds Zeno's "
        "files, as after updating in place a Zeno that registered them: run `zeno harness "
        "install codex`, which registers this directory over it."
    )


def plugin_enabled(steps):
    """Whether Codex leaves Zeno's plugin on, as its `plugin list` says: True or False, or None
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


def enabled_in_config(home):
    """Whether Codex's config.toml plainly turns Zeno's plugin on: one table for it, holding
    `enabled = true`. False for anything else, a file this cannot be sure of included, since
    adding the plugin would turn on one the person had turned off. Python 3.9 reads no TOML."""
    try:
        text = (home / "config.toml").read_text(encoding="utf-8")
    except (OSError, ValueError):
        return False
    # Inside a multi-line string, a line that looks like a table is not one.
    if '"""' in text or "'''" in text:
        return False
    lines = [line.strip() for line in text.splitlines()]
    header = f'[plugins."{PLUGIN_ID}"]'
    named = [line for line in lines if "plugins" in line and PLUGIN_ID in line]
    if named != [header]:
        return False
    settings = []
    for line in lines[lines.index(header) + 1:]:
        if line.startswith("["):
            break
        if "enabled" in line:
            settings.append(line.split("#")[0].replace(" ", "").replace("\t", ""))
    return settings == ["enabled=true"]


def say_stopped(trouble):
    print(trouble, file=sys.stderr)
    sys.exit(2)
