#!/usr/bin/env python3
"""Exercise macOS test packing, run-tests.py --manifest/--shard, and shard verification."""

from __future__ import annotations

import json
import os
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

TOOLS = Path(__file__).resolve().parent
PACK_SCRIPT = TOOLS / "pack-macos-tests.py"
RUN_TESTS_SCRIPT = TOOLS / "run-tests.py"
VERIFY_SCRIPT = TOOLS / "verify-ci-shards.py"

FAKE_TEST_BIN = """#!/usr/bin/env python3
import os
import sys
from pathlib import Path

name = Path(sys.argv[0]).name
tests = [t for t in os.environ.get(f"FIXTURE_TESTS_{name}", "").split(",") if t]
ignored = {t for t in os.environ.get(f"FIXTURE_IGNORED_{name}", "").split(",") if t}
log_file = os.environ.get("FIXTURE_LOG", "")
crash_once = os.environ.get("FIXTURE_CRASH_ONCE", "")
crash_marker = os.environ.get("FIXTURE_CRASH_MARKER", "")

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
if crash_once and crash_once in selected and crash_marker and not Path(crash_marker).exists():
    Path(crash_marker).write_text("crashed")
    sys.exit(134)
ran = 0
for t in selected:
    if t in ignored:
        continue
    ran += 1
    if log_file:
        with open(log_file, "a") as fh:
            fh.write(f"{name}:{t}\\n")
    print(f"test {t} ... ok")

print(f"test result: ok. {ran} passed; 0 failed; {len(ignored)} ignored; 0 measured; 0 filtered out; finished in 0.00s")
"""

FAKE_CARGO = """#!/usr/bin/env python3
import json
import os
import sys
from pathlib import Path

root = Path(os.environ["FIXTURE_REPO"])
args = sys.argv[1:]
if args[:1] == ["test"] and "--no-run" in args:
    for pkg, target, exe in json.loads(os.environ["FIXTURE_ARTIFACTS"]):
        print(json.dumps({
            "reason": "compiler-artifact",
            "executable": str(root / exe),
            "manifest_path": str(root / "crates" / pkg / "Cargo.toml"),
            "profile": {"test": True},
            "target": {"name": target, "kind": ["test"]},
        }))
    sys.exit(0)
if args[:1] == ["metadata"]:
    bins = json.loads(os.environ["FIXTURE_BINS"])
    print(json.dumps({
        "packages": [
            {
                "name": "fixture",
                "targets": [{"name": b, "kind": ["bin"]} for b in bins],
            }
        ]
    }))
    sys.exit(0)
print(f"unexpected cargo invocation: {args}", file=sys.stderr)
sys.exit(1)
"""


def setup_repo(root: Path, symlink_target: bool = False) -> tuple[Path, dict[str, str], set[str]]:
    repo = root / "repo"
    repo.mkdir()
    if symlink_target:
        external = root / "external-target"
        (external / "debug" / "deps").mkdir(parents=True)
        (repo / "target").symlink_to(external)
    else:
        (repo / "target" / "debug" / "deps").mkdir(parents=True)

    data = repo / "deps" / "muster-daemon-data"
    (data / "plugins").mkdir(parents=True)
    (data / "terminfo").mkdir(parents=True)
    (data / "plugins" / "compaction.lua").write_text("-- plugin\n")
    (data / "terminfo" / "ghostty.terminfo").write_text("xterm-ghostty\n")

    bins = ["muster-daemon", "muster-bridge", "muster", "muster-harness-owner"]
    for b in bins:
        p = repo / "target" / "debug" / b
        p.write_text("#!/bin/sh\nexit 0\n")
        p.chmod(0o755)
    (repo / "target" / "debug" / "libmuster.dylib").write_bytes(b"dylib")
    (repo / "target" / "gate").mkdir(parents=True, exist_ok=True)
    (repo / "target" / "gate" / "test-times.json").write_text(json.dumps({"pkg-a:splitbin::t0": 1.2}))

    specs = [
        ("pkg-a", "splitbin", "target/debug/deps/splitbin-111", [f"t{i}" for i in range(7)], ["ig_a"]),
        ("pkg-b", "wholebin", "target/debug/deps/wholebin-222", ["w1", "w2", "w3"], ["ig_b"]),
        ("pkg-c", "allignored", "target/debug/deps/allignored-333", [], ["only_ig"]),
    ]

    artifacts_meta = []
    env = dict(os.environ)
    env["PYTHONPATH"] = str(TOOLS)
    expected_tests: set[str] = set()
    for pkg, target, rel, tests, ignored in specs:
        pkg_dir = repo / "crates" / pkg
        pkg_dir.mkdir(parents=True)
        (pkg_dir / "Cargo.toml").write_text(f'[package]\nname = "{pkg}"\n')
        exe = repo / rel
        exe.write_text(FAKE_TEST_BIN)
        exe.chmod(0o755)
        artifacts_meta.append([pkg, target, rel])
        env[f"FIXTURE_TESTS_{exe.name}"] = ",".join(tests)
        env[f"FIXTURE_IGNORED_{exe.name}"] = ",".join(ignored)
        for t in tests:
            expected_tests.add(f"{exe.name}:{t}")

    fake_bin_dir = root / "fake-bin"
    fake_bin_dir.mkdir()
    cargo = fake_bin_dir / "cargo"
    cargo.write_text(FAKE_CARGO)
    cargo.chmod(0o755)

    env["PATH"] = f"{fake_bin_dir}:{env['PATH']}"
    env["FIXTURE_REPO"] = str(repo)
    env["FIXTURE_ARTIFACTS"] = json.dumps(artifacts_meta)
    env["FIXTURE_BINS"] = json.dumps(bins)
    return repo, env, expected_tests


