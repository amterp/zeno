import AppKit

/// The system's alert sound, for something asked that could not be done.
///
/// Every beep of Zeno's goes through here because `NSBeep` is a C function, which nothing can replace
/// at run time the way an AppKit method can be.
enum Beep {
  @MainActor static func play() {
    NSSound.beep()
  }
}
