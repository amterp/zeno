#!/usr/bin/env python3
"""Gets a checkout what it needs to build: somewhere to put its output, and the pinned libghostty.

    tools/prepare-checkout.py build-dirs   link target/ and .build/ into the build cache
    tools/prepare-checkout.py libghostty   have the libghostty this checkout asks for
    tools/prepare-checkout.py clean        delete what cargo built
    tools/prepare-checkout.py report       what is in the build cache, for ./dev --doctor

The build cache is the directory `git config zeno.cache` names, which every worktree of a clone
reads from the one .git/config. Without it, everything is built inside the checkout and nothing here
makes a link. With it:

    <cache>/libghostty/<id>/         a finished libghostty, for every checkout asking for that one
    <cache>/libghostty/lock          held while one is built
    <cache>/worktrees/<checkout>/    a checkout's target/ and swift-build/, and ghostty/, where it
                                     builds a libghostty no checkout has built yet

A finished libghostty appears by a rename and is read-only from then on, so checkouts can build at
once, and one can change its pin, without any of them touching what another is linking.
"""

from __future__ import annotations

import fcntl
import hashlib
import os
import shutil
import stat
import subprocess
import sys
import tempfile
from contextlib import contextmanager
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
GHOSTTY_REPO = "https://github.com/ghostty-org/ghostty"
PIN = Path("deps/ghostty.pin")
ZIG_PIN = Path("deps/zig.pin")
# Zeno's own changes to libghostty, applied in name order on top of the pin and carried for good
# rather than until upstream takes them: each is additive C API, kept small so a re-pin rebases it
# rather than rewriting it (docs/mip/0003-own-daemon.md, section 5).
PATCHES = Path("deps/ghostty-patches")
# libghostty's source and what is built from it: a directory of this checkout's, or a link.
GHOSTTY = Path("deps/ghostty")
# What GHOSTTY was built from. Written whenever GHOSTTY becomes another build, because
# crates/zeno-vt/build.rs watches it: a build finished last week is older than anything cargo
# compiled since, and cargo looks only for files that are newer.
BUILT = Path("deps/.built")
# The Linux daemons take a libghostty-vt each, in a prefix of its own, under zig's name for the
# target, which zeno-vt's build script maps cargo's name onto (MIP-3, section 12).
LINUX_TARGETS = ("x86_64-linux-musl", "aarch64-linux-musl")
# Both builds of the pin: the surface API the shell renders through, and the VT the core encodes
# keys with and the tests read grids from.
ARTIFACTS = (
    "macos/GhosttyKit.xcframework",
    "zig-out/lib/libghostty-vt.a",
    "zig-out/include/ghostty/vt.h",
    *(f"zig-out/{target}/lib/libghostty-vt.a" for target in LINUX_TARGETS),
    "zig-out/share/terminfo/78/xterm-ghostty",
    # The entry's source, which a pane's ssh installs on a host without it.
    "zig-out/share/terminfo/ghostty.terminfo",
)
APP_BUNDLES = ("macos/build/ReleaseLocal/Ghostty.app", "zig-out/Ghostty.app")
# Most of a build's size, and read only by the next build in the same place.
ZIG_LEFTOVERS = (".zig-cache", "zig-pkg")


class Stopped(Exception):
    """Why this checkout cannot be prepared: the first line is the error, the rest what to do."""


def styled(code: int, text: str) -> str:
    return f"\033[{code}m{text}\033[0m" if sys.stdout.isatty() else text


def say(text: str, code: int = 2) -> None:
    print(styled(code, text), flush=True)


YELLOW = 33


# The lock on building a libghostty, while it is held. Every program started meanwhile holds it too, so
# one that outlives a killed ./dev keeps everybody else off the files it is still writing.
lock: int | None = None


def succeeds(*command: str | Path, cwd: Path = REPO, **options) -> bool:
    return subprocess.run(command, cwd=cwd, pass_fds=() if lock is None else (lock,), **options).returncode == 0