def test_pack_and_verify() -> None:
    with tempfile.TemporaryDirectory(prefix="muster-pack-test-") as tmp:
        root = Path(tmp).resolve()
        repo, env, expected_tests = setup_repo(root, symlink_target=True)

        archive = root / "macos-tests.tar.gz"
        expected_file = root / "counts" / "expected-macos.json"

        # Import pack-macos-tests.py and call pack() with our fixture repo.
        code = (
            "import importlib.util, os, sys; from pathlib import Path\n"
            f"spec = importlib.util.spec_from_file_location('pack', {str(PACK_SCRIPT)!r})\n"
            "mod = importlib.util.module_from_spec(spec); spec.loader.exec_module(mod)\n"
            f"res = mod.pack(Path({str(repo)!r}), Path({str(archive)!r}), Path({str(expected_file)!r}))\n"
            "print(res)\n"
        )
        ran = subprocess.run([sys.executable, "-c", code], env=env, capture_output=True, text=True)
        assert ran.returncode == 0, (ran.stdout, ran.stderr)
        assert "(3, 10, 5)" in ran.stdout, ran.stdout

        expected_data = json.loads(expected_file.read_text())
        assert expected_data == {"binaries": 3, "discovered": 10, "suite": "macos"}, expected_data

        with tarfile.open(archive, "r:gz") as tar:
            names = set(tar.getnames())
        for required in (
            "target/debug/deps/splitbin-111",
            "target/debug/deps/wholebin-222",
            "target/debug/deps/allignored-333",
            "target/debug/muster-daemon",
            "target/debug/muster-bridge",
            "target/debug/muster",
            "target/debug/muster-harness-owner",
            "target/debug/libmuster.dylib",
            "deps/muster-daemon-data/plugins/compaction.lua",
            "deps/muster-daemon-data/terminfo/ghostty.terminfo",
            "target/gate/macos-test-manifest.json",
            "target/gate/test-times.json",
        ):
            assert required in names, f"missing {required} in archive"

        # Also exercise .tar.zst pack and stream-unpack when zstd is installed.
        import shutil
        if shutil.which("zstd"):
            zst_archive = root / "macos-tests.tar.zst"
            zst_code = (
                "import importlib.util; from pathlib import Path\n"
                f"spec = importlib.util.spec_from_file_location('pack', {str(PACK_SCRIPT)!r})\n"
                "mod = importlib.util.module_from_spec(spec); spec.loader.exec_module(mod)\n"
                f"mod.pack(Path({str(repo)!r}), Path({str(zst_archive)!r}), Path({str(expected_file)!r}))\n"
            )
            subprocess.run([sys.executable, "-c", zst_code], env=env, check=True)
            unpacked = root / "unpacked-zst"
            unpacked.mkdir()
            zstd_proc = subprocess.Popen(["zstd", "-dc", str(zst_archive)], stdout=subprocess.PIPE)
            tar_proc = subprocess.Popen(["tar", "-xf", "-"], cwd=unpacked, stdin=zstd_proc.stdout)
            assert zstd_proc.stdout is not None
            zstd_proc.stdout.close()
            assert tar_proc.wait() == 0 and zstd_proc.wait() == 0
            assert (unpacked / "target/gate/macos-test-manifest.json").is_file()
            assert (unpacked / "deps/muster-daemon-data/plugins/compaction.lua").is_file()

        # Test verify-ci-shards.py across valid and invalid scenarios.
        counts = root / "counts"
        for i, passed in ((1, 4), (2, 3), (3, 3)):
            (counts / f"macos-{i}.json").write_text(
                json.dumps({"suite": "macos", "shard": i, "total": 3, "passed": passed})
            )
        ver = subprocess.run(
            [sys.executable, str(VERIFY_SCRIPT), "--counts-dir", str(counts), "--expect-suite", "macos"],
            capture_output=True,
            text=True,
        )
        assert ver.returncode == 0 and "10/10 tests across 3 shard(s)" in ver.stdout, (ver.stdout, ver.stderr)

        # The same counts pass or fail with the jobs they came from.
        for needs, says in (
            ({"build": "success", "linux": "success"}, None),
            ({"build": "success", "linux": "failure"}, "linux: failure"),
            ({"build": "cancelled", "linux": "success"}, "build: cancelled"),
            ({"build": "success", "linux": "skipped"}, "linux: skipped"),
            ({}, "no job is named"),
            (None, "could not read which jobs passed"),
        ):
            given = "" if needs is None else json.dumps({job: {"result": result} for job, result in needs.items()})
            ver_needs = subprocess.run(
                [sys.executable, str(VERIFY_SCRIPT), "--needs", given, "--counts-dir", str(counts),
                 "--expect-suite", "macos"],
                capture_output=True,
                text=True,
            )
            assert (ver_needs.returncode == 0) == (says is None), (given, ver_needs.stdout, ver_needs.stderr)
            assert says is None or says in ver_needs.stderr, (given, ver_needs.stderr)

        # A failed job is named where its counts are missing too.
        nothing = root / "no-counts"
        nothing.mkdir()
        ver_none = subprocess.run(
            [sys.executable, str(VERIFY_SCRIPT), "--needs", '{"build": {"result": "failure"}}',
             "--counts-dir", str(nothing), "--expect-suite", "macos"],
            capture_output=True,
            text=True,
        )
        assert ver_none.returncode != 0 and "build: failure" in ver_none.stderr, ver_none.stderr

        # Sum mismatch fails.
        (counts / "macos-3.json").write_text(
            json.dumps({"suite": "macos", "shard": 3, "total": 3, "passed": 2})
        )
        ver_bad = subprocess.run(
            [sys.executable, str(VERIFY_SCRIPT), "--counts-dir", str(counts), "--expect-suite", "macos"],
            capture_output=True,
            text=True,
        )
        assert ver_bad.returncode != 0 and "shard sum 9" in ver_bad.stderr, (ver_bad.stdout, ver_bad.stderr)

        # Missing expected suite fails.
        ver_missing_suite = subprocess.run(
            [
                sys.executable,
                str(VERIFY_SCRIPT),
                "--counts-dir",
                str(counts),
                "--expect-suite",
                "linux-aarch64-unknown-linux-musl",
            ],
            capture_output=True,
            text=True,
        )
        assert ver_missing_suite.returncode != 0 and "no shard count files" in ver_missing_suite.stderr, (
            ver_missing_suite.stdout,
            ver_missing_suite.stderr,
        )

        # Duplicate shard fails.
        (counts / "macos-3.json").write_text(
            json.dumps({"suite": "macos", "shard": 2, "total": 3, "passed": 3})
        )
        ver_dup = subprocess.run(
            [sys.executable, str(VERIFY_SCRIPT), "--counts-dir", str(counts), "--expect-suite", "macos"],
            capture_output=True,
            text=True,
        )
        assert ver_dup.returncode != 0 and "duplicate shard 2/3" in ver_dup.stderr, (ver_dup.stdout, ver_dup.stderr)


