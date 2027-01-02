import AppKit
import SwiftUI
import Testing
import WebKit

@testable import ZenoMac

// Input only reaches a headless window, so all but the refusal run in a process of their own.

@MainActor
private final class Pad: NSView, NSDraggingSource {
  static let type = NSPasteboard.PasteboardType("dev.zeno.test")
  var heard: [String] = []
  var promise: NSFilePromiseProvider?
  var submenu: NSMenu?
  private var began = false

  override var acceptsFirstResponder: Bool { true }
  override func mouseDown(with event: NSEvent) { note("down \(event.clickCount)", event) }
  override func mouseUp(with event: NSEvent) { note("up", event) }
  override func scrollWheel(with event: NSEvent) { note("scroll \(event.scrollingDeltaY)", event) }
  override func otherMouseDown(with event: NSEvent) { note("other", event) }
  override func keyDown(with event: NSEvent) { heard.append("key \(event.characters ?? "")") }
  override func flagsChanged(with event: NSEvent) {
    heard.append(event.modifierFlags.contains(.command) ? "cmd down" : "cmd up")
  }
  override func menu(for event: NSEvent) -> NSMenu? {
    let menu = NSMenu()
    menu.addItem(withTitle: "Close", action: #selector(closed), keyEquivalent: "").target = self
    if let submenu {
      menu.addItem(withTitle: "Move", action: nil, keyEquivalent: "").submenu = submenu
    }
    return menu
  }
  @objc func closed() { heard.append("menu") }

  override func mouseDragged(with event: NSEvent) {
    guard !began else { return }
    began = true
    let item = NSPasteboardItem()
    item.setString("carried", forType: Self.type)
    beginDraggingSession(
      with: [NSDraggingItem(pasteboardWriter: promise ?? item)], event: event, source: self)
  }
  func draggingSession(
    _ session: NSDraggingSession, sourceOperationMaskFor context: NSDraggingContext
  ) -> NSDragOperation { .move }
  func draggingSession(
    _ session: NSDraggingSession, endedAt screenPoint: NSPoint, operation: NSDragOperation
  ) {
    let ends: [NSDragOperation.RawValue: String] = [
      NSDragOperation.move.rawValue: "moved", NSDragOperation.copy.rawValue: "copied",
    ]
    heard.append(ends[operation.rawValue] ?? "abandoned")
  }

  override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation { .move }
  override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
    heard.append("dropped \(sender.draggingPasteboard.string(forType: Self.type) ?? "nothing")")
    return true
  }

  private func note(_ what: String, _ event: NSEvent) {
    let at = convert(event.locationInWindow, from: nil)
    heard.append("\(what) at \(Int(at.x)),\(Int(at.y))")
  }
}

/// Without a title bar, so that its views have every point of it. AppKit gives no such window the
/// keyboard.
private final class PadWindow: NSWindow {
  override var canBecomeKey: Bool { true }
}

/// A window of 400 by 200 points with a pad in each half.
@MainActor
private func pads() -> (window: NSWindow, left: Pad, right: Pad) {
  let window = PadWindow(
    contentRect: NSRect(x: 100, y: 100, width: 400, height: 200), styleMask: [.borderless],
    backing: .buffered, defer: false)
  window.isReleasedWhenClosed = false
  let left = Pad(frame: NSRect(x: 0, y: 0, width: 200, height: 200))
  let right = Pad(frame: NSRect(x: 200, y: 0, width: 200, height: 200))
  right.registerForDraggedTypes([Pad.type])
  window.contentView?.addSubview(left)
  window.contentView?.addSubview(right)
  window.makeKeyAndOrderFront(nil)
  return (window, left, right)
}

/// Promises a file, as a drag of one on another machine does.
private final class Promise: NSObject, NSFilePromiseProviderDelegate {
  func filePromiseProvider(_ promise: NSFilePromiseProvider, fileNameForType type: String)
    -> String
  { "far.txt" }
  func filePromiseProvider(
    _ promise: NSFilePromiseProvider, writePromiseTo url: URL,
    completionHandler: @escaping (Error?) -> Void
  ) { completionHandler(nil) }
}

@MainActor
private final class Page: WKWebView {
  var entered = 0
  override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation {
    entered += 1
    return []
  }
}

