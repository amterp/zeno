#!/usr/bin/env python3
"""Record a harness's screens for corpus/conformance/agent-detection-recorded.json.

Runs the harness in a pseudo-terminal of a fixed size and walks it through the states detection
has to tell apart, writing everything it printed to <out>/raw, and the byte offset each state
was reached at to <out>/marks.json, with the harness's id and version.

    python3 tools/detection-capture.py [--harness claude] [--size 100x30] [--only a,b] <out>
    cargo run -q -p zeno-detect --example render_capture -- <out>

The second renders each marked moment through the terminal the daemon runs and prints the corpus
cases, named "<harness> <version>: <state>". Read them before committing: a screen can carry a
name, an email or a path, and anything a rule does not read should be scrubbed.

Claude Code's phases, in order: `start` (the folder trust prompt, idle at its prompt), `menus`
(menus opened from the prompt), `permission` (working on a request, blocked on a Bash
permission prompt, idle after refusing it), `queue` (at work with its prompt box empty, holding a
draft, and with a message queued), `empty-plan` (plan mode's dialog when no plan was written),
`plan` (its approval dialog over a plan, at work right after approving it, idle after declining
another), `question` (the form of its AskUserQuestion tool), `bash` (the moment a turn starts, and idle after a
turn that ran a Bash command longer than the pane). `--only` runs the named phases after `start`,
and `--size` a narrower pane, where a dialog's question wraps.

OpenCode's, after `start`: `draft`, `image`, `turn` (rung as the doorbell rings, at work, idle after),
`permission` (its config asks before a shell command), `steer` (typing while it works, and
Esc twice), `overlays` (the command palette and the session list) and `start` (the
first moment of a turn). It runs with its data and config in <out> and no credentials in its environment, so
only OpenCode's free models answer; `--binary` names a build other than the one on PATH, since its
free models refuse 1.3.15.

`claude-startup` and `claude-signin` record the screens a fresh Claude Code install shows before
a session starts, with its config in <out> and no credentials: `claude-startup` the theme picker,
the question about an API key in its environment (one that is not a key, with a base URL at
127.0.0.1:9, so nothing reaches the network or any account), the security notes, the folder trust
dialog and the bypass permissions warning, accepting each, then the /login menu opened from the
prompt, and `claude-signin` the login method picker a config with no key shows. Both then choose the
first login method and record the browser sign-in, which nothing finishes: an `open` that does
nothing stands in for the browser. Scrub its URL.

`claude-menus` runs the `menus` phase the same way, past the first-run screens and with one hook and one
MCP server of its own. The menus draw the keys that close them, which a person can rebind, so this is
how to record what they say by default.

`codex-startup` and `codex-signin` record Codex's startup screens rather than its turns, as cases
for `codex`, with its home in <out> and a model provider at 127.0.0.1:9, so nothing they run
reaches the network or any account: `codex-startup` the folder trust dialog and the hooks review,
which <out> being a fresh git repository and a hook in its config bring up, `codex-signin` the
sign-in screen a home with no provider and no login shows, and `codex-update` the update dialog,
which a version Codex is told was released brings up. Only Esc is pressed there: Return would
run the update. `codex-pickers` records, the same way, the lists Codex opens from its composer:
/new's question of where the new conversation runs, and the /model and /permissions pickers.

`agy` records folder trust and the interactive composer. Run it in a scratch directory
with agy already signed in. Its phases are `turn`, `approval`, `commands`, `interrupt`, `draft`
and `image`. The commands phase needs a conversation from an earlier phase. Check quota before
running Gemini 3.8 Flash (Low). `--only draft,image` takes no model turns. With `--conversation
ID`, the recipe opens that agy conversation and stops at the composer unless phases are named.

`image`, for both, pastes image paths quoted as Zeno quotes them for Ctrl+V, and sends nothing.

It spends a few short requests against whatever account the harness is logged in to, and runs it
in <out>, which it trusts when asked. Nothing is sent to the network by this script itself.
"""

from __future__ import annotations

import argparse
import fcntl
import json
import os
import pty
import re
import select
import signal
import struct
import subprocess
import sys
import termios
import time
import zlib
from dataclasses import dataclass
from pathlib import Path
from typing import Callable


class Capture:
    def __init__(
        self,
        out: Path,
        argv: list[str],
        strip: tuple[str, ...],
        columns: int,
        rows: int,
        environment: dict[str, str] | None = None,
        credentials: bool = True,
    ):
        self.out = out
        self.columns, self.rows = columns, rows
        self.raw = bytearray()
        self.marks: list[dict] = []
        pid, fd = pty.fork()
        if pid == 0:
            os.chdir(out)
            # A capture run from inside an agent inherits that agent's session markers, and
            # a harness takes them as a reason to skip its prompts - the very screens wanted.
            for name in [name for name in os.environ if name.startswith(strip)]:
                del os.environ[name]
            if not credentials:
                for name in [name for name in os.environ if CREDENTIAL.search(name)]:
                    del os.environ[name]
            os.environ.update(environment or {})
            os.environ["TERM"] = "xterm-256color"
            # Codex reads where it is from PWD, which a fork leaves as the parent's.
            os.environ["PWD"] = str(out)
            os.execvp(argv[0], argv)
        fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, columns, 0, 0))
        self.pid, self.fd = pid, fd

    def pump(self, seconds: float, until: bytes | None = None) -> bool:
        deadline = time.monotonic() + seconds
        seen_from = len(self.raw)
        while time.monotonic() < deadline:
            ready, _, _ = select.select([self.fd], [], [], 0.05)
            if ready:
                try:
                    chunk = os.read(self.fd, 65536)
                except OSError:
                    return False
                if not chunk:
                    return False
                self.raw.extend(chunk)
                if until is not None and until in self.raw[seen_from:]:
                    return True
        return until is None

    def mark(self, name: str, expect: str, note: str, skip: bool = False) -> None:
        self.marks.append({"name": name, "offset": len(self.raw), "expect": expect, "note": note, "skip": skip})
        print(f"marked {name} at {len(self.raw)} bytes", file=sys.stderr)

    def send(self, text: str) -> None:
        os.write(self.fd, text.encode())

    def title(self) -> str:
        """The last window title the harness set."""
        at = self.raw.rfind(b"\x1b]0;")
        if at < 0:
            return ""
        end = min((i for i in (self.raw.find(b"\x07", at), self.raw.find(b"\x1b\\", at)) if i >= 0), default=len(self.raw))
        return bytes(self.raw[at + 4 : end]).decode(errors="replace")

    def until_title(self, seconds: float, done: Callable[[str], bool]) -> bool:
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            self.pump(0.5)
            if done(self.title()):
                return True
        return False

    def end(self) -> None:
        os.kill(self.pid, signal.SIGTERM)
        self.pump(1)
        os.close(self.fd)
        os.waitpid(self.pid, 0)


