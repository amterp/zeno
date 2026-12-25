#!/usr/bin/env python3
"""Say which suites the files changed since a commit can break, for `./dev --changed`.

Prints JSON on stdout for ./dev, and on stderr what was chosen, what was skipped and why. A file it
cannot place in any suite is refused, since a change is not checked while one of its files is not.

A crate's suite is chosen when
  - a file of the crate changed, or a file its source names by path, such as a manifest it
    includes or a directory its tests read;
  - a crate it is built from was chosen for more than its tests.

When all that changed of zeno-daemon is test modules with nothing `pub` in them, only their tests are
chosen from its longest test binary, since no other module can use them.

Swift's is chosen the same way, for a file of its own or one it names. The rest is the tables below: what neither cargo nor a crate's source says.

Usage: tools/changed-suites.py [--since REV]
"""

import argparse
import importlib
import json
import re
import subprocess
import sys
from bisect import bisect_left
from pathlib import Path

sys.dont_write_bytecode = True
REPO = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(REPO / "tools"))
GATE_TESTS = importlib.import_module("gate-tests").TESTS

# Paths here are a file, or a directory with a slash after it.

# Every suite, because every crate is built with these.
EVERYTHING = (
    "Cargo.toml", "Cargo.lock", "rust-toolchain.toml", ".cargo/", "deps/", "tools/zig", "tools/zig-cc/",
)
SWIFT = ("Sources/", "Tests/", "Package.swift", "Package.resolved", "include/", "proto/zeno.proto")
GATE = ("dev", "tools/")
# Package.swift leaves this out of every build but the UI map's own.
NOT_COMPILED = ("Tests/ZenoMacTests/UIMap/",)
# The gate skips the checks that launch the app or render through a real libghostty surface.
CONTRACT = (
    "crates/zeno-contract/", "Tests/ZenoMacTests/SurfaceGUITests.swift",
    "Sources/zeno/", "Sources/ZenoRenderer/", "Package.swift",
    "Sources/ZenoMac/CanvasView.swift", "Sources/ZenoMac/DaemonLocation.swift",
    "Sources/ZenoMac/LaunchRequest.swift", "Sources/ZenoMac/PaneSurface.swift",
    "Sources/ZenoMac/PaneSurfaces.swift", "Sources/ZenoMac/SurfaceView.swift",
    "Sources/ZenoMac/TerminalBridge.swift", "Sources/ZenoMac/WKCanvasBrowser.swift",
    "Sources/ZenoMac/WindowOpening.swift", "Sources/ZenoMac/Windows.swift",
    "Sources/ZenoMac/ZenoWindow.swift", "crates/zeno-bridge/", "crates/zeno-daemon-launch/",
    "deps/ghostty.pin", "deps/ghostty-patches/", "packaging/Zeno.icns",
    "packaging/zeno-daemon-data/bin/", "packaging/zeno-release.entitlements",
)
# What only `./dev --linux` runs on Linux: the suites it runs there, what they are written with, and
# the tier itself. A change in a crate below these goes unremarked, or nearly every change would be.
LINUX = (
    "crates/zeno-daemon/", "crates/zeno-detect/", "crates/zeno-harness/", "crates/zeno-msg/",
    "crates/zeno-ssh/", "tools/linux-run/", ".cargo/",
)
# Remind the contributor to run `./dev --ui-sheet` when the window's chrome changes.
# The sheet is opt-in, so the changed gate never selects it.
UI_SHEET = (
    "Sources/ZenoMac/", "Tests/ZenoMacTests/UIContactSheetDrawing.swift",
    "Tests/ZenoMacTests/UIContactSheetScenes.swift", "Tests/ZenoMacTests/UIContactSheetTests.swift",
)
# No suite reads these. Some are checked by a tier or a step that is not a suite.
NO_SUITE = (
    ".claude/", ".fencil/", ".github/", ".gitignore", ".kan/", ".swift-format", "AGENTS.md", "CLAUDE.md",
    "LICENSE", "NOTICE", "README.md", "devenv/", "docs/", "extras/api-client-go/", "extras/skill/",
    "licenses/", "packaging/", "perf/", "rustfmt.toml",
)
# Read through the named crate, at a path its source puts together, or where ./dev copies it.
READ_THROUGH = {"corpus/": "conformance", "packaging/zeno-daemon-data/": "zeno-harness"}
# Runs the other's binary, which cargo does not count as depending on it.
RUNS = {"zeno-harness": {"zeno-daemon"}}
# Reads every crate's source, manifest and compiled-in files: its names_no_harness test.
READS_ALL_SOURCE = "zeno-adapters"
# Named in a crate's source and not read by it.
NOT_READ = {("conformance", "docs/testing.md")}
# The one test binary long enough to be worth running in part, and where its modules are.
IN_PART = "zeno-daemon:daemon"
IN_PART_MODULES = "crates/zeno-daemon/tests/daemon/"
# The module that reads the others' source, for the tests corpus/herdr-0.8.0/MIGRATION.json names.
READS_MODULES = "migration"
# Stands for a crate wherever Swift is the one naming a file.
SWIFT_SUITE = "Swift"
# The shell is a Swift program around this crate's library.
SHELL_LINKS = "zeno-seam"
# What has `cargo test` skip a test: an attribute, outside a comment and perhaps under a condition
# that rustfmt broke over lines, or a doc example marked `ignore`.
SKIPS_A_TEST = re.compile(
    r"^(?!\s*//).*(?:#\[\s*ignore\b|\bcfg_attr\b.*\bignore\b)"
    r"|^\s*ignore\s*(?:=|,|\)|$)"
    r"|^\s*//[/!]\s*(?:```|~~~).*\bignore\b")
