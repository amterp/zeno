import AppKit
import Testing

@testable import ZenoMac

// A headless Zeno shows nothing (docs/cli/headless.md). The tests that replace AppKit's methods
// run in a process of their own, since the replacements last as long as the process does.

@Suite("Headless homes")
struct HeadlessHomeTests {
  private let scratch: URL
  private let personal: URL

  init() throws {
    scratch = FileManager.default.temporaryDirectory
      .appendingPathComponent("zeno-headless-\(UUID().uuidString)", isDirectory: true)
    personal = scratch.appendingPathComponent("person/.zeno", isDirectory: true)
    try FileManager.default.createDirectory(at: personal, withIntermediateDirectories: true)
  }

  private func refusal(_ home: URL?) -> String? {
    Headless.refusal(home: home, personal: [personal])
  }

  private func directory(_ path: String) throws -> URL {
    let url = scratch.appendingPathComponent(path, isDirectory: true)
    try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
    return url
  }

  @Test("a directory of its own is accepted, whether or not it exists yet")
  func aHomeOfItsOwn() throws {
    defer { try? FileManager.default.removeItem(at: scratch) }
    #expect(refusal(scratch.appendingPathComponent("new")) == nil)
    #expect(refusal(try directory("empty")) == nil)
    #expect(refusal(scratch.appendingPathComponent("person/.zeno-qa")) == nil)
  }

  @Test("no home is refused, rather than falling back to the everyday one")
  func noHome() {
    defer { try? FileManager.default.removeItem(at: scratch) }
    #expect(refusal(nil)?.contains("ZENO_HOME") == true)
  }

  @Test("a home set to nothing is refused, rather than read as this directory")
  @MainActor
  func anEmptyHome() {
    defer { try? FileManager.default.removeItem(at: scratch) }
    #expect(Headless.begin(home: "")?.contains("ZENO_HOME") == true)
    #expect(Headless.begin(home: nil)?.contains("ZENO_HOME") == true)
    #expect(!Headless.isOn)
  }

  @Test("the everyday home is refused however it is spelled, and so is one inside or around it")
  func theEverydayHome() throws {
    defer { try? FileManager.default.removeItem(at: scratch) }
    let link = scratch.appendingPathComponent("link")
    try FileManager.default.createSymbolicLink(at: link, withDestinationURL: personal)
    for home in [
      personal, link, link.appendingPathComponent("not-yet"),
      personal.appendingPathComponent("qa"), scratch.appendingPathComponent("person"),
      scratch.appendingPathComponent("person/other/../.zeno"),
      scratch.appendingPathComponent("PERSON/.Zeno"),
    ] {
      #expect(refusal(home) != nil, "\(home.path) was accepted")
    }
  }

  @Test("a home a Zeno with windows has used is refused, and a headless one's own is not")
  func aUsedHome() throws {
    defer { try? FileManager.default.removeItem(at: scratch) }
    let home = try directory("used")
    _ = try directory("used/state")
    #expect(refusal(home)?.contains("with windows") == true)
    #expect(Headless.refusalToShow(home: home) == nil)

    try Data().write(to: Headless.marker(home))
    #expect(refusal(home) == nil)
    #expect(Headless.refusalToShow(home: home)?.contains("--headless") == true)
  }

  @Test("the account's own home counts as the person's under a changed HOME")
  func aChangedHome() {
    defer { try? FileManager.default.removeItem(at: scratch) }
    let homes = Headless.personalHomes(environment: ["HOME": "/tmp/elsewhere"]).map(\.path)
    #expect(homes.contains("/tmp/elsewhere/.zeno"))
    #expect(homes.count == 2)
  }
}

@MainActor
@Suite("Headless screen")
struct HeadlessScreenTests {
  private final class Window: NSWindow {
    var told: [String] = []
    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { true }
    override func becomeKey() { told.append("key") }
    var onResignKey: (() -> Void)?
    override func resignKey() {
      told.append("not key")
      onResignKey?()
    }
    override func becomeMain() { told.append("main") }
    override func resignMain() { told.append("not main") }
  }