def paste_images(capture: Capture) -> None:
    # An 8x8 red PNG.
    def chunk(kind: bytes, data: bytes) -> bytes:
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    png = (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", 8, 8, 8, 2, 0, 0, 0))
           + chunk(b"IDAT", zlib.compress((b"\0" + b"\xff\0\0" * 8) * 8)) + chunk(b"IEND", b""))
    for file, exists, name, note in [
        ("shot.png", True, "an image path pasted", "The path of a PNG, pasted in double quotes."),
        ("it's a $5 `shot`.png", True, "an image path with escapes pasted",
         "A second PNG, whose path holds spaces and characters that the quoting escapes."),
        ("missing.png", False, "the path of no file pasted", "A quoted path that names nothing, after the two images."),
    ]:
        path = capture.out / file
        if exists:
            path.write_bytes(png)
        # As quoted_image_path in crates/zeno-core/src/input/image.rs.
        quoted = re.sub(r'([\\"$`])', r"\\\1", str(path))
        capture.send(f'\x1b[200~"{quoted}"\x1b[201~')
        capture.pump(3)
        capture.mark(name, "idle", note)


# What a variable holding a credential is called, for a harness that must reach none of them.
CREDENTIAL = re.compile(r"KEY|TOKEN|SECRET|PASSWORD|CREDENTIAL", re.IGNORECASE)


@dataclass
class Harness:
    # The command, given the folder it runs in.
    argv: Callable[[Path], list[str]]
    # Environment variables a parent agent leaves behind, by prefix.
    strip: tuple[str, ...]
    start: Callable[[Capture], None]
    phases: dict[str, Callable[[Capture], None]]
    # Variables the harness runs with, given the folder it runs in.
    environment: Callable[[Path], dict[str, str]] = lambda out: {}
    # Whether it may see the credentials in this environment.
    credentials: bool = True
    # The manifest the cases are for, when not the harness's own name.
    agent: str = ""


# --- Claude Code -------------------------------------------------------------------------------


def claude_start(capture: Capture) -> None:
    if capture.pump(30, b"trust"):
        capture.pump(1.5)
        capture.mark("folder trust prompt", "blocked", "Claude Code asks before it works in a folder it has not seen.")
        capture.send("\r")
    capture.pump(10, b"shortcuts")
    capture.pump(3)
    capture.mark("idle at the prompt", "idle", "Claude Code waiting at its prompt box for a request.")


def claude_menus(capture: Capture) -> None:
    # Menus someone opens from the prompt, whose footers read like a dialog waiting on them.
    # Neither agent nor person is waiting on the other: detection leaves the state as it was.
    # Their titles are drawn in pieces, so there is no text to wait for.
    for command in ["hooks", "mcp", "memory"]:
        capture.send(f"/{command}")
        capture.pump(1)
        capture.send("\r")
        capture.pump(4)
        capture.mark(
            f"the /{command} menu",
            "unknown",
            f"/{command} opened from the prompt: nobody is waiting on anybody, and the state stays what it was.",
            skip=True,
        )
        if command == "hooks":
            # The first hook on the recording machine, which from 2.1.358 is one level down.
            capture.send("\r")
            capture.pump(3)
            capture.mark("the /hooks menu, a hook", "unknown", "/hooks, one hook opened: still a menu someone opened.", skip=True)
            capture.send("\x1b")
            capture.pump(1)
        capture.send("\x1b")
        capture.pump(2)


def claude_permission(capture: Capture) -> None:
    # A command that asks permission on any account, and harms nothing if it is allowed: the
    # directory does not exist, and would be inside the capture's own folder anyway.
    capture.send("Run this exact shell command with the Bash tool and nothing else: rm -rf ./no-such-dir")
    capture.pump(1)
    capture.send("\r")
    capture.pump(2.5)
    capture.mark("working on a request", "working", "Claude Code thinking about the request, its spinner in the title.")
    if capture.pump(90, b"proceed"):
        capture.pump(1.5)
        capture.mark("bash permission prompt", "blocked", "Claude Code asking whether it may run the command.")
        capture.send("\x1b")
        capture.pump(4)
        capture.mark("idle after refusing", "idle", "The prompt refused with Esc; Claude Code back at its prompt.")


def claude_queue(capture: Capture) -> None:
    # Work long enough to type into: what is typed while Claude Code works stays in its prompt
    # box, and a Return queues it for the running turn. No tool, so no dialog.
    capture.send("Without using any tools, write a 600-word story about a lighthouse keeper.")
    capture.pump(1)
    capture.send("\r")
    capture.pump(4)
    capture.mark("working with an empty prompt box", "working", "Claude Code writing, its prompt box empty below the spinner.")
    capture.send("and give it a title")
    capture.pump(1.5)
    capture.mark("working with a draft in the prompt box", "working", "Words typed into the prompt box while Claude Code works, not yet sent.")
    capture.send("\r")
    capture.pump(1.5)
    capture.mark("working with a message queued", "working", "The words sent with Return while Claude Code works: queued for the running turn.")
    capture.pump(90, b"\xe2\x9c\xb3 ")


