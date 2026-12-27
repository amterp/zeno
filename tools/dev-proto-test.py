#!/usr/bin/env python3
"""Run ./dev with --proto against stand-in tools so it stays scoped to Swift proto generation."""

import os
import subprocess
import tempfile
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent

SWIFT_STUB = """\
#!/bin/sh
echo "swift $*" >> "$RAN_FILE"
case "$*" in
  *--show-bin-path*)
    echo "$SWIFT_BIN"
    ;;
esac
"""

RUNNER_STUB = """\
#!/bin/sh
echo "runner $*" >> "$RAN_FILE"
shift
exec "$@"
"""

CARGO_STUB = """\
#!/bin/sh
echo "cargo $*" >> "$RAN_FILE"
"""

PROTOC_STUB = """\
#!/bin/sh
echo "protoc $*" >> "$RAN_FILE"
"""

PREPARE_STUB = """\
import os, sys
with open(os.environ["RAN_FILE"], "a") as f:
    f.write("prepare-checkout " + " ".join(sys.argv[1:]) + "\\n")
"""

PRE_COMMIT_STUB = """\
import os, sys
with open(os.environ["RAN_FILE"], "a") as f:
    f.write("pre-commit " + " ".join(sys.argv[1:]) + "\\n")
"""


def make_fixture(root: Path) -> tuple[Path, Path, Path]:
    checkout = root / "checkout"
    checkout.mkdir()
    ran_file = root / "ran.txt"
    ran_file.write_text("")

    bin_dir = root / "bin"
    bin_dir.mkdir()
    for name, body in (("swift", SWIFT_STUB), ("cargo", CARGO_STUB), ("protoc", PROTOC_STUB),
                       ("runner", RUNNER_STUB)):
        exe = bin_dir / name
        exe.write_text(body)
        exe.chmod(0o755)
    (bin_dir / "protoc-gen-swift").write_text("#!/bin/sh\n")
    (bin_dir / "protoc-gen-swift").chmod(0o755)

    tools = checkout / "tools"
    tools.mkdir()
    (tools / ("prepare-checkout" + ".py")).write_text(PREPARE_STUB)
    (tools / "pre-commit").write_text(PRE_COMMIT_STUB)

    (checkout / "proto").mkdir()
    (checkout / "proto" / "zeno.proto").write_text('syntax = "proto3";\n')

    # Files needed when --proto is combined with -b (deps + keycodes + staging).
    pin = "0123456789abcdef0123456789abcdef01234567"
    (checkout / "deps").mkdir()
    (checkout / "deps" / "ghostty.pin").write_text(pin + "\n")
    for rel in (
        "crates/zeno-core/src/input/key.rs",
        "crates/zeno-vt/src/key_mapping.rs",
        "Sources/ZenoMac/KeyNames.generated.swift",
    ):
        path = checkout / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(f"// generated from {pin}\n")

    terminfo = checkout / "deps" / "ghostty" / "zig-out" / "share" / "terminfo"
    for rel in ("78/xterm-ghostty", "67/ghostty", "ghostty.terminfo"):
        path = terminfo / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("ti")
    shell_int = checkout / "deps" / "ghostty" / "src" / "shell-integration"
    for rel in ("bash/ghostty.bash", "zsh/ghostty-integration", "fish/vendor_conf.d/ghostty.fish"):
        path = shell_int / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("si")
    (checkout / "deps" / "ghostty" / "LICENSE").write_text("MIT")
    (checkout / "licenses").mkdir()
    (checkout / "licenses" / "GPL-3.0.txt").write_text("GPL")
    pkg_bin = checkout / "packaging" / "zeno-daemon-data" / "bin"
    pkg_bin.mkdir(parents=True)
    for name in ("ghostty", "zeno", "zeno-open"):
        (pkg_bin / name).write_text("#!/bin/sh\n")
    (checkout / "packaging" / "zeno-daemon-data" / "README.md").write_text("readme")
    (checkout / "plugins").mkdir()
    (checkout / "plugins" / "stub.lua").write_text("")
    (checkout / "extras").mkdir()
    (checkout / "extras" / "stub.txt").write_text("")
    debug = checkout / "target" / "debug"
    debug.mkdir(parents=True)
    for name in ("zeno-bridge", "zeno", "zeno-daemon"):
        (debug / name).write_text("bin")

    return checkout, bin_dir, ran_file


