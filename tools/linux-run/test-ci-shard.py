#!/usr/bin/env python3
"""Exercise tools/linux-run/ci: sharding, counts, and running a failed test again, and ending one that
hangs, without Docker."""

from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
CI_SCRIPT = HERE / "ci"
VERIFY_SCRIPT = REPO / "tools" / "verify-ci-shards.py"

FAKE_TEST_BINARY = """#!/usr/bin/env python3
import json
import os
import signal
import sys
import time
from pathlib import Path

sys.stdout.reconfigure(line_buffering=True)
name = Path(sys.argv[0]).name
tests = os.environ[f"FAKE_TESTS_{name}"].split(",") if os.environ.get(f"FAKE_TESTS_{name}") else []
ignored = set(os.environ[f"FAKE_IGNORED_{name}"].split(",")) if os.environ.get(f"FAKE_IGNORED_{name}") else set()
# For each test named, how it ends the first time it runs, the second, and so on, the last repeating.
outcomes = json.loads(os.environ.get("FAKE_OUTCOMES", "{}"))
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
selected = [t for t in selected if t in tests]
print(f"\\nrunning {len(selected)} tests")
ran = []
failed = []
for t in selected:
    if t in ignored:
        continue
    ran.append(t)
    if log_file:
        with open(log_file, "a") as fh:
            fh.write(f"{name}:{t}\\n")
    ended = "pass"
    if t in outcomes:
        before = Path(os.environ["FAKE_STATE"], t.replace("::", "-"))
        times = len(before.read_text()) if before.exists() else 0
        before.write_text("x" * (times + 1))
        ended = outcomes[t][min(times, len(outcomes[t]) - 1)]
    if ended == "crash":
        os.kill(os.getpid(), signal.SIGKILL)
    elif "hang" in ended:
        signal.alarm(60)
        if ended != "silent hang":
            print(f"test {t} has been running for over 60 seconds")
        while ended == "noisy hang":
            print("a daemon this test started said something")
            time.sleep(0.1)
        signal.pause()
    elif ended in ("pass", "slow pass"):
        if ended == "slow pass":
            time.sleep(0.5)
        print(f"test {t} ... ok")
    else:
        print(f"test {t} ... FAILED")
        failed.append(t if ended == "fail" else f"not {t}")

if failed:
    print("\\nfailures:\\n")
    for t in failed:
        print(f"---- {t} stdout ----\\n{t} said why\\n")
    print("\\nfailures:")
    for t in failed:
        print(f"    {t}")
    print(f"\\ntest result: FAILED. {len(ran) - len(failed)} passed; {len(failed)} failed; 0 ignored;")
    sys.exit(101)
print(f"test result: ok. {len(ran)} passed; 0 failed; {len(ignored)} ignored; 0 measured; 0 filtered out; finished in 0.01s")
"""

FAKE_RUNNER = """#!/usr/bin/env python3
import os
import sys

# tools/linux-run/run <platform> <built>/<executable> [args...]
platform = sys.argv[1]
binary = sys.argv[2]
extra = sys.argv[3:]
built = os.environ["ZENO_LINUX_ROOT"]
actual_root = os.environ["FAKE_ACTUAL_ROOT"]
assert binary.startswith(built + "/"), f"unexpected binary path: {binary}"
rel = binary[len(built) + 1:]
real_binary = os.path.join(actual_root, rel)
os.execv(real_binary, [real_binary, *extra])
"""


def make_fixture(root: Path, target: str) -> tuple[Path, Path, dict[str, str]]:
    checkout = root / "checkout"
    (checkout / "tools" / "linux-run").mkdir(parents=True)
    for pkg in ("crates/zeno-daemon", "crates/zeno-detect", "crates/zeno-msg"):
        (checkout / pkg).mkdir(parents=True)

    shutil.copy2(CI_SCRIPT, checkout / "tools" / "linux-run" / "ci")
    (checkout / "tools" / "linux-run" / "ci").chmod(0o755)
    for shared in ("failed_tests.py", "gate-report.py"):
        shutil.copy2(REPO / "tools" / shared, checkout / "tools" / shared)
    fake_run = checkout / "tools" / "linux-run" / "run"
    fake_run.write_text(FAKE_RUNNER)
    fake_run.chmod(0o755)

    # Build a tarball matching build-tests' layout from a separate staging dir.
    stage = root / "stage"
    bin_dir = stage / "target" / target / "debug" / "deps"
    bin_dir.mkdir(parents=True)
    built_root = "/built/elsewhere/zeno"
    # Linked to rather than packed: each run unpacks the tarball, and macOS checks every executable
    # file the first time it runs, which can take seconds.
    standin = root / "test-binary"
    standin.write_text(FAKE_TEST_BINARY)
    standin.chmod(0o755)

    specs = [
        ("crates/zeno-daemon", "daemon", [f"mod_{i}::test_{i}" for i in range(10)], ["slow::ignored_a", "slow::ignored_b"]),
        ("crates/zeno-detect", "detect", ["a::one", "b::two", "c::three"], []),
        ("crates/zeno-msg", "tiny", ["only::one"], ["only::ignored"]),
    ]

    manifest_lines = [f"root\t{built_root}"]
    env = dict(os.environ)
    env.pop("GITHUB_ACTIONS", None)
    env["FAKE_ACTUAL_ROOT"] = str(checkout)
    tar_entries: list[Path] = []
    for pkg, name, tests, ignored in specs:
        exe = bin_dir / name
        exe.symlink_to(standin)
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