def run(*command: str | Path, cwd: Path = REPO) -> None:
    if not succeeds(*command, cwd=cwd):
        raise Stopped(f"This failed, so ./dev cannot go on: {' '.join(str(part) for part in command)}")


def output(*command: str | Path) -> str:
    return subprocess.run(
        [str(part) for part in command], cwd=REPO, check=True, stdout=subprocess.PIPE, text=True
    ).stdout.strip()


# The build cache

# A healthy cache on a machine with far more work than cores has taken more than 3 seconds, most
# of it starting the probe's own process, so that is when to say what is being waited for.
CACHE_PROBE_NOTICE_SECONDS = 3
CACHE_PROBE_TIMEOUT_SECONDS = 30


def probe_cache(cache: Path) -> int:
    try:
        # Never create the cache root: when the volume is unmounted that could fill this disk.
        status = cache.stat()
        if not stat.S_ISDIR(status.st_mode):
            return 2
        if cache.is_relative_to("/Volumes") or status.st_dev != REPO.stat().st_dev:
            with tempfile.TemporaryFile(dir=cache) as probe:
                probe.write(b"zeno\n")
                probe.seek(0)
                if probe.read() != b"zeno\n":
                    raise OSError("The probe read back different bytes.")
    except (FileNotFoundError, NotADirectoryError):
        return 2
    except OSError as error:
        print(error, file=sys.stderr)
        return 1
    return 0


def check_cache(cache: Path) -> None:
    # Even stat can hang. Give the child private streams so ./dev can exit while a killed probe
    # is still stuck in the kernel.
    probe = subprocess.Popen(
        [sys.executable, __file__, "--probe-cache", str(cache)],
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
    )
    recovery = (
        "On macOS, unlock the screen and answer any Removable Volumes permission prompt.\n"
        "Check that the volume is mounted and responding.\n"
        "To build locally for one run, move any cache links at target/, .build/, and deps/ghostty\n"
        "aside. Then run this command with your usual ./dev flags.\n"
        "  GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=zeno.cache GIT_CONFIG_VALUE_0= ./dev"
    )
    try:
        try:
            _, error = probe.communicate(timeout=CACHE_PROBE_NOTICE_SECONDS)
        except subprocess.TimeoutExpired:
            print(f"Waiting up to {CACHE_PROBE_TIMEOUT_SECONDS} seconds for the build cache to respond: {cache}",
                  file=sys.stderr, flush=True)
            _, error = probe.communicate(timeout=CACHE_PROBE_TIMEOUT_SECONDS - CACHE_PROBE_NOTICE_SECONDS)
    except (subprocess.TimeoutExpired, KeyboardInterrupt) as interrupted:
        probe.kill()
        probe.stderr.close()
        if isinstance(interrupted, KeyboardInterrupt):
            raise
        raise Stopped(f"The build cache did not respond within {CACHE_PROBE_TIMEOUT_SECONDS} seconds: {cache}\n"
                      f"{recovery}") from None
    if probe.returncode == 2:
        raise Stopped(f"The build cache is not there: {cache}\n"
                      "If the cache is new, make the directory first.\n"
                      f"{recovery}")
    if probe.returncode != 0:
        detail = error.strip() or f"Probe exited with status {probe.returncode}."
        raise Stopped(f"Cannot access the build cache: {cache}\n{detail}\n{recovery}")


