#!/usr/bin/env python3
"""Drive live-checks in a scratch checkout, with stand-ins for npm, curl, kan, cargo, git, rad and ./dev."""

import fcntl
import hashlib
import io
import json
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
import unittest.mock
from pathlib import Path

TOOL = Path(__file__).resolve().parent / "live-checks"

# Every stand-in is this program under another name. It writes down what it was run with, and `world.json`
# says what it answers.
STAND_IN = """#!{python}
import json, os, pathlib, sys
root = pathlib.Path({root!r})
world = json.loads((root / "world.json").read_text())
name, arguments = pathlib.Path(sys.argv[0]).name, sys.argv[1:]
with (root / "ran").open("a") as ran:
    ran.write(json.dumps([name, *arguments]) + "\\n")

def program(path, version):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(f"#!/bin/sh\\necho {{version}}\\n")
    path.chmod(0o755)

if name in world["broken"]:
    sys.exit(f"{{name}} is broken")
if name == "git":
    print("abc1234")
elif name == "npm" and arguments[0] == "view":
    print(world["versions"][arguments[1]])
elif name == "npm":
    package, _, version = arguments[-1].rpartition("@")
    place = pathlib.Path(arguments[arguments.index("--prefix") + 1])
    program(place / "node_modules/.bin" / world["programs"][package], world["says"].get(package, version))
elif name == "curl" and "--output" in arguments:
    pathlib.Path(arguments[arguments.index("--output") + 1]).write_bytes((root / "agy.tar.gz").read_bytes())
elif name == "curl":
    print(json.dumps(world["cask"]))
elif name == "kan" and arguments[0] == "list":
    print(json.dumps({{"cards": world["cards"]}}))
elif name == "dev" and arguments != ["--deps"]:
    found = pathlib.Path(os.environ["PATH"].split(os.pathsep)[0])
    with (root / "tiers").open("a") as tiers:
        tiers.write(json.dumps([arguments[0], str(found), os.environ["ZENO_HARNESS_BIN"]]) + "\\n")
    (root / "opencode_binary").write_text(os.environ["ZENO_OPENCODE_BINARY"])
    left = world["tier_failures"].get(arguments[0], 0)
    if left:
        world["tier_failures"][arguments[0]] = left - 1
        (root / "world.json").write_text(json.dumps(world))
        said = world["tier_says"]
        print(said if isinstance(said, str) else said[-left])
        sys.exit(1)
"""

CLAUDE, CODEX, OPENCODE = "@anthropic-ai/claude-code", "@openai/codex", "opencode-ai"
FAILED = """a secret on the screen
    private::path
failures:

failures:
    codex_live::reads_idle

test result: FAILED. 1 passed; 1 failed; 0 ignored
error: test failed, to rerun pass `-p zeno-daemon --test daemon`"""
CODEX_CARD = "Codex's live check fails on its newest version"


