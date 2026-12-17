"""Isolate native test processes from the running app and agent session."""

import os
import subprocess
import sys
import tempfile
from contextlib import contextmanager


LIVE_SESSION_VARIABLES = {
    "ANTIGRAVITY_CONVERSATION_ID",
    "CODEX_THREAD_ID",
    "OPENCODE_PID",
    "ZENO_CALLSIGN",
    "ZENO_COMMAND_SOCKET",
    "ZENO_CONFIG",
    "ZENO_DAEMON",
    "ZENO_DAEMON_SOCKET",
    "ZENO_LOG_FILE",
    "ZENO_PANE",
    "ZENO_PANE_COMMAND",
    "ZENO_PANE_NAME",
    "ZENO_PANE_TOKEN",
    "ZENO_SCHEDULE_PANE",
    "ZENO_SOCKET",
    "ZENO_STATE",
}


@contextmanager
def test_environment(environment):
    clean = {key: value for key, value in environment.items() if key not in LIVE_SESSION_VARIABLES}
    # A daemon socket under this home has to fit in sockaddr_un even on macOS.
    with tempfile.TemporaryDirectory(dir="/tmp", prefix="zeno-test-home-") as home:
        yield {**clean, "ZENO_HOME": home}


if __name__ == "__main__":
    with test_environment(os.environ) as environment:
        sys.exit(subprocess.run(sys.argv[1:], env=environment, close_fds=False).returncode)
