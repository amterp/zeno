"""Translate Antigravity hook and status JSON into the daemon's report arguments."""

import fcntl
import hashlib
import json
import math
import os
from pathlib import Path
import re
import shlex
import stat
import subprocess
import sys
import tempfile
import time


STATES = {
    "working": "working",
    "tool_use": "working",
    "reviewing": "working",
    "idle": "idle",
}

TRANSCRIPT_TAIL_BYTES = 1024 * 1024
# Antigravity truncates injected PreInvocation system messages at ~48 KiB. Stay safely below that
# cap so our truncation footer always reaches the model intact.
MAX_INJECTED_BYTES = 40_000
# The SessionStart hook's timeout in hooks.json, less a margin for Python's own start.
HOOK_SECONDS = 4.5
HEADER_RE = re.compile(r"^--- (\S+) #(\d+) \| ")
COMPACT_RE = re.compile(r"\s*/compact(?:\s|$)")


def decode_stdout(raw):
    if not raw:
        return ""
    if isinstance(raw, str):
        return raw.rstrip("\r\n")
    return raw.decode("utf-8", errors="replace").rstrip("\r\n")


def bounded_system_message(text):
    encoded = text.encode("utf-8")
    if len(encoded) <= MAX_INJECTED_BYTES:
        return text
    earliest = {}
    for line in text.split("\n"):
        match = HEADER_RE.match(line)
        if match:
            group, seq = match.group(1), int(match.group(2))
            if group not in earliest or seq < earliest[group]:
                earliest[group] = seq
    generic_footer = (
        "\n\n[zeno] truncated to fit Antigravity's hook limit; "
        "read the full messages with `zeno msg log --group <group>`"
    )
    if earliest:
        commands = ", ".join(
            f"`zeno msg log --group {shlex.quote(group)} --since {max(0, seq - 1)}`"
            for group, seq in earliest.items()
        )
        footer = (
            f"\n\n[zeno] truncated to fit Antigravity's hook limit; "
            f"read the full messages with {commands}"
        )
    else:
        footer = generic_footer
    footer_bytes = footer.encode("utf-8")
    if len(footer_bytes) >= MAX_INJECTED_BYTES:
        footer = generic_footer
        footer_bytes = footer.encode("utf-8")
    budget = MAX_INJECTED_BYTES - len(footer_bytes)
    prefix = encoded[:budget].decode("utf-8", errors="ignore")
    newline = prefix.rfind("\n")
    if newline != -1 and len(prefix) - newline <= 1024:
        prefix = prefix[:newline]
    return prefix + footer


def send(daemon, cwd, arguments, state=None, read_messages=False):
    agent = ["--agent", "agy"] if state is None else ["--agent", "agy", "--state", state]
    if not read_messages:
        try:
            return (
                subprocess.run(
                    [daemon, "report", *agent, *arguments],
                    cwd=cwd,
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    timeout=3,
                    check=False,
                ).returncode
                in (0, 4),
                "",
            )
        except (OSError, subprocess.TimeoutExpired):
            return False, ""

    try:
        result = subprocess.run(
            [daemon, "report", *agent, *arguments, "--read-messages", "at-work"],
            cwd=cwd,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=6,
            check=False,
        )
    except subprocess.TimeoutExpired as exc:
        return False, decode_stdout(exc.stdout)
    except OSError:
        return False, ""

    text = decode_stdout(result.stdout)
    if (
        result.returncode == 2
        and not text.strip()
        and b"is not an option" in (result.stderr or b"")
    ):
        return send(daemon, cwd, arguments, state, read_messages=False)
    return result.returncode in (0, 4), text


def last_compaction(transcript):
    """The step of the newest compaction in the transcript's tail, or None."""
    try:
        with open(transcript, "rb") as file:
            start = max(0, file.seek(0, os.SEEK_END) - TRANSCRIPT_TAIL_BYTES)
            file.seek(start)
            lines = file.read().split(b"\n")
    except OSError:
        return None
    for line in reversed(lines[1:] if start else lines):
        if b'"CHECKPOINT"' not in line:
            continue
        try:
            record = json.loads(line)
        except ValueError:
            continue
        if not isinstance(record, dict):
            continue
        content = record.get("content")
        step = record.get("step_index")
        if (
            record.get("type") == "CHECKPOINT"
            and record.get("status") == "DONE"
            and isinstance(content, str)
            and content.startswith("# Resuming from a compaction")
            and type(step) is int
        ):
            return step
    return None


