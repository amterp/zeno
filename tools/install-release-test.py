#!/usr/bin/env python3
"""Drive install-release and the install-bundle beside it against a scratch app and a GitHub on this machine.

Its curl is the real one, so that a download cut short and a network that is down fail as they do for a person.
"""

import subprocess
import threading
import unittest
import zipfile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

fixtures = __import__("install-bundle-test")
CLI, TOOLS = fixtures.CLI, fixtures.TOOLS
GITHUB = "https://github.com"
ASSET = "/amterp/zeno/releases/download/v2.0.0/Zeno-2.0.0-arm64.zip"
NIGHTLY = "/amterp/zeno/releases/download/v2.1.0/Zeno-2.1.0-arm64.zip"
FEED = """<?xml version="1.0" encoding="UTF-8"?>
<feed><link type="text/html" rel="alternate" href="https://github.com/amterp/zeno/releases"/>""" + "".join(
    f'\n<entry><link rel="alternate" type="text/html" href="https://github.com/amterp/zeno/releases/tag/v{version}"/></entry>'
    for version in ("2.0.0", "2.2.0", "2.1.0", "1.10.0")) + "</feed>"


class GitHub(BaseHTTPRequestHandler):
    """What github.com answers somebody with no account. The server's `fails` says what goes wrong."""

    def do_HEAD(self):
        self.answer()

    def do_GET(self):
        self.answer()

    def answer(self):
        self.server.asked.append(self.path)
        fails = self.server.fails
        if fails == "private":
            return self.send_error(404)
        if self.path == "/amterp/zeno/releases/latest":
            return self.redirect("/amterp/zeno/releases" + ("" if fails == "no release" else "/tag/v2.0.0"))
        if self.path == ASSET and fails == "no zip":
            return self.send_error(404)
        # 2.2.0 is tagged, and nobody can download it yet.
        if self.path.endswith("v2.2.0/Zeno-2.2.0-arm64.zip"):
            return self.send_error(403 if fails == "refuses" else 404)
        if self.path in (ASSET, NIGHTLY):
            return self.redirect("/storage")
        body = FEED.encode() if self.path == "/amterp/zeno/releases.atom" else self.server.archive if self.path == "/storage" else b"a page"
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        if self.command == "GET":
            self.wfile.write(body[: len(body) // 2] if fails == "cut short" else body)

    def redirect(self, path):
        self.send_response(302)
        self.send_header("Location", path)
        self.end_headers()

    def log_message(self, *_):
        pass


class Release(fixtures.Scratch):
    def setUp(self):
        super().setUp()
        self.github = ThreadingHTTPServer(("127.0.0.1", 0), GitHub)
        self.github.asked, self.github.fails = [], ""
        threading.Thread(target=self.github.serve_forever, daemon=True).start()
        self.addCleanup(self.github.server_close)
        self.addCleanup(self.github.shutdown)

        self.release = self.root / "install-release"
        script = fixtures.redirected(TOOLS / "install-release", self.app, self.root / "open")
        for real, here in ((f"{GITHUB}/", f"http://127.0.0.1:{self.github.server_port}/"), ("'=https'", "'=http'")):
            self.assertEqual(script.count(real), 1)
            script = script.replace(real, here)
        self.release.write_text(script)
        self.release.chmod(0o755)
        fixtures.executable(self.bin / "uname", "echo 'Darwin arm64'")
        fixtures.executable(self.bin / "sw_vers", "echo 26.4")
        fixtures.executable(self.bin / "codesign", """
[[ "$*" == *dev.amterp.zeno* && "$*" == *CV4835A2BN* && ${FAIL:-} != signature ]]""")
        fixtures.executable(self.bin / "spctl", """
[[ ${FAIL:-} != notarization ]] || exit 1
echo 'source=Notarized Developer ID' >&2""")
        self.publish("2.0.0")

    def publish(self, version):
        """Puts an app of this version in the ZIP that every release has."""
        source = self.root / "Published/Zeno.app"
        fixtures.make_app(source, version)
        self.pack(source)

    def pack(self, source):
        archive = self.root / "asset.zip"
        with zipfile.ZipFile(archive, "w") as asset:
            for file in source.rglob("*"):
                if file.is_file():
                    asset.write(file, file.relative_to(source.parent))
        self.github.archive = archive.read_bytes()

    def install(self, *args, ok=True, **environment):
        environment = self.environment(ZENO_DAEMON_SOCKET=f"{self.root}/custom/daemon/release.sock", **environment)
        run = subprocess.run([self.release, *args], env=environment, cwd=self.root, text=True, stdin=subprocess.DEVNULL,
                             stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=180)
        self.assertEqual(run.returncode == 0, ok, run.stdout)
        self.assertFalse(list(self.root.glob("zeno-release.*")))
        return run.stdout

    def downloads(self):
        return self.github.asked.count("/storage")

    def says_track(self, answer, code=0):
        """What the installed Zeno's CLI answers when asked to check the config file."""
        cli = self.app / CLI
        cli.write_text(cli.read_text().replace(
            "if [[", f"if [[ $* == 'config check --json' ]]; then echo '{answer}'; exit {code}; fi\nif [[", 1))

    def test_a_nightly_is_the_newest_release_that_can_be_downloaded(self):
        self.publish("2.1.0")
        self.assertIn("2.1.0, the newest nightly release", self.install("--yes", "--track", "nightly"))
        self.assertEqual(self.version_of(self.app), "2.1.0")
        said = self.install("--yes", "--track", "stable")
        self.assertIn("The newest stable release is 2.0.0, and Zeno 2.1.0 is ahead of it, so nothing was changed", said)
        self.assertEqual(self.version_of(self.app), "2.1.0")

    def test_an_older_nightly_is_not_taken_when_github_does_not_answer_for_the_newest(self):
        self.github.fails = "refuses"
        self.assertIn("Could not ask GitHub for the newest nightly", self.install("--yes", "--track", "nightly", ok=False))
        self.assertEqual(self.downloads(), 0)

    def test_the_track_is_the_one_the_installed_zeno_is_set_to(self):
        for answer, code, followed in (('{"release_track": "nightly"}', 0, "nightly"), ('{"release_track": "nightly"}', 1, "nightly"),
                                       ('{"release_track": null}', 1, "stable"), ("{}", 0, "stable"), ("reminders", 0, "stable")):
            with self.subTest(answer=answer, code=code):
                fixtures.make_app(self.app, "3.0.0")
                self.says_track(answer, code)
                self.assertIn(f"Following the {followed} releases", self.install("--yes"))
        self.assertIn("newest stable release is 2.0.0", self.install("--yes", "--track", "stable"))
        self.assertIn("takes stable or nightly", self.install("--track", "beta", ok=False))
        self.assertIn("takes stable or nightly", self.install("--track", ok=False))

    def test_only_what_macos_ships_is_needed(self):
        self.assertEqual(self.environment()["PATH"], f"{self.bin}:/usr/bin:/bin:/usr/sbin:/sbin")
        self.assertFalse({"gh", "rad", "brew"} & {tool.name for tool in self.bin.iterdir()})
        self.install("--yes")
        self.assertEqual(self.version_of(self.app), "2.0.0")

    def test_first_install_and_no_downgrade(self):
        self.assertNotIn("unbound variable", self.install("--dry-run"))
        self.assertFalse(self.app.exists())
        self.install(ok=False)
        self.assertFalse(self.app.exists())
        said = self.install("--yes")
        self.assertNotIn("zeno docs migrate", said)
        self.assertNotIn("unbound variable", said)
        self.assertTrue((self.app / CLI).is_file())
        downloads = self.downloads()
        self.assertIn("already at the newest stable release", self.install("--yes"))
        fixtures.make_app(self.app, "2.0.0-dev")
        self.assertIn("counts as the same version as the newest stable release, 2.0.0", self.install("--yes"))
        fixtures.make_app(self.app, "2.0.1-dev")
        self.assertIn("Zeno 2.0.1-dev is ahead of it", self.install("--yes"))
        self.assertEqual(self.downloads(), downloads)

    def test_upgrade_keeps_previous_bundle(self):
        fixtures.make_app(self.app, "1.9.9")
        self.install("--dry-run")
        self.assertFalse(self.backups.exists())
        self.assertNotIn("zeno docs migrate", self.install("--dry-run"))
        output = self.install("--yes")
        self.assertIn("zeno docs migrate", output)
        self.assertEqual((self.root / "checked-env").read_text().splitlines(),
                         ["/bin/zsh", str(self.root / "custom")])
        self.assertEqual(self.version_of(self.app), "2.0.0")
        backup = self.backups / "Zeno-1.9.9.app"
        self.assertEqual(self.version_of(backup), "1.9.9")
        self.assertIn(str(backup), output)
        self.only_the_app_is_left()

        rollback = next(line.strip() for line in output.splitlines() if "/bin/mv " in line)
        self.app.rename(self.app.with_name("Replacement.app"))
        subprocess.run(["/bin/sh", "-c", rollback], check=True)
        self.assertEqual(self.version_of(self.app), "1.9.9")

    def test_an_upgrade_run_from_the_app_it_replaces_finishes(self):
        fixtures.make_app(self.app, "1.9.9")
        resources = self.app / "Contents/Resources"
        resources.mkdir()
        for script in (self.release, self.installer):
            script.rename(resources / script.name)
        self.release = resources / "install-release"
        process = self.start()
        (self.root / "panes").write_text("3")
        self.assertIn("holds all 3 pane(s)", self.install("--yes"))
        self.assertIsNotNone(process.wait(5))
        self.assertEqual(self.version_of(self.app), "2.0.0")
        self.assertIn(f"ZENO_HOME={self.root}/custom\n", (self.root / "opened-env").read_text())

    def test_a_guide_the_new_version_lacks_is_not_named(self):
        fixtures.make_app(self.app, "1.9.9")
        published = self.root / "Published/Zeno.app"
        cli = published / CLI
        cli.write_text(cli.read_text().replace("if [[", "if [[ $1 == docs ]]; then exit 2; fi\nif [[", 1))
        self.pack(published)
        self.assertNotIn("zeno docs migrate", self.install("--yes"))
        self.assertEqual(self.version_of(self.app), "2.0.0")

    def test_a_damaged_installed_app_is_replaced(self):
        fixtures.make_app(self.app, "1.9.9")
        fixtures.damage(self.app)
        self.install("--yes")
        self.assertEqual(self.version_of(self.app), "2.0.0")

    def test_a_damaged_new_app_replaces_nothing(self):
        fixtures.make_app(self.app, "1.9.9")
        fixtures.damage(self.root / "Published/Zeno.app")
        self.pack(self.root / "Published/Zeno.app")
        self.install("--yes", ok=False)
        self.assertEqual(self.version_of(self.app), "1.9.9")

    def test_an_existing_backup_gets_a_distinct_bundle(self):
        fixtures.make_app(self.app, "1.9.9")
        earlier = self.backups / "Zeno-1.9.9.app"
        earlier.mkdir(parents=True)
        output = self.install("--yes")
        self.assertEqual(list(earlier.iterdir()), [])
        backup = self.backups / "Zeno-1.9.9-2.app"
        self.assertEqual(self.version_of(backup), "1.9.9")
        self.assertIn(str(backup), output)

    def test_a_download_that_cannot_be_had_leaves_the_running_zeno_alone(self):
        fixtures.make_app(self.app, "1.9.9")
        process = self.start()
        for fails, said in (("cut short", "Could not download"), ("no zip", "Could not download"),
                            ("no release", "names no stable release"), ("private", "Could not ask GitHub")):
            with self.subTest(fails=fails):
                self.github.fails = fails
                self.assertIn(said, self.install("--yes", ok=False))
                self.was_left_alone(process)
        self.github.shutdown()
        self.github.server_close()
        self.assertIn("Check the network", self.install("--yes", ok=False))
        self.was_left_alone(process)

    def test_an_app_that_fails_a_check_is_neither_run_nor_installed(self):
        fixtures.make_app(self.app, "1.9.9")
        process = self.start()
        for fail in ("signature", "notarization"):
            with self.subTest(fail=fail):
                self.install("--yes", ok=False, FAIL=fail)
                self.was_left_alone(process)
        self.publish("2.0.1")
        self.assertIn("does not match release 2.0.0", self.install("--yes", ok=False))
        self.was_left_alone(process)

    def was_left_alone(self, process):
        self.assertIsNone(process.poll(), "Zeno was quit")
        self.assertFalse((self.root / "cli").exists(), "a CLI was run")
        self.assertFalse((self.root / "opened").exists())
        self.assertEqual(self.version_of(self.app), "1.9.9")
        self.only_the_app_is_left()


if __name__ == "__main__":
    unittest.main()