def build_cache() -> Path | None:
    """The directory `zeno.cache` names, or None for a checkout that builds inside itself."""
    asked = subprocess.run(
        ["git", "config", "--type=path", "--get", "zeno.cache"],
        cwd=REPO, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
    )
    # 1 is for a setting that is not there. Any other failure is of one that is.
    if asked.returncode > 1:
        raise Stopped(f"git cannot read zeno.cache: {asked.stderr.strip()}\n"
                      "Set it again: git config zeno.cache /path/to/a/directory")
    if not asked.stdout.strip():
        return None
    cache = Path(asked.stdout.strip())
    if not cache.is_absolute():
        raise Stopped(f"zeno.cache is {cache}, which is not an absolute path.\n"
                      "Every worktree reads it, each from its own directory. Set it again:\n"
                      "  git config zeno.cache /path/to/a/directory")
    check_cache(cache)
    return cache


def checkout_cache(cache: Path) -> Path:
    """Where in the cache this checkout's own output goes."""
    path = hashlib.sha256(str(REPO).encode()).hexdigest()[:8]
    return cache / "worktrees" / f"{REPO.name}-{path}"


def make_checkout_cache(cache: Path) -> Path:
    own = checkout_cache(cache)
    own.mkdir(parents=True, exist_ok=True)
    recorded = own / "checkout"
    if not recorded.exists():
        recorded.write_text(f"{REPO}\n")
    return own


def link(name: Path, to: Path) -> bool:
    """Makes `name` a link to `to`, replacing any link there. False when it already was one."""
    if name.is_symlink() and os.readlink(name) == str(to):
        return False
    made = name.with_name(f".{name.name}.{os.getpid()}")
    made.symlink_to(to)
    os.replace(made, name)
    return True


def build_dirs() -> None:
    cache = build_cache()
    if cache is None:
        return
    own = checkout_cache(cache)
    # Side by side, as they are in a checkout: an executable under .build/ finds libzeno at
    # ../../../target (Package.swift), and that is resolved from where it really is. So they are
    # also linked together or not at all.
    links = {Path("target"): own / "target", Path(".build"): own / "swift-build"}
    linked, kept = [], []
    for name, place in links.items():
        if not os.path.lexists(name):
            continue
        if name.is_symlink() and os.readlink(name) == str(place):
            linked.append(str(name))
            continue
        if not name.exists():
            raise Stopped(f"{name} links to {os.readlink(name)}, which is not there.\n"
                          "Mount the volume it is on, or use the build cache instead:\n"
                          f"  tm {name}")
        kept.append(str(name))
    if kept and linked:
        raise Stopped(f"{linked[0]} is in the build cache and {kept[0]} is not.\n"
                      "Impact: nothing was built. Swift programs would load a libzeno from before they parted.\n"
                      "cargo clean deletes a linked target/, where ./dev --clean does not. Put it back with:\n"
                      f"  tm {kept[0]}")
    if kept:
        one = len(kept) == 1
        say(f"{' and '.join(kept)} {'was' if one else 'were'} here before the build cache, so this "
            f"checkout builds in {'it' if one else 'them'}. To use {cache}: tm {' '.join(kept)}", YELLOW)
        return
    make_checkout_cache(cache)
    for name, place in links.items():
        place.mkdir(exist_ok=True)
        link(name, place)


def clean() -> None:
    target = Path("target")
    if not target.is_symlink():
        run("cargo", "clean")
        return
    # cargo clean deletes a link and nothing behind it, and the next build would then make a real
    # target/ in this checkout.
    for entry in target.resolve().iterdir():
        if entry.is_dir() and not entry.is_symlink():
            shutil.rmtree(entry)
        else:
            entry.unlink()


