#!/usr/bin/env python3
"""Exercise tools/linux-run/ci sharding and count accounting without Docker."""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
CI_SCRIPT = HERE / "ci"
VERIFY_SCRIPT = REPO / "tools" / "verify-ci-shards.py"

FAKE_TEST_BINARY = """#!/usr/bin/env python3
import os
import sys
from pathlib import Path

name = Path(sys.argv[0]).name
tests = os.environ[f"FAKE_TESTS_{name}"].split(",") if os.environ.get(f"FAKE_TESTS_{name}") else []
ignored = set(os.environ[f"FAKE_IGNORED_{name}"].split(",")) if os.environ.get(f"FAKE_IGNORED_{name}") else set()
fail_test = os.environ.get("FAKE_FAIL_TEST", "")
log_file = os.environ.get("FAKE_RUN_LOG", "")

args = sys.argv[1:]
if "--list" in args:
    if "--ignored" in args:
        for t in sorted(ignored):
            print(f"{t}: test")
    else:
        for t in sorted(set(tests) | ignored):
            print(f"{t}: test")
    sys.exit(0)

selected = [a for a in args if a != "--exact"] if "--exact" in args else list(tests)
ran = []
failed = 0
for t in selected:
    if t in ignored:
        continue
    ran.append(t)
    if log_file:
        with open(log_file, "a") as fh:
            fh.write(f"{name}:{t}\\n")
    if t == fail_test:
        print(f"test {t} ... FAILED")
        failed += 1
    else:
        print(f"test {t} ... ok")

if failed:
    print(f"test result: FAILED. {len(ran) - failed} passed; {failed} failed; 0 ignored;")
    sys.exit(101)
print(f"test result: ok. {len(ran)} passed; 0 failed; {len(ignored)} ignored; 0 measured; 0 filtered out; finished in 0.01s")
"""

FAKE_RUNNER = """#!/usr/bin/env python3
import os
import subprocess
import sys

# tools/linux-run/run <platform> <built>/<executable> [args...]
platform = sys.argv[1]
binary = sys.argv[2]
extra = sys.argv[3:]
built = os.environ["MUSTER_LINUX_ROOT"]
actual_root = os.environ["FAKE_ACTUAL_ROOT"]
assert binary.startswith(built + "/"), f"unexpected binary path: {binary}"
rel = binary[len(built) + 1:]
real_binary = os.path.join(actual_root, rel)
res = subprocess.run([real_binary, *extra])
sys.exit(res.returncode)
"""


def make_fixture(root: Path, target: str) -> tuple[Path, Path, dict[str, str]]:
    checkout = root / "checkout"
    (checkout / "tools" / "linux-run").mkdir(parents=True)
    for pkg in ("crates/muster-daemon", "crates/muster-detect", "crates/muster-msg"):
        (checkout / pkg).mkdir(parents=True)

    shutil.copy2(CI_SCRIPT, checkout / "tools" / "linux-run" / "ci")
    (checkout / "tools" / "linux-run" / "ci").chmod(0o755)
    fake_run = checkout / "tools" / "linux-run" / "run"
    fake_run.write_text(FAKE_RUNNER)
    fake_run.chmod(0o755)

    # Build a tarball matching build-tests' layout from a separate staging dir.
    stage = root / "stage"
    bin_dir = stage / "target" / target / "debug" / "deps"
    bin_dir.mkdir(parents=True)
    built_root = "/built/elsewhere/muster"

    specs = [
        ("crates/muster-daemon", "daemon", [f"mod_{i}::test_{i}" for i in range(10)], ["slow::ignored_a", "slow::ignored_b"]),
        ("crates/muster-detect", "detect", ["a::one", "b::two", "c::three"], []),
        ("crates/muster-msg", "tiny", ["only::one"], ["only::ignored"]),
    ]

    manifest_lines = [f"root\t{built_root}"]
    env = dict(os.environ)
    env["FAKE_ACTUAL_ROOT"] = str(checkout)
    tar_entries: list[Path] = []
    for pkg, name, tests, ignored in specs:
        exe = bin_dir / name
        exe.write_text(FAKE_TEST_BINARY)
        exe.chmod(0o755)
        rel = exe.relative_to(stage)
        manifest_lines.append(f"test\t{pkg}\t{rel}\t-p {Path(pkg).name} --test {name}")
        tar_entries.append(rel)
        env[f"FAKE_TESTS_{name}"] = ",".join(tests)
        env[f"FAKE_IGNORED_{name}"] = ",".join(ignored)

    manifest = stage / "target" / target / "linux-run-manifest"
    manifest.write_text("\n".join(manifest_lines) + "\n")
    tar_entries.append(manifest.relative_to(stage))

    tarball = root / f"linux-tests-{target}.tar.gz"
    with tarfile.open(tarball, "w:gz") as tar:
        for rel in tar_entries:
            tar.add(stage / rel, arcname=str(rel))

    return checkout, tarball, env