class LiveChecks(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name).resolve()
        self.home = self.root / "state"
        checkout, programs = self.root / "checkout", self.root / "bin"
        (checkout / "tools").mkdir(parents=True)
        programs.mkdir()
        shutil.copy(TOOL, checkout / "tools/live-checks")
        self.tool = checkout / "tools/live-checks"
        for path in [checkout / "dev", *(programs / name for name in ("npm", "curl", "kan", "cargo", "git", "rad"))]:
            path.write_text(STAND_IN.format(python=sys.executable, root=str(self.root)))
            path.chmod(0o755)

        with tarfile.open(self.root / "agy.tar.gz", "w:gz") as archive:
            program = b"#!/bin/sh\necho 1.0.9\n"
            entry = tarfile.TarInfo("antigravity")
            entry.size = len(program)
            archive.addfile(entry, io.BytesIO(program))
        build = {"url": "https://example.com/darwin-x64/agy.tar.gz",
                 "sha256": hashlib.sha256((self.root / "agy.tar.gz").read_bytes()).hexdigest()}
        self.world = {
            "broken": [], "cards": [], "tier_failures": {}, "tier_says": FAILED, "says": {},
            "versions": {CLAUDE: "2.2.0", CODEX: "0.180.0", OPENCODE: "1.20.0"},
            "programs": {CLAUDE: "claude", CODEX: "codex", OPENCODE: "opencode"},
            "cask": {"version": "1.0.9,123", **build, "variations": {"sequoia": build}},
        }

    def run_it(self, *arguments):
        (self.root / "world.json").write_text(json.dumps(self.world))
        for log in ("ran", "tiers"):
            (self.root / log).write_text("")
        environment = {**os.environ, "PATH": f"{self.root / 'bin'}:/usr/bin:/bin", "ZENO_LIVE_CHECKS_HOME": str(self.home)}
        return subprocess.run([sys.executable, str(self.tool), *arguments], env=environment, capture_output=True, text=True)

    def lines(self, name):
        return [json.loads(line) for line in (self.root / name).read_text().splitlines()]

    def kan_writes(self):
        return [ran[1:] for ran in self.lines("ran") if ran[0] == "kan" and ran[1] != "list"]

    def results(self):
        return json.loads((self.home / "results.json").read_text())

    def test_every_tier_runs_against_a_copy_of_its_own_and_a_pass_records_the_version(self):
        done = self.run_it()
        self.assertEqual(done.returncode, 0, done.stderr)
        tiers = self.lines("tiers")
        self.assertEqual([tier[0] for tier in tiers], ["--claude-code", "--codex", "--agy", "--opencode"])
        for _, first_on_path, named in tiers:
            self.assertEqual(first_on_path, named)
            self.assertTrue(named.startswith(str(self.home / "versions")), named)
        passed = {name: result["passed_version"] for name, result in self.results().items()}
        self.assertEqual(passed, {"claude": "2.2.0", "codex": "0.180.0", "agy": "1.0.9", "opencode": "1.20.0"})
        self.assertEqual(self.results()["codex"]["passed_commit"], "abc1234")
        self.assertEqual(self.kan_writes(), [])

    def test_a_version_already_installed_is_not_installed_again_and_an_old_one_goes(self):
        self.run_it("codex")
        self.run_it("codex")
        self.assertNotIn("install", [ran[1] for ran in self.lines("ran") if ran[0] == "npm"])
        self.world["versions"][CODEX] = "0.181.0"
        self.run_it("codex")
        self.assertEqual([path.name for path in (self.home / "versions/codex").iterdir()], ["0.181.0"])

    def test_a_tier_that_fails_once_and_then_passes_has_passed(self):
        self.world["tier_failures"] = {"--codex": 1}
        self.assertEqual(self.run_it("codex").returncode, 0)
        self.assertEqual(len(self.lines("tiers")), 2)
        self.assertEqual(self.kan_writes(), [])

    def test_a_tier_that_fails_twice_files_a_card_and_the_other_harnesses_are_still_checked(self):
        self.world["tier_failures"] = {"--codex": 2}
        done = self.run_it()
        self.assertEqual(done.returncode, 1, done.stderr)
        [filed] = self.kan_writes()
        self.assertEqual(filed[:2], ["add", CODEX_CARD])
        self.assertIn("filed a card", done.stderr)
        self.assertIn("0.180.0", filed[2])
        self.assertIn("- `codex_live::reads_idle`", filed[2])
        self.assertNotIn("secret", filed[2])
        self.assertNotIn("private", filed[2])
        self.assertNotIn(str(self.root), filed[2])
        self.assertIn("--non-interactive", filed)
        self.assertEqual(self.results()["codex"]["failed_version"], "0.180.0")
        self.assertIn("a secret on the screen", (self.home / "logs/codex-0.180.0.log").read_text())
        self.assertEqual(self.results()["opencode"]["passed_version"], "1.20.0")

    def test_two_runs_that_each_fail_another_test_file_nothing(self):
        self.world["tier_failures"] = {"--codex": 2}
        self.world["tier_says"] = [FAILED, FAILED.replace("reads_idle", "answers_a_post")]
        done = self.run_it("codex")
        self.assertEqual(done.returncode, 2, done.stderr)
        self.assertIn("no test failed in both runs", done.stderr)
        self.assertEqual(self.kan_writes(), [])

    def test_a_failure_comments_on_the_card_still_open_for_that_harness(self):
        self.world["cards"] = [{"id": "a_done", "title": CODEX_CARD, "column": "done"},
                               {"id": "a_other", "title": "Another card", "column": "next"},
                               {"id": "a_open", "title": CODEX_CARD, "column": "backlog-hi"}]
        self.world["tier_failures"] = {"--codex": 2}
        self.assertEqual(self.run_it("codex").returncode, 1)
        [written] = self.kan_writes()
        self.assertEqual(written[:3], ["comment", "add", "a_open"])

    def test_a_card_that_is_done_does_not_take_the_comment(self):
        self.world["cards"] = [{"id": "a_done", "title": CODEX_CARD, "column": "done"}]
        self.world["tier_failures"] = {"--codex": 2}
        self.run_it("codex")
        self.assertEqual([written[0] for written in self.kan_writes()], ["add"])

    def test_a_pass_keeps_when_the_harness_last_failed(self):
        self.world["tier_failures"] = {"--codex": 2}
        self.run_it("codex")
        self.world["tier_failures"] = {}
        self.run_it("codex")
        self.assertEqual({"passed_version", "failed_version"} - set(self.results()["codex"]), set())

    def test_an_install_that_goes_wrong_files_nothing_and_leaves_the_rest_to_run(self):
        self.world["says"] = {CODEX: "0.1.0"}
        self.world["cask"]["sha256"] = "0" * 64
        self.world["cask"]["variations"]["sequoia"]["sha256"] = "0" * 64
        done = self.run_it()
        self.assertEqual(done.returncode, 2)
        self.assertIn("Codex 0.180.0 was installed, but says it is 0.1.0", done.stderr)
        self.assertIn("does not match the checksum", done.stderr)
        self.assertEqual([tier[0] for tier in self.lines("tiers")], ["--claude-code", "--opencode"])
        self.assertEqual(self.kan_writes(), [])

    def test_a_tier_that_ends_before_a_test_fails_or_cannot_start_files_nothing(self):
        for said, why in [("error: could not compile `zeno-daemon`", "ended before a test failed"),
                          (f"codex: no login.\n  Impact: so this tier did not pass.\n{FAILED}", "could not start")]:
            with self.subTest(why):
                self.world["tier_failures"], self.world["tier_says"] = {"--codex": 2}, said
                done = self.run_it("codex")
                self.assertEqual(done.returncode, 2)
                self.assertIn(why, done.stderr)
                self.assertEqual(self.kan_writes(), [])
                self.assertFalse((self.home / "results.json").exists())

    def test_the_opencode_checked_is_the_one_installed_whatever_the_person_names(self):
        with unittest.mock.patch.dict(os.environ, {"ZENO_OPENCODE_BINARY": "/persons/opencode"}):
            self.run_it("opencode")
        self.assertTrue((self.root / "opencode_binary").read_text().startswith(str(self.home / "versions/opencode")))

    def test_a_checkout_that_does_not_build_blames_no_harness(self):
        self.world["broken"] = ["cargo"]
        done = self.run_it()
        self.assertEqual(done.returncode, 2)
        self.assertIn("no harness was checked", done.stderr)
        self.assertEqual(self.lines("tiers"), [])
        self.assertEqual(self.kan_writes(), [])

    def test_a_tool_that_is_not_on_the_path_is_named(self):
        (self.root / "bin/npm").unlink()
        done = self.run_it()
        self.assertEqual(done.returncode, 2)
        self.assertIn("npm not found on the PATH", done.stderr)
        self.assertEqual(self.lines("ran"), [])

    def test_a_card_that_could_not_be_filed_is_said(self):
        self.world["broken"] = ["kan"]
        self.world["tier_failures"] = {"--codex": 2}
        done = self.run_it("codex")
        self.assertEqual(done.returncode, 2)
        self.assertIn("kan is broken", done.stderr)

    def test_a_second_run_leaves_the_first_alone(self):
        self.home.mkdir()
        with (self.home / "lock").open("w") as held:
            fcntl.flock(held, fcntl.LOCK_EX)
            done = self.run_it()
        self.assertEqual(done.returncode, 0)
        self.assertIn("another run", done.stdout)
        self.assertEqual(self.lines("ran"), [])

    def test_a_harness_it_does_not_know_is_refused(self):
        self.assertEqual(self.run_it("gemini").returncode, 2)
        self.assertEqual(self.lines("ran"), [])


if __name__ == "__main__":
    unittest.main()
