#!/usr/bin/env python3
"""What `tools/upgrade-test` calls lost, with no Zeno run. `./release promote` runs the test itself."""

import copy
import importlib.machinery
import importlib.util
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

sys.dont_write_bytecode = True
loader = importlib.machinery.SourceFileLoader("upgrade_test", str(Path(__file__).with_name("upgrade-test")))
tool = importlib.util.module_from_spec(importlib.util.spec_from_loader("upgrade_test", loader))
loader.exec_module(tool)

SHELL, AGENT = "Thu 24 Dec 17:36:14 2026 /bin/zsh", "Thu 24 Dec 17:36:15 2026 python3"


def seen():
    return SimpleNamespace(
        panes={"otter": {"name": "keeper", "tab": "t1", "session": "s1", "agent": "idle"}, "maple": {"name": None, "tab": "t1", "session": None}},
        tabs={"t1": {"name": "the tides", "splits": {"axis": "rows", "ratio": 0.5}}},
        text={"otter": "tide 1\ntide 2\n❯\n", "maple": "harbor %\n"},
        processes={"otter": {10: SHELL, 11: AGENT}, "maple": {12: SHELL}},
        directories={"otter": "/harbor", "maple": "/harbor"},
        canvases={"vortex": "# Tides"},
    )


class Compared(unittest.TestCase):
    def setUp(self):
        self.before, self.after = seen(), seen()

    def taken_over(self):
        return tool.lost_by_takeover(self.before, self.after)

    def restarted(self):
        return tool.lost_by_restart(self.before, self.after)

    def test_the_stand_in_still_says_what_the_upgrade_waits_for(self):
        stand_in = Path(__file__).with_name("qa") / "stand-in/stand-in"
        self.assertIn(tool.TASK_DONE, stand_in.read_text())

    def test_nothing_is_lost_when_nothing_changed(self):
        self.assertEqual((self.taken_over(), self.restarted()), ([], []))

    def test_both_steps_name_what_changed_shape(self):
        for change, said in (
            (lambda after: after.panes.pop("maple"), "pane maple is gone"),
            (lambda after: after.panes["otter"].update(name=None), "pane otter: name was 'keeper' and is None"),
            (lambda after: after.panes["otter"].update(agent="unknown"), "pane otter: agent was 'idle' and is 'unknown'"),
            (lambda after: after.tabs["t1"].update(splits={"axis": "rows", "ratio": 0.7}), "tab t1: splits was"),
            (lambda after: after.tabs.update(t2={}), "tab t2 is new"),
            (lambda after: after.directories.update(maple="/"), "the directory of maple was '/harbor' and is '/'"),
            (lambda after: after.canvases.update(vortex=""), "the canvas in vortex was '# Tides' and is ''"),
        ):
            with self.subTest(said):
                self.after = copy.deepcopy(self.before)
                change(self.after)
                for lost in (self.taken_over(), self.restarted()):
                    self.assertTrue(any(line.startswith(said) for line in lost), lost)

    def test_a_program_must_live_through_the_takeover(self):
        del self.after.processes["otter"][11]
        self.assertEqual(self.taken_over(), ["process 11 of otter (python3) has ended"])

    def test_another_program_with_the_same_pid_is_not_the_same_program(self):
        self.after.processes["maple"][12] = SHELL.replace("17:36:14", "17:40:00")
        self.assertEqual(self.taken_over(), ["process 12 of maple (/bin/zsh) has ended"])

    def test_a_takeover_leaves_the_text_as_it_was(self):
        self.after.text["maple"] += "harbor %\n"
        self.assertIn("the text of maple was", self.taken_over()[0])

    def test_a_restart_adds_to_the_text_and_starts_the_programs_again(self):
        self.after.text["otter"] += "Resumed\n❯\n"
        self.after.processes = {"otter": {20: SHELL, 21: AGENT}, "maple": {22: SHELL}}
        self.assertEqual(self.restarted(), [])

    def test_a_restart_must_bring_back_every_line_in_order(self):
        self.after.text["otter"] = "tide 2\n❯\n"
        self.assertEqual(self.restarted(), ["3 lines of otter's scrollback are gone, the first of them 'tide 1'"])

    def test_a_restart_must_bring_back_the_agent_and_not_only_its_shell(self):
        self.after.processes["otter"] = {20: SHELL}
        self.assertEqual(self.restarted(), ["the agent in otter did not come back"])


class InPlace(unittest.TestCase):
    def test_an_app_moves_in_where_two_were_before(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            trial = tool.Trial(root / "trial")
            for name in ("old", "new"):
                (root / name / "Zeno.app").mkdir(parents=True)
                (root / name / "Zeno.app/name").write_text(name)
            for name in ("old", "new", "old"):
                trial.put_in_place(root / name / "Zeno.app")
                self.assertEqual((trial.app_path / "name").read_text(), name)


class Versions(unittest.TestCase):
    def test_the_newest_nightly_is_the_highest_version_and_not_the_first_listed(self):
        feed = "".join(f'<link href="https://github.com/amterp/zeno/releases/tag/v{version}"/>' for version in ("0.9.1", "0.10.0", "0.9.2"))
        with mock.patch.object(tool, "fetch", return_value=feed):
            self.assertEqual(tool.newest_nightly(), "0.10.0")


if __name__ == "__main__":
    unittest.main()