/// Counts the pasteboards that this process asks macOS for. A QA box refuses them all.
@MainActor
private enum PasteboardRequests {
  static var made = 0

  static func count() throws {
    typealias Named = @convention(c) (AnyClass, Selector, NSString) -> NSPasteboard
    typealias Plain = @convention(c) (AnyClass, Selector) -> NSPasteboard
    let named = NSSelectorFromString("pasteboardWithName:")
    let byName = try #require(class_getClassMethod(NSPasteboard.self, named))
    let original = unsafeBitCast(method_getImplementation(byName), to: Named.self)
    let counted: @convention(block) (AnyClass, NSString) -> NSPasteboard = { type, name in
      MainActor.assumeIsolated { made += 1 }
      return original(type, named, name)
    }
    method_setImplementation(byName, imp_implementationWithBlock(counted))
    for name in ["generalPasteboard", "pasteboardWithUniqueName"] {
      let selector = NSSelectorFromString(name)
      let method = try #require(class_getClassMethod(NSPasteboard.self, selector))
      let original = unsafeBitCast(method_getImplementation(method), to: Plain.self)
      let counted: @convention(block) (AnyClass) -> NSPasteboard = { type in
        MainActor.assumeIsolated { made += 1 }
        return original(type, selector)
      }
      method_setImplementation(method, imp_implementationWithBlock(counted))
    }
  }
}

@MainActor
private func startHeadless() {
  let home = FileManager.default.temporaryDirectory
    .appendingPathComponent("zeno-input-\(UUID().uuidString)", isDirectory: true)
  #expect(Headless.begin(home: home.path) == nil)
  try? FileManager.default.removeItem(at: home)
  _ = Headless.application()
}

private func at(_ x: Double, _ y: Double) -> Zeno_InputPoint {
  var point = Zeno_InputPoint()
  (point.x, point.y) = (x, y)
  return point
}

private func click(
  _ x: Double, _ y: Double, _ button: Zeno_InputButton = .left, count: UInt32 = 1
) -> Zeno_SendInput.OneOf_Input {
  var click = Zeno_InputClick()
  (click.at, click.button, click.count) = (at(x, y), button, count)
  return .click(click)
}

@Suite("Synthetic input")
struct SyntheticInputTests {
  @Test("a Zeno with windows refuses input")
  @MainActor
  func shown() {
    #expect(throws: InputRefusal.self) { try SyntheticInput.give(.text("x"), to: NSWindow()) }
  }

  @Test("clicks, scrolls and keys reach the view under the pointer or with the keyboard")
  func clicksAndKeys() async {
    await #expect(processExitsWith: .success) {
      try await MainActor.run {
        startHeadless()
        let (window, left, right) = pads()

        #expect(try SyntheticInput.give(click(210, 30, count: 2), to: window) == "Pad")
        #expect(
          right.heard == ["down 1 at 10,170", "up at 10,170", "down 2 at 10,170", "up at 10,170"])
        #expect(left.heard.isEmpty && window.firstResponder === right)

        right.heard = []
        _ = try SyntheticInput.give(.text("hi\n"), to: window)
        #expect(right.heard == ["key h", "key i", "key \r"])

        var scroll = Zeno_InputScroll()
        (scroll.at, scroll.dy) = (at(10, 10), -30)
        _ = try SyntheticInput.give(.scroll(scroll), to: window)
        _ = try SyntheticInput.give(click(10, 10, .middle), to: window)
        #expect(left.heard == ["scroll -30.0 at 10,190", "other at 10,190"])

        #expect(throws: InputRefusal.self) {
          try SyntheticInput.give(click(400, 10), to: window)
        }
        scroll.dy = .nan
        #expect(throws: InputRefusal.self) { try SyntheticInput.give(.scroll(scroll), to: window) }