def report() -> None:
    try:
        cache = build_cache()
    except Stopped as stopped:
        say(f"\nbuild cache: {str(stopped).splitlines()[0]}", YELLOW)
        return
    if cache is None:
        return
    print(f"\n{styled(1, f'build cache ({cache})')}")
    recorded = {
        own: Path((own / "checkout").read_text().strip())
        for own in sorted(cache.glob("worktrees/*")) if (own / "checkout").is_file()
    }
    listed = output("git", "worktree", "list", "--porcelain").splitlines()
    checkouts = set(recorded.values())
    checkouts |= {Path(line.removeprefix("worktree ")) for line in listed if line.startswith("worktree ")}
    uses = [os.readlink(checkout / GHOSTTY) for checkout in checkouts if (checkout / GHOSTTY).is_symlink()]
    for finished in sorted(cache.glob("libghostty/[!.]*/built")):
        build = finished.parent
        count = uses.count(str(build / "ghostty"))
        row = f"  libghostty/{build.name}  {finished.read_text()[:12]}"
        if count:
            print(f"{row}  used by {count} checkout{'' if count == 1 else 's'}")
        else:
            say(f"{row}  no checkout uses it", YELLOW)
            say(f"    read-only, so to delete it: chmod -R u+w {build}")
    for own, checkout in recorded.items():
        if not checkout.exists():
            say(f"  worktrees/{own.name}  {checkout}, which no longer exists", YELLOW)


# libghostty


def patches() -> list[Path]:
    return sorted(PATCHES.glob("*.patch"))


def pin() -> str:
    return PIN.read_text().strip()


def described() -> str:
    count = len(patches())
    return pin()[:12] + (f" with {count} patch{'' if count == 1 else 'es'}" if count else "")


def deps_stamp() -> str:
    """Everything that decides what a libghostty build holds.

    The pin and patches alone cannot distinguish a build that also produced Ghostty.app, nor one
    made by another compiler, which is why the recipe and the Zig pin are in it too.
    """
    lines = [pin(), "recipe library-only-v3", f"{ZIG_PIN} {output('git', 'hash-object', ZIG_PIN)}"]
    lines += [f"{patch} {output('git', 'hash-object', patch)}" for patch in patches()]
    return "\n".join(lines)


def missing_artifact(built: Path) -> Path | None:
    return next((built / path for path in ARTIFACTS if not (built / path).exists()), None)


def refuse_app_bundles(built: Path) -> None:
    for path in APP_BUNDLES:
        bundle = built / path
        if bundle.exists():
            raise Stopped(f"Unexpected Ghostty app bundle: {bundle}\n"
                          "Zeno builds Ghostty's libraries only. Remove this checkout's leftover bundle:\n"
                          f"  tm {bundle}")


def check_out(into: Path) -> None:
    """The pinned commit with Zeno's patches applied, leaving whatever a build left there:
    zig-out, .zig-cache and the xcframework."""
    into.mkdir(parents=True, exist_ok=True)
    run("git", "init", "-q", into)
    # A fresh clone and a re-pin take the same path: fetch exactly the one commit.
    succeeds("git", "-C", into, "remote", "add", "origin", GHOSTTY_REPO, stderr=subprocess.DEVNULL)
    # Without the tidying git does in the background, which would go on holding the lock.
    run("git", "-C", into, "-c", "maintenance.auto=false", "fetch", "-q", "--depth", "1", "origin", pin())
    # Back to the pin's own files before the patches apply, so an older version of a patch never
    # stacks under this one: hard, for the files a patch changed, and clean, for the files a patch
    # created, which would otherwise make it refuse to apply a second time. Without -x, so what
    # ghostty's own .gitignore covers survives, which is everything a build leaves.
    run("git", "-C", into, "checkout", "-q", "--force", "FETCH_HEAD")
    run("git", "-C", into, "reset", "-q", "--hard", "FETCH_HEAD")
    run("git", "-C", into, "clean", "-q", "-f", "-d")
    for patch in patches():
        if not succeeds("git", "-C", into, "apply", "--whitespace=nowarn", REPO / patch):
            raise Stopped(
                f"{patch} does not apply to libghostty at {pin()[:12]}.\n"
                "Impact: nothing is built, because Zeno's replay and daemon call the API\n"
                "the patch adds, and a libghostty without it fails at link time instead.\n"
                "After a re-pin this means the patch needs rebasing: apply it in\n"
                f"{GHOSTTY} by hand, resolve, and write the result back with `git diff`\n"
                "before running ./dev again, which resets that checkout and discards it.")


