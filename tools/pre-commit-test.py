#!/usr/bin/env python3
"""Make commits in scratch repositories, and hold the pre-commit hook to which of them it refuses."""

import os
import shutil
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
GIT = shutil.which("git")

# Takes a file for unformatted when it says so. `$BROKEN` names the ones that are not working.
FORMATTER = f"""\
#!{sys.executable}
import os, sys, time
name = os.path.basename(sys.argv[0])
if os.environ.get("BROKEN") == name:
    sys.exit(f"error: {{name}} is not installed for the toolchain")
if os.environ.get("STUCK") == name:
    time.sleep(300)
if "--version" in sys.argv:
    sys.exit(0)
text = sys.stdin.read()
if "ugly" in text:
    if name == "swift":
        sys.exit("error: [Indentation]")
    print("Diff in <stdin>:1")
"""


class Checkout:
    """A repository with the hook installed, on a machine with only git, Python and stand-in formatters."""

    def __init__(self, directory, programs):
        self.home = Path(directory).resolve()
        self.root = self.home / "repo"
        self.bin = self.home / "bin"
        self.bin.mkdir()
        # Links, because macOS checks every executable file the first time it runs, which can take seconds.
        for program in programs.iterdir():
            (self.bin / program.name).symlink_to(program)
        self.env = {
            "PATH": str(self.bin), "HOME": str(self.home), "GIT_CONFIG_NOSYSTEM": "1", "GIT_EDITOR": ":",
            "PYTHONDONTWRITEBYTECODE": "1",
            **{f"GIT_{who}_{what}": "somebody@example.invalid"
               for who in ("AUTHOR", "COMMITTER") for what in ("NAME", "EMAIL")},
        }
        self.root.mkdir()
        self.git("init", "-q", "-b", "main", "--template=")
        (self.root / "tools").mkdir()
        self.allow_formatters(600)
        self.write("Cargo.toml", 'edition = "2024"\n')
        self.git("add", ".")
        self.git("commit", "-qm", "base")
        assert self.install() == ""

    def allow_formatters(self, seconds):
        source = (REPO / "tools/pre-commit").read_text()
        assert "\nFORMATTER_SECONDS = 10\n" in source
        self.write("tools/pre-commit", source.replace("FORMATTER_SECONDS = 10", f"FORMATTER_SECONDS = {seconds}"))

    def run(self, *command, cwd=None, **env):
        return subprocess.run(
            command, cwd=cwd or self.root, env={**self.env, **env}, text=True,
            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)

    def git(self, *arguments, cwd=None):
        ran = self.run("git", *arguments, cwd=cwd)
        assert ran.returncode == 0, (arguments, ran.stdout)
        return ran.stdout

    def install(self):
        ran = self.run("python3", "tools/pre-commit", "install")
        assert ran.returncode == 0, ran.stdout
        return ran.stdout

    def write(self, path, text):
        file = self.root / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(text)

    def stage(self, path, text):
        self.write(path, text)
        self.git("add", path)

    def head(self, cwd=None):
        return self.git("rev-parse", "HEAD", cwd=cwd)

    @property
    def hook(self):
        return self.root / ".git/hooks/pre-commit"

    def attempt(self, *arguments, cwd=None, command=("git", "commit", "-qm", "x"), **env):
        """Whether the commit was made, and what was said."""
        before = self.head(cwd)
        ran = self.run(*command, *arguments, cwd=cwd, **env)
        made = self.head(cwd) != before
        assert made == (ran.returncode == 0), ran.stdout
        return made, ran.stdout

    def commit(self, *arguments, **options):
        made, said = self.attempt(*arguments, **options)
        assert made, said
        return said

    def refused(self, *arguments, **options):
        made, said = self.attempt(*arguments, **options)
        assert not made and "Not committed" in said and "./dev -f" in said, said
        return said


def unformatted_files_are_refused(checkout):
    checkout.stage("src/a.rs", "pretty")
    checkout.stage("Sources/a.swift", "pretty")
    assert checkout.commit() == ""
    checkout.stage("src/a.rs", "ugly")
    said = checkout.refused()
    assert "Diff in src/a.rs:1" in said and "\n  src/a.rs\n" in said and "a.swift" not in said, said
    # Nothing was touched.
    assert (checkout.root / "src/a.rs").read_text() == "ugly"
    assert checkout.git("status", "--porcelain") == "M  src/a.rs\n"
    for path in ("Sources/a.swift", "Package.swift", "Tests/with space and ü.swift"):
        checkout.stage(path, "ugly")
    said = checkout.refused()
    assert "  Tests/with space and ü.swift\n" in said and "  Package.swift\n" in said, said
    checkout.commit("--no-verify")


