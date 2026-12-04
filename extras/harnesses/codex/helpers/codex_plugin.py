"""What Codex's install, differs and refresh helpers share: where Codex keeps its copy of Muster's
plugin, which `muster` marketplace it has registered, and running Codex's commands within a time
limit. Written for the Python 3.9 macOS ships."""

import json
import os
import re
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


def out_of_date(home, copy):
    """Whether a refresh has work to do: `copy` differs, or the `muster` marketplace Codex records
    is one an earlier Muster left. Updating Muster in place can leave that marketplace without the
    manifest Codex needs to list it, whatever the copy holds, and only a refresh replaces it."""
    root = configured_root(home)
    return differs(copy) or (root is not None and is_stale(root))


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


def muster_marketplace(steps, home):
    """The root Codex has registered for its `muster` marketplace, None when it has none. When
    Codex cannot list its marketplaces because that root is one an earlier Muster left and no
    longer holds a marketplace, as after updating Muster in place, the root Codex's config.toml
    records for it. Raises StepFailed when the listing fails for any other reason."""
    status, out, err = steps.run(LISTING)
    if status == 0:
        return registered(out)
    root = configured_root(home)
    if root is not None and is_stale(root):
        return root
    said = err.decode(errors="replace").strip()
    raise StepFailed(LISTING, f"exit status: {status}: {said}")


def configured_root(home):
    """The directory Codex's config.toml records for a local `muster` marketplace, None for none,
    for any other kind of source, such as a Git repository, and whenever the file holds a line
    this cannot read, which might hide the real entry: a caller removes what this names."""
    entries = config_entries(home) or []
    if any(path is None for path, _ in entries):
        return None
    settings = dict(entries)
    table = ("marketplaces", MARKETPLACE)
    source = settings.get(table + ("source",))
    if settings.get(table + ("source_type",)) != "local" or not isinstance(source, str):
        return None
    return Path(source)


def plugin_enabled(steps, home):
    """Whether Codex leaves Muster's plugin on: True or False, or None when that cannot be told.
    Codex's own `plugin list` says, when it can list; otherwise its config.toml, read as far as
    `config_entries` reads it."""
    status, out, _ = steps.run(PLUGIN_LIST)
    if status == 0:
        try:
            installed = json.loads(out).get("installed")
        except (ValueError, AttributeError):
            installed = None
        for plugin in installed if isinstance(installed, list) else []:
            if isinstance(plugin, dict) and plugin.get("pluginId") == PLUGIN_ID:
                enabled = plugin.get("enabled")
                if isinstance(enabled, bool):
                    return enabled
    return configured_enabled(home)


def configured_enabled(home):
    """Whether Codex's config.toml leaves Muster's plugin on: True or False, or None when the file
    holds a line this cannot read, which might be the plugin's setting written another way."""
    entries = config_entries(home)
    if entries is None:
        return True
    if any(path is None for path, _ in entries):
        return None
    setting = ("plugins", PLUGIN_ID, "enabled")
    for path, value in entries:
        if path == setting and isinstance(value, bool):
            return value
    for path, value in entries:
        if value is not HEADER and setting[: len(path)] == path:
            return None
    return True


UNREAD = object()
HEADER = object()


def config_entries(home):
    """Codex's config.toml as (key path, value) for each line, None when there is no such file. A
    key path takes in its table's header, so `[plugins.'a']` then `enabled = false` and
    `plugins."a".enabled = false` give the same one. Reads single-line strings and booleans with
    bare, quoted or dotted keys; a value in any other form is UNREAD. A line this cannot read at
    all, or one starting a value that runs past it, also comes back with no path and its text as
    the value. Not TOML at large."""
    if home is None:
        return None
    try:
        text = (home / "config.toml").read_text()
    except OSError:
        return None
    lines = text.splitlines()
    table = ()
    entries = []
    at = 0
    while at < len(lines):
        line = lines[at]
        at += 1
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        if stripped.startswith("["):
            brackets = "]]" if stripped.startswith("[[") else "]"
            header = scan_key(stripped, len(brackets))
            if header is not None and stripped[header[1]:].startswith(brackets):
                table = tuple(header[0])
                entries.append((table, HEADER))
            else:
                table = None
                entries.append((None, line))
            continue
        key = scan_key(stripped, 0)
        if table is None or key is None or not stripped[key[1]:].startswith("="):
            entries.append((None, line))
            continue
        value_text = stripped[key[1] + 1:].strip()
        entries.append((table + tuple(key[0]), value_of(value_text)))
        after = past_value(value_text, lines, at)
        if after > at:
            # Where a value spanning lines ends depends on escapes and nesting this does not
            # follow, so the lines after it cannot be trusted either.
            entries.append((None, line))
        at = after
    return entries