PLAN = (
    "Plan to create a file named {name} holding the word hi. Do not explore anything: write that "
    "one line to the plan file, and then call the ExitPlanMode tool."
)


def claude_into_plan_mode(capture: Capture) -> None:
    # Shift+Tab cycles the permission modes, from whichever one the session is in.
    for _ in range(5):
        capture.send("\x1b[Z")
        if capture.pump(2, b"plan mode on"):
            return


def claude_plan(capture: Capture) -> None:
    claude_into_plan_mode(capture)
    size = f"{capture.columns} columns"
    for name, answer in [("approved.txt", "\r"), ("declined.txt", "\x1b")]:
        capture.send(PLAN.format(name=name))
        capture.pump(1)
        capture.send("\r")
        if not capture.pump(120, b"proceed"):
            return
        capture.pump(2)
        if answer == "\r":
            capture.mark(
                "plan approval dialog",
                "blocked",
                f"Plan mode's ExitPlanMode dialog, asking whether to go ahead with the plan, in a pane {size} wide.",
            )
            capture.send(answer)
            capture.pump(0.8)
            capture.mark(
                "working right after approving the plan",
                "working",
                "The plan approved with Return: Claude Code at work on it, the dialog's question gone from below the last rule.",
            )
            capture.pump(90, b"\xe2\x9c\xb3 ")
            capture.pump(2)
            # Approving left plan mode; back into it for the second plan.
            claude_into_plan_mode(capture)
        else:
            capture.send(answer)
            capture.pump(4)
            capture.mark("idle after declining the plan", "idle", "The plan dialog left with Esc; Claude Code back at its prompt, still planning.")


def claude_empty_plan(capture: Capture) -> None:
    claude_into_plan_mode(capture)
    capture.send("Write no plan and no file. Call the ExitPlanMode tool right away.")
    capture.pump(1)
    capture.send("\r")
    asked_from = len(capture.raw)
    capture.pump(60, b"needs your approval")
    capture.pump(2)
    # Its words are drawn apart, with the cursor moved between them. The dialog over a written plan
    # sends the same notification, and asks something else.
    words = b" ".join(re.sub(rb"\x1b\[[0-9;?]*[A-Za-z]", b" ", capture.raw[asked_from:]).split())
    if b"wants to exit plan mode" in words:
        capture.mark(
            "plan mode's dialog with no plan written",
            "blocked",
            f"Claude Code asking whether to leave plan mode, having written no plan, in a pane {capture.columns} columns wide.",
        )
    else:
        print("empty-plan: Claude Code never showed its dialog for no plan, so nothing was marked", file=sys.stderr)
    capture.send("\x1b")
    capture.pump(4)


# Longer than any pane it is recorded in, so the row Claude Code draws for the finished call is
# cut off with an ellipsis.
LONG_ECHO = "echo " + " ".join(["the quick brown fox jumps over the lazy dog"] * 4)


def claude_question(capture: Capture) -> None:
    capture.send(
        "Use the AskUserQuestion tool to ask me one question, which color theme the new dashboard "
        "should use, with the options Dark, Light and System. Do nothing else."
    )
    capture.pump(1)
    capture.send("\r")
    # Its footer, whose words are drawn apart in a narrow pane.
    if not capture.pump(90, b"cancel"):
        print("question: Claude Code never showed its question form, so nothing was marked", file=sys.stderr)
        return
    capture.pump(2)
    capture.mark(
        "question form",
        "blocked",
        f"Claude Code's AskUserQuestion form waiting for an answer, in a pane {capture.columns} columns wide.",
    )
    capture.send("\x1b")
    capture.pump(4)


def claude_bash(capture: Capture) -> None:
    capture.send(f"Run this exact shell command with the Bash tool and nothing else, then reply with the single word done: {LONG_ECHO}")
    capture.pump(1)
    capture.send("\r")
    capture.pump(0.3)
    capture.mark("the moment a turn starts", "working", "A third of a second after the request was sent, before the spinner has a timer.")
    # Allowed if it asks: the command only prints.
    asked_from = len(capture.raw)
    done = lambda title: title.startswith("✳ ") or b"proceed" in capture.raw[asked_from:]
    if capture.until_title(90, done) and b"proceed" in capture.raw[asked_from:]:
        capture.pump(1)
        capture.send("\r")
        capture.until_title(90, lambda title: title.startswith("✳ "))
    capture.pump(3)
    capture.mark(
        "idle after a turn ending on a long Bash call",
        "idle",
        "A turn ended on a Bash call too long for the pane, whose row is cut off with an ellipsis like a spinner's words.",
    )


CLAUDE = Harness(
    argv=lambda out: ["claude", "--permission-mode", "default"],
    strip=("CLAUDE", "ZENO_"),
    start=claude_start,
    phases={
        "menus": claude_menus,
        "permission": claude_permission,
        "queue": claude_queue,
        # Before any plan is written, since a session keeps the one it has.
        "empty-plan": claude_empty_plan,
        "plan": claude_plan,
        "question": claude_question,
        "bash": claude_bash,
    },
)

