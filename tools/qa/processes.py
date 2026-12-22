"""What macOS says about this user's processes: who they are, when they started, and whether a
sandbox holds them."""

import ctypes
import errno
import os
import struct
import time
from dataclasses import dataclass

PROC_UID_ONLY = 4
PATH_BYTES = 4096
CTL_KERN, KERN_PROC, KERN_PROC_PID = 1, 14, 1
# `struct kinfo_proc` of <sys/sysctl.h>: its size, and the form and offset of each field used.
KINFO_PROC_BYTES = 648
START, FLAGS, STATUS, UID, NAME = ("qi", 0), ("i", 32), ("b", 36), ("I", 420), ("17s", 243)
ZOMBIE = 5
EXITING = 0x2000  # P_WEXIT

ALLOWED, REFUSED, GONE = "allowed", "refused", "gone"


def uptime_s():
    """Seconds since this Mac started, asleep or awake. Setting the clock does not move it, and every
    process reads the same one."""
    return time.clock_gettime(time.CLOCK_MONOTONIC_RAW)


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
        """This user's processes, without those that have exited or are exiting."""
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
        # Not `proc_pidinfo`, which the box's profile refuses for processes outside the box.
        asked = (ctypes.c_int * 4)(CTL_KERN, KERN_PROC, KERN_PROC_PID, pid)
        info = ctypes.create_string_buffer(KINFO_PROC_BYTES)
        size = ctypes.c_size_t(KINFO_PROC_BYTES)
        if pid <= 0 or self.libc.sysctl(asked, 4, info, ctypes.byref(size), None, 0) != 0 or size.value != KINFO_PROC_BYTES:
            return None
        (started_s, started_us), (flags,), (status,), (uid,), (name,) = (
            struct.unpack_from(form, info, offset) for form, offset in (START, FLAGS, STATUS, UID, NAME))
        # A process can hang for days while it exits. Like a zombie it runs nothing and takes no signal.
        if status == ZOMBIE or flags & EXITING:
            return None
        return Process(pid, started_s * 1_000_000 + started_us, uid, name.partition(b"\0")[0].decode(errors="replace"))

    def program(self, pid):
        """The path of the program that `pid` runs, or "" when macOS does not say. In a box it says so
        only about the box's own processes."""
        path = ctypes.create_string_buffer(PATH_BYTES)
        return os.fsdecode(path.value) if self.libc.proc_pidpath(pid, path, PATH_BYTES) > 0 else ""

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
        # macOS lets anyone signal a process that has exited or is exiting, sandbox or not.
        return ALLOWED if self.process(pid) else GONE
