"""Puts a build of this checkout's Zeno in a QA box, with a home for it to run in."""

import filecmp
import json
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from box import BoxError, boxes_dir

TOOLS = Path(__file__).resolve().parent
REPO = TOOLS.parent.parent
CARGO = REPO / "target/debug"
APP = REPO / ".build/debug"
# What a Zeno needs beside it, by the name it looks for.
HELPERS = {"zeno-cli": CARGO / "zeno", "zeno-bridge": CARGO / "zeno-bridge", "zeno-daemon": CARGO / "zeno-daemon"}
DIRECTORIES = {"zeno-daemon-data": REPO / "deps/zeno-daemon-data", "extras": REPO / "extras"}
AGENTS_A_TAB = 4

ZSHRC = """\
PROMPT='%1~ %# '
export PATH="$ZQA_BIN:$PATH"
"""
PROJECT = {
    "README.md": "# Harbor\n\nKeeps the tide tables for three small harbors.\n\n## Run\n\n    sh tides.sh porthaven\n",
    "tides.sh": "#!/bin/sh\n# Prints the next high tide for a harbor.\ngrep \"^$1\" tides.csv || echo \"no harbor named $1\"\n",
    "tides.csv": "porthaven,06:12,4.1\nskerry,07:48,3.6\nlongstrand,09:05,5.2\n",
}


def parts_of(with_app):
    app = {"zeno": APP / "zeno", "libzeno.dylib": CARGO / "libzeno.dylib"}
    return HELPERS | (app if with_app else {})


def programs(daemon_only):
    """The programs of a box's Zeno, by their paths in the box."""
    return ["build/zeno-daemon"] if daemon_only else ["build/zeno-daemon", "build/zeno"]


def why_no_build(with_app):
    """What this checkout has not built, or ""."""
    missing = [str(part) for part in [*parts_of(with_app).values(), *DIRECTORIES.values()] if not part.exists()]
    if missing:
        return f"there is no {' or '.join(missing)}"
    # `./dev -b` puts the helpers beside the app last, so these differ when the app is an older one.
    if with_app and not all(same(APP / name, built) for name, built in HELPERS.items()):
        return "this checkout's app is older than its daemon or command"
    return ""


def kept_build(with_app):
    """A copy of the checkout's build on the boxes' volume, which each box then clones for free."""
    if why := why_no_build(with_app):
        raise BoxError(f"{why}. Run ./dev -b first")
    parts = parts_of(with_app)
    made = "-".join(format(int(part.stat().st_mtime), "x") for part in parts.values())
    builds = boxes_dir() / ".builds"
    kept = builds / made
    if kept.exists():
        return kept
    builds.mkdir(exist_ok=True)
    fresh = Path(tempfile.mkdtemp(prefix="new-", dir=builds))
    for name, part in parts.items():
        shutil.copy2(part, fresh / name)
    for name, directory in DIRECTORIES.items():
        shutil.copytree(directory, fresh / name, symlinks=True)
    for bundle in APP.glob("*.bundle") if with_app else ():
        if not bundle.name.endswith("-tool.bundle"):
            shutil.copytree(bundle, fresh / bundle.name)
    (fresh / "build.json").write_text(json.dumps(about_build(), indent=2))
    try:
        fresh.rename(kept)
    except OSError:
        shutil.rmtree(fresh)  # Another box's start made it meanwhile.
    return kept


def same(one, other):
    return one.exists() and filecmp.cmp(one, other, shallow=False)


def about_build():
    def git(*args):
        return subprocess.run(["git", *args], cwd=REPO, capture_output=True, text=True).stdout.strip()
    return {
        "commit": git("rev-parse", "HEAD"),
        "subject": git("log", "-1", "--format=%s"),
        "uncommitted_changes": bool(git("status", "--porcelain")),
        "daemon_built_at": time.strftime("%Y-%m-%d %H:%M:%S", time.localtime(HELPERS["zeno-daemon"].stat().st_mtime)),
    }


def install(box, config, daemon_only):
    """Fill the box, and answer the programs that start its Zeno."""
    build = box.dir / "build"
    subprocess.run(["/bin/cp", "-Rc", kept_build(with_app=not daemon_only), build], check=True)
    (box.dir / "bin/zeno").symlink_to("../build/zeno-cli")
    (box.dir / "bin/python3").symlink_to(Path(sys.executable).resolve())
    home, zeno_home = box.dir / "home", box.dir / "zeno-home"
    (home / ".zshrc").write_text(ZSHRC.replace("$ZQA_BIN", f"{box.dir}/bin"))
    (home / "harbor").mkdir()
    for name, text in PROJECT.items():
        (home / "harbor" / name).write_text(text)
    (zeno_home / "config.toml").write_text(config)
    shutil.copytree(TOOLS / "stand-in", zeno_home / "harnesses/stand-in")
    (box.dir / "bin/stand-in").symlink_to("../zeno-home/harnesses/stand-in/stand-in")
    write_cli(box)
    return [[build / "zeno-daemon"]] if daemon_only else [[build / "zeno", "--headless"]]


def start_agent(box, number, daemon_only):
    """Start a stand-in in a pane of its own."""
    run = "cd ~/harbor; stand-in"
    if daemon_only:  # `pane new` and `tab new` ask the app, and there is none.
        command = ["lua", "-e", f"zeno.pane.new{{ operation = 'agent-{number}', run = '{run}' }}"]
    elif number % AGENTS_A_TAB == 0:
        command = ["tab", "new", "--run", run]
    else:
        command = ["pane", "new", "--down" if number % 2 == 0 else "--right", "--run", run]
    ran = subprocess.run([box.dir / "zeno", *command], capture_output=True, text=True, timeout=30)
    if ran.returncode != 0:
        raise BoxError(f"a stand-in did not start: {(ran.stdout + ran.stderr).strip()}")


def write_cli(box):
    """`./zeno` in the box's directory: the box's own command, in the box's own sandbox, whoever's shell
    runs it. It is a link to a script outside the box, where nothing in the box can change it."""
    # Whatever the command started would be in no box, and nobody's to end.
    alone = f'(deny process-fork) (deny process-exec*) (allow process-exec* (literal "{box.dir}/build/zeno-cli"))'
    settings = [f"{name}={value}" for name, value in box.environment().items()]
    command = shlex.join(["/usr/bin/env", "-i", *settings, *box.sandboxed([box.dir / "build/zeno-cli"], alone)])
    script = box.told / "zeno"
    script.write_text(f"#!/bin/sh\n# Drives the Zeno in this box, whatever Zeno the caller runs in.\ncd '{box.dir}' && exec {command} \"$@\"\n")
    script.chmod(0o755)
    (box.dir / "zeno").symlink_to(script)