def main() -> None:
    target = "x86_64-unknown-linux-musl"
    expected_all = {
        *(f"daemon:mod_{i}::test_{i}" for i in range(10)),
        "detect:a::one",
        "detect:b::two",
        "detect:c::three",
        "tiny:only::one",
    }

    with tempfile.TemporaryDirectory(prefix="muster-linux-ci-shard-") as tmp:
        root = Path(tmp).resolve()
        checkout, tarball, base_env = make_fixture(root, target)
        ci = checkout / "tools" / "linux-run" / "ci"

        # 1. Backward-compatible unsharded invocation.
        unsharded_log = root / "unsharded.log"
        unsharded_count = root / "counts-unsharded" / "linux.json"
        env = {**base_env, "FAKE_RUN_LOG": str(unsharded_log)}
        res = subprocess.run(
            [str(ci), "--count-file", str(unsharded_count), target, str(tarball)],
            env=env,
            capture_output=True,
            text=True,
        )
        assert res.returncode == 0, (res.stdout, res.stderr)
        ran = unsharded_log.read_text().splitlines()
        assert len(ran) == len(expected_all) and set(ran) == expected_all, ran
        assert json.loads(unsharded_count.read_text())["passed"] == 14

        # 2. Sharded invocation across 3 shards: exact partition, no duplicates, no ignored.
        counts_dir = root / "counts-sharded"
        seen: list[str] = []
        for shard_idx in (1, 2, 3):
            shard_log = root / f"shard-{shard_idx}.log"
            count_file = counts_dir / f"linux-{shard_idx}.json"
            env = {**base_env, "FAKE_RUN_LOG": str(shard_log)}
            res = subprocess.run(
                [
                    str(ci),
                    "--shard",
                    f"{shard_idx}/3",
                    "--count-file",
                    str(count_file),
                    target,
                    str(tarball),
                ],
                env=env,
                capture_output=True,
                text=True,
            )
            assert res.returncode == 0, (shard_idx, res.stdout, res.stderr)
            shard_ran = shard_log.read_text().splitlines()
            assert len(shard_ran) > 0, f"shard {shard_idx} ran nothing"
            seen.extend(shard_ran)
            data = json.loads(count_file.read_text())
            assert data["discovered"] == 14 and data["passed"] == len(shard_ran), data

        assert len(seen) == len(expected_all), f"duplicate or missing test: {seen}"
        assert set(seen) == expected_all, (set(seen) ^ expected_all)

        # Verify tools/verify-ci-shards.py accepts the complete 3-shard set.
        ver = subprocess.run(
            [
                sys.executable,
                str(VERIFY_SCRIPT),
                "--counts-dir",
                str(counts_dir),
                "--expect-suite",
                f"linux-{target}",
            ],
            capture_output=True,
            text=True,
        )
        assert ver.returncode == 0, (ver.stdout, ver.stderr)
        assert "14/14 tests across 3 shard(s)" in ver.stdout, ver.stdout

        # 3. Missing shard is rejected by verify-ci-shards.py.
        (counts_dir / "linux-3.json").unlink()
        ver_missing = subprocess.run(
            [
                sys.executable,
                str(VERIFY_SCRIPT),
                "--counts-dir",
                str(counts_dir),
                "--expect-suite",
                f"linux-{target}",
            ],
            capture_output=True,
            text=True,
        )
        assert ver_missing.returncode != 0 and "missing shard(s) [3]" in ver_missing.stderr, (
            ver_missing.stdout,
            ver_missing.stderr,
        )

        # 4. Shard selecting zero tests fails loudly.
        res_empty = subprocess.run(
            [str(ci), "--shard", "15/15", target, str(tarball)],
            env=base_env,
            capture_output=True,
            text=True,
        )
        assert res_empty.returncode != 0 and "selected zero tests" in res_empty.stderr, (
            res_empty.stdout,
            res_empty.stderr,
        )

        # 5. Invalid shard spec exits 2.
        for bad in ("0/3", "4/3", "nope"):
            res_bad = subprocess.run(
                [str(ci), "--shard", bad, target, str(tarball)],
                env=base_env,
                capture_output=True,
                text=True,
            )
            assert res_bad.returncode == 2, (bad, res_bad.returncode, res_bad.stderr)

        # 6. A failing test fails the shard and writes no count file.
        fail_count = root / "fail-count.json"
        env_fail = {**base_env, "FAKE_FAIL_TEST": "mod_0::test_0"}
        res_fail = subprocess.run(
            [str(ci), "--shard", "1/3", "--count-file", str(fail_count), target, str(tarball)],
            env=env_fail,
            capture_output=True,
            text=True,
        )
        assert res_fail.returncode == 1 and not fail_count.exists(), (
            res_fail.returncode,
            res_fail.stdout,
            res_fail.stderr,
        )

    print("linux-run ci sharding: partition completeness, zero-test guard, and count verification work")


if __name__ == "__main__":
    main()
