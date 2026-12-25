#!/usr/bin/env python3
"""Prepare real worktrees of a scratch repository, several at once, with a stand-in for Zig.

Git fetches "Ghostty" from a scratch repository too, so nothing here reaches the network.
"""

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
PATIENCE_SECONDS = 60

# Leaves what a real build leaves. ZIG_HOLD names a file it waits for first, with its pid in ZIG_PIDS.
# Each stand-in gives up waiting once this test is gone, since a run is in a session of its own and
# nothing else would end one.
ZIG = """\
#!/usr/bin/env python3
import os, sys, time
from pathlib import Path
here = Path.cwd()
with open(os.environ["ZIG_LOG"], "a") as log:
    log.write(f"{here} {' '.join(sys.argv[1:])}\\n")
hold = os.environ.get("ZIG_HOLD")
if hold:
    with open(os.environ["ZIG_PIDS"], "a") as pids:
        pids.write(f"{os.getpid()}\\n")
    while not os.path.exists(hold):
        os.kill(int(os.environ["TEST_PID"]), 0)
        time.sleep(0.01)
def leave(path):
    (here / path).parent.mkdir(parents=True, exist_ok=True)
    (here / path).write_text((here / "source").read_text())
leave(".zig-cache/object")
if "-Demit-xcframework=true" in sys.argv:
    leave("macos/GhosttyKit.xcframework/Info.plist")
    leave("zig-out/share/terminfo/78/xterm-ghostty")
    leave("zig-out/share/terminfo/ghostty.terminfo")
elif "--prefix" in sys.argv:
    leave(sys.argv[sys.argv.index("--prefix") + 1] + "/lib/libghostty-vt.a")
else:
    leave("zig-out/lib/libghostty-vt.a")
    leave("zig-out/include/ghostty/vt.h")
"""


# One copy for every check: macOS scans a new executable before it first runs it, one at a time.
# `git` and `cp` run the real ones, once HOLD_<name> names no file that is missing.
STANDINS = tempfile.TemporaryDirectory(prefix="zeno-prepare-standins-")
HELD = """\
#!/bin/sh
hold=$HOLD_{name}
if [ -n "$hold" ]; then
    case "$*" in *{when}*)
        echo $$ >> "$ZIG_PIDS"
        while [ ! -e "$hold" ]; do kill -0 "$TEST_PID" || exit 1; sleep 0.05; done ;;
    esac
fi
exec {real} "$@"
"""
for name, text in {
    "zig": ZIG,
    "git": HELD.format(name="git", when="fetch", real=shutil.which("git")),
    "cp": HELD.format(name="cp", when="-c", real=shutil.which("cp")),
}.items():
    Path(STANDINS.name, name).write_text(text)
    Path(STANDINS.name, name).chmod(0o755)


def git(where, *arguments):
    return subprocess.run(
        ["git", "-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false",
         *arguments],
        cwd=where, check=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
    ).stdout.strip()


def until(what, ready):
    deadline = time.monotonic() + PATIENCE_SECONDS
    while not (found := ready()):
        assert time.monotonic() < deadline, f"never: {what}"
        time.sleep(0.01)
    return found


def contents(tree):
    """Every path under `tree` with its bytes, its mode and when it last changed."""
    found = {}
    for path in sorted(tree.rglob("*")):
        status = path.lstat()
        data = os.readlink(path) if path.is_symlink() else path.read_bytes() if path.is_file() else b""
        found[str(path.relative_to(tree))] = (data, status.st_mode, status.st_mtime_ns)
    return found


