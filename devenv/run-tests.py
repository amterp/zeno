"""Keep the SSH test container alive while its runner is there to use it."""

import os
import subprocess
import sys


HEARTBEAT_SECONDS = 5
SILENCE_SECONDS = 60

# Docker can leave exec's stdin open if its client is killed. The read timeout lets the
# container stop even if the entire local process group disappears without closing it.
GUARD = """
printf 'ready\\n'
while IFS= read -r -t "$1" message; do
    if [ "$message" = keep ]; then exit 0; fi
done
kill -TERM 1
"""


def run(container, command):
    owner_pid = os.getppid()
    guard = subprocess.Popen(
        ["docker", "exec", "-i", container, "bash", "-c", GUARD, "guard", str(SILENCE_SECONDS)],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0,
    )
    tests = None
    try:
        if guard.stdout.readline() != b"ready\n":
            raise RuntimeError(f"could not guard SSH test container {container}")
        if os.getppid() != owner_pid:
            raise RuntimeError("the process that started the SSH tests exited")
        tests = subprocess.Popen(command)
        while os.getppid() == owner_pid:
            try:
                status = tests.wait(timeout=HEARTBEAT_SECONDS)
            except subprocess.TimeoutExpired:
                guard.stdin.write(b"ping\n")
                continue
            if os.getppid() != owner_pid:
                break
            if status >= 0:
                guard.stdin.write(b"keep\n")
                if guard.wait(timeout=HEARTBEAT_SECONDS) != 0:
                    raise RuntimeError(f"could not keep SSH test container {container}")
            return status if status >= 0 else 128 - status
        raise RuntimeError("the process that started the SSH tests exited")
    finally:
        if tests is not None and tests.poll() is None:
            tests.terminate()
        guard.stdin.close()
        try:
            guard.wait(timeout=HEARTBEAT_SECONDS)
        except subprocess.TimeoutExpired:
            guard.kill()
            guard.wait()


if __name__ == "__main__":
    try:
        sys.exit(run(sys.argv[1], sys.argv[2:]))
    except (OSError, RuntimeError, subprocess.TimeoutExpired) as error:
        sys.exit(f"SSH test fixture: {error}")
