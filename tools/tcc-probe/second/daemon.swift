import Foundation

// daemon <label> <dir> <pane program>
// Runs the pane program at once and again after <dir>/app-quit appears, then says how late its own
// sleeps are. Ends when <dir>/end appears, or by itself.

let label = CommandLine.arguments[1]
let dir = CommandLine.arguments[2]
let program = CommandLine.arguments[3]

func say(_ line: String, _ name: String) {
  let file = open("\(dir)/\(name)", O_WRONLY | O_APPEND | O_CREAT, 0o644)
  _ = "\(line)\n".withCString { write(file, $0, strlen($0)) }
  close(file)
}

func pane(_ step: String) {
  let words: [String] = [program, "ask", "\(label)-\(step)", "\(dir)/raw"]
  var argv: [UnsafeMutablePointer<CChar>?] = words.map { strdup($0) }
  argv.append(nil)
  var pid: pid_t = 0
  posix_spawn(&pid, program, nil, nil, argv, environ)
  var status: Int32 = 0
  waitpid(pid, &status, 0)
}

func waitFor(_ name: String, seconds: Int) {
  for _ in 0..<seconds * 20 where access("\(dir)/\(name)", F_OK) != 0 { usleep(50_000) }
}

say("\(getpid())", "daemon-pid")
pane("with-app")
waitFor("app-quit", seconds: 60)
sleep(1)
pane("app-gone")
var late: [Double] = []
for _ in 0..<200 {
  let began = DispatchTime.now().uptimeNanoseconds
  usleep(20_000)
  late.append(Double(DispatchTime.now().uptimeNanoseconds - began) / 1e6 - 20)
}
late.sort()
say(String(format: "20 ms sleeps late by p50=%.2f p95=%.2f ms", late[100], late[190]), "timing")
waitFor("end", seconds: 90)
