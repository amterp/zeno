"""Drive the UI map's server and commands the way its page and an agent do, against scratch notes."""

import json
import os
import shutil
import socket
import subprocess
import tempfile
import time
import unittest
from http.client import HTTPConnection
from pathlib import Path

MAP = Path(__file__).resolve().parent
NOTE = {"target": {"kind": "screen", "id": "sidebar.idle"}, "marks": [], "kind": "bug", "text": "Too dim.", "theme": "dark"}


def git(repo, *arguments):
    identity = ["-c", "user.name=me", "-c", "user.email=me@example.com", "-c", "commit.gpgsign=false"]
    ran = subprocess.run(["git", *identity, *arguments], cwd=repo, check=True, capture_output=True, text=True)
    return ran.stdout.strip()


class Checkout(unittest.TestCase):
    """A scratch checkout holding only the map's tool, one view and one string."""

    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.repo = self.root / "repo"
        self.map = self.repo / "tools/ui-map"
        shutil.copytree(MAP, self.map, ignore=shutil.ignore_patterns("copy", "as-of.json", "__pycache__"))
        self.write("Sources/Row.swift", 'let title = "Agent is idle"\n')
        self.write("tools/ui-map/copy/sidebar.json", json.dumps([{
            "id": "sidebar.idle-label", "group": "Rows", "kind": "label", "text": "Agent is idle",
            "when": "An agent has nothing to do.", "source": "Sources/Row.swift:1"}]))
        self.write("tools/ui-map/as-of.json", "{}")
        git(self.repo, "init", "-q", "-b", "main")
        self.commit("Start")
        self.stamped_at(git(self.repo, "rev-parse", "HEAD"))
        self.environment = {**os.environ, "ZENO_UI_MAP_NOTES": str(self.root / "notes")}

    def write(self, name, text):
        path = self.repo / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    def commit(self, subject):
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-q", "-m", subject)

    def stamped_at(self, commit):
        self.write("tools/ui-map/as-of.json", json.dumps(
            {"commit": commit, "screens": {"sidebar.idle": ["Sources/Row.swift"]}}))

    def run_map(self, *arguments):
        return subprocess.run(
            [self.map / "ui-map", *arguments], env=self.environment, capture_output=True, text=True)


class Notes(Checkout):
    def setUp(self):
        super().setUp()
        with socket.socket() as free:
            free.bind(("127.0.0.1", 0))
            self.port = free.getsockname()[1]
        server = subprocess.Popen(
            [self.map / "ui-map", "serve", "--port", str(self.port)], env=self.environment,
            stdout=subprocess.PIPE, text=True)
        self.addCleanup(server.stdout.close)
        self.addCleanup(server.wait)
        self.addCleanup(server.terminate)
        server.stdout.readline()

    def ask(self, method, path, body=None, **headers):
        connection = HTTPConnection("127.0.0.1", self.port, timeout=10)
        self.addCleanup(connection.close)
        connection.request(method, path, json.dumps(body) if body is not None else None, {"X-UI-Map": "1", **headers})
        answer = connection.getresponse()
        return answer.status, json.loads(answer.read())

    def note(self):
        return self.ask("GET", "/api/state")[1]["notes"]["n1"]

    def save(self, **changed):
        # Two changes in one millisecond would carry the same time.
        time.sleep(0.002)
        return self.ask("PUT", "/api/notes/n1", {**NOTE, **changed})[0]

    def hand_over(self):
        time.sleep(0.002)
        return self.ask("POST", "/api/send")[1]["sent"]

    def test_a_note_is_handed_over_once_until_it_says_something_new(self):
        self.save()
        self.assertEqual(self.hand_over(), 1)
        self.assertEqual(self.hand_over(), 0)
        self.save(basedOnMs=self.note()["askedAtMs"])
        self.ask("POST", "/api/notes/n1/status", {"status": "resolved"})
        self.ask("POST", "/api/notes/n1/status", {"status": "open"})
        self.assertEqual(self.hand_over(), 0, "an unchanged save or reopening asks nothing new")
        self.save(text="Too dim in light.", basedOnMs=self.note()["askedAtMs"])
        self.assertEqual(self.hand_over(), 1)
        self.assertEqual(len((self.root / "notes/sent.log").read_text().splitlines()), 2)

    def test_an_answered_note_waits_again_after_an_edit_a_reply_or_reopening(self):
        self.save()
        for ask_again in (
            lambda: self.save(text="Still dim.", basedOnMs=self.note()["askedAtMs"]),
            lambda: self.ask("POST", "/api/notes/n1/replies", {"text": "And now?"}),
            lambda: self.ask("POST", "/api/notes/n1/status", {"status": "open"}),
        ):
            time.sleep(0.002)
            self.assertEqual(self.run_map("resolve", "n1", "Made it brighter.").returncode, 0)
            self.assertIn("0 notes waiting", self.run_map("notes").stdout)
            time.sleep(0.002)
            ask_again()
            self.assertIn("1 notes waiting", self.run_map("notes").stdout)
            self.assertEqual(self.hand_over(), 1)

    def test_a_save_does_not_replace_what_another_tab_wrote(self):
        self.save()
        opened_at = self.note()["askedAtMs"]
        self.assertEqual(self.save(text="From one tab.", basedOnMs=opened_at), 200)
        self.assertEqual(self.save(text="From the other.", basedOnMs=opened_at), 409)
        self.assertEqual(self.note()["text"], "From one tab.")
        self.assertEqual(self.save(text="From one tab."), 200, "the same words sent again are no conflict")

    def test_restoring_a_deleted_note_brings_back_its_replies(self):
        self.save()
        self.hand_over()
        self.run_map("reply", "n1", "Looking.")
        before = self.note()
        self.ask("DELETE", "/api/notes/n1")
        self.ask("POST", "/api/notes/n1/restore")
        self.assertEqual(self.note(), before)

    def test_another_page_can_neither_read_nor_change_notes(self):
        self.save()
        self.assertEqual(self.ask("GET", "/api/state", Host="evil.example")[0], 403)
        self.assertEqual(self.ask("DELETE", "/api/notes/n1", **{"X-UI-Map": "0"})[0], 403)
        self.assertEqual(self.ask("GET", "/screens/../../Sources/Row.swift")[0], 404)
        self.assertEqual(self.note()["text"], "Too dim.")