def build(in_: Path) -> None:
    say(f"building libghostty at {described()} - several minutes on a cold cache")
    check_out(in_)
    # Two builds, because -Demit-lib-vt turns the xcframework off: the surface API that the shell
    # renders through, then the VT that the core encodes keys with and the tests read grids from. The
    # VT stays ReleaseFast for the daemon too: ReleaseSafe parsed every byte about 35% slower
    # (docs/mip/0003-own-daemon.md, section 13). Stripped by name, because libghostty stopped
    # stripping anything but ReleaseSmall by default.
    # Without Ghostty's translations: Zeno ships none, and making them needs gettext, which macOS lacks.
    zig = [REPO / "tools/zig", "build", "-Doptimize=ReleaseFast", "-Di18n=false"]
    vt = [*zig, "-Demit-lib-vt=true", "-Dstrip=true"]
    builds = [
        [*zig, "-Demit-xcframework=true", "-Demit-macos-app=false", "-Dxcframework-target=native",
         "-Demit-terminfo=true"],
        vt,
        *([*vt, f"-Dtarget={target}", "--prefix", f"zig-out/{target}"] for target in LINUX_TARGETS),
    ]
    for command in builds:
        run(*command, cwd=in_)
    refuse_app_bundles(in_)
    if missing := missing_artifact(in_):
        raise Stopped(f"libghostty built, and {missing} is not there.\n"
                      "ARTIFACTS in tools/prepare-checkout.py says what a build leaves, so either the pin\n"
                      "moved that file or the build stopped making it.")


def own_libghostty(stamp: str) -> None:
    """Has GHOSTTY be this checkout's own build, inside it."""
    current = BUILT.is_file() and BUILT.read_text().strip() == stamp
    if current and (missing := missing_artifact(GHOSTTY)):
        say(f"{missing} is missing; rebuilding libghostty")
        current = False
    if current:
        say(f"libghostty already built at {described()}")
        # CI caches what a build leaves - the stamp, zig-out and the xcframework - and not the
        # checkout it built from, which the daemon's data directory and its build script still read.
        # A hit restores the first without the second, so the pin is checked out again, which is a
        # single-commit fetch of a few seconds, and nothing is rebuilt.
        if not (GHOSTTY / ".git").exists():
            say(f"checking out libghostty's source at {pin()[:12]} beside the restored build")
            check_out(GHOSTTY)
        refuse_app_bundles(GHOSTTY)
        return
    if GHOSTTY.is_symlink():
        # A build from a cache this checkout no longer uses, which is not this checkout's to change.
        GHOSTTY.unlink()
    build(GHOSTTY)
    BUILT.write_text(stamp)


def shared_libghostty(cache: Path, stamp: str) -> None:
    """Has GHOSTTY link to the build every checkout asking for this one shares."""
    builds = cache / "libghostty"
    builds.mkdir(exist_ok=True)
    finished = builds / hashlib.sha256(stamp.encode()).hexdigest()[:12]
    if finished.exists():
        say(f"libghostty already built at {described()}")
    else:
        with building(builds):
            check_unchanged(stamp)
            # Another checkout may have built it while this one waited.
            if not finished.exists():
                source = make_checkout_cache(cache) / "ghostty"
                # What the last build made and this one may not.
                for made in ("zig-out", "macos/GhosttyKit.xcframework"):
                    shutil.rmtree(source / made, ignore_errors=True)
                try:
                    build(source)
                    check_unchanged(stamp)
                except Stopped:
                    # Where a person resolves a patch that does not apply.
                    if source.exists():
                        link(GHOSTTY, source)
                    raise
                publish(source, finished, stamp)
    held = finished / "built"
    missing = missing_artifact(finished / "ghostty")
    if missing or not held.is_file() or held.read_text() != stamp:
        raise Stopped(f"The libghostty in the build cache is not whole: {missing or held}\n"
                      "Impact: nothing was built. It is not repaired in place, because another checkout may\n"
                      "be linking against it. Delete it, and the next ./dev builds it again:\n"
                      f"  chmod -R u+w {finished} && tm {finished}")
    if link(GHOSTTY, finished / "ghostty") or not BUILT.is_file() or BUILT.read_text() != stamp:
        BUILT.write_text(stamp)


