#!/usr/bin/env python3
"""Hold `./dev --changed` to choosing every suite a changed file can break.

Against this checkout's own crates, so that a crate renamed, or a path a test stops naming, fails
here rather than leaving a suite unchosen.
"""

import ast
import importlib
import re
import subprocess
import sys
import tempfile
from pathlib import Path

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
changed = importlib.import_module("changed-suites")

WORKSPACE = changed.Workspace.of_checkout(changed.REPO)
EVERY_CRATE = set(WORKSPACE.directories)


def chosen(*files):
    selection = changed.Selection(WORKSPACE, set(files))
    selection.check()
    return selection


def expect(files, *, rust=(), exactly=None, swift=False, gate=()):
    selection = chosen(*files)
    said = f"{files}: {selection.suites()}"
    assert set(rust) <= set(selection.rust), said
    assert exactly is None or set(selection.rust) == set(exactly), said
    assert (selection.swift is not None) == swift, said
    assert {Path(test).name for test in selection.gate} == set(gate), said


def refused(*files):
    try:
        chosen(*files)
    except changed.Refused as refusal:
        return str(refusal)
    raise AssertionError(f"{files} was not refused")


def a_crate_nothing_is_built_from_runs_alone():
    # zeno-adapters has the test that reads every crate's source.
    expect(["crates/zeno-cli/src/dial.rs"], exactly={"zeno-cli", "zeno-adapters"})


def a_crates_tests_run_that_crate_alone():
    expect(["crates/zeno-daemon/tests/daemon/doorbell.rs"],
           exactly={"zeno-daemon", "zeno-adapters"})


def a_test_module_no_other_can_use_runs_alone():
    tests = "crates/zeno-daemon/tests/daemon/"
    used, alone, another = (f"{tests}{name}.rs" for name in ("used", "alone", "another"))
    sources = {used: "pub fn pane() {}", alone: "#[test]\nfn it_publishes() {}", another: "",
               f"{tests}main.rs": "mod alone;", f"{tests}support/mod.rs": ""}

    def read(path):
        if path not in sources:
            raise FileNotFoundError(path)
        return sources[path]

    def modules(*files):
        return changed.modules_alone(WORKSPACE, files, read)

    assert modules(alone) == ["alone", "migration"]
    assert modules(another, alone, "docs/origin.md") == ["alone", "another", "migration"]
    assert modules(alone, "crates/zeno-cli/src/dial.rs") == ["alone", "migration"]
    for other in (used, f"{tests}main.rs", f"{tests}deleted.rs", f"{tests}support/mod.rs",
                  f"{tests}agy-peer.sh", "crates/zeno-daemon/src/main.rs", "crates/zeno-core/src/lib.rs"):
        assert modules(alone, other) == [], other
    assert modules(used) == [] and modules("crates/zeno-cli/src/dial.rs") == []


def a_crate_runs_what_is_built_from_it():
    expect(["crates/zeno-core/src/lib.rs"], swift=True,
           rust={"zeno-core", "zeno-seam", "zeno-cli", "zeno-daemon", "zeno-bridge"})
    expect(["crates/zeno-seam/src/lib.rs"], swift=True,
           rust={"zeno-seam", "zeno-cli", "zeno-bridge"})


def the_daemon_runs_everything_that_starts_one():
    expect(["crates/zeno-daemon/src/main.rs"],
           rust={"zeno-daemon", "zeno-seam", "zeno-cli", "zeno-bridge", "zeno-daemon-client"})


def a_file_a_crate_names_runs_that_crate():
    expect(["docs/cli/msg.md"], exactly={"zeno-cli"})
    expect(["docs/configuration.md"], exactly={"zeno-cli", "zeno-core"})
    expect(["docs/mip/0004-agent-messaging.md"], exactly={"zeno-msg"})
    expect(["extras/harnesses/claude/plugin/hooks/hooks.json"], swift=True,
           rust={"zeno-daemon", "zeno-cli", "zeno-detect", "zeno-adapters"})
    expect(["plugins/compaction/init.lua"], swift=True, rust={"zeno-daemon", "zeno-lua"})
    expect(["crates/zeno-daemon/tests/fixtures/canvas/pixel.png"], rust={"zeno-cli"})


def what_the_daemon_is_given_runs_everything_that_starts_one():
    for program in ("ghostty", "zeno", "zeno-open"):
        expect([f"packaging/zeno-daemon-data/bin/{program}"],
               rust={"zeno-daemon", "zeno-daemon-client", "zeno-cli", "zeno-seam"})


def anything_compiled_into_a_crate_runs_the_test_that_reads_them_all():
    for path in ("crates/zeno-lua/src/prelude.lua", "crates/zeno-cli/Cargo.toml"):
        expect([path], rust={"zeno-adapters"})