def only_staged_files_that_dev_formats_are_judged(checkout):
    checkout.write("src/unstaged.rs", "ugly")
    checkout.stage("tools/probe.swift", "ugly")
    checkout.stage("notes.md", "ugly")
    (checkout.root / "src/link.rs").symlink_to("ugly")
    checkout.git("add", "src/link.rs")
    assert checkout.commit() == ""
    # A deleted file is nothing to format, and one renamed still is.
    checkout.stage("src/a.rs", "ugly")
    checkout.commit("--no-verify")
    checkout.git("mv", "src/a.rs", "src/[b].rs")
    assert "  src/[b].rs\n" in checkout.refused()
    checkout.git("rm", "-qf", "src/[b].rs")
    checkout.commit()


def part_of_a_file_is_judged_by_that_part(checkout):
    checkout.stage("src/a.rs", "pretty")
    checkout.write("src/a.rs", "ugly")
    assert checkout.commit() == ""
    checkout.refused("-a")
    checkout.git("add", "src/a.rs")
    checkout.write("src/a.rs", "pretty again")
    checkout.refused()
    # Git commits a named file through an index of its own.
    checkout.commit("src/a.rs")
    checkout.write("src/a.rs", "ugly")
    checkout.refused("src/a.rs")


def every_worktree_runs_its_own(checkout):
    first = checkout.head().strip()
    checkout.git("worktree", "add", "-q", "-b", "other", "../other")
    other = checkout.home / "other"
    (other / "deep/er").mkdir(parents=True)
    (other / "deep/er/a.rs").write_text("ugly")
    checkout.git("add", ".", cwd=other)
    checkout.refused(cwd=other)
    checkout.refused(cwd=other / "deep/er")
    checkout.refused(cwd=other, command=("git", "-C", "deep", "commit", "-qm", "x"))
    elsewhere = ("git", "-C", str(other), "commit", "-qm", "x")
    ran = checkout.run(*elsewhere, cwd="/")
    assert ran.returncode == 1 and "  deep/er/a.rs\n" in ran.stdout, ran.stdout
    # The main checkout has its own script, and the other one's changes nothing here.
    (other / "tools/pre-commit").unlink()
    checkout.stage("src/a.rs", "ugly")
    checkout.refused()
    # A worktree on a commit from before the script has nothing to run.
    assert checkout.commit(cwd=other) == ""
    assert first != checkout.head(other).strip()


def conflict(checkout):
    """Leaves main and side with a conflict between them."""
    checkout.stage("src/a.rs", "base")
    checkout.commit()
    checkout.git("switch", "-qc", "side")
    checkout.stage("src/a.rs", "side")
    checkout.commit()
    checkout.git("switch", "-q", "main")
    checkout.stage("src/a.rs", "main")
    checkout.commit()


def a_conflict_resolved_by_hand_is_judged(checkout):
    conflict(checkout)
    for starting, ending in (
        (("merge", "side"), ("merge", "--abort")),
        (("cherry-pick", "side"), ("cherry-pick", "--abort")),
        (("rebase", "side"), ("rebase", "--abort")),
    ):
        stopped = checkout.run("git", *starting)
        assert stopped.returncode != 0 and "CONFLICT" in stopped.stdout, stopped.stdout
        checkout.stage("src/a.rs", "ugly")
        checkout.refused()
        if starting[0] != "rebase":
            checkout.refused(command=("git", starting[0], "--continue"))
        # It leaves the operation where it was.
        checkout.git(*ending)
    checkout.run("git", "merge", "side")
    checkout.stage("src/a.rs", "pretty")
    checkout.commit()


def git_replaying_a_commit_is_not_stopped(checkout):
    checkout.git("switch", "-qc", "side")
    checkout.stage("src/ugly.rs", "ugly")
    checkout.commit("--no-verify")
    checkout.git("switch", "-q", "main")
    checkout.stage("other", "")
    checkout.commit()
    checkout.git("cherry-pick", "side")
    checkout.git("reset", "-q", "--hard", "HEAD~1")
    checkout.git("switch", "-q", "side")
    checkout.git("rebase", "-q", "main")


def a_rebase_continues_unchecked(checkout):
    # Git skips the hook there, which docs/testing.md says.
    conflict(checkout)
    checkout.run("git", "rebase", "side")
    checkout.stage("src/a.rs", "ugly")
    checkout.git("rebase", "--continue")
    assert checkout.git("show", "HEAD:src/a.rs") == "ugly"


