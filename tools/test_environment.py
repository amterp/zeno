"""Give a native test process a home separate from the running app."""

import os
import subprocess
import sys
import tempfile
from contextlib import contextmanager


LIVE_MUSTER_VARIABLES = {
    "MUSTER_CALLSIGN",
    "MUSTER_COMMAND_SOCKET",
    "MUSTER_CONFIG",
    "MUSTER_DAEMON",
    "MUSTER_DAEMON_SOCKET",
    "MUSTER_LOG_FILE",
    "MUSTER_PANE",
    "MUSTER_PANE_COMMAND",
    "MUSTER_PANE_NAME",
    "MUSTER_PANE_TOKEN",
    "MUSTER_SCHEDULE_PANE",
    "MUSTER_SOCKET",
    "MUSTER_STATE",
}


@contextmanager
def test_environment(environment):
    clean = {key: value for key, value in environment.items() if key not in LIVE_MUSTER_VARIABLES}
    # A daemon socket under this home has to fit in sockaddr_un even on macOS.
    with tempfile.TemporaryDirectory(dir="/tmp", prefix="muster-test-home-") as home:
        yield {**clean, "MUSTER_HOME": home}


if __name__ == "__main__":
    with test_environment(os.environ) as environment:
        sys.exit(subprocess.run(sys.argv[1:], env=environment, close_fds=False).returncode)