# Claude Code with its config in the capture's folder and no credentials, for the screens a fresh
# install shows before a session starts. The API key is not one, and is sent nowhere: the base URL
# is a port nothing listens at.
def claude_fresh(out: Path, api_key: bool) -> dict[str, str]:
    config, home, bin = out / ".claude-config", out / ".home", out / ".bin"
    for folder in (config, home, bin):
        folder.mkdir(exist_ok=True)
    # Signing in opens a browser, which a capture has no use for.
    opener = bin / "open"
    opener.write_text("#!/bin/sh\nexit 0\n")
    opener.chmod(0o755)
    environment = {
        "HOME": str(home),
        "PATH": f"{bin}:{os.environ['PATH']}",
        "BROWSER": str(opener),
        "CLAUDE_CONFIG_DIR": str(config),
        "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
    }
    if api_key:
        environment["ANTHROPIC_API_KEY"] = "sk-ant-api03-not-a-key-" + "0" * 40
        environment["ANTHROPIC_BASE_URL"] = "http://127.0.0.1:9"
    return environment


def claude_menus_environment(out: Path) -> dict[str, str]:
    environment = claude_fresh(out, api_key=True)
    config = Path(environment["CLAUDE_CONFIG_DIR"])
    # Past the first-run screens, so that the session opens at its prompt.
    config.joinpath(".claude.json").write_text(json.dumps({
        "hasCompletedOnboarding": True,
        "customApiKeyResponses": {"approved": [environment["ANTHROPIC_API_KEY"][-20:]], "rejected": []},
        "projects": {str(out): {"hasTrustDialogAccepted": True}},
        "mcpServers": {"fixture": {"command": "/usr/bin/false"}},
    }))
    hook = {"matcher": "Bash", "hooks": [{"type": "command", "command": "/usr/bin/true"}]}
    config.joinpath("settings.json").write_text(json.dumps({"hooks": {"PreToolUse": [hook]}}))
    return environment


DOWN, UP = "\x1b[B", "\x1b[A"


def press(capture: Capture, keys: list[str]) -> None:
    for key in keys:
        capture.send(key)
        capture.pump(0.3)


def claude_startup(capture: Capture) -> None:
    # Each screen is answered the way that moves on to the next: the theme as it is, the key, the
    # folder (the capture's own) and bypass mode accepted.
    capture.pump(20, b"/theme")
    capture.pump(2)
    capture.mark("theme picker", "blocked", "A fresh install asks for a theme before anything else.")
    # Each screen, and the keys that answer it once it has been marked.
    screens = [
        (b"API key", "API key question", "Claude Code asks whether to use the API key it found in its environment.", [UP, "\r"]),
        (b"Security notes", "security notes", "Claude Code's security notes, waiting for Return.", ["\r"]),
        (b"trust this folder", "folder trust dialog", "Claude Code asks whether to trust a folder it has not seen, \"No, exit\" selected.", [DOWN, "\r"]),
        (b"Bypass Permissions mode", "bypass permissions warning", "Started in bypass mode, Claude Code asks to have its risks accepted, \"No, exit\" selected.", [DOWN, "\r"]),
    ]
    answer = ["\r"]
    for wanted, name, note, then in screens:
        press(capture, answer)
        capture.pump(15, wanted)
        capture.pump(2)
        capture.mark(name, "blocked", note)
        answer = then
    press(capture, answer)
    capture.pump(15, b"bypass permissions on")
    capture.pump(2)
    capture.mark("idle after the startup screens", "idle", "Every startup screen answered: Claude Code at its prompt box.")
    # /login opened from the prompt offers the first-run login picker's options, and is a menu
    # somebody opened rather than a screen the session is waiting on.
    capture.send("/login")
    capture.pump(1)
    capture.send("\r")
    capture.pump(15, b"login method")
    capture.pump(2)
    capture.mark("the /login menu", "unknown", "/login opened from the prompt: nobody is waiting on anybody, and the state stays what it was.", skip=True)
    claude_browser_signin(capture, "browser sign-in from /login", "unknown", "The first login method chosen in the /login menu: still a menu somebody opened, so the state stays what it was.", skip=True)
    capture.send("\x1b")
    capture.pump(2)


def claude_signin(capture: Capture) -> None:
    capture.pump(20, b"/theme")
    capture.pump(2)
    capture.send("\r")
    capture.pump(15, b"login method")
    capture.pump(2)
    capture.mark("login method picker", "blocked", "A fresh install with no API key asks how to log in before any session starts.")
    claude_browser_signin(capture, "browser sign-in", "blocked", "The first login method chosen, Claude Code waits for the browser, or for a code pasted from it.")


def claude_browser_signin(capture: Capture, name: str, expect: str, note: str, skip: bool = False) -> None:
    # Never finished: the URL and its codes are to be scrubbed from what is kept.
    capture.send("\r")
    capture.pump(15, b"Opening")
    capture.pump(0.3)
    capture.mark(name.replace("sign-in", "opening to sign in"), expect, "For the few seconds before Claude Code shows the sign-in URL.", skip)
    capture.pump(15, b"Paste")
    capture.pump(5)
    capture.mark(name, expect, note, skip)


CLAUDE_MENUS = Harness(
    argv=lambda out: ["claude"],
    strip=("CLAUDE", "ANTHROPIC", "ZENO_"),
    start=claude_start,
    phases={"menus": claude_menus},
    environment=claude_menus_environment,
    credentials=False,
    agent="claude",
)

CLAUDE_STARTUP = Harness(
    argv=lambda out: ["claude", "--dangerously-skip-permissions"],
    strip=("CLAUDE", "ZENO_"),
    start=claude_startup,
    phases={},
    environment=lambda out: claude_fresh(out, api_key=True),
    credentials=False,
    agent="claude",
)

CLAUDE_SIGNIN = Harness(
    argv=lambda out: ["claude"],
    strip=("CLAUDE", "ZENO_"),
    start=claude_signin,
    phases={},
    environment=lambda out: claude_fresh(out, api_key=False),
    credentials=False,
    agent="claude",
)

# --- Codex -------------------------------------------------------------------------------------


def spinning(title: str) -> bool:
    return bool(title) and "\u2800" <= title[0] <= "\u28ff"


