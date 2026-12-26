#!/usr/bin/env python3
"""Run the tests of the gate's own tools side by side, all of them or the ones named.

Usage: tools/gate-tests.py [TEST]...
"""

import argparse
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent

# Each test, with what it reads: a file, or a directory with a slash after it. The longest to run come
# first, since the run takes as long as they do.
TESTS = {
    "tools/release-test.py": ("release", "packaging/homebrew/zeno.rb"),
    "tools/release-resume-test.py": ("release", "packaging/homebrew/zeno.rb", "tools/release-test.py"),
    "tools/release-promote-test.py": ("release", "packaging/homebrew/zeno.rb", "tools/release-test.py"),
    "tools/release-killed-test.py": ("release", "packaging/homebrew/zeno.rb", "tools/release-test.py"),
    "tools/prepare-checkout-test.py": (
        "tools/prepare-checkout.py", ".gitignore", ".github/workflows/gate.yml"),
    "tools/linux-run/test-on.py": (
        "tools/linux-run/on", "tools/linux-run/host.py", "tools/linux-run/ci", "tools/linux-run/run",
        "tools/linux-run/Dockerfile", "tools/failed_tests.py", "tools/gate-report.py"),
    "tools/dev-suites-test.py": ("dev", "tools/test_environment.py"),
    "tools/run-tests-test.py": (
        "tools/run-tests.py", "tools/run-tests-fixture", "tools/run-tests-owned", "tools/gate-report.py",
        "tools/failed_tests.py", "tools/test_environment.py"),
    "tools/linux-run/test-ci-shard.py": (
        "tools/linux-run/ci", "tools/verify-ci-shards.py", "tools/failed_tests.py", "tools/gate-report.py"),
    "tools/linux-run/test-ready.py": (
        "tools/linux-run/ready", "tools/linux-run/run", "tools/linux-run/Dockerfile"),
    "tools/linux-run/test-build-tests.py": (
        "tools/linux-run/build-tests", "tools/zig", "deps/zig.pin", "rust-toolchain.toml"),
    "tools/run-tests-shard-test.py": (
        "tools/run-tests.py", "tools/run-tests-owned", "tools/pack-macos-tests.py", "tools/verify-ci-shards.py",
        "tools/failed_tests.py", "tools/test_environment.py"),
    "tools/pre-commit-test.py": ("tools/pre-commit",),
    "tools/jobserver-test.py": ("tools/",),
    "tools/stress-test.py": (
        "tools/stress.py", "tools/run-tests.py", "tools/run-tests-fixture", "tools/run-tests-owned",
        "tools/gate-report.py", "tools/failed_tests.py", "tools/test_environment.py"),
    "tools/changed-suites-test.py": ("tools/", "tools/changed-suites.py", "tools/gate-tests.py"),
    "tools/dev-deps-test.py": ("dev",),
    "tools/dev-proto-test.py": ("dev",),
    "tools/dev-data-test.py": ("dev",),
    "tools/devenv-test.py": ("devenv/devenv",),
    "tools/dev-timing-test.py": ("dev",),
    "tools/run-swift-tests-test.py": (
        "tools/run-swift-tests.py", "tools/failed_tests.py", "tools/gate-report.py",
        "tools/test_environment.py"),
    "tools/mock-test.py": ("tools/mock",),
    "tools/launch-time-test.py": ("tools/launch-time.py",),
    "tools/install-from-source-test.py": ("tools/install-from-source", "tools/rad"),
    "tools/install-release-test.py": (
        "tools/install-release", "tools/install-bundle", "tools/install-bundle-test.py"),
    "tools/install-bundle-test.py": ("tools/install-bundle",),
    "tools/upgrade-test-test.py": ("tools/upgrade-test",),
    "tools/live-checks-test.py": ("tools/live-checks",),
    "tools/stable-candidate-test.py": (
        "tools/stable-candidate", "packaging/stable-candidate.toml", ".kan/boards/main/config.toml"),
    "tools/install-main-test.py": (
        "tools/install-main", "tools/install-bundle", "tools/install-bundle-test.py"),
    "tools/qa/findings-test.py": (
        "tools/qa/findings.py", "tools/qa/looks.py", "tools/qa/charters.py", "tools/qa/charters/", "tools/qa/box.py"),
    "tools/ui-map/ui-map-test.py": ("tools/ui-map/",),
    "tools/qa/keeper-test.py": ("tools/qa/keeper.py", "tools/qa/processes.py"),
}


def run(test):
    began = time.monotonic()
    ran = subprocess.run(
        [sys.executable, test], cwd=REPO, text=True, errors="replace",
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
        # A jobserver among them, which a test's cargo warns of when it cannot reach it.
        close_fds=False)
    return test, ran, time.monotonic() - began


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("tests", nargs="*", metavar="TEST", help="a test by its path (default: all of them)")
    asked = parser.parse_args().tests or list(TESTS)
    unknown = set(asked) - set(TESTS)
    if unknown:
        sys.exit(f"Not a test of the gate's tools: {', '.join(sorted(unknown))}")
    failed = []
    with ThreadPoolExecutor(len(asked)) as pool:
        for future in as_completed([pool.submit(run, test) for test in TESTS if test in asked]):
            test, ran, seconds = future.result()
            print(f"{ran.stdout.rstrip()}  ({seconds:.1f}s)", flush=True)
            if ran.returncode != 0:
                failed.append(test)
    if failed:
        sys.exit(f"The gate's own tests failed: {', '.join(failed)}")


if __name__ == "__main__":
    main()