class Scratch:
    """A repository with this tool in it, a Ghostty for it to fetch, and a build cache."""

    def __init__(self, cache=True):
        self.directory = tempfile.TemporaryDirectory(prefix="zeno-prepare-")
        self.root = Path(self.directory.name).resolve()
        self.started = []

        upstream = self.root / "upstream"
        upstream.mkdir()
        git(upstream, "init", "-q", "-b", "main")
        (upstream / ".gitignore").write_text("zig-out/\n.zig-cache/\n*.xcframework/\n")
        self.upstream = upstream
        first = self.release("one")

        config = self.root / "gitconfig"
        config.write_text(f'[url "file://{upstream}"]\n\tinsteadOf = https://github.com/ghostty-org/ghostty\n')
        self.env = {name: value for name, value in os.environ.items() if not name.startswith("GIT_")}
        self.env |= {
            "GIT_CONFIG_GLOBAL": str(config), "GIT_CONFIG_NOSYSTEM": "1",
            "PATH": f"{STANDINS.name}:{os.environ['PATH']}",
            "ZIG_LOG": str(self.root / "zig.log"), "ZIG_PIDS": str(self.root / "zig.pids"),
            "TEST_PID": str(os.getpid()),
        }

        main = self.main = self.root / "main"
        (main / "tools").mkdir(parents=True)
        (main / "deps").mkdir()
        shutil.copy2(REPO / "tools/prepare-checkout.py", main / "tools")
        (main / "tools/zig").symlink_to(STANDINS.name + "/zig")
        (main / "deps/ghostty.pin").write_text(f"{first}\n")
        (main / "deps/zig.pin").write_text("{}\n")
        shutil.copy2(REPO / ".gitignore", main)
        git(main, "init", "-q", "-b", "main")
        git(main, "add", ".")
        git(main, "commit", "-qm", "base")
        self.cache = self.root / "cache"
        if cache:
            self.cache.mkdir()
            git(main, "config", "zeno.cache", str(self.cache))

    def __enter__(self):
        return self

    def __exit__(self, *_):
        for process in self.started:
            if process.poll() is None:
                process.kill()
            process.wait()
            process.stdout.close()
        for directory, _, _ in os.walk(self.root):
            os.chmod(directory, 0o755)
        self.directory.cleanup()

    def release(self, text):
        """A Ghostty commit whose source, and so whatever is built from it, is `text`."""
        (self.upstream / "source").write_text(f"{text}\n")
        git(self.upstream, "add", ".")
        git(self.upstream, "commit", "-qm", text)
        return git(self.upstream, "rev-parse", "HEAD")

    def worktree(self, name):
        git(self.main, "worktree", "add", "-q", "-b", name, str(self.root / name))
        return self.root / name

    def start(self, checkout, command="libghostty", **env):
        process = subprocess.Popen(
            [sys.executable, checkout / "tools/prepare-checkout.py", command],
            cwd=checkout, env=self.env | env, text=True, start_new_session=True,
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
        )
        self.started.append(process)
        return process

    def run(self, checkout, command="libghostty", expect=0, **env):
        return self.finish(self.start(checkout, command, **env), expect)

    def finish(self, process, expect=0):
        said, _ = process.communicate(timeout=PATIENCE_SECONDS)
        assert process.returncode == expect, f"exit {process.returncode}, not {expect}:\n{said}"
        return said

    def held(self, count=1):
        """The pids of the stand-ins now waiting, once there are `count`."""
        pids = self.root / "zig.pids"
        return until("zig started", lambda: pids.exists() and len(found := pids.read_text().split()) >= count
                     and [int(pid) for pid in found])

    def zig_runs(self):
        log = self.root / "zig.log"
        return log.read_text().splitlines() if log.exists() else []

    def builds(self):
        return sorted(path.parent for path in self.cache.glob("libghostty/*/built"))

    def hold(self, name="ZIG_HOLD"):
        return {name: str(self.root / "go")}

    def let_go(self):
        (self.root / "go").touch()


A_BUILD = 4  # times zig runs to make one libghostty


def a_second_checkout_links_the_first_ones_build():
    with Scratch() as scratch:
        one, two = scratch.worktree("one"), scratch.worktree("two")
        scratch.run(one)
        [build] = scratch.builds()
        before = contents(build)
        assert "zig-out/lib/libghostty-vt.a" in contents(build / "ghostty")
        assert not (build / "ghostty/.zig-cache").exists()
        scratch.run(two)
        scratch.run(one)
        assert len(scratch.zig_runs()) == A_BUILD, scratch.zig_runs()
        for checkout in (one, two):
            assert os.readlink(checkout / "deps/ghostty") == str(build / "ghostty")
            assert (checkout / "deps/.built").read_text() == (build / "built").read_text()
        assert contents(build) == before


