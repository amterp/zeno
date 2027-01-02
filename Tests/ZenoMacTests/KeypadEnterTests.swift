import AppKit
import SwiftUI
import Testing
import WebKit

@testable import ZenoMac

@Suite("the keypad's Enter", .ownsTheSeam)
@MainActor
struct KeypadEnterTests {
  private func enter(_ flags: NSEvent.ModifierFlags = []) throws -> NSEvent {
    try #require(
      NSEvent.keyEvent(
        with: .keyDown, location: .zero, modifierFlags: flags.union(.numericPad), timestamp: 0,
        windowNumber: 0, context: nil, characters: "\u{3}", charactersIgnoringModifiers: "\u{3}",
        isARepeat: false, keyCode: 0x4C))
  }

  /// Has the core say that the key is Return in the places `isReturn` names.
  private func core(
    where isReturn: @escaping @Sendable (KeypadEnter.Place) -> Bool = { _ in true }
  ) -> RecordingDispatcher {
    let core = RecordingDispatcher { request in
      guard case .readKeypadEnter(let ask) = request.payload, let place = ask.place else {
        return nil
      }
      return .keypadEnterRead(.with { $0.isReturn = isReturn(place) })
    }
    seam(core)
    return core
  }

  private func asked(_ core: RecordingDispatcher) -> [KeypadEnter.Place] {
    core.requests.compactMap {
      if case .readKeypadEnter(let ask) = $0.payload { ask.place } else { nil }
    }
  }

  @Test("is Return to a view of Zeno's, with what is held")
  func isReturn() throws {
    let core = core()
    let read = KeypadEnter.read(try enter([.command, .shift]), by: NSTextView())
    #expect(read.charactersIgnoringModifiers == "\r" && read.keyCode == 0x24)
    #expect(
      read.modifierFlags.intersection(.deviceIndependentFlagsMask) == [.command, .shift])
    let send = Core.Binding(
      action: "send_message", key: "Enter", modifiers: ["super"], inTextField: true)
    #expect(send.matches(KeypadEnter.read(try enter(.command), by: nil)))
    guard case .readKeypadEnter(let ask)? = core.requests.first?.payload else {
      Issue.record("the core was not asked")
      return
    }
    #expect(ask.key.key == "NumpadEnter" && Set(ask.key.modifiers) == ["super", "shift"])
  }

  @Test("stays itself for a terminal and a web page, whatever the core would say")
  func staysItself() throws {
    let core = core()
    let pressed = try enter(.command)
    #expect(KeypadEnter.read(pressed, by: SurfaceView(frame: .zero)) === pressed)
    let page = WKWebView(frame: .zero)
    let inside = NSView()
    page.addSubview(inside)
    #expect(KeypadEnter.read(pressed, by: page) === pressed)
    #expect(KeypadEnter.read(pressed, by: inside) === pressed)
    #expect(asked(core).isEmpty)
  }

  @Test("stays itself where the core says something has the key, and a chord on it matches")
  func bound() throws {
    _ = core(where: { _ in false })
    let pressed = try enter(.command)
    #expect(KeypadEnter.read(pressed, by: nil) === pressed)
    #expect(NumpadAlias.mainRow(of: pressed) == nil)
    let binding = Core.Binding(
      action: "send_message", key: "NumpadEnter", modifiers: ["super"], inTextField: true)
    #expect(binding.matches(pressed))
  }

  /// The input method chooses a word with the key, and may tell the two apart.
  @Test("stays itself while an input method composes")
  func composing() throws {
    _ = core()
    let text = NSTextView()
    text.setMarkedText(
      "に", selectedRange: NSRange(location: 1, length: 0),
      replacementRange: NSRange(location: NSNotFound, length: 0))
    try #require(text.hasMarkedText())
    let pressed = try enter()
    #expect(KeypadEnter.read(pressed, by: text) === pressed)
    text.unmarkText()
    #expect(KeypadEnter.read(pressed, by: text).keyCode == 0x24)
  }

  @Test("the core is told where the keyboard is and which chords are read there")
  func places() {
    func actions(_ responder: NSResponder?) -> [String]? {
      if case .view(let view) = KeypadEnter.place(of: responder) { view.actions } else { nil }
    }
    #expect(KeypadEnter.place(of: SurfaceView(frame: .zero)) == .terminal(true))
    let quick = SurfaceView(frame: .zero)
    quick.quickTerminal = (pane: PaneKey(daemon: "local", pane: "p1"), presentation: 7)
    #expect(KeypadEnter.place(of: quick) == .quickTerminal(7))

    let card = OverlayHostingView(rootView: EmptyView())
    let field = NSTextView()
    card.addSubview(field)
    #expect(actions(field) == [])
    card.sendsReply = true
    #expect(actions(field) == ["send_message"])
    #expect(actions(NSTextView()) == [], "the omni bar or a sheet")
    #expect(actions(nil) == [])
  }

  /// A window with the keyboard in none of its views reads a conversation's chords only while it
  /// shows one there. An empty window reads only the menu's.
  @Test("a conversation's chords are read in a window only while it has the keyboard")
  func conversationInAWindow() throws {
    _ = NSApplication.shared
    _ = core()
    let zeno = ZenoWindow(
      renderer: try sharedRenderer(installAsCurrent: false), executable: "/unused")
    defer {
      zeno.window.delegate = nil
      zeno.window.close()
    }
    func actions() -> [String]? {
      guard case .view(let view) = KeypadEnter.place(of: zeno.window) else { return nil }
      return view.actions
    }
    #expect(actions() == [])
    let pane = PaneKey(daemon: "local", pane: "p1")
    let group = ConversationGroup(daemon: "local", group: "g")
    zeno.apply(
      WindowContents(
        tab: "t1",
        tree: .pane(.init(paneID: pane.pane, linkSocketPath: nil, conversation: group)),
        keyboard: pane))
    #expect(actions() == ["send_message", "close_conversation"])
    zeno.apply(WindowContents(tab: nil, tree: nil, keyboard: nil))
    #expect(actions() == [])
  }

  /// A terminal gets the key that was pressed, and the menu bar is asked before it.
  @Test("a menu's chord on Return leaves the key to a pane that has its own chord on it")
  func menuOverATerminal() throws {
    final class Target: NSObject {
      var pressed = 0
      @objc func splitRight(_ sender: Any?) { pressed += 1 }
    }
    let keyboard = KeypadEnter.keyboard
    defer { KeypadEnter.keyboard = keyboard }
    let terminal = SurfaceView(frame: .zero)
    KeypadEnter.keyboard = { terminal }
    let item = NSMenuItem(
      title: "Split", action: #selector(Target.splitRight(_:)), keyEquivalent: "\r")
    item.keyEquivalentModifierMask = .command
    let target = Target()
    item.target = target
    let menu = MainMenu()
    menu.addItem(item)

    let keeps = core(where: { $0 != .terminal(true) })
    #expect(!menu.performKeyEquivalent(with: try enter(.command)))
    #expect(asked(keeps) == [.terminal(true)])
    _ = core()
    #expect(menu.performKeyEquivalent(with: try enter(.command)))
    #expect(target.pressed == 1)
  }
}
