#!/usr/bin/env python3
"""Kill ./release around each of its steps, and check that the next run finishes the same release.

It runs in release-test.py's scratch checkouts.
"""

from __future__ import annotations

import re
import signal
import tempfile
from functools import partial
from pathlib import Path

release_test = __import__("release-test")
Checkout, completed, NEW = release_test.Checkout, release_test.completed, release_test.NEW


def killed_and_run_again(number: int, when: str) -> None:
    with tempfile.TemporaryDirectory(prefix="zeno-release-test-") as root:
        checkout = Checkout(Path(root))
        stopped = checkout.release(STOP=f"{number} {when}")
        assert stopped.returncode == -signal.SIGKILL, stopped.stdout
        stopped_at = checkout.calls[-1]
        built = checkout.called("dev --bundle --notarize") and not stopped_at.startswith("dev")
        verified = checkout.called("zeno-cli")
        if not verified:
            checkout.nothing_is_published()
        tag = checkout.origin(f"refs/tags/v{NEW}")
        gated = checkout.called("dev --bundle --notarize")
        again = checkout.release()
        try:
            completed(again)
            checkout.is_released()
            assert not tag or checkout.origin(f"refs/tags/v{NEW}") == tag, "the tag moved"
            assert not gated or not checkout.called("dev --linux"), "the gate ran twice"
            assert not (built and tag) or not checkout.called("dev --bundle --notarize"), "built twice"
        except AssertionError as error:
            raise AssertionError(f"killed {when} call {number}, {stopped_at}") from error


def kills() -> list[tuple[int, str]]:
    with tempfile.TemporaryDirectory(prefix="zeno-release-test-") as root:
        checkout = Checkout(Path(root))
        completed(checkout.release())
        calls = checkout.calls
    # Only a call that changes something leaves a state of its own behind it.
    changing = re.compile(r"dev|cargo|git (add|commit|checkout|push|-C \S+ (commit|push))|gh release (create|download|edit)")
    numbers = [number for number, call in enumerate(calls, 1) if changing.match(call)]
    assert len(numbers) >= 12 and re.match(r"git -C \S+ push", calls[numbers[-1] - 1]), calls
    # A kill after one call leaves what a kill before the next one does, except where the script
    # writes files of its own in between. Nothing is left to finish after the last push.
    writes_next = re.compile(r"dev|git commit|cargo|gh release download")
    return [(number, "before") for number in numbers] + [
        (number, "after") for number in numbers[:-1] if writes_next.match(calls[number - 1])]


if __name__ == "__main__":
    release_test.main([partial(killed_and_run_again, *kill) for kill in kills()])
    print("release: killed anywhere, it is finished by the next run")
