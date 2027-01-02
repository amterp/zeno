import AppKit
import Testing

@testable import ZenoMac

// A chord pressed on the numeric keypad does what the same chord on its main-row key does. AppKit
// matches a menu's key equivalents by the character typed, and ⌘ with the keypad's + types `+`,
// which no item is on (kan a_3E1tGC2RL).

@Suite("a chord on the numeric keypad", .ownsTheSeam)
struct NumpadAliasTests {
  @MainActor
  @Test("the text size chords work from the keypad's +, - and 0")
  func theTextSizeChordsWorkFromTheKeypad() throws {
    let restore = editingNothing()
    defer { restore() }
    let target = FontSizeTarget()
    let menu = AppMenu.build(
      target: target,
      bindings: [
        .init(action: "increase_font_size", key: "Equal", modifiers: ["super"]),
        .init(action: "decrease_font_size", key: "Minus", modifiers: ["super"]),
        .init(action: "reset_font_size", key: "Digit0", modifiers: ["super"]),
      ])

    #expect(menu.performKeyEquivalent(with: try keypad("+", keyCode: 0x45, flags: .command)))
    #expect(menu.performKeyEquivalent(with: try keypad("-", keyCode: 0x4E, flags: .command)))
    #expect(menu.performKeyEquivalent(with: try keypad("0", keyCode: 0x52, flags: .command)))
    #expect(target.pressed == ["bigger", "smaller", "actual"])
  }

  @MainActor
  @Test("a keypad key without ⌘ or ⌃ is typing, and the menu leaves it to the pane")
  func aKeypadKeyWithoutACommandIsTyping() throws {
    let restore = editingNothing()
    defer { restore() }
    let target = FontSizeTarget()
    let menu = AppMenu.build(
      target: target,
      bindings: [.init(action: "increase_font_size", key: "Equal", modifiers: ["super"])])

    #expect(!menu.performKeyEquivalent(with: try keypad("+", keyCode: 0x45, flags: [])))
    #expect(!menu.performKeyEquivalent(with: try keypad("+", keyCode: 0x45, flags: .shift)))
    #expect(!menu.performKeyEquivalent(with: try keypad("+", keyCode: 0x45, flags: .option)))
    #expect(target.pressed.isEmpty)
  }