        right.heard = []
        var held = Zeno_InputClick()
        (held.at, held.modifiers) = (at(210, 30), ["super"])
        _ = try SyntheticInput.give(.click(held), to: window)
        #expect(right.heard == ["cmd down", "down 1 at 10,170", "up at 10,170", "cmd up"])
        #expect(HeadlessWatch.windowsOnScreen().isEmpty)
      }
    }
  }

  @Test("a right click opens a menu, and a click or a title chooses from it")
  func menus() async {
    await #expect(processExitsWith: .success) {
      try await MainActor.run {
        startHeadless()
        let (window, left, _) = pads()
        _ = try SyntheticInput.give(click(10, 10, .right), to: window)
        #expect(SyntheticInput.openMenuItems.map(\.title) == ["Close"])
        #expect(throws: InputRefusal.self) {
          try SyntheticInput.give(.menuItem("Open"), to: window)
        }
        #expect(try SyntheticInput.give(.menuItem("Close"), to: window) == "Close")
        #expect(left.heard == ["menu"] && SyntheticInput.openMenuItems.isEmpty)

        _ = try SyntheticInput.give(click(10, 10, .right), to: window)
        #expect(try SyntheticInput.give(click(30, 26), to: window) == "Close")
        #expect(left.heard == ["menu", "menu"])

        _ = try SyntheticInput.give(click(10, 10, .right), to: window)
        _ = try SyntheticInput.give(click(300, 150), to: window)
        #expect(SyntheticInput.openMenuItems.isEmpty && left.heard.count == 2)

        let (other, _, _) = pads()
        _ = try SyntheticInput.give(click(10, 10, .right), to: window)
        #expect(throws: InputRefusal.self) {
          try SyntheticInput.give(.menuItem("Close"), to: other)
        }
        var drag = Zeno_InputDrag()
        (drag.from, drag.to) = (at(10, 10), at(300, 100))
        #expect(throws: InputRefusal.self) { try SyntheticInput.give(.drag(drag), to: window) }
        HeadlessScreen.shared.menu = nil

        left.submenu = NSMenu()
        left.submenu?.addItem(
          withTitle: "There", action: #selector(Pad.closed), keyEquivalent: ""
        ).target = left
        #expect(HeadlessScreen.shared.key === other)
        _ = try SyntheticInput.give(click(10, 10, .right), to: window)
        _ = try SyntheticInput.give(.menuItem("Move"), to: window)
        #expect(HeadlessScreen.shared.menu?.host === window)
        #expect(try SyntheticInput.give(.menuItem("There"), to: window) == "There")
        #expect(left.heard.count == 3)
        #expect(HeadlessWatch.windowsOnScreen().isEmpty)
      }
    }
  }

  @Test("a drag drops what it carries, and asks macOS for no pasteboard")
  func drags() async {
    await #expect(processExitsWith: .success) {
      try await MainActor.run {
        startHeadless()
        try PasteboardRequests.count()
        _ = NSPasteboard(name: .drag)
        try #require(PasteboardRequests.made > 0, "a request is counted")
        PasteboardRequests.made = 0
        let (window, left, right) = pads()
        var drag = Zeno_InputDrag()
        (drag.from, drag.to, drag.steps) = (at(10, 10), at(300, 100), 5)
        _ = try SyntheticInput.give(.drag(drag), to: window)
        #expect(PasteboardRequests.made == 0)
        #expect(right.heard == ["dropped carried"])
        #expect(left.heard == ["down 1 at 10,190", "moved"])
        #expect(HeadlessWatch.windowsOnScreen().isEmpty)
      }
    }
  }

  @Test("a page is not told of a drag, and no promised file is copied out of the window for it")
  func dragsOverAPage() async {
    await #expect(processExitsWith: .success) {
      try await MainActor.run {
        startHeadless()
        let home = FileManager.default.temporaryDirectory
          .appendingPathComponent("zeno-drag-\(UUID().uuidString)", isDirectory: true)
        setenv("ZENO_HOME", home.path, 1)
        defer { try? FileManager.default.removeItem(at: home) }
        let delegate = Promise()
        for (end, heard) in [(at(300, 100), "abandoned"), (at(900, 100), "copied")] {
          let (window, left, right) = pads()
          let page = Page(frame: right.bounds)
          right.addSubview(page)
          left.promise = NSFilePromiseProvider(fileType: "public.plain-text", delegate: delegate)
          var drag = Zeno_InputDrag()
          (drag.from, drag.to, drag.steps) = (at(10, 10), end, 5)
          _ = try SyntheticInput.give(.drag(drag), to: window)
          #expect(page.entered == 0)
          #expect(right.heard.isEmpty)
          #expect(left.heard == ["down 1 at 10,190", heard])
          window.orderOut(nil)
        }
      }
    }
  }

  @Test("a shifted chord and a title reach the menu bar, and Return and Escape a sheet")
  func chordsAndSheets() async {
    await #expect(processExitsWith: .success) {
      try await MainActor.run {
        startHeadless()
        let (window, left, _) = pads()
        let bar = NSMenu()
        let menu = NSMenu(title: "Pane")
        let item = menu.addItem(
          withTitle: "Rename", action: #selector(Pad.closed), keyEquivalent: "n")
        (item.target, item.keyEquivalentModifierMask) = (left, [.command, .shift])
        let title = NSMenuItem()
        title.submenu = menu
        bar.addItem(title)
        NSApp.mainMenu = bar
        var key = Zeno_InputKey()
        (key.key, key.modifiers) = ("KeyN", ["shift", "super"])
        _ = try SyntheticInput.give(.key(key), to: window)
        #expect(left.heard == ["menu"])
        #expect(try SyntheticInput.give(.menuItem("Pane > Rename"), to: window) == "Rename")
        #expect(left.heard == ["menu", "menu"])
        (item.keyEquivalent, item.keyEquivalentModifierMask) = ("\u{F709}", [])
        (key.key, key.modifiers) = ("F6", [])
        _ = try SyntheticInput.give(.key(key), to: window)
        #expect(left.heard == ["menu", "menu", "menu"])

        var names: [String] = []
        RenameSheet.ask(on: window, subject: "pane", current: "") { names.append($0) }
        _ = try SyntheticInput.give(.text("new\n"), to: window)
        #expect(names == ["new"] && window.sheets.isEmpty)

        RenameSheet.ask(on: window, subject: "pane", current: "") { names.append($0) }
        let (other, _, right) = pads()
        window.makeKeyAndOrderFront(nil)
        _ = try SyntheticInput.give(.text("x"), to: other)
        #expect(names == ["new"] && window.sheets.count == 1)
        #expect(HeadlessScreen.shared.key === other && right.heard.isEmpty)

        (key.key, key.modifiers) = ("Escape", [])
        _ = try SyntheticInput.give(.key(key), to: window)
        #expect(names == ["new"] && window.sheets.isEmpty)
      }
    }
  }

  @Test("the keypad's Enter reaches a view of Zeno's, a button and a text field as Return")
  func keypadEnter() async {
    await #expect(processExitsWith: .success) {
      try await MainActor.run {
        startHeadless()
        let (window, left, _) = pads()
        window.makeFirstResponder(left)
        var key = Zeno_InputKey()
        key.key = "NumpadEnter"
        _ = try SyntheticInput.give(.key(key), to: window)
        #expect(left.heard == ["key \r"])

        left.heard = []
        key.modifiers = ["super"]
        _ = try SyntheticInput.give(.key(key), to: window)
        #expect(left.heard == ["cmd down", "key \r", "cmd up"])

        key.modifiers = []
        var names: [String] = []
        RenameSheet.ask(on: window, subject: "pane", current: "") { names.append($0) }
        _ = try SyntheticInput.give(.text("new"), to: window)
        _ = try SyntheticInput.give(.key(key), to: window)
        #expect(names == ["new"] && window.sheets.isEmpty)
      }
    }
  }

  @Test("text for a named window is refused while a panel over none has the keyboard")
  func panels() async {
    await #expect(processExitsWith: .success) {
      try await MainActor.run {
        startHeadless()
        let (window, left, _) = pads()
        window.makeFirstResponder(left)
        let panel = NSPanel(
          contentRect: NSRect(x: 0, y: 0, width: 200, height: 100), styleMask: [.titled],
          backing: .buffered, defer: false)
        panel.isReleasedWhenClosed = false
        let pad = Pad(frame: NSRect(x: 0, y: 0, width: 200, height: 100))
        panel.contentView?.addSubview(pad)
        panel.makeKeyAndOrderFront(nil)
        panel.makeFirstResponder(pad)

        #expect(throws: InputRefusal.self) {
          try SyntheticInput.give(.text("a"), to: window, named: true)
        }
        #expect(pad.heard.isEmpty && left.heard.isEmpty)
        _ = try SyntheticInput.give(.text("b"), to: window)
        #expect(pad.heard == ["key b"])
        panel.close()
        _ = try SyntheticInput.give(.text("c"), to: window, named: true)
        #expect(left.heard == ["key c"])
      }
    }
  }

  @Test("Escape closes a menu opened while the Shortcuts panel has the keyboard")
  func menuOverShortcutsPanelClosesOnEscape() async {
    await #expect(processExitsWith: .success) {
      try await MainActor.run {
        startHeadless()
        let (window, left, _) = pads()
        window.makeFirstResponder(left)

        let shortcuts = ShortcutsPanel()
        let bar = NSMenu()
        let helpMenu = NSMenu(title: "Help")
        let shortcutsItem = helpMenu.addItem(
          withTitle: "Zeno Shortcuts", action: #selector(Pad.closed), keyEquivalent: "/")
        shortcutsItem.target = left
        shortcutsItem.keyEquivalentModifierMask = [.command]
        let windowMenu = NSMenu(title: "Window")
        let newWindowItem = windowMenu.addItem(
          withTitle: "New Window", action: #selector(Pad.closed), keyEquivalent: "n")
        newWindowItem.target = left
        for submenu in [helpMenu, windowMenu] {
          let title = NSMenuItem(title: submenu.title, action: nil, keyEquivalent: "")
          title.submenu = submenu
          bar.addItem(title)
        }
        NSApp.mainMenu = bar

        var escape = Zeno_InputKey()
        escape.key = "Escape"

        // Reproduces opening Shortcuts, pressing Escape, opening Help -> Zeno Shortcuts,
        // pressing Escape, opening Window, and closing with Escape (unnamed and named).
        shortcuts.show(bindings: [])
        _ = try SyntheticInput.give(.key(escape), to: window)
        #expect(try SyntheticInput.give(.menuItem("Help"), to: window) == "Help")
        #expect(HeadlessScreen.shared.menu?.host == nil)
        #expect(
          try SyntheticInput.give(.menuItem("Zeno Shortcuts"), to: window) == "Zeno Shortcuts")
        shortcuts.show(bindings: [])
        _ = try SyntheticInput.give(.key(escape), to: window)
        #expect(try SyntheticInput.give(.menuItem("Window"), to: window) == "Window")
        #expect(HeadlessScreen.shared.menu?.menu === windowMenu)
        _ = try SyntheticInput.give(.key(escape), to: window)
        #expect(HeadlessScreen.shared.menu == nil)

        // Closing the menu bar menu also succeeds when `--window` names the main window.
        #expect(try SyntheticInput.give(.menuItem("Window"), to: window) == "Window")
        _ = try SyntheticInput.give(.key(escape), to: window, named: true)
        #expect(HeadlessScreen.shared.menu == nil)

        // A context menu opened over a standalone panel also closes on Escape without deadlocking.
        let panel = NSPanel(
          contentRect: NSRect(x: 0, y: 0, width: 200, height: 100),
          styleMask: [.titled, .utilityWindow], backing: .buffered, defer: false)
        panel.isReleasedWhenClosed = false
        panel.makeKeyAndOrderFront(nil)
        let context = NSMenu(title: "Panel")
        context.addItem(withTitle: "Copy", action: nil, keyEquivalent: "")
        HeadlessScreen.shared.open(context, at: .zero, in: nil, over: panel)
        _ = try SyntheticInput.give(.key(escape), to: window, named: true)
        #expect(HeadlessScreen.shared.menu == nil)
        panel.close()
      }
    }
  }

  @Test("a click SwiftUI would lose is refused, and one on a text field in it is not")
  @MainActor
  func swiftUI() {
    #expect(SyntheticInput.isSwiftUI(NSHostingView(rootView: Text("card"))))
    #expect(SyntheticInput.isSwiftUI(OverlayHostingView(rootView: Text("card"))))
    #expect(!SyntheticInput.isSwiftUI(NSTextField(string: "")))
    #expect(!SyntheticInput.isSwiftUI(Pad()))
  }
}