def codex_start(capture: Capture) -> None:
    capture.pump(15, b"Ask Codex")
    capture.pump(3)
    capture.mark("idle at a fresh prompt", "idle", "Codex at its composer for the first time, a suggestion drawn in grey in it.")


def codex_draft(capture: Capture) -> None:
    capture.send("half typed")
    capture.pump(1.5)
    capture.mark("a draft at the prompt", "idle", "Words typed into Codex's composer and not sent: a draft, which the doorbell waits out.")
    capture.send("\x15")
    capture.pump(1.5)
    # A draft whose first line is empty and whose second is blank, pasted.
    capture.send("\x1b[200~\n\nsecond paragraph\x1b[201~")
    capture.pump(1.5)
    capture.mark("a draft opening with a blank line", "idle", "A draft whose first line is empty: still a draft, not an empty composer.")
    for _ in range(3):
        capture.send("\x15")
        capture.pump(0.5)
    capture.send("\x7f")
    capture.pump(1.5)


def codex_approval(capture: Capture) -> None:
    # Read-only, so writing the file needs a person's approval; harmless if it is given.
    capture.send("Create a file named made.txt containing hi, with the shell command: echo hi > made.txt")
    capture.pump(1)
    capture.send("\r")
    capture.pump(2.5)
    capture.mark("working on a request", "working", "Codex working on the request, its spinner in the title.")
    if capture.until_title(90, lambda title: "Action Required" in title):
        capture.pump(2)
        capture.mark("approval prompt", "blocked", "Codex asking whether it may run a command its sandbox does not allow.")
        capture.send("\x1b")
        capture.pump(4)
        capture.mark("idle after declining the command", "idle", "The command declined with Esc: the turn interrupted, Codex back at its composer.")


def codex_turn(capture: Capture) -> None:
    capture.send("Reply with the single word hi.")
    capture.pump(1)
    capture.send("\r")
    capture.pump(1)
    capture.until_title(90, lambda title: not spinning(title))
    capture.pump(2)
    capture.mark("idle after a turn", "idle", "A turn finished: the answer above, Codex at its composer again, the earlier request drawn above with the composer's caret.")


def codex_steer(capture: Capture) -> None:
    # A command that runs long enough to type into; read-only allows it.
    capture.send("Run the shell command sleep 20, and then say done.")
    capture.pump(1)
    capture.send("\r")
    capture.pump(6)
    capture.mark("working with an empty composer", "working", "Codex running a command, its composer empty below the spinner.")
    capture.send("also say the time")
    capture.pump(1.5)
    capture.mark("working with a draft in the composer", "working", "Words typed into the composer while Codex works, not yet sent.")
    capture.send("\r")
    capture.pump(1.5)
    capture.mark("working with a message queued", "working", "The words sent with Return while Codex works: held for after its next tool call.")
    capture.until_title(90, lambda title: not spinning(title))
    capture.pump(2)
    # Esc interrupts a turn with nothing queued.
    capture.send("Run the shell command sleep 20, and then say done.")
    capture.pump(1)
    capture.send("\r")
    capture.pump(6)
    capture.send("\x1b")
    capture.pump(4)
    capture.mark("idle after interrupting", "idle", "The turn interrupted with Esc: Codex says so above its composer.")


CODEX = Harness(
    argv=lambda out: [
        "codex",
        "-c", "check_for_update_on_startup=false",
        "-c", "notify=[]",
        # Trusted for this run only: answering the trust question writes it into ~/.codex.
        "-c", f'projects={{"{out}"={{trust_level="trusted"}}}}',
        "-m", "gpt-6.1-terra",
        "-c", 'model_reasoning_effort="low"',
        "-a", "on-request",
        "-s", "read-only",
    ],
    strip=("CODEX_", "ZENO_"),
    start=codex_start,
    phases={"draft": codex_draft, "approval": codex_approval, "turn": codex_turn, "steer": codex_steer},
)

# Codex with its home in the capture's folder and no credentials, for the screens it shows before
# a session starts. `--no-daemon` keeps it from leaving a shared app-server running behind it.
def codex_home(out: Path, config: str, check_for_update: bool = False) -> dict[str, str]:
    home = out / ".codex-home"
    home.mkdir(exist_ok=True)
    checks = "true" if check_for_update else "false"
    (home / "config.toml").write_text(f"check_for_update_on_startup = {checks}\n" + config)
    return {"CODEX_HOME": str(home)}


# A model provider nothing listens at, so Codex asks for no login and no turn reaches a model.
UNREACHABLE_PROVIDER = """model = "dummy"
model_provider = "unreachable"
[model_providers.unreachable]
name = "unreachable"
base_url = "http://127.0.0.1:9/v1"
"""


def codex_startup_environment(out: Path) -> dict[str, str]:
    # A fresh repository is a folder Codex asks to trust, and a hook it has not seen is one it
    # asks to review.
    subprocess.run(["git", "init", "-q", str(out)], check=True)
    hook = '[[hooks.Stop]]\n[[hooks.Stop.hooks]]\ntype = "command"\ncommand = "true"\n'
    return codex_home(out, UNREACHABLE_PROVIDER + hook)


def codex_startup(capture: Capture) -> None:
    # Codex draws a dialog's words apart with cursor moves, so single words are waited for.
    capture.pump(20, b"folder?")
    capture.pump(2)
    capture.mark("folder trust dialog", "blocked", "Codex asks whether to trust a folder it has not seen, its composer drawn above the dialog.")
    capture.send("\r")
    capture.pump(15, b"review")
    capture.pump(2)
    capture.mark("hooks review dialog", "blocked", "Codex asks about hooks it has not seen before it takes a prompt, its composer drawn above the dialog.")
    capture.send("\x1b")
    capture.pump(4)
    capture.mark("idle after skipping the hooks review", "idle", "The hooks review skipped with Esc: Codex at its composer, the dialog gone.")


