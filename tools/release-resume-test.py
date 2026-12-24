#!/usr/bin/env python3
"""Stop ./release short of the end in the ways a kill does not, and check what the next run makes of it.

release-killed-test.py kills it around each step. Both run in release-test.py's scratch checkouts.
"""

from __future__ import annotations

import os
import shutil
import tempfile
from functools import partial
from pathlib import Path

release_test = __import__("release-test")
CASK, NEW = release_test.CASK, release_test.NEW
Checkout, completed = release_test.Checkout, release_test.completed
refused, scratch = release_test.refused, release_test.scratch


@scratch
def a_release_out_before_its_cask_commit_is_pushed_is_finished(checkout):
    completed(checkout.release())
    checkout.git("push", "-q", "-f", "origin", "HEAD~1:main")
    completed(checkout.release())
    checkout.is_released()
    assert not checkout.called("dev") and not checkout.called("docker") and not checkout.called("git tag v")


@scratch
def a_release_out_before_its_tap_is_pushed_is_finished(checkout):
    refused(checkout.release(BROKEN="gh repo clone"), "Could not clone", "Run this again")
    completed(checkout.release())
    checkout.is_released()
    assert not checkout.called("dev") and not checkout.called("git push -q origin")
    refused(checkout.release(), "No release notes for 1.6.0")


@scratch
def a_tap_somebody_else_pushed_to_is_added_to(checkout):
    (checkout.fakes / "meanwhile").write_text(
        f"d=$(mktemp -d) && git clone -q '{checkout.tap}' $d/t && cd $d/t && echo theirs > Casks/other.rb && "
        "git add -A && git commit -q -m other && git push -q origin HEAD:main\n")
    refused(checkout.release(MEANWHILE="git -C"), "refused the cask", "Impact:")
    assert (checkout.fakes / "ran").exists()
    completed(checkout.release())
    checkout.is_released()


@scratch
def a_last_version_never_released_here_is_not_given_to_the_tap(checkout):
    (checkout.work / f"packaging/release-notes/{NEW}.md").unlink()
    refused(checkout.release(), f"No release notes for {NEW}")
    assert not checkout.called("gh repo clone")


def a_release_cut_while_gh_makes_it_is_completed(cut: str, lose_build: bool) -> None:
    with tempfile.TemporaryDirectory(prefix="zeno-release-test-") as root:
        checkout = Checkout(Path(root))
        checkout.release(**({"CUT": cut} if cut == "draft" else {"BROKEN": "gh release edit"}))
        assert checkout.github()["isDraft"]
        if lose_build:
            shutil.rmtree(checkout.work / ".build")
        completed(checkout.release())
        checkout.is_released()
        assert checkout.called("dev --bundle --notarize") == checkout.called("dev --linux") == lose_build
        assert "generated" in checkout.github()["body"] and not checkout.called("gh release create")


@scratch
def a_release_out_without_its_zip_is_completed(checkout):
    completed(checkout.release())
    checkout.git("reset", "-q", "--hard", f"v{NEW}")
    shutil.rmtree(checkout.work / ".build")
    checkout.git("push", "-q", "-f", "origin", "main")
    checkout.change_github(assets=[], body="somebody rewrote this")
    completed(checkout.release())
    checkout.is_released()


@scratch
def a_tag_of_other_code_is_refused_and_left_alone(checkout):
    refused(checkout.release(BROKEN="gh release create"), "GitHub did not take", "Impact:")
    tag = checkout.origin(f"refs/tags/v{NEW}")
    checkout.write(".kan/board", "two\n")
    checkout.commit("the board alone")
    checkout.write("src", "newer code\n")
    checkout.commit("code")
    refused(checkout.release(), f"v{NEW} is tagged, and main's code has changed", "src", "To finish", "To give it up")
    assert checkout.origin(f"refs/tags/v{NEW}") == tag and checkout.github() is None
    checkout.git("revert", "--no-edit", "HEAD")
    completed(checkout.release())
    assert checkout.origin(f"refs/tags/v{NEW}") == tag and not checkout.called("dev")


@scratch
def a_release_given_up_after_its_tag_makes_way_for_the_next(checkout):
    checkout.release(BROKEN="gh release create")
    cask = (checkout.work / CASK).read_text()
    checkout.write(CASK, "".join(line for line in cask.splitlines(True) if "# Still" not in line))
    checkout.commit("give it up")
    refused(checkout.release(), "No release notes for 1.6.0")


@scratch
def a_fix_after_a_red_gate_is_committed_before_the_next_one(checkout):
    refused(checkout.release(BROKEN="dev --linux"), "The Linux suites are red")
    assert not checkout.called("git commit")
    checkout.write("src", "fixed\n")
    refused(checkout.release(), "besides the bump", "src")
    assert not checkout.called("dev")
    checkout.commit("fix, with the bump swept in")
    completed(checkout.release())
    assert checkout.called("dev --linux") == 1
    checkout.is_released()


@scratch
def code_committed_after_the_gate_takes_it_again(checkout):
    refused(checkout.release(BROKEN="dev --bundle --notarize"), "was not built and notarized", "Impact:")
    checkout.write(".kan/board", "two\n")
    checkout.commit("the board alone")
    refused(checkout.release(BROKEN="spctl"), "not accepted by Gatekeeper", "Nothing was published")
    assert not checkout.called("dev --linux")
    checkout.write("src", "fixed\n")
    checkout.commit("fix the build")
    refused(checkout.release(BROKEN="dev --contract"), "The contract tier is red")
    refused(checkout.release(BROKEN="spctl"), "not accepted by Gatekeeper")
    assert checkout.called("dev --linux") == 1
    checkout.nothing_is_published()
    completed(checkout.release())
    assert not checkout.called("dev --linux") and checkout.called("dev --bundle --notarize") == 1
    checkout.is_released()