# Only the tokens needed to find attribute spans. Strings, character literals and comments
# can contain brackets without closing an attribute.
RUST_TOKEN = re.compile(
    r'//[^\n]*|/\*|\b[bc]?r(?P<hashes>\#*)"[\s\S]*?"(?P=hashes)'
    r'''|"(?:\\[\s\S]|[^"\\])*"|'(?:\\(?:u\{[0-9a-fA-F_]+\}|x[0-9a-fA-F]{2}|.)|[^'\\\n])'|\w+|[^\s]''')
BLOCK_COMMENT = re.compile(r"/\*|\*/")
# How many tests are expected to be skipped, in a row of ./dev's SKIPPED_SUITES.
COUNTS_SKIPPED = re.compile(r'"skipped":')


class Refused(Exception):
    """There is no honest selection to make."""


def under(path, places):
    return any(path == place or (place.endswith("/") and path.startswith(place)) for place in places)


class Workspace:
    """The crates: what each is built from, and which files outside it its source names."""

    def __init__(self, packages, tracked, read):
        self.directories = {}
        self.built_from = {}
        self.tested_with = {}
        for package in packages:
            name = package["name"]
            self.directories[name] = package["directory"]
            self.built_from[name] = set(package["built_from"]) | RUNS.get(name, set())
            self.tested_with[name] = set(package["tested_with"])
        self.named = self.paths_named(tracked, read)

    @staticmethod
    def of_checkout(repo):
        metadata = json.loads(output(
            repo, "cargo", "metadata", "--no-deps", "--offline", "--format-version", "1"))
        names = {package["name"] for package in metadata["packages"]}
        packages = []
        for package in metadata["packages"]:
            directory = Path(package["manifest_path"]).parent.resolve().relative_to(repo).as_posix()
            uses = [use for use in package["dependencies"] if use["name"] in names]
            packages.append({
                "name": package["name"],
                "directory": f"{directory}/",
                "built_from": {use["name"] for use in uses if use["kind"] != "dev"},
                "tested_with": {use["name"] for use in uses if use["kind"] == "dev"},
            })
        tracked = output(repo, "git", "ls-files").splitlines()
        return Workspace(packages, tracked, lambda path: (repo / path).read_text(errors="replace"))

    def package_of(self, path):
        for name, directory in self.directories.items():
            if path.startswith(directory):
                return name
        return None

    def is_test_file(self, path):
        inside = path.removeprefix(self.directories[self.package_of(path)])
        return inside.startswith(("tests/", "examples/", "benches/"))

    def paths_named(self, tracked, read):
        """[(path, package or Swift, whether only its tests name it)] for paths outside it.

        Found in the source's strings: `include_str!("../../../docs/cli/msg.md")`, or
        `.join("extras/harnesses")`. A directory on its own counts only where it is plainly a path
        from the checkout's root, since `"docs"` is also a command.
        """
        tops = "|".join(sorted({re.escape(path.split("/")[0]) for path in tracked}))
        crates = "|".join(
            re.escape(Path(directory).name) for directory in self.directories.values())
        below = re.compile(rf'["/]((?:{tops})(?:/[\w.\-]+)+)')
        top = re.compile(rf'(?:\.\./|(?:root|repo)(?:\(\))?\s*\.join\(")({tops})"')
        sibling = re.compile(rf"\.\./((?:{crates})(?:/[\w.\-]+)*)")
        found = set()
        for path in tracked:
            if under(path, NOT_COMPILED):
                continue
            package = self.package_of(path)
            in_swift = path.endswith(".swift")
            if not in_swift and (package is None or not path.endswith(".rs")):
                continue
            try:
                source = read(path)
            except OSError:
                continue
            code = "\n".join(
                line for line in source.splitlines() if not line.lstrip().startswith("//"))
            if in_swift:
                found |= {(name.rstrip("/."), SWIFT_SUITE, False) for name in below.findall(code)}
                continue
            named = [*below.findall(code), *top.findall(code)]
            named += [f"crates/{path}" for path in sibling.findall(code)]
            for name in named:
                name = name.rstrip("/.")
                # Naming every crate at once is what READS_ALL_SOURCE is for.
                own = name.startswith(self.directories[package]) or name == "crates"
                if not own and (package, name) not in NOT_READ:
                    found.add((name, package, self.is_test_file(path)))
        return sorted(found)

    def readers(self, path):
        """Who names `path` or a directory holding it: packages, and Swift."""
        for name, package, only_tests in self.named:
            if path != name and not path.startswith(f"{name}/"):
                continue
            # A name for a whole directory says nothing about a part of it no suite reads.
            if any(place.startswith(f"{name}/") and under(path, (place,)) for place in NO_SUITE):
                continue
            yield package, only_tests


