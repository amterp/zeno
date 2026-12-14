"""Check the contents of a Linux test archive without rebuilding the Rust workspace."""

import json
import os
import shutil
import subprocess
import tarfile
import tempfile
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
TARGET = "aarch64-unknown-linux-musl"


def main() -> None:
    with tempfile.TemporaryDirectory(prefix="muster-linux-pack-") as scratch:
        root = Path(scratch).resolve()
        tools = root / "tools"
        packer = tools / "linux-run" / "build-tests"
        packer.parent.mkdir(parents=True)
        shutil.copy2(REPO / "tools/linux-run/build-tests", packer)
        (tools / "zig").symlink_to(REPO / "tools/zig")
        data = root / "deps/muster-daemon-data"
        data.mkdir(parents=True)
        (data.parent / "zig.pin").symlink_to(REPO / "deps/zig.pin")
        (data / "fixture").write_bytes(b"daemon data")

        debug = root / "target" / TARGET / "debug"
        debug.mkdir(parents=True)
        test = debug / "test-executable"
        daemon = debug / "muster-daemon"
        source = root / "fixture.c"
        source.write_text("int archive_fixture_function(void) { return 42; }\n")
        subprocess.run([str(REPO / "tools/zig"), "cc", "-target", "aarch64-linux-musl",
                        "-g", "-c", str(source), "-o", str(test)], check=True)
        test.chmod(0o751)
        shutil.copy2(test, daemon)
        original = test.read_bytes()
        assert b".debug_info\0" in original

        cargo = tools / "cargo"
        artifact = {
            "reason": "compiler-artifact",
            "executable": str(test),
            "profile": {"test": True},
            "manifest_path": str(root / "crates/muster-daemon/Cargo.toml"),
            "target": {"kind": ["test"], "name": "archive-fixture"},
        }
        cargo.write_text(f"#!/usr/bin/env python3\nprint({json.dumps(artifact)!r})\n")
        cargo.chmod(0o755)
        archive = root / "tests.tar.gz"
        env = dict(os.environ, PATH=f"{tools}{os.pathsep}{os.environ['PATH']}")
        subprocess.run([str(packer), TARGET, str(archive)], cwd=root, env=env, check=True)
        with tarfile.open(archive) as packed:
            for executable in test, daemon:
                name = str(executable.relative_to(root))
                payload = packed.extractfile(name).read()
                assert b".debug_info\0" not in payload, name
                assert b"archive_fixture_function\0" in payload, name
                assert packed.getmember(name).mode == 0o751, name
                assert executable.read_bytes() == original, name
            assert packed.extractfile("deps/muster-daemon-data/fixture").read() == b"daemon data"
            manifest = packed.extractfile(f"target/{TARGET}/linux-run-manifest").read().decode()
            assert f"root\t{root}\n" in manifest
            assert f"\t{test.relative_to(root)}\t-p muster-daemon --test archive-fixture\n" in manifest
    print("linux-run build-tests: archives drop debug info and keep symbols, modes, data and paths")


if __name__ == "__main__":
    main()