class Age(Checkout):
    def test_changes_names_the_screens_and_strings_a_file_affects(self):
        self.write("Sources/Row.swift", 'let title = "Nothing to do"\n')
        self.write("Sources/NewRow.swift", 'let title = "Paused"\n')
        self.write("Elsewhere/Other.swift", "")
        self.commit("Reword the idle row")
        said = self.run_map("changes").stdout
        self.assertIn("M Sources/Row.swift: 1 strings, 1 screens\n      sidebar.idle\n", said)
        self.assertIn("A Sources/NewRow.swift", said)
        self.assertNotIn("Other.swift", said)
        self.assertIn("Reword the idle row", said)

    def test_check_finds_a_string_its_source_no_longer_holds(self):
        self.assertEqual(self.run_map("check").returncode, 0)
        self.write("Sources/Row.swift", 'let title = "Nothing to do"\n')
        checked = self.run_map("check")
        self.assertEqual(checked.returncode, 1)
        self.assertIn("sidebar.idle-label", checked.stdout)

    def test_changes_names_a_file_added_in_a_folder_the_map_has_not_met(self):
        self.write("Sources/Cards/Card.swift", "")
        self.write("Sources/tests/CardTests.swift", "")
        self.commit("Add cards")
        said = self.run_map("changes").stdout
        self.assertIn("A Sources/Cards/Card.swift", said)
        self.assertNotIn("CardTests", said)

    def test_changes_refuses_a_checkout_that_does_not_hold_the_maps_commit(self):
        start = git(self.repo, "rev-parse", "HEAD")
        self.commit("Stamp the map")
        for commit in ("0" * 40, git(self.repo, "rev-parse", "HEAD")):
            git(self.repo, "checkout", "-q", "--force", start)
            self.stamped_at(commit)
            refused = self.run_map("changes")
            self.assertEqual(refused.returncode, 1)
            self.assertIn("work from the newest main", refused.stderr)

    def drawn(self, source="Sources/Row.swift"):
        """What a full render leaves behind."""
        self.write("target/ui-map/sidebar.idle.json", json.dumps(
            {"id": "sidebar.idle", "order": 0, "sources": [source]}))
        listed = git(self.repo, "ls-files", "--stage", "--", "Sources", "tools/ui-map/tour-cards.lua").splitlines()
        self.write("target/ui-map-drawn-from.json", json.dumps(
            {line.split("\t")[1]: line.split()[1] for line in listed}))

    def test_stamp_records_the_newest_main_commit_in_the_checkout(self):
        self.write(".gitignore", "target/\n")
        self.commit("Ignore pictures")
        self.assertIn("Run `ui-map render`", self.run_map("stamp").stderr)
        git(self.repo, "update-ref", "refs/remotes/origin/main", "HEAD")
        newest = git(self.repo, "rev-parse", "HEAD")
        git(self.repo, "switch", "-q", "-c", "update")
        git(self.repo, "branch", "-q", "--force", "main", "HEAD~1")
        self.write("Sources/Row.swift", 'public let title = "Agent is idle"\n')
        self.commit("Update the map")
        self.drawn()
        stamped = self.run_map("stamp")
        self.assertEqual(stamped.returncode, 0, stamped.stderr)
        self.assertEqual(json.loads((self.map / "as-of.json").read_text())["commit"], newest)
        self.assertIn("this branch changes in:\n  Sources/Row.swift", stamped.stdout)

    def test_stamp_refuses_pictures_older_than_the_source(self):
        self.drawn()
        self.assertEqual(self.run_map("stamp").returncode, 0)
        self.write("Sources/New.swift", "")
        stamped = self.run_map("stamp")
        self.assertEqual(stamped.returncode, 1)
        self.assertIn("changed after the last full render", stamped.stderr)
        self.assertIn("Sources/New.swift", stamped.stderr)

    def test_stamp_refuses_a_screen_whose_source_is_gone(self):
        self.drawn(source="Sources/Gone.swift")
        stamped = self.run_map("stamp")
        self.assertEqual(stamped.returncode, 1)
        self.assertIn("sidebar.idle: Sources/Gone.swift is gone", stamped.stderr)


if __name__ == "__main__":
    unittest.main()