def two_checkouts_at_once_make_one_build():
    with Scratch() as scratch:
        one, two = scratch.worktree("one"), scratch.worktree("two")
        first = scratch.start(one, **scratch.hold())
        scratch.held()
        second = scratch.start(two)
        assert str(one) in until("the second waits", second.stdout.readline)
        assert not scratch.builds(), "a build nobody has finished is there to use"
        scratch.let_go()
        scratch.finish(first)
        scratch.finish(second)
        assert len(scratch.zig_runs()) == A_BUILD, scratch.zig_runs()
        assert os.readlink(one / "deps/ghostty") == os.readlink(two / "deps/ghostty")


def many_checkouts_at_once_make_one_build():
    with Scratch() as scratch:
        checkouts = [scratch.worktree(f"w{index}") for index in range(8)]
        for process in [scratch.start(checkout) for checkout in checkouts]:
            scratch.finish(process)
        assert len(scratch.zig_runs()) == A_BUILD, scratch.zig_runs()
        assert len({os.readlink(checkout / "deps/ghostty") for checkout in checkouts}) == 1


def a_run_killed_with_its_compiler_leaves_nothing_to_use():
    with Scratch() as scratch:
        one, two = scratch.worktree("one"), scratch.worktree("two")
        killed = scratch.start(one, **scratch.hold())
        scratch.held()
        os.killpg(killed.pid, signal.SIGKILL)
        killed.wait()
        assert not scratch.builds()
        scratch.run(two)
        scratch.run(one)
        assert len(scratch.builds()) == 1


def a_child_that_outlives_its_run_is_waited_for(hold):
    with Scratch() as scratch:
        one, two = scratch.worktree("one"), scratch.worktree("two")
        killed = scratch.start(one, **scratch.hold(hold))
        [child] = scratch.held()
        killed.kill()
        killed.wait()
        next_run = scratch.start(two if hold == "HOLD_cp" else one)
        assert "waiting" in until("the next run waits", next_run.stdout.readline)
        os.kill(child, 0)
        ran = len(scratch.zig_runs())
        scratch.let_go()
        scratch.finish(next_run)
        assert len(scratch.builds()) == 1 and len(scratch.zig_runs()) == ran + A_BUILD


def a_pin_changed_meanwhile_is_not_built_as_the_old_one():
    with Scratch() as scratch:
        one, two, three = (scratch.worktree(name) for name in ("one", "two", "three"))
        second, third = scratch.release("second"), scratch.release("third")
        for checkout in (two, three):
            (checkout / "deps/ghostty.pin").write_text(second)
        # Once while another checkout builds, and once while its own build is running.
        first = scratch.start(one, **scratch.hold())
        scratch.held()
        waiting = scratch.start(two)
        until("it waits", waiting.stdout.readline)
        (two / "deps/ghostty.pin").write_text(third)
        scratch.let_go()
        scratch.finish(first)
        assert "changed while" in scratch.finish(waiting, expect=1)
        (two / "deps/ghostty.pin").write_text(second)
        (scratch.root / "go").unlink()
        before = len(scratch.held())
        running = scratch.start(two, **scratch.hold())
        scratch.held(before + 1)
        (two / "deps/ghostty.pin").write_text(third)
        scratch.let_go()
        assert "changed while" in scratch.finish(running, expect=1)
        scratch.run(three)
        scratch.run(two)
        for checkout, text in ((three, "second"), (two, "third")):
            assert (checkout / "deps/ghostty/zig-out/lib/libghostty-vt.a").read_text() == f"{text}\n"


