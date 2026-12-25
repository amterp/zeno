#!/usr/bin/env python3
"""What tools/linux-run/ready and run make of docker, with a stand-in for docker."""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
ARM = "aarch64-unknown-linux-musl"
DOCKER = r"""#!/bin/sh
echo "$(echo "$*" | tr '\n' ' ')" >> "$FAKES/log"
if [ "$1" = "$STUCK" ]; then
    echo $$ > "$FAKES/stuck"
    exec sleep 600
fi
if [ "$1" = "$BROKEN" ]; then
    echo "docker says no" >&2
    exit 1
fi
case "$1" in
info) echo "${ARCHITECTURE:-aarch64}" ;;
create) echo made ;;
cp) tar -tf - > "$FAKES/copied" ;;
start) exit 42 ;;
esac
"""


class Ready(unittest.TestCase):
    def setUp(self) -> None:
        scratch = tempfile.TemporaryDirectory(prefix="zeno-linux-ready-")
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name).resolve()
        self.checkout, self.fakes, self.bin = (self.root / name for name in ("checkout", "fakes", "bin"))
        self.tools = self.checkout / "tools/linux-run"
        for directory in (self.tools, self.fakes, self.bin):
            directory.mkdir(parents=True)
        for name in ("run", "ready", "Dockerfile"):
            shutil.copy2(HERE / name, self.tools / name)
        ready = (HERE / "ready").read_text()
        for limit in ("ANSWERS_SECONDS = 30", "STARTS_SECONDS = 60"):
            self.assertIn(limit, ready)
            ready = ready.replace(limit, limit.split(" = ")[0] + " = 2")
        (self.tools / "ready").write_text(ready)
        self.stand_in("docker", DOCKER)

    def stand_in(self, name: str, text: str) -> None:
        (self.bin / name).write_text(text)
        (self.bin / name).chmod(0o755)

    def run_tool(self, name: str, *args: str, **environment: str) -> subprocess.CompletedProcess[str]:
        (self.fakes / "log").write_text("")
        env = {**os.environ, "PATH": f"{self.bin}:{os.environ['PATH']}", "FAKES": str(self.fakes),
               "STUCK": "", "BROKEN": "", "PWD": str(self.checkout), **environment}
        return subprocess.run([self.tools / name, *args], cwd=self.checkout, env=env, text=True, capture_output=True, timeout=60)

    def calls(self) -> list[str]:
        return [line.split()[0] for line in (self.fakes / "log").read_text().splitlines()]

    def test_it_names_the_target_once_a_container_has_started(self) -> None:
        for architecture, target in (("aarch64", ARM), ("x86_64", "x86_64-unknown-linux-musl")):
            ran = self.run_tool("ready", ARCHITECTURE=architecture)
            self.assertEqual((ran.returncode, ran.stdout), (0, f"{target}\n"), ran.stderr)
            self.assertEqual(self.calls()[-1], "run")

    def test_a_docker_that_hangs_is_reported_and_left_waiting_for_nothing(self) -> None:
        for call, said in (("info", "did not answer"), ("run", "did not start a container")):
            ran = self.run_tool("ready", STUCK=call)
            self.assertEqual((ran.returncode, ran.stdout), (1, ""))
            for words in ("Docker Desktop is stuck", said, "Impact:", "Restart Docker Desktop"):
                self.assertIn(words, ran.stderr)
            stuck = int((self.fakes / "stuck").read_text())
            deadline = time.monotonic() + 10
            while subprocess.run(["ps", "-p", str(stuck)], capture_output=True).returncode == 0:
                self.assertLess(time.monotonic(), deadline, "the docker command it gave up on still runs")
                time.sleep(0.05)

    def test_what_docker_says_is_passed_on(self) -> None:
        for call, said in (("info", "open -a Docker"), ("run", "could not start a container")):
            ran = self.run_tool("ready", BROKEN=call)
            self.assertEqual(ran.returncode, 1)
            for words in (said, "docker says no", "Impact:"):
                self.assertIn(words, ran.stderr)

    def test_a_checkout_on_another_volume_is_refused_unmounted(self) -> None:
        # `pwd -P` is what says where the checkout is, and no test may make a volume.
        script = (self.tools / "run").read_text()
        self.assertIn('$(cd "$root" && pwd -P)" in', script)
        (self.tools / "run").write_text(script.replace("$(uname) $(cd \"$root\" && pwd -P)", "Darwin /Volumes/drive/zeno", 1))
        ran = self.run_tool("ready")
        self.assertEqual(ran.returncode, 1)
        self.assertIn("on another volume", ran.stderr)
        self.assertNotIn("Docker could not", ran.stderr)
        self.assertEqual(self.calls(), ["info"])

    def test_a_linked_target_is_copied_in_and_never_mounted(self) -> None:
        cache = self.root / "cache"
        debug = cache / ARM / "debug"
        (debug / "deps").mkdir(parents=True)
        for name in ("deps/tests", "deps/other", "zeno-daemon"):
            (debug / name).write_text("")
        (self.checkout / "target").symlink_to(cache)
        ran = self.run_tool("run", "linux/arm64", f"{self.checkout}/target/{ARM}/debug/deps/tests")
        self.assertEqual(ran.returncode, 42, ran.stderr)
        self.assertEqual((self.fakes / "copied").read_text().split(), [
            f"{ARM}/", f"{ARM}/debug/", f"{ARM}/debug/deps/", f"{ARM}/debug/deps/tests", f"{ARM}/debug/zeno-daemon"])
        self.assertNotIn(str(cache), (self.fakes / "log").read_text())
        self.assertEqual(self.calls()[-3:], ["create", "cp", "start"])

    def test_a_container_that_could_not_be_filled_is_removed(self) -> None:
        cache = self.root / "cache"
        (cache / ARM / "debug/deps").mkdir(parents=True)
        (cache / ARM / "debug/deps/tests").write_text("")
        (self.checkout / "target").symlink_to(cache)
        ran = self.run_tool("run", "linux/arm64", f"{self.checkout}/target/{ARM}/debug/deps/tests", BROKEN="cp")
        self.assertNotEqual(ran.returncode, 0)
        self.assertIn("docker says no", ran.stderr)
        self.assertEqual(self.calls()[-2:], ["cp", "rm"])


if __name__ == "__main__":
    unittest.main(argv=[sys.argv[0], *sys.argv[1:]])
