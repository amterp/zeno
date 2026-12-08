#!/usr/bin/env python3
"""Exercise dev's target/debug/deps counting, pruning, and red-suite warning without building."""

import os
import re
import subprocess
import tempfile
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent


def extract_helpers(source: str) -> str:
    start = source.index("fn debug_deps_count(")
    end = source.index("// What this repo's own tooling has left running,")
    deps_fns = source[start:end]

    explain_start = source.index("fn explain_red_run(")
    explain_end = source.index("// The highest one-minute load")
    explain_fn = source[explain_start:explain_end]
    return deps_fns + "\n" + explain_fn


def run_rad(script_path: Path, cwd: Path, env: dict[str, str]) -> subprocess.CompletedProcess:
    return subprocess.run(
        ["rad", str(script_path)],
        cwd=cwd,
        env=env,
        text=True,
        capture_output=True,
        timeout=60,
    )


def main() -> None:
    source = (REPO / "dev").read_text()
    assert re.search(r"^DEBUG_DEPS_MAX_FILES\s*=\s*\d+", source, re.MULTILINE), (
        "DEBUG_DEPS_MAX_FILES constant not found in ./dev"
    )
    helpers = extract_helpers(source)

    with tempfile.TemporaryDirectory(prefix="muster-dev-deps-") as directory:
        root = Path(directory)
        checkout = root / "checkout"
        external_target = root / "external-target"
        deps = external_target / "debug" / "deps"
        deps.mkdir(parents=True)
        checkout.mkdir()
        (checkout / "target").symlink_to(external_target)

        # Fake `cargo` on PATH that removes target/debug when called with `clean --profile dev`.
        bin_dir = root / "bin"
        bin_dir.mkdir()
        fake_cargo = bin_dir / "cargo"
        fake_cargo.write_text(
            "#!/bin/sh\n"
            'if [ "$1" = "clean" ] && [ "$2" = "--profile" ] && [ "$3" = "dev" ]; then\n'
            '    rm -rf target/debug\n'
            "    exit 0\n"
            "fi\n"
            "exit 1\n"
        )
        fake_cargo.chmod(0o755)
        env = dict(os.environ)
        env["PATH"] = f"{bin_dir}:{env.get('PATH', '')}"

        # Populate 5 files inside the symlinked target/debug/deps.
        for i in range(5):
            (deps / f"artifact-{i}").write_text("")

        # Stubs required by explain_red_run.
        stubs = (
            'GATE_LOAD = ""\n'
            "DEBUG_DEPS_MAX_FILES = 4\n"
            "fn report_steps():\n    pass\n"
            "fn report_tests():\n    pass\n"
            "fn peak_load(samples, start):\n    return start\n"
        )

        # 1. Count through symlink and verify explain_red_run warns even at low load.
        check_script = root / "check.rad"
        check_script.write_text(
            stubs
            + helpers
            + '\nprint("COUNT=" + str(debug_deps_count(".")))\n'
            + 'explain_red_run(["the Rust suite"], [], 8, 1.0)\n'
        )
        res = run_rad(check_script, checkout, env)
        assert res.returncode == 0, (res.stdout, res.stderr)
        assert "COUNT=5" in res.stdout, res.stdout
        assert "target/debug/deps holds 5 files" in res.stderr, res.stderr

        # 2. Prune when at/above threshold: announces, clears target/debug, prints elapsed time.
        prune_script = root / "prune.rad"
        prune_script.write_text(stubs + helpers + "\nprune_debug_deps()\n")
        res = run_rad(prune_script, checkout, env)
        assert res.returncode == 0, (res.stdout, res.stderr)
        assert "target/debug/deps has 5 files" in res.stdout, res.stdout
        assert "cleared debug profile in " in res.stdout, res.stdout
        assert not (external_target / "debug").exists(), "target/debug should have been cleared"

        # 3. Below threshold: does not prune.
        deps.mkdir(parents=True)
        for i in range(3):
            (deps / f"artifact-{i}").write_text("")
        res = run_rad(prune_script, checkout, env)
        assert res.returncode == 0, (res.stdout, res.stderr)
        assert "cleared debug profile" not in res.stdout, res.stdout
        assert len(list(deps.iterdir())) == 3

    print("dev deps: symlink counting, pruning, and red-suite warning work")


if __name__ == "__main__":
    main()