def the_schemas_run_both_sides_of_them():
    expect(["proto/zeno.proto"], swift=True, rust={"zeno-proto", "zeno-seam", "zeno-cli"})
    expect(["proto/zeno_api.proto"], rust={"zeno-api", "zeno-daemon", "zeno-cli"})
    expect(["proto/zeno_daemon.proto"], swift=True,
           rust={"zeno-daemon-proto", "zeno-daemon", "zeno-daemon-client"})


def the_corpus_runs_every_driver():
    expect(["corpus/conformance/keymap.json"], swift=True,
           rust={"zeno-core", "zeno-vt", "zeno-msg", "zeno-detect", "zeno-daemon"})
    expect(["corpus/snapshots/any.txt"], rust={"zeno-core", "zeno-vt"})
    expect(["corpus/snapshots/helper-list-order.txt"], rust={"zeno-core", "zeno-vt"}, swift=True)


def the_shell_runs_swift_alone():
    for path in ("Sources/ZenoMac/Any.swift", "Tests/ZenoMacTests/Any.swift", "Package.swift"):
        expect([path], exactly=set(), swift=True)


def linux_paths_cover_the_suites_the_linux_tier_runs():
    built = (changed.REPO / "tools/linux-run/build-tests").read_text()
    packages = ast.literal_eval(re.search(r"^PACKAGES = (.*)$", built, re.M)[1])
    for package in packages:
        test = f"crates/{package}/tests/any.rs"
        assert chosen(test).linux_paths == [test]
    paths = ["crates/zeno-harness/src/lib.rs", "tools/linux-run/run"]
    assert chosen(*paths, "crates/zeno-core/src/lib.rs", "docs/testing.md").linux_paths == paths


def contract_paths_remind_without_changing_headless_suite_selection():
    paths = [
        "Sources/ZenoMac/LaunchRequest.swift",
        "Sources/ZenoMac/PaneSurface.swift",
        "Sources/ZenoRenderer/Renderer.swift",
        "Sources/zeno/main.swift",
        "Tests/ZenoMacTests/SurfaceGUITests.swift",
        "crates/zeno-contract/tests/launch.rs",
        "deps/ghostty.pin",
        "packaging/Zeno.icns",
        "packaging/zeno-daemon-data/bin/zeno",
        "packaging/zeno-release.entitlements",
    ]
    assert chosen(*paths, "docs/testing.md").contract_paths == sorted(paths)
    assert chosen(paths[-1]).suites() == {}
    assert chosen(*paths[:5]).swift is not None
    assert "zeno-contract" in chosen("crates/zeno-contract/tests/launch.rs").rust
    assert chosen("Tests/ZenoMacTests/LaunchRequestTests.swift", "dev", "docs/testing.md",
                  "crates/zeno-cli/src/dial.rs").contract_paths == []


def ui_sheet_paths_remind_without_changing_suite_selection():
    paths = ["Sources/ZenoMac/PaneHeader.swift", "Tests/ZenoMacTests/UIContactSheetScenes.swift"]
    assert chosen(*paths, "docs/testing.md").ui_sheet_paths == sorted(paths)
    assert chosen(*paths).swift is not None
    assert chosen("Sources/ZenoRenderer/Renderer.swift", "Tests/ZenoMacTests/PaneHeaderTests.swift",
                  "dev").ui_sheet_paths == []


READ_EVERY_TOOL = {"jobserver-test.py", "changed-suites-test.py"}
EVERY_GATE_TEST = {Path(test).name for test in changed.GATE_TESTS}


def the_gate_runs_the_tests_of_what_changed():
    expect(["dev"], exactly=set(), gate={"dev-suites-test.py", "dev-deps-test.py", "dev-proto-test.py", "dev-data-test.py", "dev-timing-test.py"})
    expect(["tools/launch-time.py"], exactly=set(), gate={"launch-time-test.py", *READ_EVERY_TOOL})
    expect(["tools/linux-run/build-tests"], exactly=set(), gate={"test-build-tests.py", *READ_EVERY_TOOL})
    expect(["tools/ui-map/copy/sidebar.json"], exactly=set(), gate={"ui-map-test.py", *READ_EVERY_TOOL})
    expect(["tools/stress-test.py"], exactly=set(), gate={"stress-test.py", *READ_EVERY_TOOL})
    expect([".github/workflows/gate.yml"], exactly=set(), gate={"prepare-checkout-test.py"})
    expect(["tools/install-bundle"], exactly=set(), gate={
        "install-bundle-test.py", "install-main-test.py", "install-release-test.py", *READ_EVERY_TOOL})
    expect(["release"], exactly=set(), gate={
        "release-test.py", "release-promote-test.py", "release-killed-test.py", "release-resume-test.py"})


def a_tool_no_test_names_runs_all_of_them():
    expect(["tools/new-tool.py"], exactly=set(), gate=EVERY_GATE_TEST)