class Selection:
    def __init__(self, workspace, files):
        self.files = sorted(files)
        self.contract_paths = [path for path in self.files if under(path, CONTRACT)]
        self.linux_paths = [path for path in self.files if under(path, LINUX)]
        self.ui_sheet_paths = [path for path in self.files if under(path, UI_SHEET)]
        # Suite to why it was chosen: crates, then Swift and the gate's own tests.
        self.rust = {}
        self.swift = None
        self.gate = {}
        self.no_suite = []
        self.unplaced = []
        changed = {}
        for path in self.files:
            self.place(workspace, path, changed)
        self.spread(workspace, changed)

    def place(self, workspace, path, changed):
        """Chooses the suites `path` breaks by itself, and adds to `changed` the crates whose users
        it may break too."""
        placed = False

        def choose(package, only_tests):
            self.rust.setdefault(package, path)
            if not only_tests:
                changed.setdefault(package, path)

        if under(path, EVERYTHING):
            for package in workspace.directories:
                choose(package, only_tests=False)
            self.swift = self.swift or path
            placed = True
        package = workspace.package_of(path)
        if package is not None:
            choose(package, workspace.is_test_file(path))
            self.rust.setdefault(READS_ALL_SOURCE, "reads every crate's source")
            placed = True
        for place, through in READ_THROUGH.items():
            if under(path, (place,)):
                choose(through, only_tests=False)
                placed = True
        for reader, only_tests in workspace.readers(path):
            if reader == SWIFT_SUITE:
                self.swift = self.swift or path
            else:
                choose(reader, only_tests)
            placed = True
        if under(path, SWIFT):
            self.swift = self.swift or path
            placed = True
        reading = self.gate_tests_reading(path)
        for test in reading:
            self.gate.setdefault(test, path)
            placed = True
        if placed:
            return
        (self.no_suite if under(path, NO_SUITE) else self.unplaced).append(path)

    @staticmethod
    def gate_tests_reading(path):
        reading = [test for test, reads in GATE_TESTS.items() if path == test or under(path, reads)]
        # A tool no test names may be one that some test uses anyway, so all of them run.
        named = any(under(path, (test, *(read for read in GATE_TESTS[test] if read != "tools/")))
                    for test in reading)
        return list(GATE_TESTS) if under(path, GATE) and not named else reading

    def spread(self, workspace, changed):
        """Chooses the crates built from a changed one, and those only tested with one."""
        reached = list(changed)
        for used in reached:
            for package, built_from in workspace.built_from.items():
                if used in built_from and package not in changed:
                    changed[package] = f"built from {used}"
                    reached.append(package)
        for package, why in changed.items():
            self.rust.setdefault(package, why)
        for package, tested_with in workspace.tested_with.items():
            for used in sorted(tested_with & set(changed)):
                self.rust.setdefault(package, f"tested with {used}")
        if SHELL_LINKS in changed:
            self.swift = self.swift or f"links {SHELL_LINKS}"

    def suites(self):
        chosen = dict(sorted(self.rust.items()))
        if self.swift:
            chosen[SWIFT_SUITE] = self.swift
        for test, why in self.gate.items():
            chosen[Path(test).name] = why
        return chosen

    def check(self):
        if not self.files:
            raise Refused("Nothing has changed, so there is nothing to check.")
        if self.unplaced:
            raise Refused(
                "No suite is known to cover these, so this change cannot be called checked:\n"
                + "".join(f"  {path}\n" for path in self.unplaced)
                + "Run ./dev, and add them to the tables in tools/changed-suites.py.")
        if not self.suites() and len(self.no_suite) < len(self.files):
            raise Refused("No suite was chosen for a change some suite reads. Run ./dev.")


