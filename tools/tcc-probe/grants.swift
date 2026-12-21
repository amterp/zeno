import CoreGraphics
import Foundation

// The parts `names` and `granted` need: a pane's program that says what it is allowed, a daemon in
// miniature, and a way to start a program as its own app.
//
// CGPreflightScreenCaptureAccess neither prompts nor stores anything. Do not add AXIsProcessTrusted:
// it raises no prompt either, but tccd stores a switched-off Accessibility entry for each app that
// asks and has none, and only a person can remove those (`corpus/macos-27.2.1/accessibility.txt`).

typealias Attribution = @convention(c) (UnsafeRawPointer, UInt32) -> OpaquePointer?
typealias Field = @convention(c) (OpaquePointer) -> UnsafePointer<CChar>?
typealias SetDisclaim = @convention(c) (UnsafeMutablePointer<posix_spawnattr_t?>, Int32) -> Int32

func symbol<T>(_ name: String, as type: T.Type) -> T? {
  // RTLD_DEFAULT.
  dlsym(UnsafeMutableRawPointer(bitPattern: -2), name).map { unsafeBitCast($0, to: type) }
}

func chargedTo() -> String {
  guard let ask = symbol("responsibility_get_attribution_for_audittoken", as: Attribution.self),
    let path = symbol("responsibility_identity_get_binary_path", as: Field.self)
  else { return "unavailable" }
  var token = audit_token_t()
  var count = mach_msg_type_number_t(MemoryLayout<audit_token_t>.size / MemoryLayout<natural_t>.size)
  let kern = withUnsafeMutablePointer(to: &token) { pointer in
    pointer.withMemoryRebound(to: integer_t.self, capacity: Int(count)) {
      task_info(mach_task_self_, task_flavor_t(TASK_AUDIT_TOKEN), $0, &count)
    }
  }
  guard kern == KERN_SUCCESS else { return "no audit token (\(kern))" }
  guard let identity = withUnsafePointer(to: &token, { ask($0, 0) }) else { return "nothing" }
  return path(identity).map { String(cString: $0) } ?? "no path"
}

/// Runs `program`, or with `asOwnApp` becomes it, charged to the app it is in.
@discardableResult
func run(_ program: String, _ rest: [String], asOwnApp: Bool = false) -> pid_t {
  var attributes: posix_spawnattr_t?
  posix_spawnattr_init(&attributes)
  if asOwnApp {
    posix_spawnattr_setflags(&attributes, Int16(POSIX_SPAWN_SETEXEC))
    guard let set = symbol("responsibility_spawnattrs_setdisclaim", as: SetDisclaim.self),
      set(&attributes, 1) == 0
    else { fatalError("this macOS does not start a program as its own app") }
  }
  let words = [program] + rest
  var argv: [UnsafeMutablePointer<CChar>?] = words.map { strdup($0) }
  argv.append(nil)
  var pid: pid_t = 0
  let failed = posix_spawn(&pid, program, nil, &attributes, argv, environ)
  if failed != 0 { fatalError("\(program): \(failed)") }
  return pid
}

let arguments = CommandLine.arguments
switch arguments[1] {
case "ask":
  // ask <label> <transcript>
  let label = arguments[2].padding(toLength: 26, withPad: " ", startingAt: 0)
  let line =
    "\(label) pid=\(getpid()) screen-recording=\(CGPreflightScreenCaptureAccess()) "
    + "recorded=\(chargedTo())\n"
  let handle = open(arguments[3], O_WRONLY | O_APPEND | O_CREAT, 0o644)
  _ = line.withCString { write(handle, $0, strlen($0)) }
case "daemon":
  // daemon <asker> <label> <transcript> [<file to wait for before asking again>]
  let labels = arguments.count > 5 ? ["before", "after"] : [""]
  for step in labels {
    if step == "after" {
      for _ in 0..<400 where access(arguments[5], F_OK) != 0 { usleep(50_000) }
      // Asked before the rename, its answer would be recorded as one from after it.
      guard access(arguments[5], F_OK) == 0 else { exit(1) }
    }
    var status: Int32 = 0
    waitpid(run(arguments[2], ["ask", "\(arguments[3]) \(step)", arguments[4]]), &status, 0)
  }
  // Long enough for tccd to look at this process while it answers the last question.
  sleep(1)
case "own":
  // own <program> [<argument>...]
  run(arguments[2], Array(arguments.dropFirst(3)), asOwnApp: true)
default:
  fatalError("no such part")
}
