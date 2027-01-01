#!/usr/bin/env python3
"""Run ./release in a scratch checkout, with an origin on disk and stand-ins for all it publishes with.

The release runs with a PATH holding nothing but the stand-ins and a few named tools, so a command
this file does not name is not found rather than run for real.
"""

from __future__ import annotations

import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import traceback
from concurrent.futures import ThreadPoolExecutor
from functools import partial
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
CASK = "packaging/homebrew/zeno.rb"
GUIDE = "docs/cli/migrate.md"
TAP_CASK = "Casks/zeno.rb"
OLD, NEW = "1.4.0", "1.5.0"
ZIP = f"Zeno-{NEW}-arm64.zip"
TEAM = "CV4835A2BN"
IDENTITY = "A" * 40
KEYCHAIN = f'''  1) {"D" * 40} "Apple Development: somebody@example.com (WFZKA5366F)"
  2) {"E" * 40} "Developer ID Application: Somebody Else (ZZZZZZZZZZ)"
  3) {IDENTITY} "Developer ID Application: Alexander Terp ({TEAM})"
     3 valid identities found
'''

# Harmless anywhere: they only touch the paths they are given, all of them in the scratch directory.
REAL_TOOLS = ("rad", "git", "sh", "sed", "head", "grep", "test", "mktemp", "mkdir", "cp", "shasum", "ditto", "mv", "perl", "chmod")

# Every stand-in appends its call to $FAKES/log. STOP names a call, by its number in that log or by
# how it starts, and whether to kill the whole release "before" or "after" it runs. MEANWHILE is
# how one starts, and $FAKES/meanwhile is then run before it, once: somebody else at work. git has a
# stand-in of its own, since most calls are to git and Python takes longer to start than git to run.
GIT = r'''#!/bin/sh
echo "git $*" >> "$FAKES/log"
[ -z "$STOP" ] || number=$(/usr/bin/wc -l < "$FAKES/log" | /usr/bin/tr -d " ")
[ -z "$STOP" ] || case "$STOP" in "$number before") kill -KILL 0 ;; *" before") case "git $*" in "${STOP% *}"*) kill -KILL 0 ;; esac ;; esac
case "git $*" in "${MEANWHILE:-none}"*) /bin/mv "$FAKES/meanwhile" "$FAKES/ran" 2>/dev/null && /bin/sh "$FAKES/ran" ;; esac
"@GIT@" "$@"
status=$?
[ -z "$STOP" ] || case "$STOP" in "$number after") kill -KILL 0 ;; *" after") case "git $*" in "${STOP% *}"*) kill -KILL 0 ;; esac ;; esac
exit $status
'''