  private let screen = HeadlessScreen()

  private func window() -> Window {
    let window = Window(
      contentRect: NSRect(x: 0, y: 0, width: 300, height: 200), styleMask: [.titled],
      backing: .buffered, defer: true)
    window.isReleasedWhenClosed = false
    return window
  }

  @Test("the keyboard moves between windows, and each is told")
  func theKeyboard() {
    let (one, two) = (window(), window())
    screen.makeKey(one)
    #expect(screen.key == nil, "a window that is not up took the keyboard")

    screen.front(one)
    screen.makeKey(one)
    screen.front(two)
    screen.makeKey(two)
    #expect(screen.key === two && screen.main === two)
    #expect(one.told == ["key", "main", "not key", "not main"])

    screen.out(two)
    #expect(screen.key === one && screen.main === one)
    #expect(!screen.shows(two))
  }

  @Test("a sheet holds its window's keyboard until it ends, and then answers")
  func aSheet() {
    let (host, sheet) = (window(), window())
    screen.front(host)
    screen.makeKey(host)
    var answered: [NSApplication.ModalResponse] = []
    screen.begin(sheet, on: host) { answered.append($0) }
    screen.makeKey(host)
    #expect(screen.key === sheet)
    #expect(screen.host(of: sheet) === host)
    #expect(screen.windows.map(ObjectIdentifier.init) == [host, sheet].map(ObjectIdentifier.init))

    screen.end(sheet, returning: .OK)
    #expect(answered == [.OK])
    #expect(screen.key === host && screen.sheets.isEmpty && !screen.shows(sheet))
    screen.end(sheet, returning: .OK)
    #expect(answered == [.OK], "a sheet that had ended answered again")
  }

  // The omni bar closes as it loses the keyboard, and hands it back to the window it was over.
  @Test("a window asked for keeps the keyboard when the one losing it gives it elsewhere")
  func aPanelThatGivesTheKeyboardBack() {
    let (host, panel, other) = (window(), window(), window())
    for each in [host, panel, other] { screen.front(each) }
    screen.makeKey(panel)
    panel.onResignKey = { [screen] in screen.makeKey(host) }
    screen.makeKey(other)
    #expect(screen.key === other && screen.main === other)
    #expect(host.told.last == "not main" || host.told.last == "not key")
    #expect(other.told.contains("key") && other.told.last == "main")
  }

  @Test("a sheet takes its window's appearance, and follows a theme changed under it")
  func aSheetsAppearance() {
    let (host, sheet) = (window(), window())
    screen.front(host)
    for name in [NSAppearance.Name.aqua, .darkAqua] {
      host.appearance = NSAppearance(named: name)
      screen.begin(sheet, on: host, ended: nil)
      #expect(sheet.effectiveAppearance.name == name)
      host.appearance = NSAppearance(named: name == .aqua ? .darkAqua : .aqua)
      #expect(sheet.effectiveAppearance.name == host.effectiveAppearance.name)
      screen.end(sheet, returning: .OK)
    }
  }

  @Test("a second sheet waits for the first to be answered")
  func aSecondSheet() {
    let (host, first, second) = (window(), window(), window())
    screen.front(host)
    var answered: [String] = []
    screen.begin(first, on: host) { _ in answered.append("first") }
    screen.begin(second, on: host) { _ in answered.append("second") }
    #expect(screen.sheet(on: host) === first && !screen.shows(second))
    screen.end(first, returning: .OK)
    #expect(screen.sheet(on: host) === second && screen.key === second)
    screen.end(second, returning: .OK)
    #expect(answered == ["first", "second"] && screen.key === host)
  }