  @MainActor
  @Test(
    "the keypad's Enter works a chord on Enter, whatever is held with it",
    arguments: [["super"], ["control"], ["alt"], ["super", "shift"], []])
  func theKeypadsEnterIsEnter(modifiers: [String]) throws {
    let restore = editingNothing()
    defer { restore() }
    let target = FontSizeTarget()
    let menu = AppMenu.build(
      target: target,
      bindings: [.init(action: "increase_font_size", key: "Enter", modifiers: modifiers)])
    let flags = menuModifiers(modifiers)

    #expect(menu.performKeyEquivalent(with: try keypad("\u{3}", keyCode: 0x4C, flags: flags)))
    // Fn and Return on a keyboard with no keypad.
    #expect(
      menu.performKeyEquivalent(with: try press("\u{3}", keyCode: 0x4C, flags: [.function, flags])))
    #expect(target.pressed == ["bigger", "bigger"])
  }

  @MainActor
  @Test("a chord on the keypad's Enter is its own, and Enter's beside it stays Enter's")
  func theKeypadsEnterCanBeBound() throws {
    let restore = editingNothing()
    defer { restore() }
    let target = FontSizeTarget()
    let menu = AppMenu.build(
      target: target,
      bindings: [
        .init(action: "increase_font_size", key: "Enter", modifiers: ["control"]),
        .init(action: "decrease_font_size", key: "NumpadEnter", modifiers: ["control"]),
      ])

    #expect(
      menu.performKeyEquivalent(with: try keypad("\u{3}", keyCode: 0x4C, flags: .control)))
    #expect(menu.performKeyEquivalent(with: try press("\r", keyCode: 0x24, flags: .control)))
    #expect(target.pressed == ["smaller", "bigger"])
    // ⌃C types the character the keypad's Enter does.
    let controlC = try #require(
      NSEvent.keyEvent(
        with: .keyDown, location: .zero, modifierFlags: .control, timestamp: 0, windowNumber: 0,
        context: nil, characters: "\u{3}", charactersIgnoringModifiers: "c", isARepeat: false,
        keyCode: 0x08))
    #expect(!menu.performKeyEquivalent(with: controlC))
  }

  @MainActor
  @Test("only the keypad's keys that type a main-row key's character stand for one")
  func whichKeysStandForAMainRowKey() throws {
    #expect(NumpadAlias.mainRowKey(forNumpadKeyNamed: "NumpadAdd") == "Equal")
    #expect(NumpadAlias.mainRowKey(forNumpadKeyNamed: "NumpadSubtract") == "Minus")
    #expect(NumpadAlias.mainRowKey(forNumpadKeyNamed: "Numpad7") == "Digit7")
    #expect(NumpadAlias.mainRowKey(forNumpadKeyNamed: "NumpadDecimal") == "Period")
    #expect(NumpadAlias.mainRowKey(forNumpadKeyNamed: "NumpadMultiply") == nil)
    #expect(NumpadAlias.mainRowKey(forNumpadKeyNamed: "NumpadEnter") == nil)
    #expect(NumpadAlias.mainRowKey(forNumpadKeyNamed: "Digit7") == nil)

    // A main-row key carries no keypad flag, so it is never offered twice.
    let mainRow = try #require(
      NSEvent.keyEvent(
        with: .keyDown, location: .zero, modifierFlags: .command, timestamp: 0, windowNumber: 0,
        context: nil, characters: "=", charactersIgnoringModifiers: "=", isARepeat: false,
        keyCode: 0x18))
    #expect(NumpadAlias.mainRow(of: mainRow) == nil)
  }

  @MainActor
  @Test("the run log calls a keypad chord a chord, with the key that was pressed")
  func theRecordNamesTheKeypadKey() throws {
    let item = NSMenuItem(
      title: "Bigger Text", action: #selector(ZenoWindow.increaseFontSize(_:)),
      keyEquivalent: "=")
    item.keyEquivalentModifierMask = .command
    item.representedObject = "increase_font_size"

    let fields = try #require(
      BoundAction.record(item: item, event: try keypad("+", keyCode: 0x45, flags: .command)))

    #expect(fields["source"] == "chord")
    #expect(fields["key"] == "NumpadAdd")
  }
}

/// A keypad key as macOS delivers it: its character, and the keypad flag beside `flags`.
private func keypad(_ characters: String, keyCode: UInt16, flags: NSEvent.ModifierFlags) throws
  -> NSEvent
{
  try press(characters, keyCode: keyCode, flags: flags.union(.numericPad))
}

private func press(_ characters: String, keyCode: UInt16, flags: NSEvent.ModifierFlags) throws
  -> NSEvent
{
  try #require(
    NSEvent.keyEvent(
      with: .keyDown, location: .zero, modifierFlags: flags, timestamp: 0,
      windowNumber: 0, context: nil, characters: characters,
      charactersIgnoringModifiers: characters, isARepeat: false, keyCode: keyCode))
}

/// Has the Edit menu, which every built menu bar holds, see no text being edited, and returns what
/// puts its own answer back.
@MainActor
private func editingNothing() -> () -> Void {
  _ = NSApplication.shared
  let (text, canvas) = (EditMenu.editedText, EditMenu.editedCanvas)
  EditMenu.editedText = { nil }
  EditMenu.editedCanvas = { nil }
  return { (EditMenu.editedText, EditMenu.editedCanvas) = (text, canvas) }
}

@MainActor
private final class FontSizeTarget: NSObject {
  var pressed: [String] = []
  @objc func increaseFontSize(_ sender: Any?) { pressed.append("bigger") }
  @objc func decreaseFontSize(_ sender: Any?) { pressed.append("smaller") }
  @objc func resetFontSize(_ sender: Any?) { pressed.append("actual") }
}