def every_test_of_the_gate_is_one_it_runs():
    tools = changed.REPO / "tools"
    tests = {str(path.relative_to(changed.REPO))
             for pattern in ("*-test.py", "linux-run/test-*", "qa/*-test.py", "ui-map/*-test.py") for path in tools.glob(pattern)}
    # Run by hand: the first needs docker, and the others start real boxes, which a busy machine can fail.
    tests -= {"tools/linux-run/test-runner.py", "tools/qa/box-test.py", "tools/qa/stand-in-test.py"}
    assert tests == set(changed.GATE_TESTS), tests ^ set(changed.GATE_TESTS)
    for test, reads in changed.GATE_TESTS.items():
        missing = [path for path in reads if not (changed.REPO / path).exists()]
        assert not missing, f"{test} reads what is not there: {missing}"
        # A tool it names and is not said to read would change without this test running.
        source = (changed.REPO / test).read_text()
        named = {str(path.relative_to(changed.REPO)) for path in tools.rglob("*.py")
                 if f'"{path.name}"' in source or f'/{path.name}"' in source}
        unread = {path for path in named - {test} if not changed.under(path, reads)}
        assert not unread, f"{test} names {unread}, which tools/gate-tests.py does not say it reads"


def what_every_crate_is_built_with_runs_everything():
    for path in ("Cargo.lock", "deps/ghostty.pin"):
        expect([path], exactly=EVERY_CRATE, swift=True)
    expect(["rust-toolchain.toml"], exactly=EVERY_CRATE, swift=True, gate={"test-build-tests.py"})


def prose_runs_nothing_and_is_not_refused():
    selection = chosen("docs/origin.md", ".kan/boards/main/cards/x.json", "docs/glossary.md")
    assert selection.suites() == {} and len(selection.no_suite) == 3, selection.suites()
    # Beside a file some suite reads, it changes nothing.
    expect(["docs/origin.md", "crates/zeno-cli/src/dial.rs"], rust={"zeno-cli"})


def a_file_in_no_table_is_refused():
    assert "mystery.txt" in refused("mystery.txt")
    assert "crates/gone/src/lib.rs" in refused("crates/gone/src/lib.rs", "docs/origin.md")


def choosing_nothing_for_a_real_change_is_refused():
    assert "Nothing has changed" in refused()
    selection = changed.Selection(WORKSPACE, {"crates/zeno-cli/src/dial.rs"})
    selection.rust.clear()
    try:
        selection.check()
    except changed.Refused as refusal:
        assert "No suite was chosen" in str(refusal)
    else:
        raise AssertionError("a change that chose no suite was not refused")


def every_tracked_file_has_a_place():
    tracked = changed.output(changed.REPO, "git", "ls-files").splitlines()
    unplaced = changed.Selection(WORKSPACE, set(tracked)).unplaced
    assert unplaced == [], f"add these to the tables in tools/changed-suites.py: {unplaced}"