def a_build_holds_nothing_from_the_one_before():
    with Scratch() as scratch:
        one = scratch.worktree("one")
        scratch.run(one)
        [source] = scratch.cache.glob("worktrees/*/ghostty")
        (source / "zig-out/include/ghostty/gone.h").touch()
        (one / "deps/ghostty.pin").write_text(scratch.release("two"))
        scratch.run(one)
        assert (one / "deps/ghostty/zig-out/include/ghostty/vt.h").exists()
        assert not (one / "deps/ghostty/zig-out/include/ghostty/gone.h").exists()


def a_copy_cut_short_is_not_a_build():
    with Scratch() as scratch:
        one = scratch.worktree("one")
        scratch.run(one)
        [build] = scratch.builds()
        cut = build.with_name(f".copying-{build.name}")
        build.rename(cut)
        scratch.run(one)
        assert scratch.builds() == [build] and not cut.exists()


def another_pin_is_another_build():
    with Scratch() as scratch:
        one, two = scratch.worktree("one"), scratch.worktree("two")
        scratch.run(one)
        scratch.run(two)
        [first] = scratch.builds()
        before = contents(first)
        (two / "deps/ghostty.pin").write_text(scratch.release("two"))
        scratch.run(two)
        assert (two / "deps/ghostty/zig-out/lib/libghostty-vt.a").read_text() == "two\n"
        assert (one / "deps/ghostty/zig-out/lib/libghostty-vt.a").read_text() == "one\n"
        assert os.readlink(one / "deps/ghostty") == str(first / "ghostty")
        assert contents(first) == before
        assert len(scratch.builds()) == 2


def two_pins_at_once_are_two_builds():
    with Scratch() as scratch:
        one, two = scratch.worktree("one"), scratch.worktree("two")
        (two / "deps/ghostty.pin").write_text(scratch.release("two"))
        running = [scratch.start(checkout) for checkout in (one, two)]
        for process in running:
            scratch.finish(process)
        for checkout in (one, two):
            built = checkout / "deps/ghostty/zig-out/lib/libghostty-vt.a"
            assert built.read_text() == f"{checkout.name}\n"


def taking_up_an_older_build_tells_cargo():
    with Scratch() as scratch:
        one, two = scratch.worktree("one"), scratch.worktree("two")
        newer = scratch.release("two")
        (two / "deps/ghostty.pin").write_text(newer)
        scratch.run(two)
        scratch.run(one)
        compiled = time.time_ns()
        stamp = one / "deps/.built"
        scratch.run(one)
        assert stamp.stat().st_mtime_ns < compiled, "nothing changed, and cargo would run again"
        (one / "deps/ghostty.pin").write_text(newer)
        scratch.run(one)
        assert (one / "deps/ghostty/zig-out/include/ghostty/vt.h").stat().st_mtime_ns < compiled
        assert stamp.stat().st_mtime_ns > compiled, "cargo would keep what it built against the last pin"


def a_finished_build_cannot_be_changed():
    with Scratch() as scratch:
        one = scratch.worktree("one")
        scratch.run(one)
        [build] = scratch.builds()
        for path in [build, *build.rglob("*")]:
            assert path.is_symlink() or not path.stat().st_mode & 0o222, f"{path} can be written to"
        # What ./dev did before there was a build cache, through the link.
        for command in (["git", "fetch", "-q"], ["git", "reset", "-q", "--hard"], ["mkdir", "zig-out/more"]):
            before = contents(build)
            subprocess.run(command, cwd=one / "deps/ghostty", env=scratch.env, capture_output=True)
            assert contents(build) == before, command


def a_damaged_build_is_refused_and_not_repaired():
    with Scratch() as scratch:
        one = scratch.worktree("one")
        scratch.run(one)
        [build] = scratch.builds()
        lost = build / "ghostty/zig-out/lib/libghostty-vt.a"
        lost.parent.chmod(0o755)
        lost.unlink()
        said = scratch.run(one, expect=1)
        assert str(lost) in said and str(build) in said, said
        assert not lost.exists() and len(scratch.zig_runs()) == A_BUILD


