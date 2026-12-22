"""Reads the charters: what each QA agent is to be and to try, and the Zeno it starts with."""

import tomllib
from dataclasses import dataclass
from pathlib import Path

from box import BoxError

CHARTERS = Path(__file__).resolve().parent / "charters"


@dataclass(frozen=True)
class Charter:
    name: str
    agents: int
    config: str
    text: str


def names():
    return sorted(path.stem for path in CHARTERS.glob("*.md") if path.stem != "rules" and path.stem[0] != "_")


def read(name):
    if name not in names():
        raise BoxError(f"there is no charter {name}. There are: {', '.join(names())}")
    return parse(name, (CHARTERS / f"{name}.md").read_text())


def parse(name, text):
    """A charter is Markdown below a head in TOML, between two lines of `+++`."""
    parts = text.split("+++\n", 2)
    if len(parts) != 3 or parts[0]:
        raise BoxError(f"the charter {name} does not start with a head between two lines of +++")
    try:
        head = tomllib.loads(parts[1])
    except tomllib.TOMLDecodeError as error:
        raise BoxError(f"the charter {name} has a broken head: {error}") from None
    unknown = set(head) - {"agents", "config"}
    if unknown:
        raise BoxError(f"the charter {name} has a head with {', '.join(sorted(unknown))}, which means nothing")
    return Charter(name, head.get("agents", 0), head.get("config", ""), parts[2].strip())