  @Test("a window off the screen takes its sheet along, and a closed one loses it")
  func aSheetWithoutItsWindow() {
    let (host, other, first, second) = (window(), window(), window(), window())
    screen.front(other)
    screen.front(host)
    var answered: [NSApplication.ModalResponse] = []
    screen.begin(first, on: host) { answered.append($0) }
    screen.begin(second, on: host) { answered.append($0) }
    screen.out(host)
    #expect(!screen.shows(first) && screen.key === other)
    screen.front(host)
    #expect(screen.shows(first) && screen.sheet(on: host) === first)
    #expect(answered.isEmpty)

    screen.closed(host)
    #expect(answered == [.cancel, .cancel])
    #expect(screen.sheet(on: host) == nil && screen.sheets.isEmpty)
    #expect(screen.windows == [other] && screen.key === other)
    screen.front(host)
    #expect(!screen.shows(first) && !screen.shows(second))
  }

  @Test("a child window follows its parent to the front and off the screen")
  func aChild() {
    let (parent, child, other) = (window(), window(), window())
    screen.front(parent)
    screen.add(child, to: parent, ordered: .above)
    screen.front(other)
    screen.front(parent)
    #expect(screen.windows.last === child)
    screen.out(parent)
    #expect(!screen.shows(child))
  }
}

@MainActor
@Suite("Headless intercepts")
struct HeadlessInterceptTests {
  // A subclass with its own version of a replaced method would still reach the window server.
  @Test("no window class Zeno shows overrides a replaced method unnoticed")
  func overrides() {
    let classes: [AnyClass] = [
      NSPanel.self, KeyboardWindow.self, QuickTerminalPanel.self, type(of: NSAlert().window),
      type(of: NSColorPanel.shared),
    ]
    for (original, _) in HeadlessIntercepts.windowMethods {
      let own = class_getInstanceMethod(NSWindow.self, original).map(method_getImplementation)
      #expect(own != nil, "NSWindow has no \(original)")
      for type in classes {
        let theirs = class_getInstanceMethod(type, original).map(method_getImplementation)
        #expect(theirs == own, "\(type) has its own \(original)")
      }
    }
  }

