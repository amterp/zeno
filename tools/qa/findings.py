"""Keeps what QA agents find: outside the boxes and the repository, so that ending either loses nothing.

    ~/.zeno-qa/<run>/findings/<id>/        a finding, with its evidence
    ~/.zeno-qa/<run>/reproductions/<id>-1/ what somebody saw who was given only its steps
"""

import json
import math
import os
import re
import subprocess
import time
from collections import Counter
from pathlib import Path

from box import BoxError

TOOLS = Path(__file__).resolve().parent
CARDS = TOOLS.parent.parent / ".kan/boards/main/cards"
KEPT = Path(os.environ.get("ZENO_QA_HOME") or Path.home() / ".zeno-qa")

KINDS = ("broken", "looks")
# What becomes of a finding. One that is `duplicate` or `card` says of what, or which.
OUTCOMES = ("new", "reproduced", "seen-once", "duplicate", "card", "dropped")

STEPS = """\
<!-- Only what to do, from a box just started, so exactly that somebody else does the same.
     Never what happens or what is wrong: whoever reproduces this reads nothing else. -->

1.
"""
FINDING = """\
## Expected

## Actual

## Seen how often

<!-- Such as: 3 times out of 3. -->
"""
BRIEF = """\
# Do these steps, and write down what you see

A Zeno in a sandbox of its own is running for you. Drive it with `{cli}` and nothing else, as
{rules} says. Read that first.

1. Do the steps below exactly, in order. Do not try anything else first.
2. After each step, look: take a screenshot, or read the pane.
3. Write to `{seen}` what you did, what you saw after each step, and anything that seemed wrong.
   Say so too if a step could not be done, or if nothing seemed wrong.
4. Save the end: `{qa} screenshot {box} {screen}`.

Nobody has told you what is supposed to be wrong, on purpose. Do not look for other notes about
these steps.

## Steps

{steps}
"""


def tonight():
    """A run is a night: what is found before noon belongs to the evening before."""
    return time.strftime("%Y-%m-%d", time.localtime(time.time() - 12 * 3600))


class Finding:
    def __init__(self, directory):
        self.dir = directory
        self.about = json.loads((directory / "finding.json").read_text())
        self.id = f"{directory.parent.parent.name}/{directory.name}"

    def save(self):
        fresh = self.dir / "finding.json.new"
        fresh.write_text(json.dumps(self.about, indent=2) + "\n")
        fresh.replace(self.dir / "finding.json")

    def read(self, name):
        """One of its files, without the comments that say how to fill it in."""
        path = self.dir / name
        text = path.read_text() if path.exists() else ""
        return re.sub(r"<!--.*?-->\n*", "", text, flags=re.S).strip()

    def steps(self):
        steps = self.read("steps.md")
        if not re.search(r"^\d+\.[ \t]*\S", steps, re.M):
            raise BoxError(f"{self.dir / 'steps.md'} has no steps yet")
        return steps

    def outcome(self):
        of = self.about.get("of")
        return self.about["outcome"] + (f" {of}" if of else "")

    def words(self):
        return " ".join([self.about["title"], self.about["title"], self.read("steps.md"), self.read("finding.md")])


def everything(run=None):
    return [Finding(path.parent) for path in sorted(KEPT.glob(f"{run or '*'}/findings/*/finding.json"))]


def find(name):
    """A finding by its id, with its run or, for the newest run that has one, without."""
    run, _, number = name.rpartition("/")
    found = [finding for finding in everything(run or None) if finding.dir.name == number]
    if not found:
        raise BoxError(f"there is no finding {name}")
    return found[-1]


def make(box, title, kind, area, by):
    plan = box.plan()
    if not plan:
        raise BoxError(f"there is no box named {box.name}")
    kept = KEPT / plan["run"] / "findings"
    kept.mkdir(parents=True, exist_ok=True)
    number = 1
    while True:
        directory = kept / f"f{number:03}"
        try:
            directory.mkdir()
            break
        except FileExistsError:
            number += 1
    (directory / "steps.md").write_text(STEPS)
    (directory / "finding.md").write_text(FINDING)
    missing = gather(box, directory)
    (directory / "finding.json").write_text(json.dumps({
        "title": title, "kind": kind, "area": area, "by": by, "outcome": "new",
        "charter": plan.get("charter"), "agents": plan.get("agents", 0),
        "daemon_only": plan["daemon_only"], "found_at": time.strftime("%Y-%m-%d %H:%M:%S"),
    }, indent=2) + "\n")
    return Finding(directory), missing