def a_patch_that_does_not_apply_is_resolved_in_the_checkouts_own_copy():
    with Scratch() as scratch:
        one, two = scratch.worktree("one"), scratch.worktree("two")
        scratch.run(one)
        scratch.run(two)
        [first] = scratch.builds()
        before = contents(first)
        patch = one / "deps/ghostty-patches/0001-ours.patch"
        patch.parent.mkdir()
        wrong = "--- a/source\n+++ b/source\n@@ -1 +1 @@\n-another\n+ours\n"
        patch.write_text(wrong)
        said = scratch.run(one, expect=1)
        assert "0001-ours.patch does not apply" in said and "deps/ghostty by hand" in said, said
        source = one / "deps/ghostty/source"
        source.write_text("ours\n")
        patch.write_text(git(one / "deps/ghostty", "diff", "--no-color") + "\n")
        scratch.run(one)
        assert (one / "deps/ghostty/zig-out/lib/libghostty-vt.a").read_text() == "ours\n"
        assert (two / "deps/ghostty/zig-out/lib/libghostty-vt.a").read_text() == "one\n"
        assert contents(first) == before
        # And the same checkout builds a changed patch over what it built before.
        patch.write_text(patch.read_text().replace("ours", "ours again"))
        scratch.run(one)
        assert source.read_text() == "ours again\n"


def a_missing_cache_stops_everything():
    with Scratch() as scratch:
        one = scratch.worktree("one")
        scratch.run(one, "build-dirs")
        unmounted = scratch.root / "unmounted"
        scratch.cache.rename(unmounted)
        for command in ("build-dirs", "libghostty"):
            said = scratch.run(one, command, expect=1)
            assert f"The build cache is not there: {scratch.cache}" in said, said
        new = scratch.worktree("new")
        scratch.run(new, "build-dirs", expect=1)
        assert not scratch.cache.exists() and not os.path.lexists(new / "target")
        assert str(scratch.cache) in scratch.run(one, "report")
        git(scratch.main, "config", "zeno.cache", "~nobody-by-this-name/cache")
        assert "zeno.cache" in scratch.run(new, "build-dirs", expect=1)
        git(scratch.main, "config", "zeno.cache", str(scratch.cache))
        unmounted.rename(scratch.cache)
        scratch.run(one)


def an_unresponsive_cache_stops_before_linking_build_output():
    with Scratch() as scratch:
        script = scratch.main / "tools/prepare-checkout.py"
        script.write_text(script.read_text().replace('if __name__ == "__main__":', '''\
CACHE_PROBE_NOTICE_SECONDS = 1
CACHE_PROBE_TIMEOUT_SECONDS = 10


def probe_cache(cache):
    import time
    (REPO / "probe-started").touch()
    time.sleep(600)
    return 0

if __name__ == "__main__":'''))
        process = scratch.start(scratch.main, "build-dirs")
        said, _ = process.communicate(timeout=PATIENCE_SECONDS)
        assert (scratch.main / "probe-started").exists()
        assert process.returncode == 1, said
        assert f"The build cache did not respond within 10 seconds: {scratch.cache}" in said, said
        assert f"Waiting up to 10 seconds for the build cache to respond: {scratch.cache}" in said, said
        assert "Removable Volumes permission prompt" in said and "GIT_CONFIG_KEY_0=zeno.cache" in said, said
        assert not os.path.lexists(scratch.main / "target")
        assert not os.path.lexists(scratch.main / ".build")
        assert not list(scratch.cache.iterdir())


def a_cache_slower_than_the_notice_is_used():
    with Scratch() as scratch:
        script = scratch.main / "tools/prepare-checkout.py"
        script.write_text(script.read_text().replace('if __name__ == "__main__":', '''\
CACHE_PROBE_NOTICE_SECONDS = 0.2
answer = probe_cache


def probe_cache(cache):
    import time
    time.sleep(1)
    return answer(cache)

if __name__ == "__main__":'''))
        said = scratch.run(scratch.main, "build-dirs")
        assert "for the build cache to respond" in said, said
        assert os.path.lexists(scratch.main / "target")


