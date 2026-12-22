#!/usr/bin/env python3
"""Hold what QA agents find to being kept whole, reproduced blind, and compared with what is known."""

import contextlib
import io
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

sys.dont_write_bytecode = True
TOOLS = Path(__file__).resolve().parent
sys.path.insert(0, str(TOOLS))
HOME = tempfile.TemporaryDirectory(prefix="zqa-findings-")
os.environ["ZENO_QA_HOME"] = HOME.name
import charters  # noqa: E402
import findings  # noqa: E402
import looks  # noqa: E402
import box as boxes  # noqa: E402
from box import BoxError  # noqa: E402

CARDS = {
    "a_1": ("A split's divider cannot be dragged once a pane is zoomed", "done", "Zoom a pane, then unzoom it. The divider stays put."),
    "a_2": ("The omni bar loses its text when a banner arrives", "backlog-hi", "Typing in the omni bar while a message banner appears clears the search."),
    "a_3": ("Theme colors are wrong after a reload", "review", "Saving config.toml with another theme leaves the sidebar in the old colors."),
}


def a_box(root):
    """The files of a box, without one running: its Zeno answers for its windows and has no screen."""
    boxes.BOXES = root.parent
    box = boxes.Box(root.name)
    box.plan = lambda: {"run": "2026-01-02", "charter": "keyboard", "agents": 2, "daemon_only": False,
                        "config": 'theme = "dawn"\n'}
    for part in ("zeno-home/logs", "zeno-home/daemon", "build"):
        (root / part).mkdir(parents=True)
    (root / "zeno-home/config.toml").write_text('theme = "dusk"\n')
    (root / "build/build.json").write_text("{}")
    (root / "programs.out").write_text("")
    (root / "zeno-home/logs/old.jsonl").write_text("old")
    (root / "zeno-home/logs/new.jsonl").write_text("new")
    os.utime(root / "zeno-home/logs/old.jsonl", (1, 1))
    (root / "zeno").write_text('#!/bin/sh\n[ "$2" = --json ] && echo "{}" || exit 1\n')
    (root / "zeno").chmod(0o755)
    return box


def make(box, title, steps="1. Press cmd+p.\n", actual="", kind="broken"):
    made, missing = findings.make(box, title, kind, "omni bar", "otter")
    (made.dir / "steps.md").write_text(steps)
    (made.dir / "finding.md").write_text(f"## Expected\n\nIt keeps the text.\n\n## Actual\n\n{actual}\n")
    return made, missing


def refuses(says, what, *args):
    try:
        what(*args)
    except BoxError as refused:
        assert says in str(refused), refused
        return
    raise AssertionError(f"did not refuse: {says}")


def test_a_finding_keeps_the_evidence_and_says_what_is_missing(box):
    made, missing = make(box, "The search is cleared")
    assert (made.dir / "run.jsonl").read_text() == "new", "the newest run's log"
    assert (made.dir / "config.toml").read_text() == 'theme = "dusk"\n'
    assert (made.dir / "started-with.toml").read_text() == 'theme = "dawn"\n', "what a reproduction starts with"
    assert (made.dir / "window.json").exists() and missing == ["daemon.log", "screen.png"], missing
    assert findings.find(made.dir.name).id == made.id == f"2026-01-02/{made.dir.name}"
    second, _ = make(box, "Another")
    assert second.id != made.id


def test_evidence_is_never_read_through_a_link_out_of_the_box(box):
    outside = Path(HOME.name) / "outside"
    outside.mkdir()
    (outside / "secret.log").write_text("the person's")
    (box.dir / "zeno-home/config.toml").unlink()
    (box.dir / "zeno-home/config.toml").symlink_to(outside / "secret.log")
    (box.dir / "zeno-home/daemon").rmdir()
    (box.dir / "zeno-home/daemon").symlink_to(outside)
    (box.dir / "programs.out").unlink()
    os.mkfifo(box.dir / "programs.out")  # Reading it would wait for ever.
    for path in ("zeno-home/config.toml", "zeno-home/daemon/new.log", "../outside/secret.log"):
        refuses("cannot be written", box.write, path, b"from the box")
    assert (outside / "secret.log").read_text() == "the person's" and len(list(outside.iterdir())) == 1
    box.write("zeno-home/init.lua", b"-- longer")
    box.write("zeno-home/init.lua", b"-- short")
    assert box.read("zeno-home/init.lua") == b"-- short"
    made, missing = make(box, "Links everywhere")
    assert {"config.toml", "daemon.log", "programs.out"} <= set(missing), missing
    assert not [path for path in made.dir.iterdir() if "the person's" in path.read_text()]


