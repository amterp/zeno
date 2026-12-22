import Foundation

// A small stand-in for zeno-daemon, in both places a bundle has it: the helper's executable, and the
// outer app's second one. One pty with a shell and a job, a socket, and a handoff to a newer copy.
// serve <run dir> <label> [--own] [--take <pty fd> <shell pid>]
#if NEW
  let version = "2"
#else
  let version = "1"
#endif
typealias SetDisclaim = @convention(c) (UnsafeMutablePointer<posix_spawnattr_t?>, Int32) -> Int32
let words: [String] = CommandLine.arguments
let dir = words[2]
let label = words[3]
let own = words.contains("--own")
let me = URL(fileURLWithPath: Bundle.main.executablePath!).resolvingSymlinksInPath().path
func cArguments(_ list: [String]) -> [UnsafeMutablePointer<CChar>?] {
  var argv: [UnsafeMutablePointer<CChar>?] = list.map { strdup($0) }
  argv.append(nil)
  return argv
}
func note(_ text: String) {
  let h = open("\(dir)/\(label).log", O_WRONLY | O_APPEND | O_CREAT, 0o644)
  _ = "\(text)\n".withCString { write(h, $0, strlen($0)) }
  close(h)
}
if !own {
  // The helper: becomes the outer app's second executable, in place, as its own app.
  guard let cut = me.range(of: "/Contents/Library/") else {
    note("not in a helper")
    exit(1)
  }
  let program = me[..<cut.lowerBound] + "/Contents/MacOS/trial-daemon-main"
  var at: posix_spawnattr_t?
  posix_spawnattr_init(&at)
  posix_spawnattr_setflags(&at, Int16(POSIX_SPAWN_SETEXEC))
  guard
    let found = dlsym(
      UnsafeMutableRawPointer(bitPattern: -2), "responsibility_spawnattrs_setdisclaim"),
    unsafeBitCast(found, to: SetDisclaim.self)(&at, 1) == 0
  else {
    note("no disclaim call")
    exit(1)
  }
  let failed = posix_spawn(
    nil, String(program), nil, &at, cArguments([String(program)] + words.dropFirst() + ["--own"]),
    environ)
  note("could not become \(program): \(failed)")
  exit(1)
}
signal(SIGPIPE, SIG_IGN)
signal(SIGHUP, SIG_IGN)
setsid()
var master: Int32 = -1
var shell: pid_t = 0
if let at = words.firstIndex(of: "--take") {
  master = Int32(words[at + 1])!
  shell = pid_t(words[at + 2])!
  guard master >= 0, shell > 1 else {
    note("was handed no shell: \(words[at...])")
    exit(1)
  }
} else {
  let argv = cArguments(["/bin/sh", "-i"])
  shell = forkpty(&master, nil, nil, nil)
  if shell == 0 {
    execv("/bin/sh", argv)
    _exit(127)
  }
  guard shell > 1 else {
    note("could not start a shell: \(String(cString: strerror(errno)))")
    exit(1)
  }
  let job =
    "( while :; do date +%s > '\(dir)/\(label).beat'; sleep 1; done ) & echo $! > '\(dir)/\(label).job'\n"
  _ = job.withCString { write(master, $0, strlen($0)) }
}
Thread.detachNewThread {
  var buffer = [UInt8](repeating: 0, count: 4096)
  let out = open("\(dir)/\(label).pty", O_WRONLY | O_APPEND | O_CREAT, 0o644)
  while true {
    let n = read(master, &buffer, 4096)
    if n <= 0 {
      if errno == EINTR { continue }
      note("pty ended")
      return
    }
    write(out, buffer, n)
  }
}
let path = "\(dir)/\(label).sock"
unlink(path)
let listener = socket(AF_UNIX, SOCK_STREAM, 0)
_ = fcntl(listener, F_SETFD, FD_CLOEXEC)
_ = fcntl(master, F_SETFD, FD_CLOEXEC)
var address = sockaddr_un()
address.sun_family = sa_family_t(AF_UNIX)
withUnsafeMutableBytes(of: &address.sun_path) { $0.copyBytes(from: Array(path.utf8) + [0]) }
_ = withUnsafePointer(to: &address) {
  $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
    bind(listener, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
  }
}
listen(listener, 8)
note("version \(version) serving pid=\(getpid()) ppid=\(getppid()) shell=\(shell) at \(me)")
alarm(172_800)  // Ends by itself after two days.
while true {
  let client = accept(listener, nil, nil)
  if client < 0 { continue }
  _ = fcntl(client, F_SETFD, FD_CLOEXEC)
  var buffer = [UInt8](repeating: 0, count: 2048)
  let n = read(client, &buffer, 2048)
  let request = String(decoding: buffer.prefix(max(n, 0)), as: UTF8.self).split(
    separator: "\n", omittingEmptySubsequences: false
  ).map(String.init)
  var answer = "?"
  switch request.first ?? "" {
  case "ping": answer = "\(getpid()) \(shell) \(version)"
  case "type":
    _ = (request[1] + "\n").withCString { write(master, $0, strlen($0)) }
    answer = "typed"
  case "run":  // A new program, as a new pane's would be.
    var pid: pid_t = 0
    let list = Array(request.dropFirst())
    let failed = posix_spawn(&pid, list[0], nil, nil, cArguments(list), environ)
    var status: Int32 = 0
    if failed == 0 { waitpid(pid, &status, 0) }
    answer = "ran \(failed) \(status)"
  case "handoff":
    _ = fcntl(master, F_SETFD, 0)
    close(listener)
    unlink(path)
    var pid: pid_t = 0
    let failed = posix_spawn(
      &pid, request[1], nil, nil,
      cArguments([request[1], "serve", dir, label, "--take", "\(master)", "\(shell)"]), environ)
    note("handed over to \(pid) (\(failed))")
    _ = "handed \(pid)".withCString { write(client, $0, strlen($0)) }
    exit(0)
  case "end":  // Closing the pty hangs up on the shell, and so on its job. This signals nothing.
    exit(0)
  default: break
  }
  _ = answer.withCString { write(client, $0, strlen($0)) }
  close(client)
}