STAND_IN = r'''#!@PYTHON@ -IS
import hashlib, json, os, pathlib, signal, subprocess, sys, time, uuid

fakes = pathlib.Path(os.environ["FAKES"])
name, args = pathlib.Path(sys.argv[0]).name, sys.argv[1:]
line = " ".join([name, *args])
with (fakes / "log").open("a") as log:
    log.write(line + "\n")
number = len((fakes / "log").read_text().splitlines())
stop, _, when = os.environ.get("STOP", "").rpartition(" ")
real = dict(entry.split("=", 1) for entry in (fakes / "real").read_text().splitlines())


def killed(now):
    if stop and when == now and (stop == str(number) or line.startswith(stop)):
        os.killpg(0, signal.SIGKILL)


def answers(failing=""):
    return os.environ.get("BROKEN", "") != (failing or name)


def meanwhile():
    script = fakes / "meanwhile"
    if line.startswith(os.environ.get("MEANWHILE", "none")) and script.exists():
        subprocess.run(["/bin/sh", script.rename(fakes / "ran")], check=True)


def dev():
    if not args:
        cli = pathlib.Path("target/debug/zeno")
        cli.parent.mkdir(parents=True, exist_ok=True)
        cli.write_text("#!/bin/sh\necho '## Lua API reference'\necho new\n")
        cli.chmod(0o755)
    if args != ["--bundle", "--notarize"]:
        return answers(line)
    assert os.environ["ZENO_INSTALL"] == "release" and os.environ["ZENO_NOTARY_KEY"] == ""
    with (fakes / "signed-with").open("a") as signed:
        signed.write(f"{os.environ['ZENO_SIGN_IDENTITY']} {os.environ['ZENO_NOTARY_PROFILE']}\n")
    if not answers(line):
        return False
    version = pathlib.Path("Cargo.toml").read_text().split('version = "')[1].split('"')[0]
    contents = pathlib.Path(".build/release/Zeno.app/Contents")
    (contents / "MacOS").mkdir(parents=True, exist_ok=True)
    (contents / "Info.plist").write_text(
        '<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>'
        f"<key>CFBundleShortVersionString</key><string>{version}</string>"
        f"<key>Build</key><string>{uuid.uuid4()}</string></dict></plist>")
    cli = contents / "MacOS/zeno-cli"
    cli.write_text(f'#!/bin/sh\necho "zeno-cli $*" >> "$FAKES/log"\necho "zeno {version}"\n')
    cli.chmod(0o755)
    good = cli.read_text()
    archive = pathlib.Path(f".build/Zeno-{version}-arm64.zip")
    archive.unlink(missing_ok=True)
    if os.environ.get("BAD_ZIP"):
        # The app beside it is good, and only opening the ZIP says that this one is not.
        cli.write_text("#!/bin/sh\necho zeno 0.0.1\n")
    subprocess.run([real["ditto"], "-c", "-k", "--keepParent", contents.parent, archive], check=True)
    cli.write_text(good)
    return True


def gh():
    if args[:2] == ["auth", "status"]:
        return True
    if args[:2] == ["repo", "view"]:
        print(os.environ.get("VISIBILITY", "PUBLIC"))
        return True
    if args[:2] == ["repo", "clone"]:
        assert args[2] == "amterp/homebrew-tap" and args[4] == "--", line
        return answers("gh repo clone") and subprocess.run([real["git"], "clone", *args[5:], real["tap"], args[3]]).returncode == 0
    assert args[0] == "release" and args[args.index("-R") + 1] == "amterp/zeno", line
    verb, tag = args[1:3]
    store = fakes / "github" / tag
    state = json.loads((store / "state").read_text()) if (store / "state").exists() else None
    option = lambda flag: args[args.index(flag) + 1]
    save = lambda: (store / "state").write_text(json.dumps(state))
    def upload(path):
        path = pathlib.Path(path)
        held = path.read_bytes() + (b"cut" if os.environ.get("CORRUPT") else b"")
        (store / path.name).write_bytes(held)
        digest = json.loads(os.environ.get("DIGEST", "0")) if "DIGEST" in os.environ else "sha256:" + hashlib.sha256(held).hexdigest()
        state["assets"] = [{"name": path.name, "state": "uploaded", "digest": digest}]
        save()
    if not answers(f"gh release {verb}"):
        sys.exit("HTTP 502")
    if verb == "create":
        assert state is None and {"--draft", "--prerelease", "--verify-tag", "--generate-notes"} <= set(args)
        tags = subprocess.run([real["git"], "ls-remote", "--tags", "origin", tag], capture_output=True, text=True)
        assert tags.stdout.strip(), "a release of a tag that is not pushed"
        store.mkdir(parents=True)
        body = pathlib.Path(option("--notes-file")).read_text() + "\n\n**Full Changelog**: generated"
        state = {"title": option("--title"), "body": body, "isDraft": True, "isPrerelease": True, "assets": []}
        save()
        if os.environ.get("CUT") == "draft":
            os.killpg(0, signal.SIGKILL)
        upload(args[3])
        return True
    if state is None:
        sys.exit("release not found")
    if verb == "view":
        print(json.dumps({key: state[key] for key in option("--json").split(",")}))
    elif verb == "edit":
        if "--notes-file" in args:
            state["body"] = pathlib.Path(option("--notes-file")).read_text()
        if "--draft" in args or "--draft=false" in args:
            state["isDraft"] = "--draft" in args
        if "--prerelease" in args or "--prerelease=false" in args:
            state["isPrerelease"] = "--prerelease" in args
        if "--latest" in args:
            assert not state["isDraft"] and not state["isPrerelease"], line
            (fakes / "latest").write_text(tag)
        save()
    elif verb == "upload":
        assert "--clobber" in args
        upload(args[3])
    elif verb == "download":
        (pathlib.Path(option("--dir")) / option("--pattern")).write_bytes((store / option("--pattern")).read_bytes())
    else:
        raise AssertionError(line)
    return True


def curl():
    """GitHub as somebody with no account sees it, which is nothing of a draft."""
    assert args[0] == "-q" and "--fail" in args, line
    url, github = args[-1], "https://github.com/amterp/zeno/releases"
    if not answers("curl"):
        print("curl: (56) The requested URL returned error: 404", file=sys.stderr)
        return False
    out = lambda: [tag for tag in fakes.glob("github/v*") if not json.loads((tag / "state").read_text())["isDraft"]]
    if url == f"{github}/latest":
        print(f"{github}/tag/" + os.environ.get("LATEST", (fakes / "latest").read_text()))
        return True
    tag, name = url.removeprefix(f"{github}/download/").split("/")
    assert fakes / "github" / tag in out(), line
    pathlib.Path(args[args.index("--output") + 1]).write_bytes((fakes / "github" / tag / name).read_bytes())
    return True


def brew():
    tapped = fakes / "homebrew/amterp/tap"
    if args == ["tap", "amterp/tap"]:
        return tapped.exists() or subprocess.run([real["git"], "clone", "-q", real["tap"], tapped]).returncode == 0
    if args == ["--repository", "amterp/tap"]:
        print(tapped)
        return True
    assert args == ["fetch", "--force", "--cask", "amterp/tap/zeno"] and os.environ["HOMEBREW_NO_AUTO_UPDATE"] == "1", line
    lines = (tapped / "Casks/zeno.rb").read_text().splitlines()
    version, sha = ([text.split('"')[1] for text in lines if text.startswith(f"  {key} ")][0] for key in ("version", "sha256"))
    archive = fakes / "github" / f"v{version}" / f"Zeno-{version}-arm64.zip"
    assert hashlib.sha256(archive.read_bytes()).hexdigest() == sha, "the tap names another ZIP"
    return answers("brew fetch")


def codesign():
    if "-f" in args:
        assert args[:3] == ["-f", "-s", args[2]] and args[-1].startswith(os.environ["TMPDIR"]), line
        if os.environ.get("BROKEN") == "keychain dialog":
            time.sleep(600)
        return answers("codesign -f")
    assert 'identifier "dev.amterp.zeno"' in line and "CV4835A2BN" in line, line
    return answers()


def xcrun():
    assert args[:2] in (["stapler", "validate"], ["notarytool", "history"]), line
    return answers(" ".join([name, *args[:2]]))


def spctl():
    print("source=Notarized Developer ID" if answers() else "source=Unnotarized Developer ID", file=sys.stderr)
    return answers()


def security():
    assert args == ["find-identity", "-v", "-p", "codesigning"], line
    print((fakes / "keychain").read_text(), end="")
    return True


def docker():
    raise AssertionError(f"{line}, which is tools/linux-run/ready's to run")


def ready():
    print("linux-run: docker is not answering", file=sys.stderr)
    return answers()


def upgrade_test():
    return answers()


def ditto():
    return subprocess.run([real["ditto"], *args]).returncode == 0


def cargo():
    assert args[0] == "metadata", line
    return True


killed("before")
meanwhile()
succeeded = globals()[name.replace("-", "_")]()
killed("after")
sys.exit(0 if succeeded else 1)
'''