def build_output_goes_to_the_cache():
    with Scratch() as scratch:
        one, two = scratch.worktree("one"), scratch.worktree("two")
        for checkout in (one, two):
            for process in [scratch.start(checkout, "build-dirs") for _ in range(4)]:
                scratch.finish(process)
            (checkout / "target/built").write_text(checkout.name)
            # Where an executable under .build/ looks for libzeno.
            deep = (checkout / ".build").resolve() / "triple/debug"
            deep.mkdir(parents=True)
            assert (deep / "../../../target/built").read_text() == checkout.name
            assert (checkout / "target").resolve().is_relative_to(scratch.cache)
            assert not git(checkout, "status", "--porcelain"), "a prepared checkout is not a changed one"
        assert (one / "target").resolve() != (two / "target").resolve()


def build_output_already_there_is_left_alone():
    with Scratch() as scratch:
        elsewhere = scratch.root / "elsewhere"
        elsewhere.mkdir()
        real, linked, dangling = (scratch.worktree(name) for name in ("real", "linked", "dangling"))
        (real / "target").mkdir()
        (real / "target/kept").touch()
        (linked / "target").symlink_to(elsewhere)
        (dangling / "target").symlink_to(scratch.root / "nowhere")
        assert "tm target" in scratch.run(real, "build-dirs")
        assert "tm target" in scratch.run(linked, "build-dirs")
        assert (real / "target/kept").exists() and os.readlink(linked / "target") == str(elsewhere)
        for checkout in (real, linked):
            assert not os.path.lexists(checkout / ".build"), "linked apart from target/"
        assert "which is not there" in scratch.run(dangling, "build-dirs", expect=1)
        assert not list(scratch.cache.iterdir()), "room made for checkouts that use none"


def build_output_in_two_places_is_refused():
    """As after a person's own cargo clean, which deletes the link, and cargo build."""
    with Scratch() as scratch:
        for lost in ("target", ".build"):
            one = scratch.worktree(lost.strip("."))
            scratch.run(one, "build-dirs")
            (one / lost).unlink()
            (one / lost).mkdir()
            assert f"tm {lost}\n" in scratch.run(one, "build-dirs", expect=1)


def a_libghostty_already_there_is_left_alone():
    with Scratch(cache=False) as scratch:
        one = scratch.worktree("one")
        scratch.run(one)
        before = contents(one / "deps")
        scratch.cache.mkdir()
        git(scratch.main, "config", "zeno.cache", str(scratch.cache))
        assert "tm deps/ghostty deps/.built" in scratch.run(one)
        assert contents(one / "deps") == before and not scratch.builds()


def without_a_cache_everything_is_in_the_checkout():
    with Scratch(cache=False) as scratch:
        one = scratch.worktree("one")
        assert scratch.run(one, "build-dirs") == ""
        assert not os.path.lexists(one / "target") and not os.path.lexists(one / ".build")
        assert scratch.run(one, "report") == ""
        scratch.run(one)
        assert not (one / "deps/ghostty").is_symlink()
        assert (one / "deps/ghostty/.zig-cache").exists()
        assert all(line.startswith(f"{one}/deps/ghostty build ") for line in scratch.zig_runs())
        scratch.run(one)
        assert len(scratch.zig_runs()) == A_BUILD
        # What CI restores: the build without the source it was built from.
        shutil.rmtree(one / "deps/ghostty/.git")
        (one / "deps/ghostty/source").unlink()
        scratch.run(one)
        assert (one / "deps/ghostty/source").exists() and len(scratch.zig_runs()) == A_BUILD
        (one / "deps/ghostty/zig-out/lib/libghostty-vt.a").unlink()
        scratch.run(one)
        assert len(scratch.zig_runs()) == 2 * A_BUILD