@scratch
def a_main_somebody_else_pushed_to_keeps_the_build(checkout):
    refused(checkout.release(BROKEN="spctl"))
    other = checkout.root / "other"
    checkout.git("clone", "-q", str(checkout.root / "origin.git"), str(other))
    (other / ".kan/board").write_text("theirs\n")
    checkout.git("-C", str(other), "commit", "-q", "-am", "board")
    checkout.release(STOP="git push -q --atomic before")
    checkout.git("-C", str(other), "push", "-q")
    checkout.git("pull", "-q", "--rebase", "origin", "main")
    completed(checkout.release())
    checkout.is_released()
    assert not checkout.called("dev")


@scratch
def a_zip_github_holds_wrongly_stays_a_draft_and_is_replaced(checkout):
    refused(checkout.release(CORRUPT="1"), "which the release body does not name", "still a draft")
    assert checkout.github()["isDraft"]
    completed(checkout.release())
    checkout.is_released()
    assert not checkout.called("dev")


@scratch
def a_published_zip_that_is_not_the_one_named_is_replaced(checkout):
    checkout.release(STOP="git push -q origin before")
    checkout.git("reset", "-q", "--hard", f"v{NEW}")
    asset = checkout.github()["assets"][0]
    checkout.change_github(assets=[{**asset, "digest": "sha256:" + "0" * 64}])
    completed(checkout.release())
    checkout.is_released()
    assert checkout.called("gh release upload") == 1


@scratch
def a_zip_github_gives_no_right_checksum_for_stays_a_draft(checkout):
    for digest, said in (("null", "gives no checksum"), (f'"sha256:{"0" * 64}"', "0" * 64)):
        refused(checkout.release(DIGEST=digest), said, "would refuse the app", "still a draft")
        assert checkout.github()["isDraft"]
    checkout.release(STOP="git add packaging before")
    checkout.git("reset", "-q", "--hard", f"v{NEW}")
    checkout.change_github(assets=[{**checkout.github()["assets"][0], "digest": None}])
    completed(checkout.release())
    checkout.is_released()
    assert checkout.called("gh release upload") == 1


@scratch
def a_release_another_run_finished_meanwhile_is_left_alone(checkout):
    refused(checkout.release(BROKEN="gh release edit"), "did not publish")
    state = checkout.fakes / "github" / f"v{NEW}" / "state"
    (checkout.fakes / "meanwhile").write_text(f"sed 's/\"isDraft\": true/\"isDraft\": false/' '{state}' > '{state}.new' && mv '{state}.new' '{state}'\n")
    completed(checkout.release(MEANWHILE="ditto -x -k"))
    assert (checkout.fakes / "ran").exists()
    assert not checkout.called("gh release edit") and not checkout.called("gh release upload")
    checkout.is_released()


@scratch
def a_commit_named_like_the_release_does_not_stand_in_for_the_gate(checkout):
    refused(checkout.release(BROKEN="dev"), "The gate is red")
    checkout.write("src", "a fix nothing has checked\n")
    checkout.commit(f"chore: {NEW}")
    completed(checkout.release())
    assert [checkout.called(call) for call in ("dev --linux", "dev --contract")] == [1, 1]
    checkout.is_released()


@scratch
def the_cask_is_replaced_whole_and_a_damaged_one_is_not_built_on(checkout):
    # A link to the file as it was: writing into the file would show through it.
    os.link(checkout.work / CASK, checkout.root / "before")
    before = (checkout.root / "before").read_text()
    checkout.release(STOP=f"git add {CASK} before")
    assert (checkout.root / "before").read_text() == before, "the cask was written in place"
    whole = (checkout.work / CASK).read_text()
    for damaged in ("", whole[: whole.index("sha256") + 20], whole + f'  sha256 "{"1" * 64}"\n'):
        checkout.write(CASK, damaged)
        refused(checkout.release(), "not exactly one checksum", "git checkout")
    checkout.git("checkout", "--", CASK)
    completed(checkout.release())
    checkout.is_released()


CHECKS = [
    a_release_out_before_its_cask_commit_is_pushed_is_finished,
    a_release_out_before_its_tap_is_pushed_is_finished,
    a_tap_somebody_else_pushed_to_is_added_to,
    a_last_version_never_released_here_is_not_given_to_the_tap,
    *(partial(a_release_cut_while_gh_makes_it_is_completed, cut, lost) for cut in ("draft", "uploaded") for lost in (False, True)),
    a_release_out_without_its_zip_is_completed,
    a_tag_of_other_code_is_refused_and_left_alone,
    a_release_given_up_after_its_tag_makes_way_for_the_next,
    a_fix_after_a_red_gate_is_committed_before_the_next_one,
    code_committed_after_the_gate_takes_it_again,
    a_main_somebody_else_pushed_to_keeps_the_build,
    a_zip_github_holds_wrongly_stays_a_draft_and_is_replaced,
    a_published_zip_that_is_not_the_one_named_is_replaced,
    a_zip_github_gives_no_right_checksum_for_stays_a_draft,
    a_release_another_run_finished_meanwhile_is_left_alone,
    a_commit_named_like_the_release_does_not_stand_in_for_the_gate,
    the_cask_is_replaced_whole_and_a_damaged_one_is_not_built_on,
]


if __name__ == "__main__":
    release_test.main(CHECKS)
    print("release: stopped short, it is finished, refused or given up, and its tag never moves")
