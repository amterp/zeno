#!/usr/bin/env python3
"""Run install-from-source and the Rad it fetches against a scratch checkout, with nothing downloaded."""

import hashlib
import json
import os
import shutil
import subprocess
import tarfile
import tempfile
import unittest
from pathlib import Path

TOOLS = Path(__file__).resolve().parent


def executable(path, body):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("#!/bin/bash\n" + body + "\n")
    path.chmod(0o755)


class FromSource(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory(prefix="install source ")
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.repo = self.root / "zeno"
        (self.repo / "tools").mkdir(parents=True)
        for tool in ("rad", "install-from-source"):
            shutil.copy(TOOLS / tool, self.repo / "tools")
        # Reached through the PATH, as install-main and ./dev reach Rad.
        executable(self.repo / "tools/install-main", 'exec rad "$@"')

        executable(self.root / "archive/rad", 'echo "rad ran: $*"')
        archive = self.root / "rad.tar.gz"
        with tarfile.open(archive, "w:gz") as tar:
            tar.add(self.root / "archive/rad", "rad")
        self.pin(hashlib.sha256(archive.read_bytes()).hexdigest())

        self.bin = self.root / "bin"
        executable(self.bin / "uname", "echo 'Darwin arm64'")
        executable(self.bin / "sw_vers", "echo 26.4")
        executable(self.bin / "xcodebuild", "exit 0")
        executable(self.bin / "swift", "echo 'Apple Swift version 6.2.3 (swiftlang)'")
        executable(self.bin / "xcrun", "exit 0")
        self.rustup_in(self.bin)
        executable(self.bin / "curl", f"""
echo fetched >> "{self.root}/fetches"
while [[ $1 != -o ]]; do shift; done
cp "{archive}" "$2" """)

    def rustup_in(self, directory):
        executable(directory / "rustup", "echo the cargo of rustup")
        (directory / "cargo").symlink_to("rustup")

    def pin(self, checksum):
        (self.repo / "deps").mkdir(exist_ok=True)
        (self.repo / "deps/rad.pin").write_text(json.dumps(
            {"version": "9.9.9", "checksums": {"rad_darwin_arm64.tar.gz": checksum}}))

    def run_it(self, *arguments):
        return subprocess.run(
            [self.repo / "tools/install-from-source", *arguments], text=True, capture_output=True,
            env={"HOME": str(self.root / "home"), "PATH": f"{self.bin}:/usr/bin:/bin:/usr/sbin:/sbin",
                 "TMPDIR": os.environ.get("TMPDIR", "/tmp")})

    def test_source_without_git_or_rad_reaches_the_installer(self):
        for _ in range(2):
            ran = self.run_it("--dry-run")
            self.assertEqual(ran.returncode, 0, ran.stderr)
            self.assertIn("rad ran: --rev HEAD --dry-run", ran.stdout)
        self.assertEqual((self.root / "fetches").read_text(), "fetched\n")
        tracked = subprocess.run(
            ["git", "ls-files"], cwd=self.repo, text=True, capture_output=True, check=True).stdout
        self.assertIn("deps/rad.pin", tracked)

    def committed(self, path):
        return subprocess.run(
            ["git", "show", f"HEAD:{path}"], cwd=self.repo, text=True, capture_output=True, check=True).stdout

    def test_newer_source_unzipped_over_an_older_copy_is_what_gets_built(self):
        (self.repo / ".gitignore").write_text("target\n")
        (self.repo / "target").mkdir()
        (self.repo / "target/built").write_text("large\n")
        (self.repo / "Cargo.toml").write_text("1\n")
        self.assertEqual(self.run_it("--dry-run").returncode, 0)
        (self.repo / "Cargo.toml").write_text("2\n")
        self.assertEqual(self.run_it("--dry-run").returncode, 0)
        self.assertEqual(self.committed("Cargo.toml"), "2\n")
        self.assertNotIn("target/built", self.committed(""))

    def test_a_clone_is_built_as_committed_and_says_what_it_leaves_out(self):
        identity = ["-c", "user.name=me", "-c", "user.email=me@example.com", "-c", "commit.gpgsign=false"]
        (self.repo / "Cargo.toml").write_text("1\n")
        for command in (["init", "-q"], ["add", "-A"], [*identity, "commit", "-q", "-m", "Start"]):
            subprocess.run(["git", *command], cwd=self.repo, check=True)
        (self.repo / "Cargo.toml").write_text("2\n")
        ran = self.run_it("--dry-run")
        self.assertIn("not committed are left out", ran.stdout)
        self.assertEqual(self.committed("Cargo.toml"), "1\n")

    def test_everything_missing_is_named_at_once(self):
        executable(self.bin / "sw_vers", "echo 15.7")
        executable(self.bin / "swift", "echo 'Apple Swift version 6.1 (swiftlang)'")
        executable(self.bin / "xcrun", "exit 1")
        (self.bin / "rustup").unlink()
        ran = self.run_it()
        self.assertEqual(ran.returncode, 1)
        for wanted in ("macOS 26.4", "this has 6.1", "downloadComponent MetalToolchain", "https://rustup.rs"):
            self.assertIn(wanted, ran.stderr)
        self.assertFalse((self.repo / ".git").exists())
        self.assertFalse((self.root / "fetches").exists())

    def test_the_build_gets_the_cargo_of_rustup_whichever_comes_first(self):
        executable(self.repo / "tools/install-main", "cargo")
        keg = self.root / "homebrew/Cellar/rustup/bin"
        (self.bin / "rustup").unlink()
        (self.bin / "cargo").unlink()
        executable(self.bin / "cargo", "echo another cargo")

        ran = self.run_it()
        self.assertEqual(ran.returncode, 1, "no rustup")
        self.assertIn("https://rustup.rs", ran.stderr)

        for where in (self.root / "home/.cargo/bin", keg):
            with self.subTest(where=where):
                self.rustup_in(where)
                if where == keg:
                    shutil.rmtree(self.root / "home/.cargo")
                    # Homebrew links the rustup of its keg into the directory its own Rust is in.
                    (self.bin / "rustup").symlink_to(keg / "rustup")
                ran = self.run_it()
                self.assertEqual(ran.returncode, 0, ran.stderr)
                self.assertIn("the cargo of rustup", ran.stdout)

    def test_a_rad_that_does_not_match_its_pin_is_not_run(self):
        self.pin("0" * 64)
        ran = self.run_it()
        self.assertNotEqual(ran.returncode, 0)
        self.assertIn("deps/rad.pin expects", ran.stderr)
        self.assertNotIn("rad ran", ran.stdout)


if __name__ == "__main__":
    unittest.main()
