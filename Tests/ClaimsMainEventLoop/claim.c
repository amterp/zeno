// Gives Carbon's main event loop to the main thread as the test bundle loads, as an app does at
// launch. The first thread to call GetCurrentEventLoop gets it, and in `swift test` that was a
// worker. ViewBridge compares loops to tell whether it is on AppKit's thread, so it took that
// worker for AppKit's, and raised an exception that ended the whole test process ("already on an
// AppKit thread", "unexpected thread"). It is C because Swift runs no code when a bundle loads.
#include <Carbon/Carbon.h>

__attribute__((constructor)) static void claim_main_event_loop(void) { GetCurrentEventLoop(); }
