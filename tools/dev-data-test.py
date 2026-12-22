#!/usr/bin/env python3
"""Check that dev's daemon data directory holds exactly the checkout's built-in plugins, and that a
bundle holds only files git tracks.

A daemon loads every plugin in its data directory's plugins/, so one removed or renamed in the
repo but left in the copy keeps running in every daemon a test or a build starts. This runs dev's
own assemble_daemon_data under rad in a scratch checkout, with stand-ins for the libghostty files
it copies.
"""

import re
import shutil
import subprocess
import tempfile
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent

# What assemble_daemon_data copies besides plugins/, relative to the checkout.
INPUTS = [
    "deps/ghostty/src/shell-integration/bash/ghostty.bash",
    "deps/ghostty/src/shell-integration/zsh/ghostty-integration",
    "deps/ghostty/src/shell-integration/fish/vendor_conf.d/ghostty.fish",
    "deps/ghostty/zig-out/share/terminfo/78/xterm-ghostty",
    "deps/ghostty/zig-out/share/terminfo/67/ghostty",
    "deps/ghostty/zig-out/share/terminfo/ghostty.terminfo",
    "deps/ghostty/LICENSE",
    "packaging/zeno-daemon-data/bin/ghostty",
    "packaging/zeno-daemon-data/bin/zeno",
    "packaging/zeno-daemon-data/bin/zeno-open",
    "packaging/zeno-daemon-data/README.md",
    "licenses/GPL-3.0.txt",
]


def assemble_script(source: str) -> str:
    """dev's constants the function reads, the function itself, and a call to it."""
    constants = []
    for name in ("GHOSTTY_DIR", "DAEMON_DATA"):
        line = re.search(rf"^{name} = .*$", source, re.MULTILINE)
        assert line, f"{name} is not defined in ./dev"
        constants.append(line.group(0))
    start = source.index("fn assemble_daemon_data():")
    end = source.index("\n// ", start)
    return "\n".join(constants) + "\n" + source[start:end] + "\n\nassemble_daemon_data()\n"


def assemble(script: Path, checkout: Path) -> None:
    ran = subprocess.run(
        ["rad", str(script)], cwd=checkout, text=True, capture_output=True, timeout=60
    )
    assert ran.returncode == 0, (ran.stdout, ran.stderr)


def bundle_holds_only_tracked_files(source: str) -> None:
    """A release is built in a contributor's checkout, where ignored and untracked files collect."""
    assert not re.search(r"(rsync|cp -R)[^`]* extras/ \{contents\}", source), "a bundle copies extras/ whole"
    start = source.index("fn copy_tracked(")
    script_source = 'DAEMON_DATA = "data"\n' + source[start : source.index("\n// ", start)] + (
        '\ncopy_tracked("extras", "bundle/Resources")\ncopy_daemon_data("bundle/data")\n')
    with tempfile.TemporaryDirectory(prefix="zeno-dev-bundle-") as directory:
        checkout = Path(directory)
        tracked = ["extras/harnesses/a b/hook.py", "plugins/tour/init.lua"]
        for name in [*tracked, "data/bin/zeno", "data/plugins/tour/init.lua"]:
            (checkout / name).parent.mkdir(parents=True, exist_ok=True)
            (checkout / name).write_text(name)
        (checkout / tracked[0]).chmod(0o755)
        subprocess.run(["git", "init", "-q"], cwd=checkout, check=True)
        subprocess.run(["git", "add", *tracked], cwd=checkout, check=True)
        for stray in ("extras/.DS_Store", "extras/harnesses/a b/__pycache__/hook.pyc", "extras/scratch/notes",
                      "plugins/mine/init.lua", "data/plugins/mine/init.lua", "data/.DS_Store"):
            (checkout / stray).parent.mkdir(parents=True, exist_ok=True)
            (checkout / stray).write_text("stray")
        script = checkout / "copy.rad"
        script.write_text(script_source)
        assemble(script, checkout)
        copied = sorted(str(path.relative_to(checkout / "bundle")) for path in (checkout / "bundle").rglob("*") if path.is_file())
        assert copied == ["Resources/extras/harnesses/a b/hook.py", "data/bin/zeno", "data/plugins/tour/init.lua"], copied
        assert (checkout / "bundle/Resources" / tracked[0]).stat().st_mode & 0o111


def plugins_in(data: Path) -> list[str]:
    return sorted(entry.name for entry in (data / "plugins").iterdir())


def main() -> None:
    source = (REPO / "dev").read_text()
    bundle_holds_only_tracked_files(source)
    data_path = re.search(r'^DAEMON_DATA = "(.*)"$', source, re.MULTILINE).group(1)
    ghostty = re.search(r'^GHOSTTY_DIR = "(.*)"$', source, re.MULTILINE).group(1)
    # Worktrees share one libghostty through the build cache, so data kept under it is shared too,
    # and each checkout's build would overwrite the plugins of every other.
    assert not Path(data_path).is_relative_to(ghostty), (
        f"DAEMON_DATA ({data_path}) is inside GHOSTTY_DIR ({ghostty}), which worktrees share"
    )

    with tempfile.TemporaryDirectory(prefix="zeno-dev-data-") as directory:
        root = Path(directory)
        checkout = root / "checkout"
        for name in INPUTS:
            (checkout / name).parent.mkdir(parents=True, exist_ok=True)
            (checkout / name).write_text(f"{name}\n")
        for plugin in ("keep", "gone"):
            (checkout / "plugins" / plugin).mkdir(parents=True)
            (checkout / "plugins" / plugin / "init.lua").write_text(f"-- {plugin}\n")
        script = root / "assemble.rad"
        script.write_text(assemble_script(source))
        data = checkout / data_path

        assemble(script, checkout)
        assert plugins_in(data) == ["gone", "keep"], plugins_in(data)

        shutil.rmtree(checkout / "plugins" / "gone")
        (checkout / "plugins" / "keep").rename(checkout / "plugins" / "kept")
        assemble(script, checkout)
        assert plugins_in(data) == ["kept"], (
            f"the daemon data holds {plugins_in(data)} after plugins/ came to hold only kept/: "
            "a removed or renamed built-in plugin would still run in every daemon"
        )
        assert (data / "plugins" / "kept" / "init.lua").read_text() == "-- keep\n"

        unchanged = data.stat().st_ino
        assemble(script, checkout)
        assert data.stat().st_ino == unchanged, "an unchanged checkout replaced the directory"
        left = [entry.name for entry in data.parent.glob(f"{data.name}.*")]
        assert not left, f"staged copies were left beside the directory: {left}"

    print("dev data: the daemon data directory holds exactly the checkout's built-in plugins, and a bundle only tracked files")


if __name__ == "__main__":
    main()
