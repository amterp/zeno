import AppKit

// The outer app: says it started, opens its helper the first time, and quits when <dir>/quit-<pid>
// appears, or by itself.

func setting(_ key: String) -> String {
  Bundle.main.object(forInfoDictionaryKey: key) as? String ?? ""
}

let here = Bundle.main.bundleURL.path
let dir = setting("ProbeDir")
let file = open("\(dir)/app-started", O_WRONLY | O_APPEND | O_CREAT, 0o644)
_ = "\(getpid())\n".withCString { write(file, $0, strlen($0)) }
close(file)
if access("\(dir)/daemon-pid", F_OK) != 0 {
  let opening = Process()
  opening.executableURL = URL(fileURLWithPath: "/usr/bin/open")
  opening.arguments = [
    "-n", "-a", "\(here)/Contents/Library/Helper.app", "--args", "own",
    "\(here)/Contents/MacOS/Daemon", setting("ProbeLabel"), dir, setting("ProbeProgram"),
  ]
  try? opening.run()
}
let watching = Timer.scheduledTimer(withTimeInterval: 0.1, repeats: true) { _ in
  if access("\(dir)/quit-\(getpid())", F_OK) == 0 { exit(0) }
}
DispatchQueue.main.asyncAfter(deadline: .now() + 90) { exit(0) }
_ = watching
NSApplication.shared.run()