  // Some ways to reach the person are not methods that can be replaced: a C function, or a window
  // another process owns. Each has one place that asks whether this Zeno is headless.
  @Test("what cannot be replaced is called from one place")
  func oneDoor() throws {
    let sources = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
      .appendingPathComponent("../../Sources").standardizedFileURL
    let doors = [
      "NSSound.beep": ["Beep.swift"], "NSBeep(": [],
      "NSOpenPanel(": ["WKCanvasBrowser.swift"], "NSSavePanel(": [],
      "UNUserNotificationCenter.current": ["Notifications.swift"],
      "RegisterEventHotKey(": ["GlobalHotkeys.swift"], "NSStatusBar": [],
    ]
    var read = 0
    for case let file as URL in try #require(
      FileManager.default.enumerator(at: sources, includingPropertiesForKeys: nil))
    where file.pathExtension == "swift" {
      let text = try String(contentsOf: file, encoding: .utf8)
      read += 1
      for (call, allowed) in doors where text.contains(call) {
        #expect(allowed.contains(file.lastPathComponent), "\(file.path) calls \(call)")
      }
    }
    #expect(read > 50)
  }

  // SwiftUI asks for the modifiers on its display link's thread while it animates a view.
  @Test("the pointer, buttons, modifiers and a window's scale can be read on any thread")
  func readOffTheMainThread() async {
    await #expect(processExitsWith: .success) {
      let window = await MainActor.run {
        HeadlessIntercepts.install()
        HeadlessScreen.shared.pointer = NSPoint(x: 12, y: 34)
        HeadlessScreen.shared.heldModifiers = [.command, .shift]
        HeadlessScreen.shared.pressedButtons = 2
        return NSWindow()
      }
      await withCheckedContinuation { done in
        DispatchQueue.global().async {
          #expect(NSEvent.mouseLocation == NSPoint(x: 12, y: 34))
          #expect(NSEvent.modifierFlags == [.command, .shift])
          #expect(NSEvent.pressedMouseButtons == 2)
          #expect(window.value(forKey: "backingScaleFactor") as? CGFloat == 2)
          done.resume()
        }
      }
    }
  }

  @Test("windows, sheets, alerts, menus and the clipboard stay off the person's Mac")
  func nothingIsShown() async {
    await #expect(processExitsWith: .success) {
      await MainActor.run {
        HeadlessIntercepts.install()

        let window = NSWindow(
          contentRect: NSRect(x: 100, y: 100, width: 500, height: 400), styleMask: [.titled],
          backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.makeKeyAndOrderFront(nil)
        #expect(window.isVisible && window.isKeyWindow && window.isMainWindow)
        #expect(window.occlusionState.contains(.visible))

        let panel = NSPanel(
          contentRect: NSRect(x: 0, y: 0, width: 200, height: 100), styleMask: [.titled],
          backing: .buffered, defer: false)
        panel.orderFrontRegardless()
        window.addChildWindow(panel, ordered: .above)
        #expect(panel.isVisible && panel.parent === window)
        NSColorPanel.shared.orderFront(nil)

        var answered: NSApplication.ModalResponse?
        let alert = NSAlert()
        alert.messageText = "Close this pane?"
        alert.addButton(withTitle: "Close")
        alert.addButton(withTitle: "Cancel")
        alert.beginSheetModal(for: window) { answered = $0 }
        #expect(window.attachedSheet === alert.window && alert.window.isKeyWindow)
        #expect(alert.runModal() == .cancel)

        let menu = NSMenu(title: "Pane")
        menu.addItem(withTitle: "Split Right", action: nil, keyEquivalent: "")
        _ = menu.popUp(positioning: nil, at: .zero, in: window.contentView)
        #expect(HeadlessScreen.shared.menu?.menu === menu)
        // Checked before one is pressed, which would otherwise open on the person's screen.
        let methods = HeadlessIntercepts.privateMenuMethods()
        try? #require(methods.count > 1)
        // The one WebKit calls for a page's `<select>`, in PopupMenu.mm.
        #expect(
          methods.contains {
            NSStringFromSelector(method_getName($0))
              == "popUpMenu:atLocation:width:forView:withSelectedItem:withFont:withFlags:withOptions:"
          })
        if Set(methods.map { unsafeBitCast(method_getImplementation($0), to: Int.self) }).count == 1
        {
          let popUp = NSPopUpButton(frame: NSRect(x: 0, y: 0, width: 80, height: 24))
          popUp.addItems(withTitles: ["one", "two"])
          window.contentView?.addSubview(popUp)
          popUp.performClick(nil)
          #expect(popUp.titleOfSelectedItem == "one")
        } else {
          Issue.record("a private menu method was left as AppKit's")
        }

        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString("headless", forType: .string)
        #expect(NSPasteboard.general.string(forType: .string) == "headless")
        #expect(NSPasteboard.general.name != .general)

        HeadlessScreen.shared.pointer = window.convertPoint(toScreen: NSPoint(x: 30, y: 40))
        HeadlessScreen.shared.heldModifiers = .option
        #expect(window.mouseLocationOutsideOfEventStream == NSPoint(x: 30, y: 40))
        #expect(NSEvent.mouseLocation == HeadlessScreen.shared.pointer)
        #expect(NSEvent.modifierFlags == .option && NSEvent.pressedMouseButtons == 0)

        window.displayIfNeeded()
        RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.3))
        #expect(HeadlessWatch.windowsOnScreen().isEmpty)

        alert.buttons[1].performClick(nil)
        #expect(answered == .alertSecondButtonReturn)
        #expect(window.attachedSheet == nil && window.isKeyWindow)
        window.close()
        #expect(!window.isVisible && !panel.isVisible)
        #expect(HeadlessWatch.windowsOnScreen().isEmpty)
      }
    }
  }

  @Test("Tab, Space and Return press a plugin card's buttons in a headless window")
  func cardButtonsHearSpaceAndReturn() async {
    await #expect(processExitsWith: .success) {
      await MainActor.run {
        let scratch = FileManager.default.temporaryDirectory
          .appendingPathComponent("zeno-headless-card-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: scratch) }
        if let refusal = Headless.begin(home: scratch.path) {
          Issue.record("Headless.begin failed: \(refusal)")
          return
        }
        let app = Headless.application()
        app.finishLaunching()

        let window = NSWindow(
          contentRect: NSRect(x: 0, y: 0, width: 800, height: 600), styleMask: [.titled],
          backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        let root = NSView(frame: NSRect(x: 0, y: 0, width: 800, height: 600))
        let typing = NSTextView(frame: NSRect(x: 0, y: 0, width: 100, height: 20))
        let host = OverlayHost()
        final class Targets: OverlayTargets {
          let root: NSView
          init(_ root: NSView) { self.root = root }
          func overlayPlace(of target: Zeno_OverlayTarget, in root: NSView)
            -> (place: OverlayGeometry.Place, covers: [CGRect])
          { (.rect(root.bounds), []) }
          func overlaySafeRect(in root: NSView) -> CGRect { root.bounds }
          func overlayReserved(in root: NSView) -> [Zeno_OverlayReserved] { [] }
        }
        let targets = Targets(root)
        window.contentView = root
        root.addSubview(typing)
        host.view.frame = root.bounds
        root.addSubview(host.view)
        host.targets = targets
        host.announce = { _ in }
        host.reduceMotion = { true }
        host.increaseContrast = { false }
        var pressed: [String] = []
        host.requests = OverlayRequests(
          layout: { request in
            var layout = Zeno_OverlayLayout()
            layout.revision = request.revision
            layout.layoutEpoch = request.layoutEpoch
            layout.placements = request.measured.map { measured in
              var placement = Zeno_OverlayPlacement()
              placement.id = measured.id
              placement.presentation = .shown
              placement.rect = OverlayGeometry.wire(
                CGRect(x: 484, y: 16, width: measured.widthPt, height: measured.heightPt))
              return placement
            }
            return layout
          },
          respond: { response, _ in
            if case .button(let button) = response.response { pressed.append(button) }
            return nil
          })

        window.makeKeyAndOrderFront(nil)
        window.makeFirstResponder(typing)

        var target = Zeno_OverlayTarget()
        target.id = "window"
        target.role = .window
        var card = Zeno_OverlayCardView()
        card.id = "c1"
        card.target = "window"
        card.generation = 1
        card.answerable = true
        card.content.title = "Keyboard check"
        card.content.actions = [
          .with {
            $0.id = "first"
            $0.label = "First"
          },
          .with {
            $0.id = "second"
            $0.label = "Second"
          },
        ]
        var changed = Zeno_OverlaysChanged()
        changed.revision = 1
        changed.targets = [target]
        changed.cards = [card]
        host.apply(changed)
        host.layoutNow()
        window.displayIfNeeded()
        RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.1))

        #expect(host.enterNext())
        RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.1))

        @MainActor func send(_ keyName: String) {
          var key = Zeno_InputKey()
          key.key = keyName
          let sent = try? SyntheticInput.give(.key(key), to: window)
          #expect(sent != nil, "SyntheticInput refused \(keyName)")
          RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.05))
        }

        // First Tab lands on Dismiss, second on "first", third on "second".
        send("Tab")
        send("Tab")
        send("Space")
        #expect(pressed == ["first"], "Space must activate the focused card button")

        send("Tab")
        send("Enter")
        #expect(pressed == ["first", "second"], "Return must activate the focused card button")

        window.close()
      }
    }
  }

  @Test("with raised limits a very long cut card keeps its rendered Dismiss button reachable")
  func cutLongCardDismissButtonActivatesByKeyboard() async {
    await #expect(processExitsWith: .success) {
      await MainActor.run {
        let scratch = FileManager.default.temporaryDirectory
          .appendingPathComponent("zeno-headless-dismiss-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: scratch) }
        if let refusal = Headless.begin(home: scratch.path) {
          Issue.record("Headless.begin failed: \(refusal)")
          return
        }
        let app = Headless.application()
        app.finishLaunching()

        let window = NSWindow(
          contentRect: NSRect(x: 0, y: 0, width: 800, height: 600), styleMask: [.titled],
          backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        let root = NSView(frame: NSRect(x: 0, y: 0, width: 800, height: 600))
        let typing = NSTextView(frame: NSRect(x: 0, y: 0, width: 100, height: 20))
        let host = OverlayHost()
        final class Targets: OverlayTargets {
          let root: NSView
          init(_ root: NSView) { self.root = root }
          func overlayPlace(of target: Zeno_OverlayTarget, in root: NSView)
            -> (place: OverlayGeometry.Place, covers: [CGRect])
          { (.rect(root.bounds), []) }
          func overlaySafeRect(in root: NSView) -> CGRect { root.bounds }
          func overlayReserved(in root: NSView) -> [Zeno_OverlayReserved] { [] }
        }
        let targets = Targets(root)
        window.contentView = root
        root.addSubview(typing)
        host.view.frame = root.bounds
        root.addSubview(host.view)
        host.targets = targets
        host.announce = { _ in }
        host.reduceMotion = { true }
        host.increaseContrast = { false }
        let maxHeight = 600.0 * 0.90
        var dismissed = false
        host.requests = OverlayRequests(
          layout: { request in
            var layout = Zeno_OverlayLayout()
            layout.revision = request.revision
            layout.layoutEpoch = request.layoutEpoch
            layout.placements = request.measured.map { measured in
              var placement = Zeno_OverlayPlacement()
              placement.id = measured.id
              placement.presentation = .shown
              let height = min(maxHeight, measured.heightPt)
              placement.rect = OverlayGeometry.wire(
                CGRect(x: 484, y: 16, width: measured.widthPt, height: height))
              return placement
            }
            return layout
          },
          respond: { response, _ in
            if case .dismiss = response.response { dismissed = true }
            return nil
          })

        window.makeKeyAndOrderFront(nil)
        window.makeFirstResponder(typing)

        var target = Zeno_OverlayTarget()
        target.id = "window"
        target.role = .window
        var card = Zeno_OverlayCardView()
        card.id = "long-1"
        card.target = "window"
        card.generation = 1
        card.answerable = true
        card.content.title = "Long card"
        card.content.body = (1...80).map { line in
          var block = Zeno_MarkdownBlock()
          var run = Zeno_MarkdownRun()
          run.text = "Paragraph \(line) of a very long card that exceeds the window height."
          block.paragraph.runs = [run]
          return block
        }
        var changed = Zeno_OverlaysChanged()
        changed.revision = 1
        changed.targets = [target]
        changed.cards = [card]
        host.apply(changed)
        host.layoutNow()
        window.displayIfNeeded()
        RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.1))

        let chrome = host.chrome(for: "long-1")
        #expect(chrome != nil)
        if let chrome {
          #expect(chrome.frame.minY >= 0 && chrome.frame.maxY <= 600)
          #expect(Double(chrome.content.fittingSize.height) <= maxHeight + 0.5)
        }

        #expect(host.enterNext())
        RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.1))

        @MainActor func send(_ keyName: String) {
          var key = Zeno_InputKey()
          key.key = keyName
          let sent = try? SyntheticInput.give(.key(key), to: window)
          #expect(sent != nil, "SyntheticInput refused \(keyName)")
          RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.05))
        }

        // First Tab inside the entered cut card lands directly on the rendered Dismiss button.
        send("Tab")
        send("Space")
        #expect(dismissed, "Space on the focused Dismiss button must dismiss the cut long card")
        #expect(host.chrome(for: "long-1")?.isHidden == true)

        window.close()
      }
    }
  }
}
