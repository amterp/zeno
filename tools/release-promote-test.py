#!/usr/bin/env python3
"""Promote a nightly to stable with ./release promote, stop it around each step, and run it again.

It runs in release-test.py's scratch checkouts.
"""

from __future__ import annotations

import hashlib
import re
import signal
import subprocess
import tempfile
from functools import partial
from pathlib import Path

release_test = __import__("release-test")
CASK, GUIDE, TAP_CASK, OLD, NEW, ZIP = (
    getattr(release_test, name) for name in ("CASK", "GUIDE", "TAP_CASK", "OLD", "NEW", "ZIP"))
Checkout, completed = release_test.Checkout, release_test.completed
refused, scratch = release_test.refused, release_test.scratch
NEWEST = "1.6.0"


def promoted(ran: subprocess.CompletedProcess[str], version: str = NEW) -> None:
    assert ran.returncode == 0 and f"Zeno {version} is the stable release" in ran.stdout, ran.stdout


def is_stable(checkout: Checkout) -> None:
    state = checkout.github()
    assert not state["isPrerelease"] and not state["isDraft"], state
    assert (checkout.fakes / "latest").read_text() == f"v{NEW}"
    assert checkout.origin("refs/heads/stable") == checkout.git("rev-parse", f"v{NEW}^0")
    sha = hashlib.sha256((checkout.fakes / "github" / f"v{NEW}" / ZIP).read_bytes()).hexdigest()
    cask = checkout.git("-C", str(checkout.tap), "show", f"main:{TAP_CASK}")
    assert f'version "{NEW}"' in cask and f'sha256 "{sha}"' in cask and "# Still" not in cask, cask
    assert "Casks/muster.rb" in checkout.git("-C", str(checkout.tap), "ls-tree", "-r", "--name-only", "main")


def is_still_a_nightly(checkout: Checkout) -> None:
    checkout.is_released()
    assert not checkout.called("gh release edit") and not checkout.called("git push")


@scratch
def a_nightly_is_promoted_as_it_was_published(checkout):
    completed(checkout.release())
    main = checkout.origin("refs/heads/main")
    checkout.write("src", "work under way\n")
    promoted(checkout.release("promote", NEW))
    is_stable(checkout)
    assert checkout.at(f"upgrade-test {OLD} {NEW}") < checkout.at("gh release edit") < checkout.at("git push -q origin")
    assert not checkout.called("dev") and not checkout.called("gh release upload")
    assert checkout.origin("refs/heads/main") == main, "main was pushed"
    body = checkout.github()["body"]
    assert body.startswith("# What changed\n\n`$HOME` and {braces} stay.\n"), body
    assert "brew install --cask amterp/tap/zeno" in body and "nightly" not in body
    assert body.endswith(f"**Full Changelog**: https://github.com/amterp/zeno/compare/v{OLD}...v{NEW}"), body


@scratch
def the_notes_cover_every_release_since_the_last_stable(checkout):
    completed(checkout.release())
    checkout.write("packaging/release-notes/1.5.1.md", "Given up before its tag.\n")
    checkout.write(f"packaging/release-notes/{NEWEST}.md", "The newest notes.\n")
    checkout.git("add", "packaging/release-notes/1.5.1.md")
    checkout.git("commit", "-q", "-m", "notes")
    ran = checkout.release()
    assert ran.returncode == 0 and f"Zeno {NEWEST} is out" in ran.stdout, ran.stdout
    promoted(checkout.release("promote", NEWEST), NEWEST)
    assert checkout.called(f"upgrade-test {OLD} {NEWEST}") == 1
    body = (checkout.fakes / "github" / f"v{NEWEST}" / "state").read_text()
    assert re.search(rf"# Zeno {NEWEST}.*The newest notes.*# Zeno {NEW}.*What changed", body), body
    assert "Given up" not in body and f"# Zeno {OLD}" not in body
    refused(checkout.release("promote", NEW), f"{NEW} is older than {NEWEST}", "Impact:")


@scratch
def the_guide_is_linked_for_a_change_in_a_nightly_nobody_on_stable_had(checkout):
    checkout.write(GUIDE, f"# Migrating\n\n## {NEW}\n\nSay the other word.\n")
    completed(checkout.release())
    checkout.write(f"packaging/release-notes/{NEWEST}.md", "The newest notes.\n")
    ran = checkout.release()
    assert ran.returncode == 0, ran.stdout
    body = checkout.fakes / "github" / f"v{NEWEST}" / "state"
    assert "zeno docs migrate" not in body.read_text(), "the newer nightly breaks nothing itself"
    promoted(checkout.release("promote", NEWEST), NEWEST)
    assert f"blob/v{NEWEST}/{GUIDE}" in body.read_text()


