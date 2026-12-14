#!/usr/bin/env python3
"""Packs built macOS Rust test binaries and runtime assets for sharded CI jobs.

    tools/pack-macos-tests.py <archive> [--expected-file <path>]

The archive holds, under this checkout's relative paths:
- every compiled workspace test executable (`cargo test --workspace --no-run`),
- every workspace binary executable in `target/debug/` (daemon, bridge, CLI,
  harness owner, perf, latency) plus `target/debug/libmuster.dylib` when built,
- `deps/muster-daemon-data` (terminfo, shell integration,
  helper wrappers, and built-in Lua plugins),
- `target/gate/test-times.json` when present (preserving scheduling and hang
  deadlines),
- `target/gate/macos-test-manifest.json` (checkout root and artifact metadata
  read by `tools/run-tests.py --manifest`).

Also writes the discovered runnable test count across all test binaries to
`--expected-file` (default `target/gate/expected-macos.json`) so the summary CI
job can verify that all shards together ran every test.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import tarfile
import tomllib
from pathlib import Path

from test_environment import test_environment

REPO = Path(__file__).resolve().parent.parent
DATA = Path("deps/muster-daemon-data")
MANIFEST_REL = Path("target/gate/macos-test-manifest.json")
TIMES_REL = Path("target/gate/test-times.json")
DEFAULT_EXPECTED_REL = Path("target/gate/expected-macos.json")


def discover_test_artifacts(repo: Path) -> list[dict]:
    built = subprocess.run(
        ["cargo", "test", "--workspace", "--no-run", "--message-format=json"],
        cwd=repo,
        stdout=subprocess.PIPE,
        text=True,
        # Python would otherwise close the jobserver that limits how many compilers cargo starts.
        close_fds=False,
    )
    if built.returncode != 0:
        raise RuntimeError("cargo test --workspace --no-run failed")

    artifacts: list[dict] = []
    for line in built.stdout.splitlines():
        message = json.loads(line)
        if (
            message.get("reason") == "compiler-artifact"
            and message.get("executable")
            and message.get("profile", {}).get("test")
        ):
            artifacts.append(message)

    if not artifacts:
        raise RuntimeError("cargo reported zero workspace test executables")

    def sort_key(artifact: dict) -> tuple[str, str, str]:
        with open(artifact["manifest_path"], "rb") as manifest:
            package = tomllib.load(manifest)["package"]["name"]
        return (package, artifact["target"]["name"], artifact["executable"])

    artifacts.sort(key=sort_key)
    return artifacts


def discover_workspace_bins(repo: Path) -> list[Path]:
    meta = subprocess.run(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"],
        cwd=repo,
        stdout=subprocess.PIPE,
        text=True,
    )
    if meta.returncode != 0:
        raise RuntimeError("cargo metadata --no-deps failed")

    data = json.loads(meta.stdout)
    bins: list[Path] = []
    for package in data.get("packages", []):
        for target in package.get("targets", []):
            if "bin" in target.get("kind", []):
                rel = Path("target/debug") / target["name"]
                if not (repo / rel).is_file():
                    raise RuntimeError(
                        f"missing workspace binary {rel}; build the workspace first"
                    )
                bins.append(rel)

    libmuster = Path("target/debug/libmuster.dylib")
    if (repo / libmuster).is_file():
        bins.append(libmuster)

    return sorted(set(bins))


def list_tests(executable: str, manifest_path: Path, package: str, target_name: str, ignored: bool) -> set[str]:
    flags = ["--list", "--format", "terse"] + (["--ignored"] if ignored else [])
    env = {
        **os.environ,
        "CARGO_MANIFEST_DIR": str(manifest_path.parent),
        "CARGO_PKG_NAME": package,
        "CARGO_CRATE_NAME": target_name.replace("-", "_"),
    }
    with test_environment(env) as environment:
        listed = subprocess.run(
            [executable, *flags],
            cwd=manifest_path.parent,
            env=environment,
            capture_output=True,
            text=True,
            check=True,
        )
    return {
        line[: -len(": test")]
        for line in listed.stdout.splitlines()
        if line.endswith(": test")
    }


def count_runnable_tests(artifacts: list[dict]) -> int:
    total = 0
    for artifact in artifacts:
        manifest_path = Path(artifact["manifest_path"])
        with open(manifest_path, "rb") as manifest:
            package = tomllib.load(manifest)["package"]["name"]
        target_name = artifact["target"]["name"]
        executable = artifact["executable"]
        all_tests = list_tests(executable, manifest_path, package, target_name, ignored=False)
        ignored_tests = list_tests(executable, manifest_path, package, target_name, ignored=True)
        total += len(all_tests - ignored_tests)
    if total == 0:
        raise RuntimeError("discovered zero runnable Rust tests across workspace binaries")
    return total


def write_archive(repo: Path, archive: Path, paths: list[Path]) -> None:
    archive.parent.mkdir(parents=True, exist_ok=True)
    name = archive.name
    if name.endswith(".tar.zst"):
        zstd = shutil.which("zstd")
        if not zstd:
            raise RuntimeError("zstd not found on PATH for .tar.zst archive")
        proc = subprocess.Popen(
            [zstd, "-T0", "-q", "-f", "-o", str(archive)],
            stdin=subprocess.PIPE,
        )
        assert proc.stdin is not None
        try:
            with tarfile.open(fileobj=proc.stdin, mode="w|") as tar:
                for rel in paths:
                    tar.add(repo / rel, arcname=str(rel))
        finally:
            proc.stdin.close()
        if proc.wait() != 0:
            raise RuntimeError(f"zstd failed while writing {archive}")
    elif name.endswith(".tar.gz"):
        with tarfile.open(archive, "w:gz") as tar:
            for rel in paths:
                tar.add(repo / rel, arcname=str(rel))
    elif name.endswith(".tar"):
        with tarfile.open(archive, "w") as tar:
            for rel in paths:
                tar.add(repo / rel, arcname=str(rel))
    else:
        raise RuntimeError(f"unsupported archive extension: {archive}")


def pack(repo: Path, archive: Path, expected_file: Path) -> tuple[int, int, int]:
    data_dir = repo / DATA
    if not data_dir.is_dir() or not (data_dir / "plugins").is_dir() or not (data_dir / "terminfo").is_dir():
        raise RuntimeError(f"missing {DATA} (with plugins/ and terminfo/); run ./dev -d first")

    artifacts = discover_test_artifacts(repo)
    workspace_bins = discover_workspace_bins(repo)
    runnable_count = count_runnable_tests(artifacts)

    manifest_path = repo / MANIFEST_REL
    manifest_path.parent.mkdir(parents=True, exist_ok=True)
    manifest_payload = {
        "root": str(repo),
        "binaries": artifacts,
    }
    manifest_path.write_text(json.dumps(manifest_payload, indent=1) + "\n")

    expected_file.parent.mkdir(parents=True, exist_ok=True)
    expected_payload = {
        "suite": "macos",
        "discovered": runnable_count,
        "binaries": len(artifacts),
    }
    expected_file.write_text(json.dumps(expected_payload, indent=1, sort_keys=True) + "\n")

    test_paths = [
        Path(os.path.abspath(artifact["executable"])).relative_to(Path(os.path.abspath(repo)))
        for artifact in artifacts
    ]
    archive_paths: list[Path] = sorted(
        set(test_paths + workspace_bins + [DATA, MANIFEST_REL])
    )
    if (repo / TIMES_REL).is_file():
        archive_paths.append(TIMES_REL)

    write_archive(repo, archive, archive_paths)
    return len(artifacts), runnable_count, len(workspace_bins)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("archive", help="output archive path (.tar.zst, .tar.gz, or .tar)")
    parser.add_argument(
        "--expected-file",
        default=str(REPO / DEFAULT_EXPECTED_REL),
        help="where to write the discovered runnable test count JSON",
    )
    arguments = parser.parse_args()

    archive = Path(arguments.archive).resolve()
    expected_file = Path(arguments.expected_file).resolve()
    try:
        binary_count, runnable_count, bin_count = pack(REPO, archive, expected_file)
    except RuntimeError as error:
        print(f"pack-macos-tests: {error}", file=sys.stderr)
        return 1

    size_mb = archive.stat().st_size / (1024 * 1024)
    print(
        f"pack-macos-tests: {binary_count} test executable(s), {runnable_count} runnable test(s), "
        f"{bin_count} workspace bin(s) in {archive} ({size_mb:.1f} MB)"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
