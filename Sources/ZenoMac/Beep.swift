import AppKit

/// The system's alert sound, for something asked that could not be done.
///
/// Every beep of Zeno's goes through here because `NSBeep` is a C function, which a headless Zeno
/// cannot replace the way it replaces AppKit's methods.
enum Beep {
  @MainActor static func play() {
    guard !Headless.isOn else { return Headless.swallowed("beep", [:]) }
    NSSound.beep()
  }
}