def test_run_tests_manifest_and_shard() -> None:
    with tempfile.TemporaryDirectory(prefix="muster-run-shard-test-") as tmp:
        root = Path(tmp).resolve()
        repo, env, expected_tests = setup_repo(root, symlink_target=False)

        archive = root / "macos-tests.tar.gz"
        counts_dir = root / "counts"
        expected_file = counts_dir / "expected-macos.json"

        code = (
            "import importlib.util; from pathlib import Path\n"
            f"spec = importlib.util.spec_from_file_location('pack', {str(PACK_SCRIPT)!r})\n"
            "mod = importlib.util.module_from_spec(spec); spec.loader.exec_module(mod)\n"
            f"mod.pack(Path({str(repo)!r}), Path({str(archive)!r}), Path({str(expected_file)!r}))\n"
        )
        subprocess.run([sys.executable, "-c", code], env=env, check=True)

        # Remove fake cargo from PATH to prove --manifest never invokes cargo (nor doc tests).
        no_cargo_env = {**env, "PATH": "/usr/bin:/bin"}
        manifest = repo / "target" / "gate" / "macos-test-manifest.json"

        seen: list[str] = []
        for idx in (1, 2, 3):
            log_file = root / f"shard-{idx}.log"
            count_file = repo / "target" / "gate" / "shard-count.json"
            if count_file.exists():
                count_file.unlink()
            shard_env = {**no_cargo_env, "FIXTURE_LOG": str(log_file)}
            res = subprocess.run(
                [
                    sys.executable,
                    str(RUN_TESTS_SCRIPT),
                    "--jobs",
                    "2",
                    "--manifest",
                    str(manifest),
                    "--shard",
                    f"{idx}/3",
                    "--split",
                    "pkg-a:splitbin",
                ],
                cwd=repo,
                env=shard_env,
                capture_output=True,
                text=True,
            )
            assert res.returncode == 0, (idx, res.stdout, res.stderr)
            lines = log_file.read_text().splitlines() if log_file.exists() else []
            seen.extend(lines)
            recorded = json.loads(count_file.read_text())
            assert recorded["passed"] == len(lines), (idx, recorded, lines)
            (counts_dir / f"macos-shard-{idx}.json").write_text(count_file.read_text())

        assert len(seen) == len(expected_tests), f"duplicate or missing: {seen}"
        assert set(seen) == expected_tests, set(seen) ^ expected_tests

        # End-to-end verification of shards against pack-macos-tests.py's expected count.
        ver = subprocess.run(
            [sys.executable, str(VERIFY_SCRIPT), "--counts-dir", str(counts_dir), "--expect-suite", "macos"],
            capture_output=True,
            text=True,
        )
        assert ver.returncode == 0 and "10/10 tests across 3 shard(s)" in ver.stdout, (ver.stdout, ver.stderr)

        # Shard selecting zero jobs fails loudly.
        res_zero = subprocess.run(
            [
                sys.executable,
                str(RUN_TESTS_SCRIPT),
                "--manifest",
                str(manifest),
                "--shard",
                "99/99",
                "--split",
                "pkg-a:splitbin",
            ],
            cwd=repo,
            env=no_cargo_env,
            capture_output=True,
            text=True,
        )
        assert res_zero.returncode != 0, (res_zero.stdout, res_zero.stderr)

        # Invalid shard spec exits 2.
        res_bad = subprocess.run(
            [
                sys.executable,
                str(RUN_TESTS_SCRIPT),
                "--manifest",
                str(manifest),
                "--shard",
                "0/3",
            ],
            cwd=repo,
            env=no_cargo_env,
            capture_output=True,
            text=True,
        )
        assert res_bad.returncode == 2, (res_bad.returncode, res_bad.stderr)

        # Root mismatch fails loudly.
        other_dir = root / "wrong-checkout"
        other_dir.mkdir()
        res_root = subprocess.run(
            [
                sys.executable,
                str(RUN_TESTS_SCRIPT),
                "--manifest",
                str(manifest),
                "--shard",
                "1/3",
            ],
            cwd=other_dir,
            env=no_cargo_env,
            capture_output=True,
            text=True,
        )
        assert res_root.returncode != 0, (res_root.stdout, res_root.stderr)

        # A split test that crashes without libtest output once and then passes alone is
        # flaky and still counted in shard-count.json so verify-ci-shards.py stays green.
        crash_counts = root / "crash-counts"
        crash_counts.mkdir()
        (crash_counts / "expected-macos.json").write_text(expected_file.read_text())
        crash_marker = root / "crashed-once"
        count_file = repo / "target" / "gate" / "shard-count.json"
        if count_file.exists():
            count_file.unlink()
        crash_env = {
            **no_cargo_env,
            "FIXTURE_CRASH_ONCE": "t0",
            "FIXTURE_CRASH_MARKER": str(crash_marker),
        }
        res_crash = subprocess.run(
            [
                sys.executable,
                str(RUN_TESTS_SCRIPT),
                "--jobs",
                "2",
                "--manifest",
                str(manifest),
                "--shard",
                "1/1",
                "--split",
                "pkg-a:splitbin",
            ],
            cwd=repo,
            env=crash_env,
            capture_output=True,
            text=True,
        )
        assert res_crash.returncode == 0 and "1 flaky" in res_crash.stdout, (
            res_crash.returncode,
            res_crash.stdout,
            res_crash.stderr,
        )
        assert crash_marker.exists(), "fixture did not simulate the initial crash"
        (crash_counts / "macos-shard-1.json").write_text(count_file.read_text())
        ver_crash = subprocess.run(
            [
                sys.executable,
                str(VERIFY_SCRIPT),
                "--counts-dir",
                str(crash_counts),
                "--expect-suite",
                "macos",
            ],
            capture_output=True,
            text=True,
        )
        assert ver_crash.returncode == 0 and "10/10 tests across 1 shard(s)" in ver_crash.stdout, (
            ver_crash.stdout,
            ver_crash.stderr,
        )


if __name__ == "__main__":
    test_pack_and_verify()
    test_run_tests_manifest_and_shard()
    print("macOS test packing and sharding: manifest, partitioning, and count verification work")
