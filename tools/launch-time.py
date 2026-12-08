#!/usr/bin/env python3
"""Time how long this machine takes to start a program, before the gate starts thousands.

A gate that ran on an idle machine failed three times over nine hours because every program in
target/debug/deps took 25 seconds to start: the directory held 587,000 files. Nothing said so.

Two programs are started, each from a file made for the purpose, because a program that ran a
moment ago starts quickly whatever is wrong. One is a copy of a small test program, made in
target/debug/deps, whose time grows with that directory. The other is a shell script, which takes
only as long as macOS's check of a new executable.

Prints one line saying how long each took, and a warning after it when either is slow. Never fails.

Usage: tools/launch-time.py
"""

import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

DEPS = Path("target/debug/deps")
SCRATCH = Path("target/gate")

# Measured on a 10-core Mac at a load of 11, with 45,000 files in target/debug/deps: 500 to 630 ms
# for the program and 210 to 280 ms for the script, on a machine whose tests were passing.
SLOW_PROGRAM_MS = 2000
SLOW_SCRIPT_MS = 1000
# One slow start can be a busy moment. Both being slow is the machine.
ATTEMPTS = 2
GIVE_UP_SECONDS = 60


def smallest_program(deps):
    """The smallest executable cargo left in `deps`, whose names end in a hash and no extension."""
    programs = [
        (entry.stat().st_size, entry.path)
        for entry in os.scandir(deps)
        if "." not in entry.name and entry.is_file() and os.access(entry.path, os.X_OK)
    ]
    return Path(min(programs)[1]) if programs else None


def start_ms(program, *arguments):
    began = time.monotonic()
    try:
        subprocess.run(
            [str(program.absolute()), *arguments],
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            timeout=GIVE_UP_SECONDS,
        )
    except subprocess.TimeoutExpired:
        pass
    return round((time.monotonic() - began) * 1000)


def program_ms(deps):
    program = smallest_program(deps)
    if program is None:
        return None
    copy = deps / f"launch-time-{os.getpid()}-{time.time_ns()}"
    shutil.copy2(program, copy)
    try:
        return start_ms(copy, "--list")
    finally:
        copy.unlink()


def script_ms(directory):
    directory.mkdir(parents=True, exist_ok=True)
    script = directory / f"launch-time-{os.getpid()}-{time.time_ns()}"
    script.write_text("#!/bin/sh\nexit 0\n")
    script.chmod(0o755)
    try:
        return start_ms(script)
    finally:
        script.unlink()


def quickest(measure, slow_ms):
    quickest_ms = None
    for _ in range(ATTEMPTS):
        took_ms = measure()
        if took_ms is None or took_ms < slow_ms:
            return took_ms
        quickest_ms = took_ms if quickest_ms is None else min(quickest_ms, took_ms)
    return quickest_ms


def shown(ms):
    if ms is None:
        return "not measured"
    return f"{ms} ms" if ms < 1000 else f"{ms / 1000:.1f} s"


def report(program, script, deps_files):
    """The line that says how long a start took, and the warning after it if that is slow."""
    lines = [f"starting a program: {shown(program)} in target/debug/deps, {shown(script)} for a new script"]
    slow_program = program is not None and program >= SLOW_PROGRAM_MS
    slow_script = script >= SLOW_SCRIPT_MS
    if not slow_program and not slow_script:
        return lines
    lines += [
        "This machine is slow to start programs. Tests that start a daemon or an agent may time out",
        "with nothing wrong in the code.",
    ]
    if slow_program:
        lines += [
            f"  A program in target/debug/deps should start in under {shown(SLOW_PROGRAM_MS)}. That directory holds",
            f"  {deps_files:,} files, and starting slows as it grows: cargo clean --profile dev empties it.",
        ]
    if slow_script:
        lines += [
            f"  A new script should start in under {shown(SLOW_SCRIPT_MS)}. macOS checks every executable file the first",
            "  time it runs, and that check is backed up: see whether syspolicyd or XprotectService is",
            "  busy with ./dev --doctor, and what else is building here.",
        ]
    return lines


def main():
    if not DEPS.is_dir():
        sys.exit(0)
    program = quickest(lambda: program_ms(DEPS), SLOW_PROGRAM_MS)
    script = quickest(lambda: script_ms(SCRATCH), SLOW_SCRIPT_MS)
    print("\n".join(report(program, script, sum(1 for _ in os.scandir(DEPS)))))


if __name__ == "__main__":
    main()
