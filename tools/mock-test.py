#!/usr/bin/env python3
"""Checks which settings tools/mock gives the Zeno it opens, and what it says of an unknown mock."""

import importlib.machinery
import importlib.util
import sys
import tomllib
from pathlib import Path

sys.dont_write_bytecode = True
LOADER = importlib.machinery.SourceFileLoader("mock", str(Path(__file__).resolve().parent / "mock"))
MOCK = importlib.util.module_from_spec(importlib.util.spec_from_loader("mock", LOADER))
LOADER.exec_module(MOCK)

CONFIG = """
include = [
  "~/shared.toml",
  "?local.toml",
]
plugins.tour.enabled = true
theme = "tokyo-night"
scroll_multiplier = 2.0

[colors]
divider = "#ffffff"

[harness.claude]
plugins.compaction.nudge_at_tokens = 350000

[[daemon]]
id = "devbox"
host = "devbox"

[[schedule]]
command = "say hello"
unused = [
  ["theme"],
]

["plugins"."tour"]
enabled = true

[text] # sent as typed
"shift+enter" = "\\n"
"""


def leaves_out_machines_and_what_runs():
    sample = tomllib.loads(MOCK.sample_config(CONFIG, None))
    assert set(sample) == {"theme", "scroll_multiplier", "colors", "text"}, sample
    assert sample["theme"] == "tokyo-night"


def another_theme_replaces_the_configured_one():
    sample = tomllib.loads(MOCK.sample_config(CONFIG, "catppuccin-latte"))
    assert sample["theme"] == "catppuccin-latte"
    assert sample["scroll_multiplier"] == 2.0


def says_which_mocks_are_open():
    assert "no mock is open" in MOCK.no_such_mock("badge", [])
    assert "badge, divider" in MOCK.no_such_mock("ring", ["badge", "divider"])


TESTS = [
    leaves_out_machines_and_what_runs, another_theme_replaces_the_configured_one,
    says_which_mocks_are_open,
]

for test in TESTS:
    test()
    print(f"ok {test.__name__}")