def git(repo, *arguments):
    subprocess.run(
        ["git", "-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false", *arguments],
        cwd=repo, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def a_change_to_what_is_skipped_has_it_counted():
    ran = "#[test]\nfn it_runs() {}\n" * 10
    skipped = f'{ran}#[test]\n#[ignore = "needs a devenv"]\nfn it_waits() {{}}\n'
    suites = 'SKIPPED_SUITES = [\n    { "suite": "a", "skipped": 1 },\n]\n'

    def differs(change, beside={}):
        with tempfile.TemporaryDirectory(prefix="zeno-changed-skips-") as directory:
            repo = Path(directory)
            git(repo, "init", "-b", "main")
            for name, source in {"ran.rs": ran, "skipped.rs": skipped, "dev": suites, "notes.md": ran, **beside}.items():
                (repo / name).write_text(source)
            git(repo, "add", ".")
            git(repo, "commit", "-m", "base")
            change(repo)
            return changed.skips_may_differ(repo, "HEAD")

    def writes(name, source):
        return lambda repo: (repo / name).write_text(source)

    for skips in (
        "#[ignore]\n", "    #[ignore = \"slow\"]\n", "#[cfg_attr(target_os = \"linux\", ignore)]\n",
        "#[cfg_attr(\n    not(target_os = \"macos\"),\n    ignore = \"slow\"\n)]\n",
        "/// ```ignore\n", "//! ```rust,ignore\n",
    ):
        assert differs(writes("ran.rs", ran + skips)), skips
        assert differs(writes("new.rs", skips)), f"{skips} in a new file"
    assert differs(writes("skipped.rs", ran)), "removed"
    assert differs(lambda repo: (repo / "skipped.rs").unlink()), "removed with its file"
    assert differs(writes("dev", suites.replace("1", "2"))), "the count"

    for skipping in ('#[cfg(target_os = "linux")]\n' + skipped, skipped.replace("#[ignore", "#[cfg(unix)]\n#[ignore")):
        assert differs(writes("skipped.rs", skipping)), f"under a condition: {skipping}"
    split = '#[cfg_attr(\n    not(target_os = "macos"),\n    ignore = "slow"\n)]\n#[test]\nfn it_waits() {}\n'
    assert differs(writes("split.rs", split.replace("macos", "linux")), {"split.rs": split}), "its condition alone"
    feature = split.replace('target_os = "macos"', 'feature = "skip_slow_fixture"')
    assert differs(writes("split.rs", feature.replace("skip_slow_fixture", "skip_other_fixture")),
                   {"split.rs": feature}), "a changed feature inside a multiline attribute"
    any_condition = feature.replace('    not(feature = "skip_slow_fixture"),',
                                    '    any(\n        feature = "skip_slow_fixture",\n    ),')
    assert differs(writes("split.rs", any_condition.replace('        feature = "skip_slow_fixture",\n', '')),
                   {"split.rs": any_condition}), "a removed line inside a multiline attribute"
    assert differs(writes("skipped.rs", '#[allow(\n    dead_code,\n)]\n' + skipped),
                   {"skipped.rs": '#[allow(\n    unused,\n)]\n' + skipped}), "any attribute in the file"
    doc = '#[doc = r#"a bracket ]\nanother line\n"#]\n' + skipped
    assert differs(writes("skipped.rs", doc.replace("another line", "more text")),
                   {"skipped.rs": doc}), "a bracket inside an attribute string"

    assert not differs(lambda repo: None)
    assert not differs(writes("ran.rs", '#[cfg(target_os = "linux")]\n' + ran)), "a condition where none is skipped"
    assert not differs(lambda repo: git(repo, "mv", "skipped.rs", "moved.rs")), "moved whole"
    assert not differs(writes("skipped.rs", skipped + "fn helper() {}\n")), "beside one that stays"
    assert not differs(writes("dev", suites + "build = true\n")), "elsewhere in ./dev"
    assert not differs(writes("notes.md", "#[ignore]\n")), "in prose"
    for says in (
        "// Uses `#[ignore]` to stay there.\n", "//! Its `#[ignore]` keeps it there.\n", "let ignored = ignore(1);\n",
    ):
        assert not differs(writes("ran.rs", ran + says)), says


def what_changed_is_committed_uncommitted_and_new_files():
    with tempfile.TemporaryDirectory(prefix="zeno-changed-suites-") as directory:
        repo = Path(directory)
        git(repo, "init", "-b", "main")
        for name in ("kept", "edited", "moved", "gone"):
            (repo / name).write_text(f"{name}\n" * 20)
        git(repo, "add", ".")
        git(repo, "commit", "-m", "base")
        git(repo, "checkout", "-b", "work")
        (repo / "committed").write_text("new\n")
        git(repo, "mv", "moved", "elsewhere")
        git(repo, "add", ".")
        git(repo, "commit", "-m", "work")
        (repo / "edited").write_text("edited since\n")
        (repo / "gone").unlink()
        (repo / "untracked").write_text("new\n")
        found = changed.changed_files(repo, changed.base_commit(repo, None))
        assert found == {"committed", "moved", "elsewhere", "edited", "gone", "untracked"}, found


CHECKS = [
    a_crate_nothing_is_built_from_runs_alone,
    a_crates_tests_run_that_crate_alone,
    a_test_module_no_other_can_use_runs_alone,
    a_crate_runs_what_is_built_from_it,
    the_daemon_runs_everything_that_starts_one,
    a_file_a_crate_names_runs_that_crate,
    what_the_daemon_is_given_runs_everything_that_starts_one,
    anything_compiled_into_a_crate_runs_the_test_that_reads_them_all,
    the_schemas_run_both_sides_of_them,
    the_corpus_runs_every_driver,
    the_shell_runs_swift_alone,
    linux_paths_cover_the_suites_the_linux_tier_runs,
    contract_paths_remind_without_changing_headless_suite_selection,
    ui_sheet_paths_remind_without_changing_suite_selection,
    the_gate_runs_the_tests_of_what_changed,
    a_tool_no_test_names_runs_all_of_them,
    every_test_of_the_gate_is_one_it_runs,
    what_every_crate_is_built_with_runs_everything,
    prose_runs_nothing_and_is_not_refused,
    a_file_in_no_table_is_refused,
    choosing_nothing_for_a_real_change_is_refused,
    every_tracked_file_has_a_place,
    what_changed_is_committed_uncommitted_and_new_files,
    a_change_to_what_is_skipped_has_it_counted,
]


if __name__ == "__main__":
    for check in CHECKS:
        check()
    print("changed suites: every kind of changed file chooses the suites it can break")
