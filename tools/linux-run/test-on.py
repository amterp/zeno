#!/usr/bin/env python3
"""Run the Linux tests on "another machine" that is this one, with stand-ins for ssh, docker and sudo.

Both ends are real processes, so this holds them to what each leaves behind when a run is stopped.
"""

import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import traceback
from concurrent.futures import ThreadPoolExecutor
from functools import partial
from pathlib import Path

HERE = Path(__file__).resolve().parent
PATIENCE_SECONDS = 120
TARGET = "x86_64-unknown-linux-musl"

STANDINS = {
    # Takes options and a host, and carries a command's input and output as sshd does: the command goes
    # on when this is killed, with nobody at either end. SLOW_SSH stops part way through its input.
    "ssh": """\
#!/usr/bin/env python3
import os, subprocess, sys, threading
arguments = sys.argv[1:]
host, command = arguments[arguments.index("--") + 1:]
fake = os.environ["FAKE"]
if os.path.exists(fake + "/unreachable"):
    print(f"ssh: connect to host {host} port 22: Operation timed out", file=sys.stderr)
    sys.exit(255)
env = {name: value for name, value in os.environ.items() if name != "RUST_LOG"}
remote = subprocess.Popen(
    ["sh", "-c", command], env=env, start_new_session=True,
    stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
if "uname" not in command:
    with open(fake + "/ssh.pid", "w") as file:
        file.write(str(os.getpid()))
slow = "uname" not in command and os.environ.get("SLOW_SSH")
def carry():
    sent = 0
    while data := os.read(0, 60_000):
        if slow and sent:
            open(fake + "/copying", "w").close()
            continue
        try:
            os.write(remote.stdin.fileno(), data)
        except BrokenPipeError:
            return
        sent += len(data)
    remote.stdin.close()
threading.Thread(target=carry, daemon=True).start()
while data := os.read(remote.stdout.fileno(), 60_000):
    os.write(1, data)
os._exit(remote.wait())
""",
    "uname": '#!/bin/sh\ncat "$FAKE/uname"\n',
    "sudo": """\
#!/bin/sh
shift
if [ "$1" = dockerd ] && [ -e "$FAKE/slow-sudo" ]; then
    touch "$FAKE/starting"
    sleep 3
fi
exec "$@"
""",
    "pgrep": "#!/bin/sh\nexit 1\n",
    "dockerd": """\
#!/usr/bin/env python3
import os, pathlib, signal, sys, time
fake = pathlib.Path(os.environ["FAKE"])
if (fake / "dockerd-fails").exists():
    sys.exit("failed to start daemon: no such storage driver")
pidfile = pathlib.Path(sys.argv[sys.argv.index("--pidfile") + 1])
if (fake / "slow-dockerd").exists():
    # What started it passes on what it is told, as sudo does, too soon for it to hear.
    if child := os.fork():
        signal.signal(signal.SIGTERM, lambda *_: os.kill(child, signal.SIGTERM))
        os.wait()
        sys.exit(0)
    pidfile.touch()
    (fake / "starting").touch()
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    time.sleep(2)
def stop(*_):
    (fake / "docker-up").unlink(missing_ok=True)
    sys.exit(0)
# Before it says its pid, because what reads that tells it to stop once and not again.
signal.signal(signal.SIGTERM, stop)
pidfile.write_text(str(os.getpid()))
(fake / "dockerd-started").touch()
(fake / "docker-up").touch()
while True:
    time.sleep(0.1)
""",
    # A container is a process in a session of its own, which outlives a client that is killed.
    "docker": """\
#!/usr/bin/env python3
import os, pathlib, signal, subprocess, sys
fake = pathlib.Path(os.environ["FAKE"])
containers = fake / "containers"
containers.mkdir(exist_ok=True)
verb, arguments = sys.argv[1], sys.argv[2:]
if verb == "info":
    sys.exit(0 if (fake / "docker-up").exists() else "Cannot connect to the Docker daemon")
if verb == "ps":
    wanted = arguments[arguments.index("--filter") + 1].removeprefix("label=")
    for path in containers.iterdir():
        if path.read_text() == wanted:
            print(path.name)
if verb == "rm":
    for name in arguments[1:]:
        os.killpg(int(name), signal.SIGKILL)
        (containers / name).unlink()
if verb == "run":
    label = arguments[arguments.index("--label") + 1]
    root, mount = arguments[arguments.index("-v") + 1].split(":")
    command = arguments[arguments.index("linux-run") + 1:]
    command[0] = command[0].replace(mount, root, 1)
    # It starts its program only once it is listed, as docker lists a container before starting it:
    # otherwise a client killed in between would leave one that nothing can find.
    wait = 'until [ -e "$0/$$" ]; do sleep 0.01; done; exec sh "$@"'
    container = subprocess.Popen(["sh", "-c", wait, containers, *command], start_new_session=True)
    entry = containers / str(container.pid)
    if not (fake / "deaf-docker").exists():
        signal.signal(signal.SIGTERM, lambda *_: os.killpg(container.pid, signal.SIGTERM))
    else:
        signal.signal(signal.SIGTERM, signal.SIG_DFL)
    listing = fake / f"listing-{container.pid}"
    listing.write_text(label)
    listing.rename(entry)
    status = container.wait()
    entry.unlink(missing_ok=True)
    sys.exit(status if status >= 0 else 128 - status)
""",
}

