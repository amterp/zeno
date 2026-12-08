#!/usr/bin/env python3
"""Hold `./dev --changed` to choosing every suite a changed file can break.

Against this checkout's own crates, so that a crate renamed, or a path a test stops naming, fails
here rather than leaving a suite unchosen.
"""

import importlib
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


def expect(files, *, rust=(), exactly=None, swift=False, gate=False):
    selection = chosen(*files)
    said = f"{files}: {selection.suites()}"
    assert set(rust) <= set(selection.rust), said
    assert exactly is None or set(selection.rust) == set(exactly), said
    assert (selection.swift is not None) == swift, said
    assert (selection.gate is not None) == gate, said


def refused(*files):
    try:
        chosen(*files)
    except changed.Refused as refusal:
        return str(refusal)
    raise AssertionError(f"{files} was not refused")


def a_crate_nothing_is_built_from_runs_alone():
    # muster-adapters has the test that reads every crate's source.
    expect(["crates/muster-cli/src/dial.rs"], exactly={"muster-cli", "muster-adapters"})


def a_crates_tests_run_that_crate_alone():
    expect(["crates/muster-daemon/tests/daemon/doorbell.rs"],
           exactly={"muster-daemon", "muster-adapters"})


def a_crate_runs_what_is_built_from_it():
    expect(["crates/muster-core/src/lib.rs"], swift=True,
           rust={"muster-core", "muster-seam", "muster-cli", "muster-daemon", "muster-bridge"})
    expect(["crates/muster-seam/src/lib.rs"], swift=True,
           rust={"muster-seam", "muster-cli", "muster-bridge"})


def the_daemon_runs_everything_that_starts_one():
    expect(["crates/muster-daemon/src/main.rs"],
           rust={"muster-daemon", "muster-seam", "muster-cli", "muster-bridge", "muster-daemon-client"})


def a_file_a_crate_names_runs_that_crate():
    expect(["docs/cli/msg.md"], exactly={"muster-cli"})
    expect(["docs/mip/0004-agent-messaging.md"], exactly={"muster-msg"})
    expect(["extras/harnesses/claude/plugin/hooks/hooks.json"], swift=True,
           rust={"muster-daemon", "muster-cli", "muster-detect", "muster-adapters"})
    expect(["plugins/compaction/init.lua"], swift=True, rust={"muster-daemon", "muster-lua"})
    expect(["crates/muster-daemon/tests/fixtures/canvas/pixel.png"], rust={"muster-cli"})


def what_the_daemon_is_given_runs_everything_that_starts_one():
    for program in ("ghostty", "muster", "muster-open"):
        expect([f"packaging/muster-daemon-data/bin/{program}"],
               rust={"muster-daemon", "muster-daemon-client", "muster-cli", "muster-seam"})


def anything_compiled_into_a_crate_runs_the_test_that_reads_them_all():
    for path in ("crates/muster-lua/src/prelude.lua", "crates/muster-cli/Cargo.toml"):
        expect([path], rust={"muster-adapters"})


def the_schemas_run_both_sides_of_them():
    expect(["proto/muster.proto"], swift=True, rust={"muster-proto", "muster-seam", "muster-cli"})
    expect(["proto/muster_api.proto"], rust={"muster-api", "muster-daemon", "muster-cli"})
    expect(["proto/muster_daemon.proto"], swift=True,
           rust={"muster-daemon-proto", "muster-daemon", "muster-daemon-client"})


def the_corpus_runs_every_driver():
    expect(["corpus/conformance/keymap.json"], swift=True,
           rust={"muster-core", "muster-vt", "muster-msg", "muster-detect", "muster-daemon"})
    expect(["corpus/snapshots/any.txt"], rust={"muster-core", "muster-vt"})
    expect(["corpus/snapshots/helper-list-order.txt"], rust={"muster-core", "muster-vt"}, swift=True)


def the_shell_runs_swift_alone():
    for path in ("Sources/MusterMac/Any.swift", "Tests/MusterMacTests/Any.swift", "Package.swift"):
        expect([path], exactly=set(), swift=True)


def the_gate_runs_its_own_tests():
    expect(["dev"], exactly=set(), gate=True)
    expect(["tools/run-tests.py"], exactly=set(), gate=True)
    expect(["tools/install-main"], rust={"muster-cli"}, gate=True)


def what_every_crate_is_built_with_runs_everything():
    for path in ("Cargo.lock", "rust-toolchain.toml", "deps/ghostty.pin"):
        expect([path], exactly=EVERY_CRATE, swift=True)


def prose_runs_nothing_and_is_not_refused():
    selection = chosen("docs/origin.md", ".kan/boards/main/cards/x.json", "README.md")
    assert selection.suites() == {} and len(selection.no_suite) == 3, selection.suites()
    # Beside a file some suite reads, it changes nothing.
    expect(["docs/origin.md", "crates/muster-cli/src/dial.rs"], rust={"muster-cli"})


def a_file_in_no_table_is_refused():
    assert "mystery.txt" in refused("mystery.txt")
    assert "crates/gone/src/lib.rs" in refused("crates/gone/src/lib.rs", "docs/origin.md")


def choosing_nothing_for_a_real_change_is_refused():
    assert "Nothing has changed" in refused()
    selection = changed.Selection(WORKSPACE, {"crates/muster-cli/src/dial.rs"})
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


def what_changed_is_committed_uncommitted_and_new_files():
    with tempfile.TemporaryDirectory(prefix="muster-changed-suites-") as directory:
        repo = Path(directory)

        def git(*arguments):
            subprocess.run(
                ["git", "-c", "user.name=t", "-c", "user.email=t@example.com",
                 "-c", "commit.gpgsign=false", *arguments],
                cwd=repo, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

        git("init", "-b", "main")
        for name in ("kept", "edited", "moved", "gone"):
            (repo / name).write_text(f"{name}\n" * 20)
        git("add", ".")
        git("commit", "-m", "base")
        git("checkout", "-b", "work")
        (repo / "committed").write_text("new\n")
        git("mv", "moved", "elsewhere")
        git("add", ".")
        git("commit", "-m", "work")
        (repo / "edited").write_text("edited since\n")
        (repo / "gone").unlink()
        (repo / "untracked").write_text("new\n")
        found = changed.changed_files(repo, changed.base_commit(repo, None))
        assert found == {"committed", "moved", "elsewhere", "edited", "gone", "untracked"}, found


CHECKS = [
    a_crate_nothing_is_built_from_runs_alone,
    a_crates_tests_run_that_crate_alone,
    a_crate_runs_what_is_built_from_it,
    the_daemon_runs_everything_that_starts_one,
    a_file_a_crate_names_runs_that_crate,
    what_the_daemon_is_given_runs_everything_that_starts_one,
    anything_compiled_into_a_crate_runs_the_test_that_reads_them_all,
    the_schemas_run_both_sides_of_them,
    the_corpus_runs_every_driver,
    the_shell_runs_swift_alone,
    the_gate_runs_its_own_tests,
    what_every_crate_is_built_with_runs_everything,
    prose_runs_nothing_and_is_not_refused,
    a_file_in_no_table_is_refused,
    choosing_nothing_for_a_real_change_is_refused,
    every_tracked_file_has_a_place,
    what_changed_is_committed_uncommitted_and_new_files,
]


if __name__ == "__main__":
    for check in CHECKS:
        check()
    print("changed suites: every kind of changed file chooses the suites it can break")