def again(
    base_env: dict[str, str], ci: Path, root: Path, target: str, tarball: Path,
    outcomes: dict[str, list[str]], *arguments: str, **environment: str,
) -> tuple[subprocess.CompletedProcess, dict[str | None, str]]:
    """Runs ci with tests that end as `outcomes` says, and returns the verdict it recorded on each."""
    with tempfile.TemporaryDirectory(dir=root) as state:
        record = Path(state, "failed-tests.jsonl")
        ran = subprocess.run(
            [str(ci), "--failed-tests", str(record), *arguments, target, str(tarball)],
            env={**base_env, "FAKE_OUTCOMES": json.dumps(outcomes), "FAKE_STATE": state, **environment},
            capture_output=True,
            text=True,
        )
        lines = record.read_text().splitlines() if record.exists() else []
        recorded = [json.loads(line) for line in lines]
    for failure in recorded:
        assert failure["cargo"].endswith(f" --target {target}"), failure
    return ran, {failure["test"]: failure["verdict"] for failure in recorded}


def failed_tests_run_again(
    base_env: dict[str, str], ci: Path, root: Path, target: str, tarball: Path,
) -> None:
    flaky, bad, other = "mod_0::test_0", "a::one", "mod_3::test_3"
    shard = ("--shard", "1/1")

    def run(outcomes, *arguments, **environment):
        return again(base_env, ci, root, target, tarball, outcomes, *arguments, **environment)

    def expect(holds, ran, verdicts):
        assert holds, f"exit {ran.returncode}, {verdicts}\n{ran.stdout}\n--- stderr\n{ran.stderr}"

    # A test that passes alone twice fails nothing, and is counted, recorded and reported.
    for which in ((), shard):
        count_file = root / f"flaky-{len(which)}.json"
        ran, verdicts = run({flaky: ["fail", "pass"]}, *which, "--count-file", str(count_file))
        expect(ran.returncode == 0 and verdicts == {flaky: "flaky"}, ran, verdicts)
        expect(json.loads(count_file.read_text())["passed"] == 14, ran, verdicts)
        expect("FLAKY: 1 test" in ran.stdout and "zeno-daemon:daemon" in ran.stdout, ran, verdicts)
        expect("::warning" not in ran.stdout, ran, verdicts)
    # In CI it is an annotation, the one sign of it on a green run.
    ran, verdicts = run({flaky: ["fail", "pass"]}, *shard, GITHUB_ACTIONS="true")
    said = [line for line in ran.stdout.splitlines() if line.startswith("::warning title=Flaky test::")]
    expect(ran.returncode == 0 and len(said) == 1 and flaky in said[0], ran, verdicts)

    # One that fails either time is a failure.
    for outcomes in (["fail"], ["fail", "pass", "fail"]):
        ran, verdicts = run({bad: outcomes, flaky: ["fail", "pass"]}, *shard)
        expect(ran.returncode == 1 and verdicts == {bad: "failed", flaky: "flaky"}, ran, verdicts)
        ended = "error: 1 target failed:\n    `-p zeno-detect --test detect`\n"
        expect(ran.stderr.endswith(ended), ran, verdicts)

    # So are a crash, a name no test has, and more failures than flaky tests would explain.
    ran, verdicts = run({other: ["crash", "pass"], flaky: ["fail", "pass"]}, *shard)
    expect(ran.returncode == 1 and verdicts == {None: "failed"}, ran, verdicts)
    ran, verdicts = run({bad: ["fail misnamed", "pass"]}, *shard)
    expect(ran.returncode == 1 and verdicts == {f"not {bad}": "failed"}, ran, verdicts)
    many = {f"mod_{number}::test_{number}": ["fail", "pass"] for number in range(10)}
    ran, verdicts = run({**many, bad: ["fail", "pass"]}, *shard)
    expect(ran.returncode == 1 and list(verdicts.values()) == ["failed"] * 11, ran, verdicts)

    # And one that hangs when it runs alone.
    with tests_that_hang_soon(ci):
        ran, verdicts = run({bad: ["fail", "hang"]}, *shard)
    expect(ran.returncode == 1 and verdicts == {bad: "failed"}, ran, verdicts)


