import AppKit
import ZenoRenderer

// The one place an NSEvent becomes something the core understands. Everything below the
// shell speaks the seam's vocabulary, so this is the whole surface area of "macOS" in
// Zeno's input path (architecture.md: the shell wires OS events in and nothing more).
//
// Names rather than numbers, because that vocabulary has to survive leaving the process:
// the same `KeyA` and `shift` appear in the conformance corpus and in the run log, and a
// GTK shell would write its own table producing them (docs/testing.md, what stays native).
//
// The heuristics here are ported from ghostty's own macOS app
// (macos/Sources/Ghostty/NSEvent+Extension.swift, MIT, Mitchell Hashimoto and Ghostty
// contributors - see NOTICE). They are not obvious and they are load-bearing: macOS does
// not tell an application which modifiers a layout spent producing a character, and the
// answer ghostty settled on has years of keyboard layouts behind it. Reinventing it would
// mean rediscovering the same edge cases through bug reports.

extension NSEvent {
  /// This event as a Zeno keystroke.
  ///
  /// A key macOS names but libghostty does not - the JIS kana and eisu keys are the only
  /// two at this pin - still types its character, so it becomes an unidentified key with
  /// text rather than a dropped keystroke.
  func zenoKeyEvent(action: String, isComposing: Bool) -> Zeno_KeyEvent {
    var event = Zeno_KeyEvent()
    event.action = action
    event.key = KeyNames.name(forMacOSKeycode: UInt16(keyCode)) ?? "unidentified"
    event.modifiers = modifierFlags.zenoNames
    // macOS offers no way to ask which modifiers the layout consumed. ghostty's heuristic,
    // unchanged for years: control and command never contribute to text, everything else is
    // assumed to have.
    event.consumedModifiers = event.modifiers.filter { $0 != "control" && $0 != "super" }
    event.text = zenoText(self.characters) ?? ""
    // The other reading of the same keystroke, for the core to pick between. Only while
    // option is down, because that is the only time the two differ and translating twice on
    // every keypress would cost the input path a layout lookup it never uses.
    if modifierFlags.contains(.option) {
      let withoutOption = modifierFlags.subtracting(.option)
      event.textWithoutOption = zenoText(characters(byApplyingModifiers: withoutOption)) ?? ""
    }
    if let unshifted = unshiftedCodepoint {
      event.unshiftedCodepoint = unshifted.value
    }
    event.isComposing = isComposing
    return event
  }

  /// A translation of this keystroke, with the two cases a terminal must not see.
  private func zenoText(_ produced: String?) -> String? {
    guard let produced else { return nil }
    guard produced.count == 1, let scalar = produced.unicodeScalars.first else {
      return produced
    }

    // A control character means macOS already applied ctrl. The encoder does its own
    // control mapping, and would otherwise apply it twice.
    //
    // Undoing ctrl leaves a character for ctrl+C, but not for Tab, Return, Escape or
    // Backspace, whose characters are control characters with or without it - Backspace's is
    // DEL, which is above the C0 range. Those go with no text, as Ghostty's app sends them:
    // given text, the encoder counts the modifiers as spent on it, so a program in kitty
    // keyboard mode gets a bare Tab for Shift+Tab, a bare Return for Shift+Return, and a bare
    // DEL for Option+Backspace.
    if scalar.isASCIIControl {
      let unwound = characters(byApplyingModifiers: modifierFlags.subtracting(.control))
      guard let first = unwound?.unicodeScalars.first, !first.isASCIIControl else { return nil }
      return unwound
    }

    // Function keys arrive as private-use codepoints. They are keys, not text, and sending
    // them would type a glyph nobody has.
    if scalar.value >= 0xF700 && scalar.value <= 0xF8FF {
      return nil
    }

    return produced
  }

  /// What this key produces with no modifiers at all.
  ///
  /// `characters(byApplyingModifiers: [])` rather than `charactersIgnoringModifiers`, which
  /// changes behavior when control is held and would report the wrong key.
  private var unshiftedCodepoint: Unicode.Scalar? {
    guard type == .keyDown || type == .keyUp else { return nil }
    return characters(byApplyingModifiers: [])?.unicodeScalars.first
  }
}

extension NSEvent.ModifierFlags {
  init(zenoNames: [String]) {
    self = []
    for name in zenoNames {
      switch name {
      case "shift": insert(.shift)
      case "control": insert(.control)
      case "alt": insert(.option)
      case "super": insert(.command)
      default: break
      }
    }
  }

  /// The modifiers that are down, named as the core names them, in a stable order.
  var zenoNames: [String] {
    var names: [String] = []
    if contains(.shift) { names.append("shift") }
    if contains(.control) { names.append("control") }
    if contains(.option) { names.append("alt") }
    if contains(.command) { names.append("super") }
    if contains(.capsLock) { names.append("capsLock") }

    // Which side, from the device-dependent bits AppKit does not expose by name. Only the
    // right-hand bits are checked because the encoding treats left as the default, and a
    // chord with both sides down is not something the protocol can express anyway.
    if rawValue & UInt(NX_DEVICERSHIFTKEYMASK) != 0 { names.append("shiftIsRight") }
    if rawValue & UInt(NX_DEVICERCTLKEYMASK) != 0 { names.append("controlIsRight") }
    if rawValue & UInt(NX_DEVICERALTKEYMASK) != 0 { names.append("altIsRight") }
    if rawValue & UInt(NX_DEVICERCMDKEYMASK) != 0 { names.append("superIsRight") }

    return names
  }
}
