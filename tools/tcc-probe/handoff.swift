import Foundation

// A daemon that hands over to a successor, in miniature, so macOS can be asked which app it
// charges each part to once the first daemon's app is moved, replaced or removed.
//
// One binary plays every part, as in probe.swift. The driver, `handoff`, owns the timeline: it
// moves the apps about and makes a file each time a part is to take its next step.
//
// The question asked is `responsibility_get_attribution_for_audittoken`, which returns the app a
// process is charged to by path. `responsibility_get_pid_responsible_for_pid`, which probe.swift
// uses, answers with a pid and says "itself" for every process that outlived a handoff.

typealias Attribution = @convention(c) (UnsafeRawPointer, UInt32) -> OpaquePointer?
typealias Field = @convention(c) (OpaquePointer) -> UnsafePointer<CChar>?
typealias SetDisclaim =
  @convention(c) (UnsafeMutablePointer<posix_spawnattr_t?>, Int32) -> Int32

func symbol<T>(_ name: String, as type: T.Type) -> T? {
  // RTLD_DEFAULT. Resolved at runtime, so a macOS that drops one says so in the transcript.
  dlsym(UnsafeMutableRawPointer(bitPattern: -2), name).map { unsafeBitCast($0, to: type) }
}

let arguments = CommandLine.arguments
let role = arguments[1]
let root = arguments[2]
let arm = arguments[3]

func write(_ who: String, _ what: String) {
  let line =
    "\(arm.padding(toLength: 12, withPad: " ", startingAt: 0)) "
    + "\(who.padding(toLength: 26, withPad: " ", startingAt: 0)) \(what)\n"
  let handle = open("\(root)/transcript.raw", O_WRONLY | O_APPEND | O_CREAT, 0o644)
  guard handle >= 0 else { return }
  _ = line.withCString { Darwin.write(handle, $0, strlen($0)) }
  close(handle)
}

func chargedTo() -> String {
  guard let ask = symbol("responsibility_get_attribution_for_audittoken", as: Attribution.self),
    let path = symbol("responsibility_identity_get_binary_path", as: Field.self),
    let signingID = symbol("responsibility_identity_get_binary_signing_id", as: Field.self)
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
  let app = path(identity).map { String(cString: $0) } ?? "no path"
  let name = signingID(identity).map { String(cString: $0) } ?? "no id"
  let there = access(app, F_OK) == 0 ? "on disk" : "errno \(errno)"
  return "\(app.replacingOccurrences(of: root + "/", with: "")) (\(name); \(there))"
}

func report(_ who: String) {
  write(who, "pid=\(getpid()) ppid=\(getppid()) charged-to=\(chargedTo())")
}

func waitFor(_ step: String) {
  for _ in 0..<1200 where access("\(root)/\(arm).\(step)", F_OK) != 0 { usleep(50_000) }
}

/// Runs `program`, replacing this process with `inPlace`, and disclaiming it with `disclaim`.
@discardableResult
func run(
  _ program: String, _ rest: [String], disclaim: Bool = false, inPlace: Bool = false
) -> pid_t {
  var attributes: posix_spawnattr_t?
  posix_spawnattr_init(&attributes)
  if inPlace { posix_spawnattr_setflags(&attributes, Int16(POSIX_SPAWN_SETEXEC)) }
  if disclaim {
    let set = symbol("responsibility_spawnattrs_setdisclaim", as: SetDisclaim.self)
    write("disclaim", "answered \(set.map { String($0(&attributes, 1)) } ?? "unavailable")")
  }
  var argv: [UnsafeMutablePointer<CChar>?] = ([program] + rest).map { strdup($0) }
  argv.append(nil)
  var pid: pid_t = 0
  let failed = posix_spawn(&pid, program, nil, &attributes, argv, environ)
  if failed != 0 { write("spawn", "\(program) failed: \(failed)") }
  return pid
}

switch role {
case "daemon":
  // daemon <root> <arm> <successor> <plain|disclaim>
  report("first daemon")
  run("\(root)/bare", ["pane", root, arm, "old pane"])
  waitFor("handoff")
  run(arguments[4], ["successor", root, arm, arguments[5]])
  usleep(1_500_000)
case "successor":
  report("successor, as spawned")
  if arguments[4] == "disclaim" {
    run(arguments[0], ["serving", root, arm], disclaim: true, inPlace: true)
    write("successor", "still here after SETEXEC, so it failed")
  }
  fallthrough
case "serving":
  report("successor, serving")
  run("\(root)/bare", ["pane", root, arm, "new pane"])
  waitFor("done")
case "pane":
  let who = arguments[4]
  report("\(who), started")
  // A program macOS has not seen makes syspolicyd ask tccd about its Developer Tool
  // permission, which names the app charged and raises no prompt.
  let slug = who.replacingOccurrences(of: " ", with: "-")
  for step in ["before", "after"] {
    waitFor(step)
    report("\(who), \(step)")
    var status: Int32 = 0
    waitpid(run("\(root)/peek/\(arm)-\(slug)-\(step)", ["peek", root, arm]), &status, 0)
  }
default:
  break
}
