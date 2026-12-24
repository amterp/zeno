#!/usr/bin/env python3
"""Drive install-main in a scratch checkout whose ./dev puts together a small app, and check what it installs."""

import shutil
import subprocess
import unittest

fixtures = __import__("install-bundle-test")


class Main(fixtures.Scratch):
    def setUp(self):
        super().setUp()
        self.repo = self.root / "checkout"
        (self.repo / "tools").mkdir(parents=True)
        self.installer.rename(self.repo / "tools/install-bundle")
        shutil.copy(fixtures.TOOLS / "install-main", self.repo / "tools")
        (self.repo / "Cargo.toml").write_text('[workspace.package]\nversion = "1.4.0"\n')
        (self.repo / ".gitignore").write_text("target\n.build\n__pycache__\n")
        shutil.copy(fixtures.TOOLS / "install-bundle-test.py", self.repo)
        fixtures.executable(self.repo / "dev", """
[[ $* == --bundle ]]
version=$(sed -n 's/^version = "\\(.*\\)"/\\1/p' Cargo.toml)
/usr/bin/env python3 -c 'import pathlib, sys
fixtures = __import__("install-bundle-test")
fixtures.make_app(pathlib.Path(".build/zeno.app"), sys.argv[1], sys.argv[2])' "$version" "$ZENO_INSTALL" """)
        fixtures.executable(self.bin / "security", "true")
        fixtures.executable(self.bin / "df", "echo 'disk 1 1 99999999 1%'")
        (self.bin / "rad").symlink_to(shutil.which("rad"))
        self.git("init", "-q", "-b", "main")
        self.git("add", "-A")
        self.git("-c", "user.name=a", "-c", "user.email=a@example.com", "commit", "-q", "-m", "a commit")

    def git(self, *args):
        return subprocess.run(["git", *args], cwd=self.repo, env=self.environment(GIT_CONFIG_GLOBAL="/dev/null"),
                              check=True, capture_output=True, text=True).stdout

    def install(self, *args, ok=True, **environment):
        run = subprocess.run([self.repo / "tools/install-main", "--app", self.app, *args], cwd=self.repo, text=True,
                             env=self.environment(GIT_CONFIG_GLOBAL="/dev/null", **environment),
                             stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=180)
        self.assertEqual(run.returncode == 0, ok, run.stdout)
        self.assertEqual(len(self.git("worktree", "list").splitlines()), 1, run.stdout)
        return run.stdout

    def built(self):
        return list(self.root.glob("zeno-install/run-*/Zeno.app"))

    def test_the_build_is_newer_than_what_it_replaces_and_made_for_its_install(self):
        fixtures.make_app(self.app, "1.9.9", install="mine")
        self.install("--yes")
        self.assertEqual(self.version_of(self.app), "1.9.10-dev")
        self.assertIn("(mine)", (self.app / fixtures.DAEMON).read_text())
        self.assertEqual(self.version_of(self.backups / "Zeno-1.9.9.app"), "1.9.9")
        self.assertEqual(self.built(), [])

    def test_a_dry_run_builds_nothing(self):
        self.assertIn("builds as 1.4.1-dev", self.install("--dry-run"))
        self.assertFalse((self.root / "zeno-install").exists())

    def test_a_build_that_was_not_installed_is_kept(self):
        fixtures.make_app(self.app, "1.9.9")
        self.assertIn("The bundle is still at", self.install("--yes", ok=False, FAIL="into-place"))
        self.assertEqual(self.version_of(self.app), "1.9.9")
        self.assertEqual([self.version_of(app) for app in self.built()], ["1.9.10-dev"])


if __name__ == "__main__":
    unittest.main()