def test_a_file_in_a_box_is_not_taken_for_the_callers_own(_):
    if sys.platform != "darwin":
        return  # There is no /private to hold boxes.
    boxes_dir = Path("/private/tmp/zqa")
    boxes_dir.mkdir(mode=0o700, exist_ok=True)
    linked = Path(HOME.name) / "linked"
    linked.symlink_to(boxes_dir)
    for file in (boxes_dir / "b/x", "/tmp/zqa/b/x", linked / "b/x"):
        for command in (["get", "none", "path", file], ["put", "none", file, "path"], ["screenshot", "none", file]):
            ran = subprocess.run([TOOLS / "qa", *command], capture_output=True, text=True)
            assert ran.returncode == 2 and "is in a box" in ran.stderr, (command, ran)
    ran = subprocess.run([TOOLS / "qa", "get", "none", "path", Path(HOME.name) / "x"], capture_output=True, text=True)
    assert "no box named none" in ran.stderr, ran


def test_a_brief_holds_the_steps_and_gives_nothing_away(box):
    empty, _ = findings.make(box, "Nothing written yet", "broken", "omni bar", "")
    refuses("no steps yet", findings.reproduction, empty, box)
    made, _ = make(box, "The secret title", "<!-- the secret comment -->\n1. Press cmd+p.\n2. Type tide.\n", "the secret result")
    brief = findings.reproduction(made, box)
    text = brief.read_text()
    assert "2. Type tide." in text and "secret" not in text and str(made.dir) not in text, text
    assert findings.reproduction(made, box) != brief, "a second try writes over the first"


def test_the_same_thing_said_otherwise_is_found_on_the_board_and_among_findings(box):
    cards = Path(HOME.name) / "cards"
    cards.mkdir()
    for name, (title, column, description) in CARDS.items():
        (cards / f"{name}.json").write_text(json.dumps({"id": name, "title": title, "column": column, "description": description}))
    first, _ = make(box, "Search text vanishes from the omni bar", actual="A banner came and the text was gone.")
    again, _ = make(box, "A message banner clears what I typed in the omni bar", actual="The search was empty after the banner.")
    ranked = findings.similar(again, cards)
    assert ranked[0][1] == "a_2" and first.id in [name for _, name, *_ in ranked[:3]], ranked
    assert "a_1" not in [name for _, name, *_ in ranked], ranked
    unlike, _ = make(box, "Quitting takes a minute", "1. Quit.\n", "It hung.")
    assert "a_3" not in [name for _, name, *_ in findings.similar(unlike, cards)]


def test_the_looks_page_numbers_what_it_shows_and_runs_none_of_it(box):
    made, _ = make(box, "The <b>header</b> is cut", kind="looks", actual="<script>alert(1)</script>")
    page = looks.page("2026-01-02", [made])
    assert "<b>1</b>The &lt;b&gt;header" in page and "<script>" not in page, page


def test_every_charter_can_be_started(_):
    assert len(charters.names()) >= 8, charters.names()
    for name in charters.names():
        charter = charters.read(name)
        assert 0 <= charter.agents <= 12 and "## Goal" in charter.text, name
    refuses("broken head", charters.parse, "x", "+++\nagents =\n+++\n")
    refuses("which means nothing", charters.parse, "x", "+++\nagent = 1\n+++\n")
    refuses("does not start with a head", charters.parse, "x", "# Nothing\n")


def main():
    tests = [test for name, test in globals().items() if name.startswith("test_")]
    with HOME, contextlib.redirect_stderr(io.StringIO()):
        for number, test in enumerate(tests):
            test(a_box(Path(HOME.name) / f"box-{number}"))
    print(f"qa findings: {len(tests)} tests passed")


if __name__ == "__main__":
    main()