def session_start(daemon, sampled_at):
    """What `zeno-daemon session-start` says to a conversation starting in this pane, or "".

    The daemon owns the text so that it describes the Zeno running this pane, whatever Zeno this
    copy of the plugin came from. It gets what is left of the hook's time once the report is
    sent, since agy discards the output of a hook that runs past its timeout.
    """
    left = HOOK_SECONDS - (time.monotonic_ns() - sampled_at) / 1e9
    if left < 0.25:
        return ""
    try:
        result = subprocess.run(
            [daemon, "session-start"],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            timeout=min(1.5, left),
            check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return ""
    return decode_stdout(result.stdout) if result.returncode == 0 else ""


def hook_report(daemon, payload, seen, sampled_at):
    conversation = payload.get("conversationId")
    if not conversation or conversation != os.environ.get("ANTIGRAVITY_CONVERSATION_ID"):
        return ""
    root = payload.get("rootConversationId")
    if isinstance(root, str) and root and root != conversation:
        return ""
    if sampled_at < seen.get("hook_sampled_at", 0):
        return ""

    event = payload.get("hookEventName")
    known = seen.get("conversation")
    changed = known != conversation
    args = []
    state = None
    transcript = payload.get("transcriptPath")
    has_transcript = (
        isinstance(transcript, str) and os.path.isabs(transcript) and "\0" not in transcript
    )
    if event == "PreInvocation":
        if known and changed and seen.get("pending_conversation") != conversation:
            return ""
        state = "working"
    elif event == "Stop":
        if changed:
            return ""
        if payload.get("fullyIdle") is True and payload.get("continuationActive") is False:
            state = "idle"
    elif event != "SessionStart":
        return ""

    if event in ("SessionStart", "PreInvocation"):
        if changed or has_transcript:
            args.extend(("--session-id", conversation))
        if changed:
            args.extend(("--context-session", conversation))
            if known:
                args.extend(("--clear", "--session-started"))
        if has_transcript:
            args.extend(("--session-transcript", transcript, "--session-directory", payload["cwd"]))

    # A compaction the conversation already held when this launch met it is not news.
    compaction = last_compaction(transcript) if has_transcript else None
    compacted = (
        not changed
        and "compaction" in seen
        and compaction is not None
        and compaction != seen["compaction"]
    )
    if compacted:
        args.extend(("--context-compacted", "--context-change-id", f"{conversation}:{compaction}"))

    if not (args or state):
        return ""
    # The model call of a compaction runs this hook too. Messages handed to it would count as read
    # and then go with the context being replaced, so they stay unread and wake the agent after.
    asked = payload.get("lastUserInput")
    compacting = isinstance(asked, str) and COMPACT_RE.match(asked) is not None
    ok, messages = send(
        daemon,
        payload["cwd"],
        args,
        state,
        read_messages=(event == "PreInvocation" and not compacting),
    )
    if not ok:
        if event == "SessionStart" and known and changed:
            # The next PreInvocation can retry this transition if the start report failed.
            seen["pending_conversation"] = conversation
            seen["hook_sampled_at"] = sampled_at
        return messages
    if event == "SessionStart" and changed:
        # Only once the daemon took the report as the pane's own: a nested agy's hook can carry
        # this pane's environment and a conversation of its own.
        brief = session_start(daemon, sampled_at)
        messages = "\n\n".join(part for part in (brief, messages) if part)
    seen["conversation"] = conversation
    seen["hook_sampled_at"] = sampled_at
    seen["sampled_at"] = max(seen.get("sampled_at", 0), sampled_at)
    if changed:
        seen.pop("pending_conversation", None)
        seen.pop("compaction", None)
        seen.pop("stale_used", None)
        seen.pop("used", None)
    if compaction is not None:
        seen["compaction"] = compaction
    elif has_transcript:
        seen.setdefault("compaction", None)
    if compacted:
        seen["stale_used"] = seen.get("used")
        seen.pop("status", None)
    if changed or state is not None:
        seen["turn_stopped"] = state == "idle"
        seen.pop("status", None)
    return messages


def status_state(payload):
    if payload.get("tool_confirmation_pending") is True:
        return "blocked"
    return STATES.get(payload.get("agent_state"))


def count(value):
    return value if type(value) is int and value >= 0 else None


def context_measure(window):
    """The report's arguments for how full the context is: the tokens it holds and the model's
    whole window when agy gives both, which the report turns into a percent of the whole window,
    else agy's own percent."""
    size = count(window.get("context_window_size"))
    usage = window.get("current_usage")
    if size and isinstance(usage, dict):
        parts = [
            count(usage.get(key))
            for key in ("input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens")
        ]
        if parts[0] is not None:
            tokens = sum(part or 0 for part in parts)
            return ["--context-tokens", str(tokens), "--context-window-tokens", str(size)]
    used = window.get("used_percentage")
    if type(used) in (float, int) and math.isfinite(used) and 0 <= used <= 100:
        return ["--context-used", str(used)]
    return None


def status_report(daemon, payload, seen, state, sampled_at):
    conversation = payload.get("conversation_id")
    known = seen.get("conversation")
    if known and conversation != known:
        return
    if sampled_at < seen.get("sampled_at", 0):
        return
    if not state:
        seen.pop("status", None)
        return
    # agy can finish drawing the old turn after its Stop hook already reported idle.
    if seen.get("turn_stopped"):
        state = None

    args = []
    model = payload.get("model")
    if isinstance(model, dict) and isinstance(model.get("display_name"), str):
        effort = model.get("effort")
        args.extend(("--model", model["display_name"], "--effort", effort if isinstance(effort, str) else ""))

    window = payload.get("context_window")
    if known and isinstance(window, dict):
        measure = context_measure(window)
        if measure is not None:
            seen["used"] = measure
            # agy goes on giving the size from before a compaction until its next turn ends.
            if seen.get("stale_used") != measure:
                seen.pop("stale_used", None)
                args.extend(("--context-session", known, *measure))
    title = payload.get("conversation_title")
    if known and isinstance(title, str) and title:
        args.extend(("--session-name", title))

    status = [state, args]
    if seen.get("status") == status or not (args or state):
        return
    ok, _ = send(daemon, payload["cwd"], args, state)
    if ok:
        seen["status"] = status
        seen["sampled_at"] = sampled_at


def foreground_group(mode):
    tty = os.open("/dev/tty", os.O_RDONLY | os.O_NOCTTY)
    try:
        foreground = os.tcgetpgrp(tty)
        # agy runs each hook in its own process group. Hooks retain their ancestry for the
        # daemon's attribution. Detached status reports can only use the foreground group.
        return foreground if mode == "hook" or os.getpgrp() == foreground else None
    finally:
        os.close(tty)


def report(mode, daemon, socket, pane, payload, sampled_at):
    cwd = payload.get("cwd")
    if not isinstance(cwd, str) or not os.path.isabs(cwd):
        return ""
    group = foreground_group(mode)
    if group is None:
        return ""

    directory = Path(tempfile.gettempdir()) / f"zeno-agy-{os.getuid()}"
    directory.mkdir(mode=0o700, exist_ok=True)
    info = directory.lstat()
    if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077:
        return ""
    key = hashlib.sha256(f"{socket}\0{pane}".encode()).hexdigest()
    fd = os.open(directory / key, os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o600)
    messages = ""
    try:
        with os.fdopen(fd, "r+") as cache:
            state = status_state(payload) if mode == "status" else None
            lock = fcntl.LOCK_EX
            # Esc and a Stop that still has background tasks can leave idle to the status line.
            # Let that final sample reach the daemon even if the preceding report is still sending.
            if mode == "status" and state != "idle":
                lock |= fcntl.LOCK_NB
            fcntl.flock(cache, lock)
            if foreground_group(mode) != group:
                return ""
            try:
                seen = json.load(cache)
            except ValueError:
                seen = {}
            if not isinstance(seen, dict) or seen.get("group") != group:
                seen = {"group": group}
            previous = seen.copy()

            if mode == "hook":
                messages = hook_report(daemon, payload, seen, sampled_at)
            else:
                status_report(daemon, payload, seen, state, sampled_at)
            if seen != previous:
                cache.seek(0)
                json.dump(seen, cache)
                cache.truncate()
    except OSError:
        if messages.strip():
            return messages
        raise
    return messages


def main():
    sampled_at = time.monotonic_ns()
    mode = sys.argv[1]
    daemon = os.environ.get("ZENO_DAEMON")
    socket = os.environ.get("ZENO_DAEMON_SOCKET")
    pane = os.environ.get("ZENO_PANE")
    messages = ""
    try:
        if daemon and socket and pane:
            payload = json.load(sys.stdin)
            if isinstance(payload, dict):
                if mode == "status" and sys.argv[2:] == ["--background"] and os.fork() != 0:
                    return
                messages = report(mode, daemon, socket, pane, payload, sampled_at) or ""
    except (OSError, ValueError, TypeError, OverflowError):
        pass
    finally:
        if mode == "hook":
            output = (
                {
                    "injectSteps": [
                        {"systemMessage": {"systemMessage": bounded_system_message(messages)}}
                    ]
                }
                if messages.strip()
                else {}
            )
            print(json.dumps(output), flush=True)


if __name__ == "__main__":
    main()
