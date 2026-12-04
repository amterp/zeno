"""Exercise the Linux runner with Docker: python3 tools/linux-run/test-runner.py linux/arm64."""

import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory

RUNNER = Path(__file__).resolve().parent


def run(checkout, mount, binary, *args):
    cwd = checkout / "crates"
    env = os.environ | {"PWD": str(cwd), "MUSTER_LINUX_ROOT": str(mount)}
    return subprocess.run(
        [checkout / "tools/linux-run/run", sys.argv[1], binary, *args],
        cwd=cwd,
        env=env,
        text=True,
        capture_output=True,
    )


def check(checkout, target, mount):
    binary = target / "probe"
    binary.write_text(
        '#!/bin/sh\n'
        'set -eu\n'
        'test "$PWD" = "$1/crates"\n'
        'test "$(cat "$1/target/sibling")" = "$2"\n'
        'exit "$3"\n'
    )
    binary.chmod(0o755)
    (target / "sibling").write_text("value with spaces\n")

    visible_binary = mount / "target/probe"
    ran = run(checkout, mount, visible_binary, mount, "value with spaces", "42")
    assert ran.returncode == 42, (ran.returncode, ran.stdout, ran.stderr)

    missing = mount / "target/missing-probe"
    refused = run(checkout, mount, missing)
    assert refused.returncode == 127 and str(missing) in refused.stderr, refused


def make_checkout(root):
    checkout = root / "checkout with spaces"
    runner = checkout / "tools/linux-run"
    runner.mkdir(parents=True)
    (checkout / "crates").mkdir()
    for name in ("run", "Dockerfile"):
        shutil.copy2(RUNNER / name, runner / name)
    return checkout


def main():
    if len(sys.argv) != 2:
        raise SystemExit(__doc__)
    with TemporaryDirectory(prefix="muster-linux-run-") as scratch:
        root = Path(scratch).resolve()
        checkout = make_checkout(root)
        external = root / "external target"
        external.mkdir()
        target = checkout / "target"
        target.symlink_to(external)
        check(checkout, external, checkout)
        check(checkout, external, Path("/muster-test-checkout"))

        checkout = make_checkout(root / "plain")
        target = checkout / "target"
        target.mkdir()
        check(checkout, target, Path("/muster-test-checkout"))


if __name__ == "__main__":
    main()
