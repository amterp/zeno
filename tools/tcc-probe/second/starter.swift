import Foundation

// starter <how> <program> <argument>...
// Becomes <program> by a plain exec (`plain`) or as that program's own app (`own`), or starts it as
// its own app and ends (`spawned`). Built as the helper's executable, it is what Zeno Daemon does.

typealias SetDisclaim =
  @convention(c) (UnsafeMutablePointer<posix_spawnattr_t?>, Int32) -> Int32

let words: [String] = CommandLine.arguments
let how = words[1]
let program = words[2]
var argv: [UnsafeMutablePointer<CChar>?] = words.dropFirst(2).map { strdup($0) }
argv.append(nil)
if how == "plain" {
  execv(program, argv)
  exit(9)
}
var attributes: posix_spawnattr_t?
posix_spawnattr_init(&attributes)
let posixSpawnSetsid: Int32 = 0x0400
posix_spawnattr_setflags(
  &attributes, Int16(how == "own" ? POSIX_SPAWN_SETEXEC : posixSpawnSetsid))
let rtldDefault = UnsafeMutableRawPointer(bitPattern: -2)
guard let found = dlsym(rtldDefault, "responsibility_spawnattrs_setdisclaim") else { exit(8) }
_ = unsafeBitCast(found, to: SetDisclaim.self)(&attributes, 1)
var pid: pid_t = 0
exit(posix_spawn(&pid, program, nil, &attributes, argv, environ))