class Checkout:
    """A clone of a small Zeno at 1.4.0, with notes for 1.5.0 written."""

    def __init__(self, root: Path):
        self.root = root.resolve()
        self.work = self.root / "work"
        self.fakes = self.root / "fakes"
        self.bin = self.root / "bin"
        self.tap = self.root / "tap.git"
        for directory in (self.work, self.fakes, self.bin, self.root / "home", self.root / "tmp"):
            directory.mkdir()
        self.stand_ins()
        self.sources()
        (self.fakes / "keychain").write_text(KEYCHAIN)
        (self.fakes / "latest").write_text(f"v{OLD}")
        self.git("init", "-q", "-b", "main")
        self.git("init", "-q", "--bare", "-b", "main", str(self.root / "origin.git"))
        self.git("remote", "add", "origin", str(self.root / "origin.git"))
        self.commit("the last release")
        self.git("tag", f"v{OLD}")
        self.git("push", "-q", "origin", "main", f"v{OLD}")
        self.git("init", "-q", "--bare", "-b", "main", str(self.tap))
        self.tapped("muster")
        self.write(f"packaging/release-notes/{NEW}.md", "# What changed\n\n`$HOME` and {braces} stay.\n")

    def stand_ins(self) -> None:
        real = {tool: shutil.which(tool) for tool in REAL_TOOLS}
        assert all(real.values()), real
        (self.fakes / "real").write_text("".join(f"{tool}={path}\n" for tool, path in [*real.items(), ("tap", self.tap)]))
        self.script = STAND_IN.replace("@PYTHON@", sys.executable)
        for name in ("gh", "curl", "brew", "codesign", "xcrun", "spctl", "security", "docker", "cargo", "ditto"):
            self.executable(self.bin / name, self.script)
        self.executable(self.bin / "git", GIT.replace("@GIT@", real["git"]))
        for tool in set(REAL_TOOLS) - {"git", "ditto"}:
            self.executable(self.bin / tool, f'#!/bin/sh\nexec "{real[tool]}" "$@"\n')
        # macOS's mktemp does not read TMPDIR.
        self.executable(self.bin / "mktemp", f'#!/bin/sh\nexec "{real["mktemp"]}" "${{@:-$TMPDIR/tmp.XXXXXXXX}}"\n')
        self.git_program = real["git"]

    def sources(self) -> None:
        script = (REPO / "release").read_text()
        copied = set(re.findall(r'"((?:proto|crates|corpus)/[\w./-]+\.\w+)"', script)) - {"corpus/lua-baseline/reference.md"}
        copied |= {str(path.relative_to(REPO)) for path in (REPO / "corpus/conformance").glob("api-*.json")}
        copied |= {str(path.relative_to(REPO)) for path in (REPO / "corpus/api-baseline").iterdir()}
        # A dialog nobody answers is given up on sooner than on a real Mac.
        script = script.replace("SIGNING_TRIAL_SECONDS = 30", "SIGNING_TRIAL_SECONDS = 5")
        for path in copied:
            (self.work / path).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy(REPO / path, self.work / path)
        self.write("corpus/lua-baseline/reference.md", "## Lua API reference\nold\n")
        self.executable(self.work / "release", script)
        self.executable(self.work / "dev", self.script)
        (self.work / "tools/linux-run").mkdir(parents=True)
        self.executable(self.work / "tools/linux-run/ready", self.script)
        self.executable(self.work / "tools/upgrade-test", self.script)
        self.write("Cargo.toml", f'[workspace.package]\nversion = "{OLD}"\n')
        self.write("Cargo.lock", "")
        self.write(".gitignore", ".build\ntarget\n")
        self.write(".kan/board", "one\n")
        self.write("src", "the code\n")
        self.write(GUIDE, f"# Migrating\n\n## {OLD}\n\nOld advice.\n")
        cask = (REPO / CASK).read_text()
        cask = "".join(line for line in cask.splitlines(True) if "'s checksum, until" not in line)
        cask = re.sub(r'^  version ".*"$', f'  version "{OLD}"', cask, flags=re.M)
        self.write(CASK, re.sub(r'^  sha256 ".*"$', f'  sha256 "{"0" * 64}"', cask, flags=re.M))

    def tapped(self, cask: str) -> None:
        """Somebody else's commit to the tap."""
        with tempfile.TemporaryDirectory(dir=self.root) as clone:
            self.git("clone", "-q", str(self.tap), clone)
            (Path(clone) / "Casks").mkdir(exist_ok=True)
            (Path(clone) / f"Casks/{cask}.rb").write_text(f'cask "{cask}"\n')
            self.git("-C", clone, "add", "-A")
            self.git("-C", clone, "commit", "-q", "-m", cask)
            self.git("-C", clone, "push", "-q", "origin", "HEAD:main")

    def executable(self, path: Path, text: str) -> None:
        path.write_text(text)
        path.chmod(0o755)

    def write(self, path: str, text: str) -> None:
        (self.work / path).parent.mkdir(parents=True, exist_ok=True)
        (self.work / path).write_text(text)

    @property
    def environment(self) -> dict[str, str]:
        return {
            "PATH": str(self.bin), "SHELL": "/bin/sh", "HOME": str(self.root / "home"), "TMPDIR": str(self.root / "tmp"),
            "FAKES": str(self.fakes), "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_AUTHOR_NAME": "a", "GIT_AUTHOR_EMAIL": "a@example.com",
            "GIT_COMMITTER_NAME": "a", "GIT_COMMITTER_EMAIL": "a@example.com",
        }

    def git(self, *args: str) -> str:
        ran = subprocess.run([self.git_program, *args], cwd=self.work, env=self.environment, text=True, capture_output=True)
        assert ran.returncode == 0, (args, ran.stderr)
        return ran.stdout.strip()

    def commit(self, message: str) -> None:
        self.git("add", "-A")
        self.git("commit", "-q", "-m", message)

    def release(self, *args: str, **environment: str) -> subprocess.CompletedProcess[str]:
        """One run. `calls` is what it called, in order."""
        (self.fakes / "log").write_text("")
        process = subprocess.Popen(
            [self.bin / "rad", "release", *(args or ["minor"])], cwd=self.work, env={**self.environment, **environment}, text=True,
            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, start_new_session=True)
        output, _ = process.communicate(timeout=300)
        self.calls = (self.fakes / "log").read_text().splitlines()
        return subprocess.CompletedProcess(process.args, process.returncode, output)

    def held_at(self, call: str) -> subprocess.Popen:
        """A release that has got to `call`, where $FAKES/meanwhile keeps it."""
        held = subprocess.Popen(
            [self.bin / "rad", "release", "minor"], cwd=self.work, env={**self.environment, "MEANWHILE": call},
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
        deadline = time.monotonic() + 60
        while not (self.fakes / "ran").exists():
            assert time.monotonic() < deadline and held.poll() is None, f"the release never got to {call}"
            time.sleep(0.05)
        return held

    def called(self, prefix: str) -> int:
        return sum(call == prefix or call.startswith(prefix + " ") for call in self.calls)

    def at(self, prefix: str) -> int:
        return next(index for index, call in enumerate(self.calls) if call.startswith(prefix))

    def origin(self, ref: str) -> str:
        return self.git("ls-remote", "origin", ref).split("\t")[0]

    def github(self) -> dict | None:
        state = self.fakes / "github" / f"v{NEW}" / "state"
        return json.loads(state.read_text()) if state.exists() else None

    def change_github(self, **changes) -> None:
        (self.fakes / "github" / f"v{NEW}" / "state").write_text(json.dumps({**self.github(), **changes}))

    def nothing_is_published(self) -> None:
        assert self.origin("refs/heads/main") == self.git("rev-parse", f"v{OLD}"), "main was pushed"
        assert self.origin(f"refs/tags/v{NEW}") == "" and self.github() is None
        assert self.tap_has_no_cask(), "the tap was pushed"

    def tap_has_no_cask(self) -> bool:
        return TAP_CASK not in self.git("-C", str(self.tap), "ls-tree", "-r", "--name-only", "main")

    def is_released(self) -> None:
        """As a nightly, which leaves the stable release, its branch and the tap as they were."""
        state = self.github()
        assert state["isPrerelease"] and (self.fakes / "latest").read_text() == f"v{OLD}"
        assert self.origin("refs/heads/stable") == "" and self.tap_has_no_cask()
        assert state and not state["isDraft"] and [asset["name"] for asset in state["assets"]] == [ZIP], state
        archive = self.fakes / "github" / f"v{NEW}" / ZIP
        sha = subprocess.run(["shasum", "-a", "256", archive], capture_output=True, text=True).stdout.split()[0]
        assert f"sha256 `{sha}`" in state["body"] and state["title"] == f"Zeno {NEW}"
        tag = self.origin(f"refs/tags/v{NEW}")
        assert tag and self.git("show", f"{tag}:src") == (self.work / "src").read_text().strip()
        assert f'version = "{NEW}"' in self.git("show", f"{tag}:Cargo.toml")
        assert self.origin("refs/heads/main") == self.git("rev-parse", "HEAD")
        cask = self.git("show", f"HEAD:{CASK}")
        assert f'version "{NEW}"' in cask and f'sha256 "{sha}"' in cask and "# Still" not in cask
        assert self.git("show", "HEAD:corpus/lua-baseline/reference.md") == "## Lua API reference\nnew"
        assert self.git("status", "--porcelain", "--", ".", ":!.kan") == ""


# Somebody commits code to the checkout.
NEWER = "echo newer > src && git commit -qam newer\n"


def scratch(check):
    """Hands `check` a Checkout of its own."""
    def run():
        with tempfile.TemporaryDirectory(prefix="zeno-release-test-") as root:
            check(Checkout(Path(root)))
    run.__name__ = check.__name__
    return run


def refused(ran: subprocess.CompletedProcess[str], *said: str) -> None:
    assert ran.returncode == 1, ran.stdout
    for words in said:
        assert words in ran.stdout, (words, ran.stdout)


def completed(ran: subprocess.CompletedProcess[str]) -> None:
    assert ran.returncode == 0 and f"Zeno {NEW} is out" in ran.stdout, ran.stdout


@scratch
def only_the_stand_ins_can_be_reached(checkout):
    asked = "for tool in gh curl brew security xcrun codesign spctl docker cargo git ditto; do command -v $tool; done; command -v ssh open"
    found = subprocess.run(["/bin/sh", "-c", asked], env=checkout.environment, text=True, capture_output=True).stdout.split()
    tools = ("gh", "curl", "brew", "security", "xcrun", "codesign", "spctl", "docker", "cargo", "git", "ditto")
    assert found == [str(checkout.bin / tool) for tool in tools], found
    # Rad runs its commands through the same shell, with the same PATH.
    probe = checkout.root / "probe.rad"
    probe.write_text("print($`command -v gh`.stdout)\nprint($`gh auth status`.ok)\n")
    ran = subprocess.run([checkout.bin / "rad", probe], cwd=checkout.work, env=checkout.environment, text=True, capture_output=True)
    assert str(checkout.bin / "gh") in ran.stdout and "true" in ran.stdout, (ran.stdout, ran.stderr)
    assert "gh auth status" in (checkout.fakes / "log").read_text()
    assert checkout.git("remote", "get-url", "origin").startswith(str(checkout.root))


@scratch
def a_release_is_checked_here_before_anything_is_pushed(checkout):
    checkout.write(".kan/board", "edited and left uncommitted\n")
    completed(checkout.release())
    checkout.is_released()
    order = [checkout.at(call) for call in (
        "ready", "security find-identity", "xcrun notarytool history --keychain-profile zeno-notary",
        "dev", "dev --linux", "dev --contract", "git commit", "dev --bundle --notarize", "ditto -x -k .build", "codesign --verify --deep --strict",
        "xcrun stapler validate", "spctl", "zeno-cli --version", "git push -q --atomic origin", "gh release create",
        "gh release download", f"gh release edit v{NEW} -R amterp/zeno --draft=false",
        "curl -q --fail --location --silent --show-error --retry 5 --retry-all-errors --output", "git push -q origin")]
    assert order == sorted(order), checkout.calls
    assert (checkout.fakes / "signed-with").read_text() == f"{IDENTITY} zeno-notary\n"
    assert checkout.git("status", "--porcelain") == "M .kan/board"
    assert not any("gh run" in call or "workflow" in call for call in checkout.calls)


@scratch
def the_release_says_what_changed_and_how_to_install_it(checkout):
    completed(checkout.release())
    sha = re.search(r'sha256 "(\w+)"', (checkout.work / CASK).read_text()).group(1)
    assert checkout.github()["body"] == f"""# What changed

`$HOME` and {{braces}} stay.

Apple Silicon, macOS 26.4 or newer. Notarized and stapled.

This is a nightly release. [How to be given these](https://github.com/amterp/zeno/blob/main/docs/configuration.md#release-tracks) by **Upgrade Zeno** and `zeno upgrade`.
Zeno 0.39.2 and earlier refuse a `config.toml` that names a release track, so read that first.

sha256 `{sha}`

**Full Changelog**: generated"""


@scratch
def changes_outside_the_board_stop_the_release(checkout):
    checkout.write("src", "uncommitted\n")
    refused(checkout.release(), "working tree has changes", "src")
    assert not checkout.called("dev")
    checkout.git("checkout", "src")
    refused(checkout.release(BROKEN="dev --bundle --notarize"), "was not built and notarized")
    checkout.write("untracked", "")
    refused(checkout.release(), "changes outside .kan/", "untracked")
    assert not checkout.called("dev")
    checkout.nothing_is_published()


@scratch
def a_badly_signed_app_is_neither_run_nor_published(checkout):
    refused(checkout.release(BROKEN="codesign"), "expected Developer ID signature")
    assert not checkout.called("zeno-cli")
    refused(checkout.release(BROKEN="xcrun stapler validate"), "stapling")
    assert not checkout.called("zeno-cli")
    checkout.nothing_is_published()


@scratch
def code_committed_after_the_build_is_not_tagged(checkout):
    (checkout.fakes / "meanwhile").write_text(NEWER)
    # The app's version is asked last, once the checkout has been compared with what was built.
    meanwhile = "spctl -a -vv -t exec"
    refused(checkout.release(MEANWHILE=meanwhile), "code changed after the 1.5.0 app was built", "Impact:")
    checkout.nothing_is_published()
    completed(checkout.release())
    assert checkout.called("dev --linux") == 1 and checkout.called("dev --bundle --notarize") == 1
    checkout.is_released()


@scratch
def code_committed_just_after_the_gate_has_not_passed_it(checkout):
    (checkout.fakes / "meanwhile").write_text(NEWER)
    refused(checkout.release(MEANWHILE="git add Cargo.toml"), "code changed while the gate ran", "src", "Impact:")
    assert not checkout.called("dev --bundle --notarize")
    # With the gate already passed, one that lands while preflight is still asking.
    refused(checkout.release(BROKEN="dev --bundle --notarize"), "was not built and notarized")
    assert checkout.called("dev --linux") == 1
    (checkout.fakes / "meanwhile").write_text(NEWER.replace("newer", "newest"))
    refused(checkout.release(MEANWHILE="xcrun notarytool"), "after the gate passed", "Impact:")
    assert not checkout.called("dev")
    checkout.nothing_is_published()
    completed(checkout.release())
    assert checkout.called("dev --linux") == 1
    checkout.is_released()


@scratch
def a_commit_made_during_the_push_is_neither_tagged_nor_pushed(checkout):
    (checkout.fakes / "meanwhile").write_text(NEWER)
    refused(checkout.release(MEANWHILE="git push -q --atomic"), "is out, but main here holds code", "src", "To finish")
    built = (checkout.work / f".build/release-{NEW}/built").read_text().split()[0]
    assert (checkout.fakes / "ran").exists() and not checkout.github()["isDraft"]
    assert checkout.origin(f"refs/tags/v{NEW}") == checkout.origin("refs/heads/main") == built
    checkout.git("reset", "-q", "--hard", "HEAD~1")
    completed(checkout.release())
    checkout.is_released()


@scratch
def code_committed_under_the_cask_commit_is_not_pushed(checkout):
    (checkout.fakes / "meanwhile").write_text(NEWER)
    refused(checkout.release(MEANWHILE="git commit -q -m chore: the cask"), "is out, but main here holds code", "src")
    pushed = checkout.origin("refs/heads/main")
    assert pushed == checkout.origin(f"refs/tags/v{NEW}")
    # The rerun has only the cask commit left to push, which still sits on the other one.
    refused(checkout.release(), "is out, but main here holds code", "src")
    assert checkout.origin("refs/heads/main") == pushed


@scratch
def code_reverted_before_the_cask_commit_is_not_pushed(checkout):
    (checkout.fakes / "meanwhile").write_text(NEWER + "git revert --no-edit HEAD\n")
    refused(checkout.release(MEANWHILE="git push -q --atomic"), "is out, but main here holds code", "newer", "src")
    assert checkout.origin("refs/heads/main") == checkout.origin(f"refs/tags/v{NEW}")
    refused(checkout.release(), "newer", "src", "To finish")
    assert checkout.origin("refs/heads/main") == checkout.origin(f"refs/tags/v{NEW}")


def a_shipped_copy_overwritten_before_its_commit_has_not_passed_the_gate(copy: str) -> None:
    with tempfile.TemporaryDirectory(prefix="zeno-release-test-") as root:
        checkout = Checkout(Path(root))
        (checkout.fakes / "meanwhile").write_text(f"echo nothing checked this >> {copy}\n")
        refused(checkout.release(MEANWHILE="git add Cargo.toml"), "code changed while the gate ran", Path(copy).name, "Impact:")
        assert (checkout.fakes / "ran").exists() and not checkout.called("dev --bundle --notarize")
        checkout.nothing_is_published()
        completed(checkout.release())
        assert checkout.called("dev --linux") == 1
        checkout.is_released()


@scratch
def the_shipped_copies_are_what_this_release_ships(checkout):
    checkout.write("corpus/conformance/api-new.json", "{}\n")
    checkout.write("corpus/api-baseline/api-gone.json", "{}\n")
    checkout.commit("one conversation more, and one fewer")
    completed(checkout.release())
    corpus, shipped = checkout.work / "corpus/conformance", checkout.work / "corpus/api-baseline"
    held = {path.name: path.read_text() for path in [*corpus.glob("api-*"), checkout.work / "proto/zeno_api.proto"]}
    version = re.search(r"API: Version = .*major: (\d+), minor: (\d+)", (checkout.work / "crates/zeno-api/src/version.rs").read_text())
    assert "api-new.json" in held and "api-events.jsonl" in held
    assert {path.name: path.read_text() for path in shipped.iterdir()} == {**held, "VERSION": f"{version[1]}.{version[2]}\n"}
    features = "proto/zeno_api.v0.baseline.features.toml"
    assert (checkout.work / features).read_text() == (checkout.work / "proto/zeno_api.features.toml").read_text()


@scratch
def the_lock_is_the_releases_own(checkout):
    (checkout.fakes / "meanwhile").write_text("exec /bin/sleep 600\n")
    first = checkout.held_at("ready")
    try:
        listed = subprocess.run(["ps", "-A", "-o", "pid=,ppid=,pgid=,command="], capture_output=True, text=True).stdout
        parent, rads = {}, []
        for line in listed.splitlines():
            pid, ppid, group, command = line.split(None, 3)
            if int(group) == first.pid:
                parent[int(pid)] = int(ppid)
                rads += [int(pid)] if Path(command.split()[0]).name == "rad" else []
        (releasing,) = [pid for pid in rads if pid != first.pid]
        # Everything it was started through ends, and it goes on.
        above = parent[releasing]
        while above in parent:
            os.kill(above, signal.SIGKILL)
            above = parent[above]
        first.wait()
        refused(checkout.release(), "Another ./release is running", "Impact:")
        # It ends, and what it started goes on.
        os.kill(releasing, signal.SIGKILL)
        completed(checkout.release())
        os.killpg(first.pid, 0)
    finally:
        os.killpg(first.pid, signal.SIGKILL)


@scratch
def one_release_runs_at_a_time(checkout):
    (checkout.fakes / "meanwhile").write_text("exec /bin/sleep 600\n")
    first = checkout.held_at("ready")
    try:
        refused(checkout.release(), "Another ./release is running", "Impact:")
        assert not checkout.called("gh") and not checkout.called("dev")
    finally:
        os.killpg(first.pid, signal.SIGKILL)
        first.wait()
    completed(checkout.release())


@scratch
def files_named_like_a_replacement_are_left_alone(checkout):
    kept = [checkout.work / f"{name}.new" for name in ("Cargo.toml", CASK)]
    (checkout.work / ".git/info/exclude").write_text("*.new\n")
    for path in kept:
        path.write_text("mine")
    completed(checkout.release())
    assert [path.read_text() for path in kept] == ["mine", "mine"]
    names = {path.name for path in (checkout.work / CASK).parent.iterdir()}
    assert names == {Path(CASK).name, f"{Path(CASK).name}.new"}, names
    assert (checkout.work / CASK).stat().st_mode & 0o777 == 0o644


@scratch
def the_board_can_be_committed_to_while_the_app_builds(checkout):
    (checkout.fakes / "meanwhile").write_text("echo theirs > .kan/board && git commit -qam board\n")
    completed(checkout.release(MEANWHILE="spctl -a -vv -t exec"))
    assert (checkout.fakes / "ran").exists()
    checkout.is_released()


@scratch
def a_tag_somebody_pushes_during_the_build_gets_no_app(checkout):
    (checkout.fakes / "meanwhile").write_text(
        f"git push -q origin $(git commit-tree -m theirs 'v{OLD}^{{tree}}'):refs/tags/v{NEW}\n")
    refused(checkout.release(MEANWHILE="spctl -a -vv -t exec"), f"origin's v{NEW} names", "Impact:")
    assert (checkout.fakes / "ran").exists() and checkout.github() is None
    assert checkout.origin("refs/heads/main") == checkout.git("rev-parse", f"v{OLD}")


@scratch
def the_zip_itself_is_checked_before_anything_is_pushed(checkout):
    refused(checkout.release(BAD_ZIP="1"), "zeno 0.0.1", "Nothing was published")
    checkout.nothing_is_published()


@scratch
def another_build_in_the_checkout_does_not_reach_the_release(checkout):
    (checkout.fakes / "meanwhile").write_text(f"echo another > .build/{ZIP}\n")
    completed(checkout.release(MEANWHILE="git push -q --atomic"))
    assert (checkout.fakes / "ran").exists()
    checkout.is_released()


@scratch
def what_the_release_needs_is_asked_for_before_the_gate(checkout):
    asked = [
        ({"BROKEN": "ready"}, "The Linux suites cannot run", "docker is not answering"),
        ({"BROKEN": "xcrun notarytool history"}, "profile zeno-notary", "store-credentials zeno-notary"),
        ({"BROKEN": "xcrun notarytool history", "ZENO_NOTARY_PROFILE": "mine"}, "profile mine"),
        ({"ZENO_SIGN_IDENTITY": "E" * 40}, "ZENO_SIGN_IDENTITY is", TEAM),
        ({"ZENO_SIGN_IDENTITY": "Developer ID Application"}, "ZENO_SIGN_IDENTITY is"),
        ({"VISIBILITY": "PRIVATE"}, "is not public", "--prepare"),
        ({"BROKEN": "codesign -f"}, "could not sign", "set-key-partition-list"),
        ({"BROKEN": "keychain dialog"}, "within 5 seconds", "Always Allow"),
    ]
    for environment, *said in asked:
        refused(checkout.release(**environment), "Impact:", *said)
        assert not checkout.called("dev") and checkout.git("status", "--porcelain", "Cargo.toml", CASK) == ""
    (checkout.fakes / "keychain").write_text("     0 valid identities found\n")
    refused(checkout.release(), "No valid Developer ID Application identity", "Impact:")
    assert not checkout.called("dev")
    checkout.nothing_is_published()


@scratch
def the_identity_and_profile_asked_for_are_used(checkout):
    renewed = "B" * 40
    (checkout.fakes / "keychain").write_text(KEYCHAIN + f'  4) {renewed} "Developer ID Application: Alexander Terp ({TEAM})"\n')
    completed(checkout.release(ZENO_SIGN_IDENTITY=renewed, ZENO_NOTARY_PROFILE="mine"))
    assert (checkout.fakes / "signed-with").read_text() == f"{renewed} mine\n"


@scratch
def a_prepared_release_is_published_without_building_again(checkout):
    ran = checkout.release("minor", "--prepare", VISIBILITY="PRIVATE")
    assert ran.returncode == 0 and "nothing was pushed" in ran.stdout, ran.stdout
    assert checkout.called("dev --bundle --notarize") == checkout.called("dev --linux") == 1
    checkout.nothing_is_published()
    refused(checkout.release(VISIBILITY="PRIVATE"), "is not public")
    checkout.nothing_is_published()
    checkout.write(".kan/board", "two\n")
    checkout.commit("the board alone")
    completed(checkout.release())
    checkout.is_released()
    assert not checkout.called("dev") and not checkout.called("ready") and not checkout.called("codesign -f")


@scratch
def a_prepared_release_is_refused_once_main_has_other_code(checkout):
    checkout.release("minor", "--prepare")
    checkout.write("src", "newer\n")
    checkout.commit("newer")
    refused(checkout.release(), "changed since 1.5.0 was prepared", "src", "Impact:", "./release minor --prepare")
    checkout.nothing_is_published()
    refused(checkout.release("minor", "--prepare", BROKEN="dev"), "The gate is red")
    refused(checkout.release(), "changed since 1.5.0 was prepared")
    assert checkout.release("minor", "--prepare").returncode == 0
    assert checkout.called("dev --linux") == checkout.called("dev --bundle --notarize") == 1
    completed(checkout.release())
    checkout.is_released()


@scratch
def a_release_past_preparing_is_not_prepared(checkout):
    refused(checkout.release(BROKEN="gh release create"), "GitHub did not take")
    refused(checkout.release("minor", "--prepare"), "tagged already", "Impact:")
    checkout.release(STOP="git push -q origin before")
    refused(checkout.release("minor", "--prepare"), "its cask is not pushed", "Impact:")
    completed(checkout.release())


@scratch
def a_release_nobody_else_can_download_reaches_no_cask(checkout):
    refused(checkout.release(BROKEN="curl"), "cannot be downloaded without a GitHub account", "Impact:")
    assert "# Still" in checkout.git("show", f"HEAD:{CASK}")
    completed(checkout.release())
    checkout.is_released()
    assert not checkout.called("dev")


def breaks(checkout: Checkout, message: str) -> None:
    checkout.git("commit", "-q", "--allow-empty", "-m", message)


@scratch
def a_breaking_change_needs_its_entry_before_the_gate(checkout):
    guide = (checkout.work / GUIDE).read_text()
    before = checkout.git("rev-parse", "HEAD")
    for message in ("feat!: rename a verb", "fix(cli)!: drop a flag", "fix: a word\n\nBREAKING CHANGE: say the other word."):
        breaks(checkout, message)
        for text in (guide, guide.replace(f"## {OLD}", f"## {NEW}\n\n## {OLD}"), guide.replace(OLD, f"{NEW}.1")):
            checkout.write(GUIDE, text)
            refused(checkout.release(), f"says nothing under '## {NEW}'", message.splitlines()[0], "Impact:")
            assert not checkout.called("dev") and not checkout.called("ready")
        checkout.git("checkout", GUIDE)
        checkout.git("reset", "-q", "--soft", before)
    breaks(checkout, "feat: add a verb\n\nNobody is hurt by this BREAKING CHANGE: or by\nfix(cli)!: at the start of a line.")
    completed(checkout.release())
    assert "zeno docs migrate" not in checkout.github()["body"]


@scratch
def entries_are_moved_out_of_unreleased(checkout):
    checkout.write(GUIDE, f"# Migrating\n\n## Unreleased\n\nSay the other word.\n\n## {NEW}\n\nAdvice.\n")
    checkout.commit("docs: an entry nobody marked as breaking")
    refused(checkout.release(), "still has entries under '## Unreleased'", f"## {NEW}", "Impact:")
    assert not checkout.called("dev")
    checkout.write(GUIDE, f"# Migrating\n\n## Unreleased\n\n## {NEW}\n\nAdvice.\n")
    completed(checkout.release())


@scratch
def the_next_releases_entries_do_not_hold_up_a_tagged_one(checkout):
    checkout.release(BROKEN="curl")
    checkout.write(GUIDE, f"# Migrating\n\n## Unreleased\n\nFor the next one.\n\n## {OLD}\n\nOld advice.\n")
    completed(checkout.release())
    assert "zeno docs migrate" not in checkout.github()["body"]


@scratch
def the_guide_is_released_with_its_link(checkout):
    breaks(checkout, "feat!: rename a verb")
    checkout.write(GUIDE, f"# Migrating\n\n## {NEW}\n\nSay the other word.\n")
    completed(checkout.release())
    checkout.is_released()
    assert "Say the other word." in checkout.git("show", f"v{NEW}:{GUIDE}"), "the uncommitted guide was left out"
    body = checkout.github()["body"]
    assert f"https://github.com/amterp/zeno/blob/v{NEW}/{GUIDE}" in body and "`zeno docs migrate`" in body, body


CHECKS = [
    only_the_stand_ins_can_be_reached,
    a_release_is_checked_here_before_anything_is_pushed,
    the_release_says_what_changed_and_how_to_install_it,
    changes_outside_the_board_stop_the_release,
    a_badly_signed_app_is_neither_run_nor_published,
    code_committed_after_the_build_is_not_tagged,
    code_committed_just_after_the_gate_has_not_passed_it,
    a_commit_made_during_the_push_is_neither_tagged_nor_pushed,
    code_committed_under_the_cask_commit_is_not_pushed,
    code_reverted_before_the_cask_commit_is_not_pushed,
    *(partial(a_shipped_copy_overwritten_before_its_commit_has_not_passed_the_gate, copy) for copy in (
        "corpus/lua-baseline/reference.md", "corpus/api-baseline/VERSION", "proto/zeno_api.v0.baseline.features.toml")),
    the_shipped_copies_are_what_this_release_ships,
    one_release_runs_at_a_time,
    the_lock_is_the_releases_own,
    files_named_like_a_replacement_are_left_alone,
    the_board_can_be_committed_to_while_the_app_builds,
    a_tag_somebody_pushes_during_the_build_gets_no_app,
    the_zip_itself_is_checked_before_anything_is_pushed,
    another_build_in_the_checkout_does_not_reach_the_release,
    what_the_release_needs_is_asked_for_before_the_gate,
    the_identity_and_profile_asked_for_are_used,
    a_prepared_release_is_published_without_building_again,
    a_prepared_release_is_refused_once_main_has_other_code,
    a_release_past_preparing_is_not_prepared,
    a_release_nobody_else_can_download_reaches_no_cask,
    a_breaking_change_needs_its_entry_before_the_gate,
    entries_are_moved_out_of_unreleased,
    the_next_releases_entries_do_not_hold_up_a_tagged_one,
    the_guide_is_released_with_its_link,
]


def main(checks) -> None:
    """Runs the checks named on the command line, or all of them."""
    named = [check for check in checks if getattr(check, "func", check).__name__ in sys.argv[1:]]
    with ThreadPoolExecutor(6) as pool:
        ran = [pool.submit(check) for check in named or checks]
    failed = [result.exception() for result in ran if result.exception()]
    for exception in failed:
        traceback.print_exception(exception)
    if failed:
        sys.exit(f"{Path(sys.argv[0]).name}: {len(failed)} of {len(ran)} checks failed")


if __name__ == "__main__":
    checked = subprocess.run(["rad", "check", str(REPO / "release")], text=True, capture_output=True)
    if checked.returncode != 0:
        sys.exit(checked.stdout + checked.stderr)
    main(CHECKS)
    print("release: only the app that was built and checked here is tagged and published")