def somebody_elses_hook_is_left_alone(checkout):
    theirs = "#!/bin/sh\nexit 0\n"
    checkout.hook.write_text(theirs)
    said = checkout.install()
    assert "one of your own" in said and f"{checkout.hook}:\n  python3 tools/pre-commit || exit 1\n" in said, said
    assert checkout.hook.read_text() == theirs
    # Until it runs this one too.
    checkout.hook.write_text(theirs.replace("exit 0", "python3 tools/pre-commit || exit 1"))
    checkout.hook.chmod(0o755)
    assert checkout.install() == ""
    checkout.stage("src/a.rs", "ugly")
    checkout.refused()

    # Nor is anything written through a link, even to a copy of this hook.
    checkout.hook.unlink()
    target = checkout.home / "target"
    for points_at in ("missing", target):
        target.write_text("theirs")
        checkout.hook.symlink_to(points_at)
        assert "one of your own" in checkout.install()
        assert os.readlink(checkout.hook) == str(points_at) and target.read_text() == "theirs"
        checkout.hook.unlink()


def hooks_kept_elsewhere_are_left_alone(checkout):
    checkout.hook.unlink()
    everybodys = checkout.home / "hooks"
    everybodys.mkdir()
    for scope in ("--global", "--local"):
        checkout.git("config", scope, "core.hooksPath", str(everybodys))
        configured = checkout.git("config", "--list", "--show-origin")
        said = checkout.install()
        assert "core.hooksPath" in said and f"{everybodys}/pre-commit:" in said, said
        assert not list(everybodys.iterdir()) and not checkout.hook.exists()
        assert checkout.git("config", "--list", "--show-origin") == configured
        checkout.git("config", scope, "--unset", "core.hooksPath")
    checkout.git("config", "--global", "core.hooksPath", str(everybodys))
    (everybodys / "pre-commit").write_text("#!/bin/sh\npython3 tools/pre-commit || exit 1\n")
    assert checkout.install() == ""


def its_own_hook_is_kept_current(checkout):
    installed = checkout.hook.read_text()
    configured = checkout.git("config", "--list", "--show-origin")
    made = checkout.hook.stat().st_ino
    assert checkout.install() == "" and checkout.hook.stat().st_ino == made
    checkout.hook.write_text(installed + "# from an older ./dev\n")
    assert checkout.install() == "" and checkout.hook.read_text() == installed
    checkout.hook.chmod(0o644)
    assert checkout.install() == "" and os.access(checkout.hook, os.X_OK)
    assert checkout.git("config", "--list", "--show-origin") == configured
    assert sorted(path.name for path in checkout.hook.parent.iterdir() if not path.name.endswith(".sample")) == [
        "pre-commit"]
    # From a worktree too, and where git made no hooks directory.
    checkout.git("worktree", "add", "-q", "../other")
    shutil.rmtree(checkout.hook.parent)
    ran = checkout.run("python3", "tools/pre-commit", "install", cwd=checkout.home / "other")
    assert ran.stdout == "" and checkout.hook.read_text() == installed, ran.stdout


def a_directory_that_is_no_checkout_is_fine(checkout):
    copy = checkout.home / "copy/tools"
    copy.mkdir(parents=True)
    shutil.copy2(checkout.root / "tools/pre-commit", copy)
    ran = checkout.run("python3", str(copy / "pre-commit"), "install")
    assert ran.returncode == 0 and ran.stdout == "", ran.stdout


def a_formatter_that_does_not_run_stops_nothing(checkout):
    checkout.stage("src/a.rs", "ugly")
    checkout.stage("Sources/a.swift", "pretty")
    said = checkout.commit(BROKEN="rustfmt")
    assert "rustfmt did not run (error: rustfmt is not installed for the toolchain)" in said, said
    # The other is still checked.
    checkout.stage("src/a.rs", "ugly again")
    checkout.stage("Sources/a.swift", "ugly")
    said = checkout.refused(BROKEN="rustfmt")
    assert "  Sources/a.swift\n" in said and "  src/a.rs\n" not in said, said
    (checkout.bin / "swift").unlink()
    (checkout.bin / "rustfmt").unlink()
    said = checkout.commit()
    assert "rustfmt did not run (No such file or directory)" in said and "swift format did not run" in said, said


