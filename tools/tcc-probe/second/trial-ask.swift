import ApplicationServices
import Foundation

// ask <screen|access> <answers file> <label>. Asking about Accessibility makes tccd store an entry for an app that
// has none, so it is refused until <run dir>/owner-added-it exists.
let a: [String] = CommandLine.arguments
var said = "refused: the owner has not added the app"
if a[1] == "screen" {
  said = "\(CGPreflightScreenCaptureAccess())"
} else if access(
  URL(fileURLWithPath: a[2]).deletingLastPathComponent().path + "/owner-added-it", F_OK) == 0
{
  said = "\(AXIsProcessTrusted())"
}
let h = open(a[2], O_WRONLY | O_APPEND | O_CREAT, 0o644)
_ = "\(a[3]) \(a[1]) \(getpid()) \(said)\n".withCString { write(h, $0, strlen($0)) }
