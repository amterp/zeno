#!/usr/bin/env python3
"""Hold the gate's launch check to its thresholds, without depending on how fast this machine is."""

import importlib
import sys
import tempfile
from pathlib import Path

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
launch = importlib.import_module("launch-time")


def a_quick_machine_gets_one_line():
    lines = launch.report(launch.SLOW_PROGRAM_MS - 1, launch.SLOW_SCRIPT_MS - 1, 45_000)
    assert len(lines) == 1, lines
    assert len(launch.report(None, 5, 0)) == 1


def a_slow_start_is_warned_about_with_its_cause():
    program = "\n".join(launch.report(28_000, 200, 586_793))
    assert "28.0 s" in program and "586,793" in program and "cargo clean" in program, program
    assert "syspolicyd" not in program, program
    script = "\n".join(launch.report(500, 2_700, 45_000))
    assert "2.7 s" in script and "syspolicyd" in script and "cargo clean" not in script, script
    both = "\n".join(launch.report(28_000, 2_700, 586_793))
    assert "cargo clean" in both and "syspolicyd" in both, both


def one_slow_start_is_not_a_slow_machine():
    took = iter([9_000, 300])
    assert launch.quickest(lambda: next(took), 1_000) == 300
    took = iter([9_000, 8_000])
    assert launch.quickest(lambda: next(took), 1_000) == 8_000
    assert launch.quickest(lambda: None, 1_000) is None


def a_copy_of_the_smallest_program_is_run_and_removed():
    with tempfile.TemporaryDirectory(prefix="muster-launch-time-") as directory:
        deps = Path(directory)
        said = deps / "said.txt"
        for name, padding in (("small-0a1b", ""), ("large-2c3d", "#" * 4096)):
            program = deps / name
            program.write_text(f'#!/bin/sh\necho "{name} $0 $*" >> "{said}"\n{padding}\n')
            program.chmod(0o755)
        (deps / "library-4e5f.rlib").write_text("")
        assert launch.program_ms(deps) >= 0
        ran = said.read_text().splitlines()
        assert len(ran) == 1 and ran[0].startswith("small-0a1b") and ran[0].endswith("--list"), ran
        assert str(deps / "small-0a1b") not in ran[0], "the program itself ran, not a copy of it"
        left = sorted(path.name for path in deps.iterdir())
        assert left == ["large-2c3d", "library-4e5f.rlib", "said.txt", "small-0a1b"], left


def a_directory_with_no_program_is_not_measured():
    with tempfile.TemporaryDirectory(prefix="muster-launch-time-") as directory:
        assert launch.program_ms(Path(directory)) is None


if __name__ == "__main__":
    a_quick_machine_gets_one_line()
    a_slow_start_is_warned_about_with_its_cause()
    one_slow_start_is_not_a_slow_machine()
    a_copy_of_the_smallest_program_is_run_and_removed()
    a_directory_with_no_program_is_not_measured()
    print("launch time: slow starts are warned about and quick ones are not")