def run_dev(checkout: Path, bin_dir: Path, ran_file: Path, *flags: str, runner: str = "") -> tuple[subprocess.CompletedProcess, list[str]]:
    ran_file.write_text("")
    env = {
        **os.environ,
        "PATH": f"{bin_dir}:{os.environ['PATH']}",
        "RAN_FILE": str(ran_file),
        "SWIFT_BIN": str(bin_dir),
        "GIT_CONFIG_COUNT": "1",
        "GIT_CONFIG_KEY_0": "zeno.swift-runner",
        "GIT_CONFIG_VALUE_0": runner,
    }
    res = subprocess.run(
        ["rad", str(REPO / "dev"), *flags],
        cwd=checkout,
        env=env,
        text=True,
        capture_output=True,
        timeout=60,
    )
    return res, ran_file.read_text().splitlines()


def expect(holds: bool, res: subprocess.CompletedProcess, ran: list[str], msg: str = "") -> None:
    assert holds, f"{msg}\nexit {res.returncode}\nran={ran}\nstdout:\n{res.stdout}\nstderr:\n{res.stderr}"


def proto_alone_fetches_libghostty_and_regenerates_only() -> None:
    with tempfile.TemporaryDirectory(prefix="zeno-dev-proto-") as directory:
        checkout, bin_dir, ran_file = make_fixture(Path(directory))
        res, ran = run_dev(checkout, bin_dir, ran_file, "--proto")
        expect(res.returncode == 0, res, ran, "--proto should succeed")
        expected = [
            "prepare-checkout build-dirs",
            "pre-commit install",
            "prepare-checkout libghostty",
            "swift build --show-bin-path",
            "swift build --product protoc",
            "swift build --product protoc-gen-swift",
            f"protoc --plugin=protoc-gen-swift={bin_dir}/protoc-gen-swift "
            "--swift_out=Sources/ZenoMac/Generated --proto_path=proto proto/zeno.proto",
        ]
        expect(ran == expected, res, ran, f"expected only proto steps:\n  want={expected}\n  got ={ran}")
        expect(not (checkout / "deps" / "zeno-daemon-data").exists(), res, ran, "--proto should not assemble daemon data")
        stamp = checkout / "Sources" / "ZenoMac" / "Generated" / ".proto.sha256"
        expect(stamp.exists() and len(stamp.read_text().strip()) == 64, res, ran, "proto stamp should be written")

        # Running --proto again with a current stamp still regenerates.
        res2, ran2 = run_dev(checkout, bin_dir, ran_file, "--proto")
        expect(res2.returncode == 0, res2, ran2, "second --proto should succeed")
        expect(ran2 == expected, res2, ran2, "--proto should regenerate even when stamp is current")


def proto_with_build_regenerates_once_and_skips_test_and_lint() -> None:
    with tempfile.TemporaryDirectory(prefix="zeno-dev-proto-build-") as directory:
        checkout, bin_dir, ran_file = make_fixture(Path(directory))
        res, ran = run_dev(checkout, bin_dir, ran_file, "--proto", "-b", "--host-only")
        expect(res.returncode == 0, res, ran, "--proto -b --host-only should succeed")
        protoc_calls = [line for line in ran if line.startswith("protoc ")]
        libghostty_calls = [line for line in ran if line == "prepare-checkout libghostty"]
        expect(len(protoc_calls) == 1, res, ran, f"expected 1 protoc call, got {protoc_calls}")
        expect(len(libghostty_calls) == 1, res, ran, f"expected 1 libghostty call, got {libghostty_calls}")
        expect("cargo build --workspace --all-targets" in ran, res, ran, "build should run cargo build")
        expect("swift build" in ran, res, ran, "build should run swift build")
        expect(not any("cargo clippy" in line or "cargo fmt" in line for line in ran), res, ran, "lint should not run")
        expect(not any("test" in line for line in ran), res, ran, "tests should not run")


def a_swift_runner_starts_every_build_and_no_question() -> None:
    with tempfile.TemporaryDirectory(prefix="zeno-dev-proto-runner-") as directory:
        checkout, bin_dir, ran_file = make_fixture(Path(directory))
        res, ran = run_dev(checkout, bin_dir, ran_file, "--proto", "-b", "--host-only", runner=" runner\t-- \n")
        expect(res.returncode == 0, res, ran, "a build under a runner should succeed")
        held = [line for line in ran if line.startswith("runner ")]
        expected = [
            "runner -- swift build --product protoc",
            "runner -- swift build --product protoc-gen-swift",
            "runner -- swift build",
        ]
        expect(held == expected, res, ran, f"expected the runner before each build, got {held}")
        for line in held:
            expect(ran[ran.index(line) + 1] == line.removeprefix("runner -- "), res, ran, f"{line} started nothing")


def main() -> None:
    proto_alone_fetches_libghostty_and_regenerates_only()
    proto_with_build_regenerates_once_and_skips_test_and_lint()
    a_swift_runner_starts_every_build_and_no_question()
    print("ok: dev-proto")


if __name__ == "__main__":
    main()