def a_formatter_that_takes_too_long_stops_nothing(checkout):
    checkout.allow_formatters(1)
    checkout.stage("src/a.rs", "ugly")
    said = checkout.commit(STUCK="rustfmt")
    assert "rustfmt did not run (it took over 1 s)" in said, said


def a_hook_that_breaks_stops_nothing(checkout):
    (checkout.root / "Cargo.toml").unlink()
    checkout.stage("src/a.rs", "ugly")
    said = checkout.commit()
    assert "it broke, so formatting was not checked" in said, said
    (checkout.bin / "python3").unlink()
    checkout.stage("src/a.rs", "ugly again")
    said = checkout.commit()
    assert "no python3" in said, said


def the_first_commit_of_a_repository(checkout):
    checkout.git("switch", "-q", "--orphan", "new")
    checkout.allow_formatters(600)
    checkout.write("Cargo.toml", 'edition = "2024"\n')
    checkout.stage("src/a.rs", "ugly")
    ran = checkout.run("git", "commit", "-qm", "x")
    assert ran.returncode == 1 and "  src/a.rs\n" in ran.stdout, ran.stdout


def the_real_formatters_agree(checkout):
    """With the repository's own configuration, on a badly formatted file and on a good one."""
    shutil.copy2(REPO / "rustfmt.toml", checkout.root)
    shutil.copy2(REPO / "rust-toolchain.toml", checkout.root)
    shutil.copy2(REPO / "Cargo.toml", checkout.root)
    home = Path.home()
    real = {
        "PATH": os.environ["PATH"],
        "RUSTUP_HOME": os.environ.get("RUSTUP_HOME", str(home / ".rustup")),
        "CARGO_HOME": os.environ.get("CARGO_HOME", str(home / ".cargo")),
    }
    # A module in another file, which is not there to be read.
    checkout.stage("src/a.rs", "mod elsewhere;\n\nfn main() {\n    let pair = (1, 2);\n}\n")
    checkout.stage("Sources/a.swift", "struct A {\n  let b = 1\n}\n")
    assert checkout.commit(**real) == ""
    checkout.stage("src/a.rs", "fn main() {\n  let pair = (1,2);\n}\n")
    checkout.stage("Sources/a.swift", "struct A {\n      let b = 1\n}\n")
    said = checkout.refused(**real)
    assert "Diff in src/a.rs:1" in said and "Sources/a.swift:2" in said, said
    assert "  src/a.rs\n" in said and "  Sources/a.swift\n" in said, said


CHECKS = [
    unformatted_files_are_refused,
    only_staged_files_that_dev_formats_are_judged,
    part_of_a_file_is_judged_by_that_part,
    every_worktree_runs_its_own,
    a_conflict_resolved_by_hand_is_judged,
    git_replaying_a_commit_is_not_stopped,
    a_rebase_continues_unchecked,
    somebody_elses_hook_is_left_alone,
    hooks_kept_elsewhere_are_left_alone,
    its_own_hook_is_kept_current,
    a_directory_that_is_no_checkout_is_fine,
    a_formatter_that_does_not_run_stops_nothing,
    a_formatter_that_takes_too_long_stops_nothing,
    a_hook_that_breaks_stops_nothing,
    the_first_commit_of_a_repository,
    the_real_formatters_agree,
]


def make_programs(directory):
    for name, text in (
        # Apple's git finds out what it is from the name it is run under, so not a link to it.
        ("git", f'#!/bin/sh\nexec "{GIT}" "$@"\n'),
        ("python3", f'#!/bin/sh\nexec "{sys.executable}" "$@"\n'),
        ("rustfmt", FORMATTER),
        ("swift", FORMATTER),
    ):
        (directory / name).write_text(text)
        (directory / name).chmod(0o755)


def main():
    def run(check):
        with tempfile.TemporaryDirectory(prefix="muster-pre-commit-") as directory:
            check(Checkout(directory, Path(programs)))

    failed = []
    with tempfile.TemporaryDirectory(prefix="muster-pre-commit-programs-") as programs, ThreadPoolExecutor() as pool:
        make_programs(Path(programs))
        for check, ran in [(check, pool.submit(run, check)) for check in CHECKS]:
            try:
                ran.result()
            except Exception as error:
                failed.append(check.__name__)
                print(f"{check.__name__}: {type(error).__name__}: {error}")
    if failed:
        sys.exit(f"pre-commit: failed: {', '.join(failed)}")
    print("pre-commit: unformatted commits are refused, and nothing else is")


if __name__ == "__main__":
    main()