# Both test binaries: FAKE/failing fails the daemon's, and FAKE/hold keeps either running.
TEST_BINARY = """\
#!/bin/sh
echo "running 2 tests"
echo "checkout says $(cat "$CHECKOUT_FILE")"
echo "RUST_LOG is ${RUST_LOG:-unset}"
if [ -e "$FAKE/hold" ]; then
    echo $$ > "$FAKE/test.pid"
    while :; do sleep 0.1; done
fi
if [ -e "$FAKE/failing" ] && [ "${0##*/}" = daemon-1 ]; then
    echo "test one ... FAILED"
    echo "test result: FAILED. 1 passed; 1 failed; 0 ignored;"
    exit 101
fi
echo "test result: ok. 2 passed; 0 failed; 0 ignored;"
"""

BUILD_TESTS = """\
#!/usr/bin/env python3
import os, sys, tarfile, pathlib
target, tarball = sys.argv[1:]
if os.path.exists(os.environ["FAKE"] + "/unbuildable"):
    sys.exit(1)
# Not resolved, since it is a link to a file outside the checkout.
repo = pathlib.Path(os.path.abspath(__file__)).parents[2]
manifest = pathlib.Path("target", target, "linux-run-manifest")
binaries = [pathlib.Path("target", target, "debug/deps", name) for name in ("daemon-1", "msg-1")]
lines = [f"root\\t{repo}"]
for binary in binaries:
    (repo / binary).parent.mkdir(parents=True, exist_ok=True)
    (repo / binary).write_text((repo / "test-binary").read_text())
    (repo / binary).chmod(0o755)
    lines.append(f"test\\tcrates/muster-daemon\\t{binary}\\t-p muster-daemon --test {binary.name[:-2]}")
(repo / manifest).write_text("\\n".join(lines))
with tarfile.open(tarball, "w:gz") as tar:
    for path in (*binaries, manifest):
        tar.add(repo / path, arcname=str(path))
"""


# One copy of the stand-ins for every check: macOS scans a new executable before it first runs it, one at
# a time.
COMMANDS = tempfile.TemporaryDirectory(prefix="muster-on-commands-")
for name, text in {**STANDINS, "build-tests": BUILD_TESTS}.items():
    Path(COMMANDS.name, name).write_text(text)
    Path(COMMANDS.name, name).chmod(0o755)


def until(what, ready):
    deadline = time.monotonic() + PATIENCE_SECONDS
    while not (found := ready()):
        assert time.monotonic() < deadline, f"never: {what}"
        time.sleep(0.02)
    return found