def modules_alone(workspace, files, read):
    """The modules of IN_PART whose tests are all of it that the change can break, or none when it
    can break any of it."""
    modules = {}
    for path in files:
        module = Path(path).stem
        if path != f"{IN_PART_MODULES}{module}.rs" or module == "main":
            continue
        try:
            source = read(path)
        except OSError:
            # Deleted.
            continue
        if not re.search(r"\bpub\b", source):
            modules[path] = module
    rest = Selection(workspace, set(files) - set(modules))
    if not modules or IN_PART.split(":")[0] in rest.rust:
        return []
    return sorted({*modules.values(), READS_MODULES})


def output(repo, *command):
    # Cargo warns of a jobserver it was told of and cannot reach, which Python would otherwise close.
    return subprocess.run(
        command, cwd=repo, check=True, text=True, stdout=subprocess.PIPE, close_fds=False).stdout


def base_commit(repo, since):
    if since is None:
        on_main = output(repo, "git", "rev-parse", "--abbrev-ref", "HEAD").strip() == "main"
        since = "origin/main" if on_main else "main"
    return output(repo, "git", "merge-base", "HEAD", since).strip()


def changed_files(repo, base):
    changed = output(repo, "git", "diff", "--name-only", "--no-renames", base).splitlines()
    new = output(repo, "git", "ls-files", "--others", "--exclude-standard").splitlines()
    return {*changed, *new}


def changed_attribute(lines):
    """Whether any edited line falls inside a Rust attribute in this version of the file."""
    edits = []
    offset = 0
    for line, edited in lines:
        if edited:
            edits.append(offset)
        offset += len(line) + 1
    if not edits:
        return False

    source = "\n".join(line for line, _ in lines)
    position = depth = 0
    start = None
    while (match := RUST_TOKEN.search(source, position)) is not None:
        token = match[0]
        position = match.end()
        if token == "/*":
            nesting = 1
            for part in BLOCK_COMMENT.finditer(source, position):
                position = part.end()
                nesting += 1 if part[0] == "/*" else -1
                if nesting == 0:
                    break
            if nesting:
                break
        elif token.startswith("//"):
            continue
        elif depth:
            if token == "[":
                depth += 1
            elif token == "]":
                depth -= 1
                if depth == 0:
                    first_line = source.rfind("\n", 0, start) + 1
                    edit = bisect_left(edits, first_line)
                    if edit < len(edits) and edits[edit] < position:
                        return True
                    start = None
        elif token == "#":
            start = match.start()
        elif start is not None and token == "[":
            depth = 1
        elif token != "!":
            start = None
    return False