def a_checkout_that_stops_using_the_cache_does_not_write_to_it():
    with Scratch() as scratch:
        one = scratch.worktree("one")
        scratch.run(one)
        [build] = scratch.builds()
        before = contents(build)
        git(scratch.main, "config", "--unset", "zeno.cache")
        scratch.run(one)
        assert len(scratch.zig_runs()) == A_BUILD
        (one / "deps/ghostty.pin").write_text(scratch.release("two"))
        scratch.run(one)
        assert (one / "deps/ghostty").is_dir() and not (one / "deps/ghostty").is_symlink()
        assert contents(build) == before


def cleaning_empties_the_cache_and_keeps_the_link():
    with Scratch() as scratch:
        one = scratch.worktree("one")
        scratch.run(one, "build-dirs")
        place = (one / "target").resolve()
        (place / "debug/deps").mkdir(parents=True)
        (place / "file").touch()
        scratch.run(one, "clean")
        assert (one / "target").resolve() == place and list(place.iterdir()) == []


def the_report_says_what_nothing_uses():
    with Scratch() as scratch:
        one, two = scratch.worktree("one"), scratch.worktree("two")
        scratch.run(one)
        scratch.run(two)
        [first] = scratch.builds()
        shutil.copytree(first, first.with_name(".copying-0123"))
        said = scratch.run(one, "report")
        assert "used by 2 checkouts" in said and ".copying" not in said, said
        newer = scratch.release("two")
        for checkout in (one, two):
            (checkout / "deps/ghostty.pin").write_text(newer)
            scratch.run(checkout)
        assert re.search(rf"{first.name}  \w+  no checkout uses it", scratch.run(one, "report"))
        shutil.rmtree(one)
        assert f"{one}, which no longer exists" in scratch.run(two, "report")


def the_stamp_is_the_one_ci_keeps():
    """gate.yml's cache key is written by hand to change when the stamp does."""
    source = (REPO / "tools/prepare-checkout.py").read_text()
    recipe = re.search(r'"recipe ([\w-]+)"', source).group(1)
    keys = re.findall(r"key: (ghostty-.*)", (REPO / ".github/workflows/gate.yml").read_text())
    assert keys and all(recipe in key for key in keys), (recipe, keys)


CHECKS = [
    a_second_checkout_links_the_first_ones_build,
    two_checkouts_at_once_make_one_build,
    many_checkouts_at_once_make_one_build,
    a_run_killed_with_its_compiler_leaves_nothing_to_use,
    *(partial(a_child_that_outlives_its_run_is_waited_for, hold) for hold in ("ZIG_HOLD", "HOLD_git", "HOLD_cp")),
    a_pin_changed_meanwhile_is_not_built_as_the_old_one,
    a_build_holds_nothing_from_the_one_before,
    a_copy_cut_short_is_not_a_build,
    another_pin_is_another_build,
    two_pins_at_once_are_two_builds,
    taking_up_an_older_build_tells_cargo,
    a_finished_build_cannot_be_changed,
    a_damaged_build_is_refused_and_not_repaired,
    a_patch_that_does_not_apply_is_resolved_in_the_checkouts_own_copy,
    a_missing_cache_stops_everything,
    an_unresponsive_cache_stops_before_linking_build_output,
    a_cache_slower_than_the_notice_is_used,
    build_output_goes_to_the_cache,
    build_output_already_there_is_left_alone,
    build_output_in_two_places_is_refused,
    a_libghostty_already_there_is_left_alone,
    without_a_cache_everything_is_in_the_checkout,
    a_checkout_that_stops_using_the_cache_does_not_write_to_it,
    cleaning_empties_the_cache_and_keeps_the_link,
    the_report_says_what_nothing_uses,
    the_stamp_is_the_one_ci_keeps,
]


if __name__ == "__main__":
    with ThreadPoolExecutor() as pool:
        ran = [pool.submit(check) for check in CHECKS]
    failed = [result.exception() for result in ran if result.exception()]
    for exception in failed:
        traceback.print_exception(exception)
    if failed:
        sys.exit(f"prepare checkout: {len(failed)} of {len(CHECKS)} checks failed")
    print("prepare checkout: worktrees share one libghostty, and nothing changes one in use")