def past_value(text, lines, at):
    """Where the next key starts, `lines[at]` onward, after a value starting with `text` that may
    run past its line: a multi-line string, or an array or inline table across lines."""
    for quote in ('"""', "'''"):
        if text.startswith(quote):
            if text.count(quote) >= 2:
                return at
            while at < len(lines) and quote not in lines[at]:
                at += 1
            return at + 1
    depth = bracket_depth(text)
    while depth > 0 and at < len(lines):
        depth += bracket_depth(lines[at])
        at += 1
    return at


def bracket_depth(text):
    """How many more brackets `text` opens than it closes, outside strings and comments."""
    depth = 0
    quote = None
    for char in text:
        if quote:
            quote = None if char == quote else quote
        elif char in "\"'":
            quote = char
        elif char == "#":
            break
        elif char in "[{":
            depth += 1
        elif char in "]}":
            depth -= 1
    return depth


def scan_key(text, at):
    """The parts of the dotted key starting at `at` in `text`, and where it ends after any space;
    None when there is no key there."""
    parts = []
    while True:
        while at < len(text) and text[at] in " \t":
            at += 1
        if at >= len(text):
            return None
        if text[at] == '"':
            end = closing_quote(text, at)
            if end < 0:
                return None
            part = basic_string(text[at:end + 1])
            if part is None:
                return None
            parts.append(part)
            at = end + 1
        elif text[at] == "'":
            end = text.find("'", at + 1)
            if end < 0:
                return None
            parts.append(text[at + 1:end])
            at = end + 1
        else:
            start = at
            while at < len(text) and (text[at].isalnum() or text[at] in "_-"):
                at += 1
            if at == start:
                return None
            parts.append(text[start:at])
        while at < len(text) and text[at] in " \t":
            at += 1
        if at < len(text) and text[at] == ".":
            at += 1
            continue
        return parts, at


def closing_quote(text, start):
    at = start + 1
    while at < len(text):
        if text[at] == "\\":
            at += 2
            continue
        if text[at] == '"':
            return at
        at += 1
    return -1


TOML_ONLY_ESCAPE = re.compile(r"\\\\|\\U([0-9A-Fa-f]{8})|\\x([0-9A-Fa-f]{2})|\\e")


def basic_string(quoted):
    """A TOML basic string's value, `quoted` holding its quotes; None when it is not one. JSON reads
    the same escapes except three, which become the characters they stand for first."""

    def plain(match):
        if match.group(0) == "\\\\":
            return match.group(0)
        number = match.group(1) or match.group(2)
        character = chr(int(number, 16)) if number else "\x1b"
        return json.dumps(character)[1:-1]

    try:
        return json.loads(TOML_ONLY_ESCAPE.sub(plain, quoted))
    except (ValueError, OverflowError):
        return None


def value_of(text):
    if text.startswith(('"""', "'''")):
        return UNREAD
    if text.startswith('"'):
        end = closing_quote(text, 0)
        value = basic_string(text[:end + 1]) if end > 0 else None
        return UNREAD if value is None else value
    if text.startswith("'"):
        end = text.find("'", 1)
        return text[1:end] if end > 0 else UNREAD
    return {"true": True, "false": False}.get(text.split("#")[0].strip(), UNREAD)


def say_stopped(trouble):
    print(trouble, file=sys.stderr)
    sys.exit(2)