def gather(box, directory):
    """Copy the evidence that a box holds. What there was none of."""
    (directory / "started-with.toml").write_text(box.plan()["config"])
    missing = []
    said = answer(box, "window", "--json")
    for name, contents in {
        "config.toml": box.read("zeno-home/config.toml"), "build.json": box.read("build/build.json"),
        "programs.out": box.read("programs.out"), "run.jsonl": newest(box, "zeno-home/logs", ".jsonl"),
        "daemon.log": newest(box, "zeno-home/daemon", ".log"), "window.json": said, "screen.png": picture(box),
    }.items():
        if contents is None:
            missing.append(name)
        else:
            (directory / name).write_bytes(contents)
    return missing


def answer(box, *command):
    """What the box's own command prints, or None when it fails."""
    try:
        ran = subprocess.run([box.dir / "zeno", *command], capture_output=True, timeout=30)
    except subprocess.TimeoutExpired:
        return None
    return ran.stdout if ran.returncode == 0 else None


def picture(box):
    """A screenshot of the box's window, or None."""
    path = f"tmp/screen-{time.time_ns()}.png"
    return box.read(path) if answer(box, "window", "screenshot", "--out", path) is not None else None


def newest(box, directory, suffix=""):
    path = box.newest(directory, suffix)
    return box.read(path) if path else None


def reproduction(finding, box):
    """The brief for somebody who has not seen the finding, and where they write what they saw."""
    kept = finding.dir.parent.parent / "reproductions"
    kept.mkdir(exist_ok=True)
    number = 1
    while (kept / f"{finding.dir.name}-{number}").exists():
        number += 1
    directory = kept / f"{finding.dir.name}-{number}"
    directory.mkdir()
    brief = directory / "brief.md"
    brief.write_text(BRIEF.format(cli=box.dir / "zeno", rules=TOOLS / "charters/rules.md", seen=directory / "seen.md",
                                  qa=TOOLS / "qa", box=box.name, screen=directory / "screen.png", steps=finding.steps()))
    return brief


# Words too common in reports to say that two are about the same thing.
COMMON = set("the and for with that this from into its was were are not when then than has have had but "
             "you your can will does did done one two after before only all any there here where what which "
             "while still zeno pane panes window expected actual seen step steps times out".split())


def terms(text):
    return Counter(re.sub(r"(ing|ed|es|s)$", "", word) if len(word) > 4 else word
                   for word in re.findall(r"[a-z][a-z0-9]{2,}", text.lower()) if word not in COMMON)


def similar(finding, cards=CARDS, most=6):
    """Earlier findings and cards most like this one: (likeness from 0 to 1, id, title, state)."""
    others = [(other.id, other.about["title"], other.outcome(), other.words())
              for other in everything() if other.dir != finding.dir]
    for path in cards.glob("*.json"):
        card = json.loads(path.read_text())
        others.append((card["id"], card["title"], card["column"], f"{card['title']} {card['title']} {card.get('description', '')}"))
    counted = [terms(words) for *_, words in others]
    mine = terms(finding.words())
    in_how_many = Counter(term for one in [mine, *counted] for term in one)

    def weights(one):
        return {term: (1 + math.log(count)) * math.log((len(counted) + 2) / in_how_many[term]) for term, count in one.items()}

    def length(one):
        return math.sqrt(sum(weight * weight for weight in one.values())) or 1

    mine = weights(mine)
    ranked = []
    for (name, title, state, _), theirs in zip(others, map(weights, counted)):
        shared = sum(weight * theirs[term] for term, weight in mine.items() if term in theirs)
        ranked.append((shared / (length(mine) * length(theirs)), name, title, state))
    return [one for one in sorted(ranked, reverse=True)[:most] if one[0] >= 0.1]