@contextmanager
def tests_that_hang_soon(ci: Path):
    shared = ci.parent.parent / "failed_tests.py"
    source = shared.read_text()
    assert "TEST_HANGS_SECONDS = 180" in source
    shared.write_text(source.replace("TEST_HANGS_SECONDS = 180", "TEST_HANGS_SECONDS = 4"))
    try:
        yield
    finally:
        shared.write_text(source)


def shards_and_flaky_tests() -> None:
    target = "x86_64-unknown-linux-musl"
    expected_all = {
        *(f"daemon:mod_{i}::test_{i}" for i in range(10)),
        "detect:a::one",
        "detect:b::two",
        "detect:c::three",
        "tiny:only::one",
    }

    with tempfile.TemporaryDirectory(prefix="zeno-linux-ci-shard-") as tmp:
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

        # Without a tarball, as ./dev --linux runs it, what is built here runs in place.
        in_place = subprocess.run(
            [str(ci), target], env={**base_env, "FAKE_RUN_LOG": str(root / "in-place.log")}, capture_output=True, text=True
        )
        assert in_place.returncode == 0, (in_place.stdout, in_place.stderr)
        assert set((root / "in-place.log").read_text().splitlines()) == expected_all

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
        res_fail, _ = again(base_env, ci, root, target, tarball, {"mod_0::test_0": ["fail"]},
                            "--shard", "1/3", "--count-file", str(fail_count))
        assert res_fail.returncode == 1 and not fail_count.exists(), (
            res_fail.returncode,
            res_fail.stdout,
            res_fail.stderr,
        )

        failed_tests_run_again(base_env, ci, root, target, tarball)


def a_binary_that_hangs_is_ended() -> None:
    target = "x86_64-unknown-linux-musl"
    with tempfile.TemporaryDirectory(prefix="zeno-linux-ci-hang-") as tmp:
        root = Path(tmp).resolve()
        checkout, tarball, base_env = make_fixture(root, target)
        ci = checkout / "tools" / "linux-run" / "ci"
        log = root / "hung.log"

        def run(outcomes, *arguments):
            log.write_text("")
            ran, verdicts = again(base_env, ci, root, target, tarball, outcomes, *arguments, FAKE_RUN_LOG=str(log))
            said = f"exit {ran.returncode}, {verdicts}\n{ran.stdout}\n--- stderr\n{ran.stderr}"
            # It is red, and goes on to the binaries after it.
            assert ran.returncode == 1 and "`-p zeno-daemon --test daemon`" in ran.stderr, said
            assert "tiny:only::one" in log.read_text().splitlines(), said
            return ran, verdicts, said

        early, stuck, unnamed = "mod_0::test_0", "mod_4::test_4", "b::two"
        with tests_that_hang_soon(ci):
            # A test that hung is named, or if libtest never named it, its binary is. Nothing of either
            # binary is run again to be called flaky.
            ran, verdicts, said = run({early: ["fail", "pass"], stuck: ["hang", "pass"], unnamed: ["silent hang", "pass"]})
            assert verdicts == {early: "failed", stuck: "failed", None: "failed"}, said
            assert re.search(rf"HUNG    zeno-daemon:daemon after [\d.]+s \({stuck}\)\n", ran.stdout), said
            assert re.search(r"HUNG    zeno-detect:detect after [\d.]+s\n", ran.stdout), said
            assert log.read_text().splitlines().count(f"daemon:{early}") == 1, said

            # Together these slow tests take longer than one test may, and they hang nothing. What the
            # hung one's daemon goes on printing does not keep it alive.
            last = "mod_9::test_9"
            slow = {f"mod_{number}::test_{number}": ["slow pass"] for number in range(9)}
            ran, verdicts, said = run({**slow, last: ["noisy hang"]}, "--shard", "1/1")
            assert verdicts == {last: "failed"}, said


def main() -> None:
    # Side by side, because a hang waits out its deadline.
    with ThreadPoolExecutor() as pool:
        for check in [pool.submit(check) for check in (shards_and_flaky_tests, a_binary_that_hangs_is_ended)]:
            check.result()
    print("linux-run ci: shards run every test once, and flaky, failed and hung tests are told apart")


if __name__ == "__main__":
    main()
