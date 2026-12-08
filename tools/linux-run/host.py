"""Runs the Linux tests on this machine, for the machine at the other end of its standard input.

tools/linux-run/on sends this file to another machine over ssh, where it is run from memory:

    python3 -c <something that runs this> <what to run, as JSON>

Its input is a checkout and the tests built from it, each a tar.gz, and then a byte every few seconds
for as long as they are wanted. However it ends - the tests finish, its input closes, or nothing comes
for SILENCE_SECONDS - it leaves behind no process, container or file, but for the container image and
an empty lock file.
"""

import fcntl
import json
import os
import select
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

SILENCE_SECONDS = 60
DOCKER_STARTS_SECONDS = 60
ENDS_SECONDS = 20
# How this ends when somebody stopped the run, which tools/linux-run/on reads as everything being gone.
STOPPED = 130
ENDINGS = (signal.SIGTERM, signal.SIGHUP, signal.SIGINT)
# What could not be cleaned up, in words.
left = []


class Stop(BaseException):
    """Whoever wanted this has gone."""


class Failed(Exception):
    """A step this machine could not take."""


def say(text):
    try:
        print(f"linux-run: {text}", file=sys.stderr, flush=True)
    except OSError:
        pass


def stop(*_):
    ignore_endings()
    raise Stop


def ignore_endings():
    """Once it is cleaning up, nothing stops this short."""
    for number in ENDINGS:
        signal.signal(number, signal.SIG_IGN)


def receive(most):
    """Up to `most` bytes of input, waiting for the first. Stops when no more is coming."""
    ready, _, _ = select.select([0], [], [], SILENCE_SECONDS)
    data = os.read(0, most) if ready else b""
    if not data:
        raise Stop
    return data


def receive_file(path, size):
    with open(path, "wb") as file:
        while size:
            data = receive(min(size, 1 << 20))
            file.write(data)
            size -= len(data)


def stop_when_nobody_is_there():
    """Ends this process as SIGTERM does, once its input does."""

    def watch():
        try:
            while True:
                receive(4096)
        except Stop:
            os.kill(os.getpid(), signal.SIGTERM)

    threading.Thread(target=watch, daemon=True).start()


def quietly(*command):
    return subprocess.run(command, stdin=subprocess.DEVNULL, capture_output=True, text=True)


def docker_answers():
    return quietly("docker", "info").returncode == 0


class Docker:
    """Docker, started for as long as this is held if it was not running."""

    def __init__(self, directory):
        self.pidfile = directory / "dockerd.pid"
        self.log = directory / "dockerd.log"
        self.started = None

    def __enter__(self):
        if docker_answers():
            return
        if quietly("pgrep", "-x", "dockerd").returncode == 0:
            raise Failed("docker is running and refuses this user:\n" + quietly("docker", "info").stderr.strip())
        say("docker is not running, so starting it for this run")
        with open(self.log, "wb") as log:
            # A session of its own, so that what stops the tests does not reach it first.
            self.started = subprocess.Popen(
                ["sudo", "-n", "dockerd", "--group", "docker", "--pidfile", str(self.pidfile)],
                stdin=subprocess.DEVNULL, stdout=log, stderr=log, start_new_session=True,
            )
        try:
            deadline = time.monotonic() + DOCKER_STARTS_SECONDS
            while not docker_answers():
                if self.started.poll() is not None or time.monotonic() > deadline:
                    raise Failed(f"could not start docker:\n{self.log.read_text(errors='replace')[-2000:].strip()}")
                time.sleep(0.2)
        except BaseException:
            self.__exit__()
            raise

    def __exit__(self, *_):
        ignore_endings()
        if self.started is None:
            return
        # Each is told once, because dockerd takes a third telling as a reason to drop everything. One
        # that is only now starting says its pid late, or part way through being told.
        told = set()
        deadline = time.monotonic() + ENDS_SECONDS
        while self.started.poll() is None and time.monotonic() < deadline:
            for pid in {str(self.started.pid), self.pid()} - told - {""}:
                # They are root's: dockerd, and the sudo that started it.
                quietly("sudo", "-n", "kill", pid)
                told.add(pid)
            time.sleep(0.1)
        if self.started.poll() is None or docker_answers():
            left.append(f"the dockerd it started, pid {self.pid() or 'unknown'}")

    def pid(self):
        try:
            pid = self.pidfile.read_text().strip()
        except OSError:
            return ""
        return pid if pid.isdigit() else ""


def run_tests(directory, asked):
    """Runs them as CI does. The status is theirs."""
    checkout = directory / "checkout"
    checkout.mkdir()
    subprocess.run(["tar", "-xzf", directory / "checkout.tar.gz", "-C", checkout], check=True)
    label = f"muster-linux-run={directory.name}"
    running = subprocess.Popen(
        [checkout / "tools/linux-run/ci", asked["target"], directory / "tests.tar.gz"],
        cwd=checkout, env=os.environ | asked["env"] | {"MUSTER_LINUX_LABEL": label},
        stdin=subprocess.DEVNULL, start_new_session=True,
    )
    try:
        return running.wait()
    except Stop:
        end_group(running)
        # A docker client that was killed leaves its container running.
        def containers():
            return quietly("docker", "ps", "-aq", "--filter", f"label={label}").stdout.split()

        if found := containers():
            quietly("docker", "rm", "-f", *found)
            left.extend(f"container {name}" for name in containers())
        raise


def end_group(leader):
    for number in (signal.SIGTERM, signal.SIGKILL):
        try:
            os.killpg(leader.pid, number)
        except ProcessLookupError:
            return
        deadline = time.monotonic() + ENDS_SECONDS
        while time.monotonic() < deadline:
            leader.poll()
            try:
                os.killpg(leader.pid, 0)
            except (ProcessLookupError, PermissionError):
                return
            time.sleep(0.05)


def take_turn(place):
    """Holds this machine's one run until this process ends, so that none stops another's docker."""
    turn = os.open(place / f"muster-linux-run-{os.getuid()}.lock", os.O_RDWR | os.O_CREAT, 0o600)
    try:
        fcntl.flock(turn, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        say("another run has this machine, so waiting for it to finish")
        fcntl.flock(turn, fcntl.LOCK_EX)


def main():
    asked = json.loads(sys.argv[1])
    for number in ENDINGS:
        signal.signal(number, stop)
    # Not /tmp, which can be in memory: a run takes about a gigabyte.
    place = Path(os.environ.get("TMPDIR", "/var/tmp"))
    directory = Path(tempfile.mkdtemp(prefix="muster-linux-run.", dir=place))
    status = STOPPED
    try:
        try:
            receive_file(directory / "checkout.tar.gz", asked["checkout_bytes"])
            receive_file(directory / "tests.tar.gz", asked["tests_bytes"])
            say("copied")
            stop_when_nobody_is_there()
            take_turn(place)
            with Docker(directory):
                try:
                    status = run_tests(directory, asked)
                finally:
                    ignore_endings()
        except Stop:
            pass
        except (Failed, OSError, subprocess.CalledProcessError) as error:
            say(error)
            status = 1
    finally:
        ignore_endings()
        shutil.rmtree(directory, ignore_errors=True)
        if directory.exists():
            left.append(str(directory))
    for thing in left:
        say(f"could not clean up {thing}")
    return 1 if left else status


sys.exit(main())