def alive(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    return True


class Machines:
    """A checkout here, and the same machine again as the host it runs tests on."""

    def __init__(self, docker_up=True):
        self.directory = tempfile.TemporaryDirectory(prefix="muster-on-")
        self.root = Path(self.directory.name).resolve()
        self.fake = self.root / "fake"
        self.there = self.root / "there"
        checkout = self.checkout = self.root / "checkout"
        tools = checkout / "tools/linux-run"
        for made in (self.fake, self.there, tools, checkout / "crates/muster-daemon"):
            made.mkdir(parents=True)
        for name in ("on", "host.py", "ci", "run", "Dockerfile"):
            shutil.copy2(HERE / name, tools / name)
        for name in ("failed_tests.py", "gate-report.py"):
            shutil.copy2(HERE.parent / name, tools.parent / name)
        (tools / "build-tests").symlink_to(Path(COMMANDS.name, "build-tests"))
        (checkout / "test-binary").write_text(TEST_BINARY)
        (checkout / "crates/muster-daemon/file").write_text("committed")
        (checkout / ".gitignore").write_text("target\n")
        # Past what a pipe and this test's slow ssh will hold, so that a copy can be caught half done.
        (checkout / "large").write_bytes(os.urandom(2_000_000))
        self.env = os.environ | {
            "PATH": f"{COMMANDS.name}:{os.environ['PATH']}", "FAKE": str(self.fake), "TMPDIR": str(self.there),
            "CHECKOUT_FILE": "file", "GIT_CONFIG_GLOBAL": os.devnull,
        }
        self.env.pop("RUST_LOG", None)
        for arguments in (("init", "-q"), ("add", ".")):
            subprocess.run(["git", *arguments], cwd=checkout, env=self.env, check=True)
        self.set("uname", "Linux x86_64\n")
        if docker_up:
            self.set("docker-up")
        self.process = None

    def __enter__(self):
        return self

    def __exit__(self, *_):
        for pid in self.running():
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        if self.process:
            self.process.wait()
            self.process.stdout.close()
        self.directory.cleanup()

    def set(self, name, text=""):
        (self.fake / name).write_text(text)

    def running(self):
        """Every process that this run started, on either machine."""
        listed = subprocess.run(
            ["ps", "-axo", "pid=,command="], stdout=subprocess.PIPE, text=True, check=True).stdout
        return [int(line.split()[0]) for line in listed.splitlines() if str(self.root) in line]

    def start(self, **env):
        self.process = subprocess.Popen(
            [sys.executable, self.checkout / "tools/linux-run/on", "elsewhere"], cwd=self.checkout, env=self.env | env,
            text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, start_new_session=True)

    def signal(self, number):
        """As a person's Ctrl-C arrives, at everything in the terminal, or as kill sends it, at one."""
        if number == signal.SIGINT:
            os.killpg(self.process.pid, number)
        else:
            self.process.send_signal(number)

    def finish(self):
        said, _ = self.process.communicate(timeout=PATIENCE_SECONDS)
        return self.process.returncode, said

    def run(self, **env):
        self.start(**env)
        return self.finish()

    def started(self, marker):
        until(marker, (self.fake / marker).exists)

    def left(self):
        """What a run has left on the other machine."""
        containers = self.fake / "containers"
        return [
            *self.running(),
            *(path for path in self.there.iterdir() if path.suffix != ".lock"),
            *(containers.iterdir() if containers.exists() else ()),
        ]

    def nothing_is_left(self, docker_was_up):
        """Which the other machine may take a moment over, when there is nobody to wait for it."""
        try:
            until("everything gone", lambda: not self.left())
        except AssertionError:
            raise AssertionError(f"never gone: {self.left()}") from None
        assert (self.fake / "docker-up").exists() == docker_was_up


def a_green_run():
    with Machines() as machines:
        (machines.checkout / "crates/muster-daemon/file").write_text("changed since")
        code, said = machines.run(RUST_LOG="debug")
        assert code == 0, said
        assert "checkout says changed since" in said, said
        assert "RUST_LOG is debug" in said, said
        assert "test result: ok. 2 passed" in said
        assert not (machines.fake / "dockerd-started").exists()
        machines.nothing_is_left(docker_was_up=True)


def a_failing_test_ends_as_cargo_ends():
    with Machines() as machines:
        machines.set("failing")
        code, said = machines.run()
        assert code == 1, said
        assert "test one ... FAILED" in said
        assert said.rstrip().endswith("error: 1 target failed:\n    `-p muster-daemon --test daemon`"), said
        machines.nothing_is_left(docker_was_up=True)


def docker_that_was_not_running_runs_for_the_tests():
    with Machines(docker_up=False) as machines:
        code, said = machines.run()
        assert code == 0 and "starting it for this run" in said, said
        assert (machines.fake / "dockerd-started").exists()
        machines.nothing_is_left(docker_was_up=False)


def a_step_that_fails_is_named():
    for standin, text, expected, built in (
        ("unreachable", "", "could not reach elsewhere", False),
        ("uname", "MINGW64_NT-10.0 x86_64\n", "elsewhere is MINGW64_NT-10.0", False),
        ("unbuildable", "", "tests did not build", False),
        ("dockerd-fails", "", "could not start docker:\nfailed to start daemon", True),
    ):
        with Machines(docker_up=standin != "dockerd-fails") as machines:
            machines.set(standin, text)
            code, said = machines.run()
            assert code == 1 and expected in said, (standin, code, said)
            assert (machines.checkout / "target" / f"linux-tests-{TARGET}.tar.gz").exists() == built
            machines.nothing_is_left(docker_was_up=standin != "dockerd-fails")


def a_machine_without_docker_is_refused():
    with Machines() as machines:
        bare = machines.root / "bare"
        bare.mkdir()
        for name in ("ssh", "uname"):
            shutil.copy2(Path(COMMANDS.name, name), bare)
        python = Path(sys.executable).parent
        # No docker on it, whatever this machine has.
        path = f"{bare}:{python}:/usr/bin:/bin:/usr/sbin:/sbin"
        code, said = machines.run(PATH=path)
        assert code == 1 and "elsewhere has no docker" in said, said


def stopping_it_here_stops_it_there(number, docker_up, deaf=False):
    with Machines(docker_up) as machines:
        machines.set("hold")
        if deaf:
            machines.set("deaf-docker")
        machines.start()
        machines.started("test.pid")
        test = int(until("the test says its pid", (machines.fake / "test.pid").read_text))
        assert alive(test)
        machines.signal(number)
        if number == signal.SIGKILL:
            machines.process.wait()
        else:
            code, said = machines.finish()
            assert code == 130 and "nothing of it is left on elsewhere" in said, (code, said)
        until("the test ends", lambda: not alive(test))
        machines.nothing_is_left(docker_was_up=docker_up)


def stopping_a_copy_leaves_nothing(number):
    with Machines() as machines:
        machines.start(SLOW_SSH="1")
        machines.started("copying")
        machines.signal(number)
        if number == signal.SIGKILL:
            machines.process.wait()
        else:
            code, said = machines.finish()
            assert code == 130, (code, said)
        machines.nothing_is_left(docker_was_up=True)


def stopping_docker_as_it_starts_leaves_none(how):
    with Machines(docker_up=False) as machines:
        machines.set(how)
        machines.start()
        machines.started("starting")
        machines.signal(signal.SIGINT)
        code, said = machines.finish()
        assert code == 130 and "nothing of it is left on elsewhere" in said, (code, said)
        machines.nothing_is_left(docker_was_up=False)


def a_lost_connection_is_not_a_red_test():
    with Machines(docker_up=False) as machines:
        machines.set("hold")
        machines.start()
        machines.started("test.pid")
        os.kill(int((machines.fake / "ssh.pid").read_text()), signal.SIGKILL)
        code, said = machines.finish()
        assert code == 1 and "connection to elsewhere was lost" in said, (code, said)
        machines.nothing_is_left(docker_was_up=False)


def two_runs_take_turns():
    with Machines() as machines:
        machines.set("hold")
        machines.start()
        machines.started("test.pid")
        first = machines.process
        (machines.fake / "hold").unlink()
        machines.start()
        for line in machines.process.stdout:
            if "another run has this machine" in line:
                break
        else:
            raise AssertionError("the second did not wait")
        second = machines.process
        first.send_signal(signal.SIGTERM)
        assert first.wait(timeout=PATIENCE_SECONDS) == 130
        first.stdout.close()
        assert second.wait(timeout=PATIENCE_SECONDS) == 0
        machines.nothing_is_left(docker_was_up=True)


CHECKS = [
    a_green_run,
    a_failing_test_ends_as_cargo_ends,
    docker_that_was_not_running_runs_for_the_tests,
    a_step_that_fails_is_named,
    a_machine_without_docker_is_refused,
    *(
        lambda number=number, up=up: stopping_it_here_stops_it_there(number, up)
        for number in (signal.SIGINT, signal.SIGTERM, signal.SIGKILL) for up in (True, False)
    ),
    lambda: stopping_it_here_stops_it_there(signal.SIGINT, True, deaf=True),
    *(lambda number=number: stopping_a_copy_leaves_nothing(number)
      for number in (signal.SIGINT, signal.SIGKILL)),
    *(partial(stopping_docker_as_it_starts_leaves_none, how) for how in ("slow-sudo", "slow-dockerd")),
    a_lost_connection_is_not_a_red_test,
    two_runs_take_turns,
]


if __name__ == "__main__":
    with ThreadPoolExecutor(len(CHECKS)) as pool:
        ran = [(check, pool.submit(check)) for check in CHECKS]
    failed = [result for _, result in ran if result.exception()]
    for result in failed:
        traceback.print_exception(result.exception())
    if failed:
        sys.exit(f"linux-run on another machine: {len(failed)} of {len(ran)} checks failed")
    print("linux-run on another machine: it runs there, and leaves nothing there however it ends")