def check_unchanged(stamp: str) -> None:
    if deps_stamp() != stamp:
        raise Stopped("The pin or the patches changed while this was getting the libghostty they ask for.\n"
                      "Impact: nothing was built, because every checkout would take it for the one asked for\n"
                      "before. Run it again.")


@contextmanager
def building(builds: Path):
    """Holds the one lock on building a libghostty in this cache, waiting for it if need be.

    One for every build rather than one for each, because two at once starve a small machine and
    neither finishes sooner.
    """
    global lock
    lock = os.open(builds / "lock", os.O_RDWR | os.O_CREAT, 0o644)
    try:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            holder = os.read(lock, 4096).decode().strip()
            say(f"waiting for {holder or 'another checkout'}, which is building libghostty", YELLOW)
            fcntl.flock(lock, fcntl.LOCK_EX)
        os.ftruncate(lock, 0)
        os.pwrite(lock, f"{REPO}\n".encode(), 0)
        yield
    finally:
        os.close(lock)
        lock = None


def publish(source: Path, finished: Path, stamp: str) -> None:
    """Copies a build to where every checkout finds it, all at once. Only with the lock held."""
    for leftover in finished.parent.glob(".copying-*"):
        delete_read_only(leftover)
    copying = finished.with_name(f".copying-{finished.name}")
    (copying / "ghostty").mkdir(parents=True)
    entries = [entry for entry in source.iterdir() if entry.name not in ZIG_LEFTOVERS]
    # -c for a clone, which takes no space while the two are on one APFS volume.
    run("cp", "-c", "-R", *entries, copying / "ghostty")
    (copying / "built").write_text(stamp)
    for directory, _, files in os.walk(copying, topdown=False):
        for path in [*(Path(directory) / name for name in files), Path(directory)]:
            if not path.is_symlink():
                path.chmod(path.stat().st_mode & ~0o222)
    os.rename(copying, finished)


def delete_read_only(tree: Path) -> None:
    for directory, _, _ in os.walk(tree):
        Path(directory).chmod(0o755)
    shutil.rmtree(tree)


def libghostty() -> None:
    cache = build_cache()
    stamp = deps_stamp()
    if cache is None:
        own_libghostty(stamp)
    elif os.path.lexists(GHOSTTY) and not GHOSTTY.is_symlink():
        say(f"{GHOSTTY} was here before the build cache, so this checkout uses its own libghostty. To "
            f"share one: tm {GHOSTTY} {BUILT}", YELLOW)
        own_libghostty(stamp)
    else:
        shared_libghostty(cache, stamp)


COMMANDS = {"build-dirs": build_dirs, "libghostty": libghostty, "clean": clean, "report": report}


def main() -> int:
    if len(sys.argv) == 3 and sys.argv[1] == "--probe-cache":
        return probe_cache(Path(sys.argv[2]))
    if len(sys.argv) != 2 or sys.argv[1] not in COMMANDS:
        print(__doc__, file=sys.stderr)
        return 2
    os.chdir(REPO)
    try:
        COMMANDS[sys.argv[1]]()
    except Stopped as stopped:
        first, *rest = str(stopped).splitlines()
        print(f"\033[31m{first}\033[0m" if sys.stderr.isatty() else first, file=sys.stderr)
        for line in rest:
            print(line, file=sys.stderr)
        return 1
    except KeyboardInterrupt:
        return 130
    return 0


if __name__ == "__main__":
    sys.exit(main())
