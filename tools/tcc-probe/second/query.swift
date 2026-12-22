import AppKit

// query <bundle id> <daemon pid>
// What Launch Services says is running with that id, and what it takes the daemon's pid for.

let id = CommandLine.arguments[1]
let daemon = pid_t(CommandLine.arguments[2]) ?? 0
let running = NSRunningApplication.runningApplications(withBundleIdentifier: id)
let names = running.map { $0.processIdentifier == daemon ? "the daemon" : "the app" }
print("  running with the app's id: \(names.isEmpty ? "none" : names.joined(separator: ", "))")
let known = NSRunningApplication(processIdentifier: daemon)?.bundleIdentifier ?? "not an app"
print("  the daemon's pid is: \(known)")