def codex_update_environment(out: Path) -> dict[str, str]:
    # Where Codex keeps the last version it heard of, checked just now, so it asks nobody.
    environment = codex_home(out, UNREACHABLE_PROVIDER, check_for_update=True)
    checked = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
    version = {"latest_version": "99.0.0", "last_checked_at": checked, "dismissed_version": None}
    (out / ".codex-home" / "version.json").write_text(json.dumps(version))
    return environment


def codex_update(capture: Capture) -> None:
    capture.pump(20, b"Skip")
    capture.pump(2)
    capture.mark("update dialog", "blocked", "Codex offers to update before it starts, its composer drawn above the dialog.")
    capture.send("\x1b")
    capture.pump(4)
    capture.mark("idle after skipping the update", "idle", "The update skipped with Esc: Codex at its composer, the dialog gone.")


def codex_signin(capture: Capture) -> None:
    capture.pump(20, b"ChatGPT")
    capture.pump(2)
    capture.mark("sign-in screen", "blocked", "A Codex with no login and no other provider asks how to sign in before anything else.")


def codex_pickers_environment(out: Path) -> dict[str, str]:
    subprocess.run(["git", "init", "-q", str(out)], check=True)
    trusted = f'[projects."{out}"]\ntrust_level = "trusted"\n'
    return codex_home(out, UNREACHABLE_PROVIDER + trusted)


def codex_picker(capture: Capture, command: str, until: bytes, name: str, expect: str, note: str, skip: bool = False) -> None:
    capture.send(command)
    capture.pump(1)
    capture.send("\r")
    capture.pump(10, until)
    capture.pump(2)
    capture.mark(name, expect, note, skip=skip)
    capture.send("\x1b")
    capture.pump(3)


def codex_pickers(capture: Capture) -> None:
    capture.pump(20, b"Ask Codex")
    capture.pump(2)
    codex_picker(capture, "/new", b"worktree", "/new asking where the new conversation runs", "blocked", "/new in a git repository asks whether the new conversation keeps this worktree: the command waits on the answer.")
    capture.mark("idle after leaving the /new question", "idle", "The question left with Esc: Codex at its composer.")
    codex_picker(capture, "/model", b"Effort", "the model picker", "unknown", "/model opened from the composer, under the same footer as /new's question: a picker somebody opened, so the state stays what it was.", skip=True)
    codex_picker(capture, "/permissions", b"Permissions", "the permissions picker", "unknown", "/permissions opened from the composer: a picker somebody opened, so the state stays what it was.", skip=True)


CODEX_PICKERS = Harness(
    argv=lambda out: ["codex", "--no-daemon"],
    strip=("CODEX_", "ZENO_"),
    start=codex_pickers,
    phases={},
    environment=codex_pickers_environment,
    credentials=False,
    agent="codex",
)

CODEX_STARTUP = Harness(
    argv=lambda out: ["codex", "--no-daemon"],
    strip=("CODEX_", "ZENO_"),
    start=codex_startup,
    phases={},
    environment=codex_startup_environment,
    credentials=False,
    agent="codex",
)

CODEX_UPDATE = Harness(
    argv=lambda out: ["codex", "--no-daemon"],
    strip=("CODEX_", "ZENO_"),
    start=codex_update,
    phases={},
    environment=codex_update_environment,
    credentials=False,
    agent="codex",
)

CODEX_SIGNIN = Harness(
    argv=lambda out: ["codex", "--no-daemon"],
    strip=("CODEX_", "ZENO_"),
    start=codex_signin,
    phases={},
    environment=lambda out: codex_home(out, ""),
    credentials=False,
    agent="codex",
)

# --- OpenCode ----------------------------------------------------------------------------------

OPENCODE_MODEL = "opencode/big-pickle"


def opencode_environment(out: Path) -> dict[str, str]:
    # Its data and config in the capture's folder: it finds no stored login, so the only model
    # it can reach is a free one, and its config here asks before every shell command.
    folders = {name: out / ".opencode-home" / name.lower() for name in ["XDG_DATA_HOME", "XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME"]}
    for folder in folders.values():
        folder.mkdir(parents=True, exist_ok=True)
    config = folders["XDG_CONFIG_HOME"] / "opencode"
    config.mkdir(exist_ok=True)
    (config / "opencode.json").write_text(json.dumps({"autoupdate": False, "permission": {"bash": "ask"}}) + "\n")
    return {name: str(folder) for name, folder in folders.items()}


def opencode_busy(capture: Capture) -> bool:
    """Whether OpenCode drew its progress bar in the last second."""
    seen_from = len(capture.raw)
    capture.pump(1)
    return "\u2b1d".encode() in capture.raw[seen_from:]


def opencode_until_idle(capture: Capture, seconds: float) -> None:
    deadline = time.monotonic() + seconds
    quiet = 0
    while time.monotonic() < deadline and quiet < 3:
        quiet = 0 if opencode_busy(capture) else quiet + 1


def opencode_clear(capture: Capture) -> None:
    # One at a time: a burst of them loses some.
    for _ in range(30):
        capture.send("\x7f")
        capture.pump(0.05)
    capture.pump(1.5)


def opencode_start(capture: Capture) -> None:
    capture.pump(30, b"Ask anything")
    capture.pump(3)
    capture.mark("idle at a fresh prompt", "idle", "OpenCode at its prompt box for the first time, a suggestion drawn in grey in it.")


def opencode_draft(capture: Capture) -> None:
    capture.send("half typed")
    capture.pump(1.5)
    capture.mark("a draft at the prompt", "idle", "Words typed into OpenCode's prompt box and not sent: a draft, which the doorbell waits out.")
    opencode_clear(capture)
    capture.send("\x1b[200~first line\nsecond line\x1b[201~")
    capture.pump(1.5)
    capture.mark("a two-line draft", "idle", "Two lines pasted into the prompt box and not sent.")
    opencode_clear(capture)