@scratch
def a_nightly_from_before_the_guide_is_promoted(checkout):
    completed(checkout.release())
    without = checkout.root / "without"
    checkout.git("worktree", "add", "-q", "--detach", str(without), f"v{NEW}")
    checkout.git("-C", str(without), "rm", "-q", GUIDE)
    checkout.git("-C", str(without), "commit", "-q", "-m", "no guide")
    checkout.git("tag", "-f", f"v{NEW}", checkout.git("-C", str(without), "rev-parse", "HEAD"))
    checkout.git("push", "-q", "-f", "origin", f"v{NEW}")
    promoted(checkout.release("promote", NEW))


@scratch
def what_cannot_be_promoted_changes_nothing(checkout):
    refused(checkout.release("promote", NEW), "not a published release", "Impact:")
    checkout.release(BROKEN="gh release edit")
    refused(checkout.release("promote", NEW), "not a published release")
    completed(checkout.release())
    for arguments, environment, said in (
        (("promote",), {}, "takes a version"), (("promote", "newest"), {}, "Say which version"),
        (("promote", NEW, "--prepare"), {}, "no --prepare"), (("minor", NEW), {}, "takes no version"),
        (("promote", NEW), {"BROKEN": "upgrade-test"}, f"upgrade from {OLD} to {NEW} failed its test"),
        (("promote", NEW), {"LATEST": "v9.9.9"}, "is older than 9.9.9"),
        (("promote", NEW), {"BROKEN": "curl"}, "GitHub does not say"),
        (("promote", NEW), {"VISIBILITY": "PRIVATE"}, "is not public"),
    ):
        refused(checkout.release(*arguments, **environment), said)
        is_still_a_nightly(checkout)


@scratch
def a_promotion_is_finished_after_a_step_that_failed(checkout):
    completed(checkout.release())
    refused(checkout.release("promote", NEW, BROKEN="gh release edit"), f"{OLD} is still the stable release")
    refused(checkout.release("promote", NEW, BROKEN="gh repo clone"), "Could not clone", "Run this again")
    # Somebody pushes to the tap while its cask is being written.
    (checkout.fakes / "meanwhile").write_text(
        f"d=$(mktemp -d) && git clone -q '{checkout.tap}' $d/t && cd $d/t && echo theirs > Casks/other.rb && "
        "git add -A && git commit -q -m other && git push -q origin HEAD:main\n")
    refused(checkout.release("promote", NEW, MEANWHILE="git -C"), "refused the cask", "Impact:")
    assert (checkout.fakes / "ran").exists()
    promoted(checkout.release("promote", NEW))
    is_stable(checkout)
    assert not checkout.called("upgrade-test") and not checkout.called("gh release edit")


@scratch
def a_stable_branch_somebody_pushed_to_is_not_overwritten(checkout):
    completed(checkout.release())
    theirs = checkout.git("commit-tree", "-m", "theirs", "-p", f"v{OLD}", f"v{OLD}^{{tree}}")
    checkout.git("push", "-q", "origin", f"{theirs}:refs/heads/stable")
    refused(checkout.release("promote", NEW), "which v1.5.0 does not hold", "Impact:")
    assert checkout.origin("refs/heads/stable") == theirs and checkout.tap_has_no_cask()
    checkout.git("push", "-q", "-f", "origin", f"v{OLD}^0:refs/heads/stable")
    promoted(checkout.release("promote", NEW))
    is_stable(checkout)


CHANGING = re.compile(r"upgrade-test|gh release (edit|download)|gh repo clone|git (push|-C \S+ (commit|push))|brew")


def killed_and_run_again(number: int, when: str) -> None:
    with tempfile.TemporaryDirectory(prefix="zeno-release-test-") as root:
        checkout = Checkout(Path(root))
        completed(checkout.release())
        stopped = checkout.release("promote", NEW, STOP=f"{number} {when}")
        assert stopped.returncode == -signal.SIGKILL, stopped.stdout
        stopped_at = checkout.calls[-1]
        try:
            promoted(checkout.release("promote", NEW))
            is_stable(checkout)
        except AssertionError as error:
            raise AssertionError(f"killed {when} call {number}, {stopped_at}") from error


def kills() -> list[tuple[int, str]]:
    with tempfile.TemporaryDirectory(prefix="zeno-release-test-") as root:
        checkout = Checkout(Path(root))
        completed(checkout.release())
        promoted(checkout.release("promote", NEW))
        numbers = [number for number, call in enumerate(checkout.calls, 1) if CHANGING.match(call)]
        assert len(numbers) >= 7, checkout.calls
    return [(number, when) for number in numbers for when in ("before", "after")]


CHECKS = [
    a_nightly_is_promoted_as_it_was_published,
    the_notes_cover_every_release_since_the_last_stable,
    the_guide_is_linked_for_a_change_in_a_nightly_nobody_on_stable_had,
    a_nightly_from_before_the_guide_is_promoted,
    what_cannot_be_promoted_changes_nothing,
    a_promotion_is_finished_after_a_step_that_failed,
    a_stable_branch_somebody_pushed_to_is_not_overwritten,
]


if __name__ == "__main__":
    release_test.main([*CHECKS, *(partial(killed_and_run_again, *kill) for kill in kills())])
    print("release: a nightly is promoted whole, and an interrupted promotion is finished by the next run")
