"""What the person at this Mac has on the screen and in front, to show that no box reached it.

It asks macOS for window owners and counts, which needs no permission, and reads no window's title or
picture and nothing on the clipboard.
"""

import ctypes
from ctypes import c_bool, c_char_p, c_int, c_int64, c_long, c_uint32, c_void_p

ON_SCREEN_ONLY = 1
SINT32 = 3
UTF8 = 0x08000100


def _library(path, **functions):
    library = ctypes.CDLL(path)
    for name, (answers, *takes) in functions.items():
        function = getattr(library, name)
        function.restype, function.argtypes = answers, takes
    return library


_cf = _library(
    "/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation",
    CFArrayGetCount=(c_long, c_void_p), CFArrayGetValueAtIndex=(c_void_p, c_void_p, c_long),
    CFDictionaryGetValue=(c_void_p, c_void_p, c_void_p), CFNumberGetValue=(c_bool, c_void_p, c_int, c_void_p),
    CFStringCreateWithCString=(c_void_p, c_void_p, c_char_p, c_uint32), CFRelease=(None, c_void_p))
_cg = _library(
    "/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics",
    CGWindowListCopyWindowInfo=(c_void_p, c_uint32, c_uint32))


def window_owners():
    """The pid behind each window on the screen."""
    windows = _cg.CGWindowListCopyWindowInfo(ON_SCREEN_ONLY, 0)
    if not windows:
        raise OSError("macOS did not list the windows, as when nobody is logged in at the screen")
    key = _cf.CFStringCreateWithCString(None, b"kCGWindowOwnerPID", UTF8)
    owners = []
    for index in range(_cf.CFArrayGetCount(windows)):
        number, pid = _cf.CFDictionaryGetValue(_cf.CFArrayGetValueAtIndex(windows, index), key), c_int()
        if number and _cf.CFNumberGetValue(number, SINT32, ctypes.byref(pid)):
            owners.append(pid.value)
    _cf.CFRelease(key)
    _cf.CFRelease(windows)
    return owners


def _objc():
    ctypes.CDLL("/System/Library/Frameworks/AppKit.framework/AppKit")
    return _library("/usr/lib/libobjc.A.dylib", objc_getClass=(c_void_p, c_char_p), sel_registerName=(c_void_p, c_char_p))


def _send(objc, answers, target, message):
    call = ctypes.cast(objc.objc_msgSend, ctypes.CFUNCTYPE(answers, c_void_p, c_void_p))
    return call(target, objc.sel_registerName(message))


def front_app():
    """The pid of the front app, or None."""
    objc = _objc()
    workspace = _send(objc, c_void_p, objc.objc_getClass(b"NSWorkspace"), b"sharedWorkspace")
    front = _send(objc, c_void_p, workspace, b"frontmostApplication")
    return _send(objc, c_int, front, b"processIdentifier") if front else None


def clipboard_changes():
    """How often the clipboard has changed since login. The person's own copying counts too."""
    objc = _objc()
    general = _send(objc, c_void_p, objc.objc_getClass(b"NSPasteboard"), b"generalPasteboard")
    return _send(objc, c_int64, general, b"changeCount")