def opencode_turn(capture: Capture) -> None:
    # As the doorbell rings an idle agent: a bracketed paste and its Return in one write. A
    # request long enough to still be at work a few seconds on.
    capture.send("\x1b[200~Without using any tools, count from 1 to 40, one number per line.\x1b[201~\r")
    capture.pump(1)
    if not opencode_busy(capture):
        capture.mark("a paste and its Return in one write, unsent", "idle", "The line pasted with its Return in the same write: still in the prompt box, unsent.")
        capture.send("\r")
        capture.pump(1.5)
    capture.mark("working on a request", "working", "OpenCode working on the request, its progress bar drawn under the prompt box.")
    opencode_until_idle(capture, 90)
    capture.pump(1)
    capture.mark("idle after a turn", "idle", "A turn finished: the answer above, OpenCode at its prompt box again.")


def opencode_permission(capture: Capture) -> None:
    capture.send("Run the shell command echo hi, and nothing else.")
    capture.pump(1)
    capture.send("\r")
    if capture.pump(90, b"Permission required"):
        capture.pump(2)
        capture.mark("permission prompt", "blocked", "OpenCode asking whether it may run a shell command, as its config says to ask.")
        capture.send("\x1b")
        capture.pump(1)
        opencode_until_idle(capture, 30)
        capture.mark("idle after rejecting the command", "idle", "The command rejected with Esc; OpenCode back at its prompt box.")


def opencode_steer(capture: Capture) -> None:
    # A long answer, so there is time to type into the prompt box while OpenCode works. No tool,
    # so no permission prompt.
    capture.send("Without using any tools, write a 400-word story about a lighthouse keeper.")
    capture.pump(1)
    capture.send("\r")
    capture.pump(5)
    capture.mark("working with an empty prompt box", "working", "OpenCode writing, its prompt box empty above the progress bar.")
    capture.send("and give it a title")
    capture.pump(1.5)
    capture.mark("working with a draft in the prompt box", "working", "Words typed into the prompt box while OpenCode works, not yet sent.")
    capture.send("\r")
    capture.pump(1.5)
    capture.mark("working with a message queued", "working", "The words sent with Return while OpenCode works.")
    opencode_until_idle(capture, 120)
    # Esc twice interrupts a turn.
    capture.send("Without using any tools, write a 600-word story about a lighthouse keeper.")
    capture.pump(1)
    capture.send("\r")
    capture.pump(5)
    capture.send("\x1b")
    capture.pump(0.5)
    capture.send("\x1b")
    capture.pump(4)
    capture.mark("idle after interrupting", "idle", "The turn interrupted with Esc twice: OpenCode back at its prompt box.")


def opencode_overlays(capture: Capture) -> None:
    # Pickers opened from the prompt box, drawn over the screen with the box still behind them.
    # Nobody is waiting on anybody, and a ring typed there would land in the picker's search.
    # A slash command's first Return takes the completion offered; the second runs it.
    for name, keys in [("the command palette", ["\x10"]), ("the session list", ["/sessions", "\r", "\r"])]:
        for key in keys:
            capture.send(key)
            capture.pump(1)
        capture.pump(1.5)
        capture.mark(name, "unknown", f"{name[0].upper()}{name[1:]} opened from the prompt box: a ring typed now would land in it.", skip=True)
        capture.send("\x1b")
        capture.pump(1.5)


def opencode_start_of_turn(capture: Capture) -> None:
    capture.send("\x1b[200~Without using any tools, count from 1 to 30, one number per line.\x1b[201~\r")
    capture.pump(0.25)
    capture.mark("the moment a turn starts", "working", "A quarter of a second after the request was sent, before the model has answered.")
    opencode_until_idle(capture, 90)
    capture.pump(1)


OPENCODE = Harness(
    argv=lambda out: ["opencode", "-m", OPENCODE_MODEL],
    strip=("OPENCODE", "ZENO_"),
    start=opencode_start,
    phases={
        "draft": opencode_draft,
        "image": paste_images,
        "turn": opencode_turn,
        "permission": opencode_permission,
        "steer": opencode_steer,
        "overlays": opencode_overlays,
        "start": opencode_start_of_turn,
    },
    environment=opencode_environment,
    credentials=False,
)

def agy_argv(out: Path) -> list[str]:
    settings = out / "capture-settings.json"
    settings.write_text(json.dumps({"permissions": {"ask": ["command(printf)"]}}) + "\n")
    return ["agy", "--model", "gemini-3.8-flash-low", "--settings", str(settings),
            "--log-file", str(out / "agy.log")]


def agy_expect(capture: Capture, text: str, seconds: float = 20) -> None:
    if not capture.pump(seconds, text.encode()):
        raise RuntimeError(f"agy did not draw {text!r}")
    capture.pump(0.2)


def agy_start(capture: Capture) -> None:
    capture.pump(4)
    # Only the folder-trust choice receives Return. Existing sign-in is required.
    if b"Yes, I trust this folder" in capture.raw and b"No, exit" in capture.raw:
        capture.mark("folder trust", "blocked", "Return answers the fresh-folder trust dialog.")
        capture.send("\r")
    # The placeholder, since a status line of the person's own replaces `? for shortcuts`.
    if b"mode: " not in capture.raw and not capture.pump(15, b"mode: "):
        raise RuntimeError("agy did not reach the composer with its existing sign-in")
    capture.pump(0.2)
    capture.mark("startup composer", "idle", "The mode hint is a placeholder, so the composer is empty.")


def agy_paste(capture: Capture, text: str) -> None:
    capture.send(f"\x1b[200~{text}\x1b[201~")


def agy_submit(capture: Capture, text: str) -> None:
    agy_paste(capture, text)
    capture.send("\r")