def changed_sources(repo, base, paths):
    """The old and new source for each changed file, with edited lines marked."""
    diff = output(repo, "git", "diff", "--find-renames", "--unified=2147483647",
                  "--no-color", "--no-ext-diff", base, "--", paths)
    before, after = [], []
    in_hunk = False
    for line in diff.split("\n"):
        if line.startswith("diff --git "):
            yield before, after
            before, after = [], []
            in_hunk = False
        elif line.startswith("@@ "):
            in_hunk = True
        elif in_hunk:
            if line.startswith((" ", "-")):
                before.append((line[1:], line[0] == "-"))
            if line.startswith((" ", "+")):
                after.append((line[1:], line[0] == "+"))
    yield before, after


def skips_may_differ(repo, base):
    """Whether an edited line could change the ignored Rust tests or their expected counts."""
    for versions in changed_sources(repo, base, "dev"):
        if any(edited and COUNTS_SKIPPED.search(line) for lines in versions for line, edited in lines):
            return True
    for versions in changed_sources(repo, base, "*.rs"):
        for lines in versions:
            ignored = [edited for line, edited in lines if SKIPS_A_TEST.search(line)]
            if any(ignored) or (ignored and changed_attribute(lines)):
                return True
    new = output(repo, "git", "ls-files", "--others", "--exclude-standard", "--", "*.rs").splitlines()
    return any(SKIPS_A_TEST.search(line) for path in new
               for line in (repo / path).read_text(errors="replace").splitlines())


def explain(selection, modules, count_skipped, workspace, base):
    count = len(selection.files)
    lines = [f"{count} file{'' if count == 1 else 's'} changed since {base[:9]}"]
    chosen = selection.suites()
    width = max((len(suite) for suite in chosen), default=0)
    lines += [f"  run   {suite:<{width}}  {why}" for suite, why in chosen.items()]
    if modules:
        lines.append(f"  of {IN_PART}, only {', '.join(modules)}: no other module can use what changed")
    if count_skipped:
        lines.append("  count the skipped Rust tests: an ignore, an attribute in a file with one, or a count changed")
    every = [*sorted(workspace.directories), SWIFT_SUITE, *(Path(test).name for test in GATE_TESTS)]
    skipped = [suite for suite in every if suite not in chosen]
    if skipped:
        lines.append(f"  skip  {', '.join(skipped)}: nothing they are built from or read changed")
    if selection.no_suite:
        lines.append(f"  no suite reads  {', '.join(selection.no_suite)}")
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--since", metavar="REV", help="what changed since here (default: main)")
    arguments = parser.parse_args()
    try:
        base = base_commit(REPO, arguments.since)
        workspace = Workspace.of_checkout(REPO)
        selection = Selection(workspace, changed_files(REPO, base))
        selection.check()
        modules = modules_alone(workspace, selection.files,
                                lambda path: (REPO / path).read_text(errors="replace"))
        count_skipped = skips_may_differ(REPO, base)
    except subprocess.CalledProcessError as failed:
        sys.exit(f"{' '.join(failed.cmd)} failed, so what changed is unknown. Name a commit with --since.")
    except Refused as refused:
        sys.exit(str(refused))
    print(explain(selection, modules, count_skipped, workspace, base), file=sys.stderr)
    print(json.dumps({
        "base": base[:9],
        "rust": sorted(selection.rust),
        "modules": [f"{IN_PART}::{module}" for module in modules],
        "swift": selection.swift is not None,
        "gate": list(selection.gate),
        "count_skipped": count_skipped,
        "contract_paths": selection.contract_paths,
        "linux_paths": selection.linux_paths,
        "ui_sheet_paths": selection.ui_sheet_paths,
    }))


if __name__ == "__main__":
    main()
