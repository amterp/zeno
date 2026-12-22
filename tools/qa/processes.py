"""What macOS says about this user's processes: who they are, when they started, and whether a
sandbox holds them."""

import ctypes
import errno
import os
import time
from dataclasses import dataclass

PROC_UID_ONLY = 4
PROC_PIDTBSDINFO = 3
ZOMBIE = 5

ALLOWED, REFUSED, GONE = "allowed", "refused", "gone"


def uptime_s():
    """Seconds since this Mac started, asleep or awake. Setting the clock does not move it, and every
    process reads the same one."""
    return time.clock_gettime(time.CLOCK_MONOTONIC_RAW)


class BsdInfo(ctypes.Structure):
    """`struct proc_bsdinfo` of <sys/proc_info.h>."""
    _fields_ = [
        (name, ctypes.c_uint32) for name in (
            "flags", "status", "xstatus", "pid", "ppid", "uid", "gid", "ruid", "rgid", "svuid", "svgid", "rfu")
    ] + [("comm", ctypes.c_char * 16), ("name", ctypes.c_char * 32)] + [
        (name, ctypes.c_uint32) for name in ("nfiles", "pgid", "pjobc", "tdev", "tpgid", "nice")
    ] + [("start_s", ctypes.c_uint64), ("start_us", ctypes.c_uint64)]


class Usage(ctypes.Structure):
    """`struct rusage_info_v0` of <sys/resource.h>."""
    _fields_ = [("uuid", ctypes.c_uint8 * 16)] + [
        (name, ctypes.c_uint64) for name in (
            "user_time", "system_time", "idle_wakeups", "interrupt_wakeups", "pageins", "wired_bytes",
            "resident_bytes", "footprint_bytes", "started", "exited")
    ]


@dataclass(frozen=True)
class Process:
    """One process. Its pid and start time together name it, since a pid is used again."""
    pid: int
    started_us: int
    uid: int
    name: str = ""

    def fields(self):
        """For JSON; `Process(*fields)` is the process again."""
        return [self.pid, self.started_us, self.uid, self.name]


class Machine:
    """This Mac's processes. Asking never changes one: the only signal sent here is 0."""

    def __init__(self):
        self.libc = ctypes.CDLL(None, use_errno=True)
        self.me = os.getpid()
        self.uid = os.getuid()

    def processes(self):
        """This user's processes, without those that have exited and wait to be reaped."""
        room = 4096
        while True:
            pids = (ctypes.c_int * room)()
            used = self.libc.proc_listpids(PROC_UID_ONLY, self.uid, pids, ctypes.sizeof(pids))
            if used <= 0:
                raise OSError(ctypes.get_errno(), "macOS did not list the processes")
            if used < ctypes.sizeof(pids):
                break
            room *= 2
        listed = pids[:used // ctypes.sizeof(ctypes.c_int)]
        return [process for process in map(self.process, listed) if process]

    def process(self, pid):
        info = BsdInfo()
        size = ctypes.sizeof(info)
        if pid <= 0 or self.libc.proc_pidinfo(pid, PROC_PIDTBSDINFO, ctypes.c_uint64(0), ctypes.byref(info), size) != size:
            return None
        if info.status == ZOMBIE:
            return None
        name = (info.name or info.comm).decode(errors="replace")
        return Process(info.pid, info.start_s * 1_000_000 + info.start_us, info.uid, name)

    def memory_bytes(self, pid):
        """The process's memory as Activity Monitor counts it, or 0 once it has gone."""
        usage = Usage()
        return usage.footprint_bytes if self.libc.proc_pid_rusage(pid, 0, ctypes.byref(usage)) == 0 else 0

    def sandboxed(self, pid):
        """Whether the kernel holds `pid` in a sandbox. False when it cannot say."""
        return self.libc.sandbox_check(pid, None, 0) == 1

    def may_signal(self, pid):
        if pid <= 1:
            return REFUSED  # 0, 1 and negative pids name groups, launchd or everything.
        try:
            os.kill(pid, 0)
        except OSError as error:
            return GONE if error.errno == errno.ESRCH else REFUSED
        # macOS lets anyone signal a process that has exited and waits to be reaped, sandbox or not.
        return ALLOWED if self.process(pid) else GONE