def agy_draft(capture: Capture) -> None:
    capture.send("/")
    agy_expect(capture, "/add-dir")
    capture.mark("slash menu", "unknown", "The menu takes Return and covers the composer.", skip=True)
    capture.send("\x1b")
    capture.pump(0.3)
    capture.send("\x15")
    agy_paste(capture, "\nfirst draft line\nsecond draft line")
    agy_expect(capture, "second draft line")
    capture.mark("multiline draft", "idle", "The draft starts with a blank line and holds two lines of text.")
    capture.send("\x15\x7f\x15\x7f\x15")
    capture.pump(0.3)


def agy_turn(capture: Capture) -> None:
    agy_submit(capture, "Reply with exactly ZENO-AGY-OK.")
    agy_expect(capture, "esc to cancel")
    capture.mark("working", "working", "A new turn draws a spinner above the composer.")
    agy_expect(capture, "? for shortcuts", 45)
    capture.mark("after a turn", "idle", "The old prompt is visible above the empty composer.")


def agy_approval(capture: Capture) -> None:
    agy_submit(capture, "Use your shell tool to run exactly: printf zeno-approval")
    agy_expect(capture, "No, cancel", 45)
    capture.mark("command approval", "blocked", "Return approves a command while this dialog is open.")
    capture.send("\x1b")
    agy_expect(capture, "Interrupted")
    capture.mark("approval dismissed", "idle", "Esc dismisses the dialog and restores the composer.")


def agy_interrupt(capture: Capture) -> None:
    agy_submit(capture, "Write a numbered list of 100 short animal names.")
    agy_expect(capture, "esc to cancel")
    agy_paste(capture, "draft while working")
    agy_expect(capture, "draft while working")
    capture.mark("draft while working", "working", "The draft does not end the running turn.")
    capture.send("\x1b")
    agy_expect(capture, "Interrupted")
    capture.mark("interrupted turn", "idle", "After Esc, the composer still holds the draft.")
    capture.send("\x15")
    capture.pump(0.3)


def agy_commands(capture: Capture) -> None:
    agy_submit(capture, "/rename Zeno Capture")
    capture.pump(1)
    capture.mark("one Return on /rename", "idle", "One Return submits the whole rename command.")
    for suffix in ("", " keep the animal names"):
        agy_submit(capture, "/compact" + suffix)
        agy_expect(capture, "Compacting conversation")
        label = " with focus" if suffix else ""
        capture.mark("compacting" + label, "working", "One Return starts compaction.")
        agy_expect(capture, "Conversation compacted", 45)
        capture.pump(0.5)
    agy_submit(capture, "/clear")
    agy_expect(capture, "? for shortcuts")
    capture.mark("after /clear", "idle", "The new composer is empty before its first turn.")
    agy_submit(capture, "Reply with exactly FRESH.")
    agy_expect(capture, "esc to cancel")
    agy_expect(capture, "? for shortcuts", 45)
    capture.mark("first reply after /clear", "idle", "The new conversation has completed its first turn.")


AGY = Harness(
    argv=agy_argv,
    strip=("AGY_", "ANTIGRAVITY_", "CLAUDE_", "CODEX_", "ZENO_"),
    start=agy_start,
    phases={"turn": agy_turn, "approval": agy_approval, "commands": agy_commands,
            "interrupt": agy_interrupt, "draft": agy_draft, "image": paste_images},
)


HARNESSES = {
    "agy": AGY,
    "claude": CLAUDE,
    "claude-menus": CLAUDE_MENUS,
    "claude-startup": CLAUDE_STARTUP,
    "claude-signin": CLAUDE_SIGNIN,
    "codex": CODEX,
    "codex-startup": CODEX_STARTUP,
    "codex-signin": CODEX_SIGNIN,
    "codex-update": CODEX_UPDATE,
    "codex-pickers": CODEX_PICKERS,
    "opencode": OPENCODE,
}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("out", type=Path)
    parser.add_argument("--harness", choices=sorted(HARNESSES), default="claude")
    parser.add_argument("--size", default="100x30", help="COLUMNSxROWS")
    parser.add_argument("--only", help="comma-separated phases to run after the start")
    parser.add_argument("--binary", help="the harness's executable, when not the one on PATH")
    parser.add_argument("--conversation", help="an Antigravity conversation ID to reopen in <out>")
    arguments = parser.parse_args()
    if arguments.conversation and arguments.harness != "agy":
        parser.error("--conversation requires --harness agy")
    harness = HARNESSES[arguments.harness]
    columns, rows = (int(part) for part in arguments.size.split("x"))
    phases = list(harness.phases) if arguments.only is None else arguments.only.split(",")
    if arguments.conversation and arguments.only is None:
        phases = []
    unknown = [phase for phase in phases if phase not in harness.phases]
    if unknown:
        sys.exit(f"{arguments.harness} has no phase {', '.join(unknown)}; it has {', '.join(harness.phases)}")
    out = arguments.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    argv = harness.argv(out)
    if arguments.conversation:
        argv.extend(("--conversation", arguments.conversation))
    if arguments.binary:
        argv[0] = arguments.binary
    said = subprocess.run([argv[0], "--version"], capture_output=True, text=True).stdout
    version = re.search(r"\d+(?:\.\d+)+", said)
    version = version.group(0) if version else said.strip()

    capture = Capture(out, argv, harness.strip, columns, rows, harness.environment(out), harness.credentials)
    try:
        harness.start(capture)
        for phase in phases:
            harness.phases[phase](capture)
    finally:
        capture.end()
        (out / "raw").write_bytes(bytes(capture.raw))
        (out / "marks.json").write_text(
            json.dumps(
                {"agent": harness.agent or arguments.harness, "version": version, "columns": columns, "rows": rows, "marks": capture.marks},
                indent=2,
            )
            + "\n"
        )
    print(f"wrote {len(capture.raw)} bytes and {len(capture.marks)} marks to {out}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
