import AppKit
import Testing

@testable import ZenoMac
@testable import ZenoRenderer

// A link rule's card under the pointer. The renderer reports only which rule matched at a point,
// so the shell binds each hover to a handle and ends it, with the reason, whenever what is under
// the pointer may no longer be what the card describes.

@Suite("link rule cards", .ownsTheSeam)
@MainActor
struct LinkMatchTests {
  private let paneKey = PaneKey(daemon: "local", pane: "p1")

  private func rule(card: Bool = true, pin: Bool = false) -> Zeno_TerminalLinkRule {
    var rule = Zeno_TerminalLinkRule()
    rule.label = "ticket"
    rule.pattern = "REF-([0-9]+)"
    rule.url = "https://tickets.example/$1"
    rule.overlayPreview = card
    rule.pin = pin
    return rule
  }

  private func match(_ text: String = "REF-42", capture: String = "42") -> CustomLinkMatch {
    CustomLinkMatch(
      ruleIndex: 0, textBytes: Data(text.utf8), captureBytes: [Data(capture.utf8)])
  }

  private func grid(
    cols: UInt16 = 80, rows: UInt16 = 24, top: UInt64 = 100, total: UInt64 = 124,
    trimmed: UInt64 = 0, alternate: Bool = false
  ) -> CopyGridInfo {
    CopyGridInfo(
      cols: cols, rows: rows, totalRows: total, viewportTopRow: top, rowsTrimmed: trimmed,
      cursorCol: 0, cursorRow: 0, isAlternateScreen: alternate)
  }

  private func event(
    _ type: NSEvent.EventType, x: CGFloat = 10, flags: NSEvent.ModifierFlags = .command
  ) -> NSEvent {
    NSEvent.mouseEvent(
      with: type, location: NSPoint(x: x, y: 290), modifierFlags: flags, timestamp: 0,
      windowNumber: 0, context: nil, eventNumber: 0, clickCount: 1, pressure: 1)!
  }

  @MainActor
  private final class Pane {
    let core: RecordingDispatcher
    let view: SurfaceView
    let surface: RecordingSurface
    let chrome: PaneChrome
    /// What the renderer reports under the pointer, which a test replaces to mimic new output.
    var under: CustomLinkMatch?
    var followed: [CustomLinkMatch] = []

    init(core: RecordingDispatcher) {
      self.core = core
      let frame = NSRect(x: 0, y: 0, width: 400, height: 300)
      view = SurfaceView(frame: frame)
      chrome = PaneChrome(frame: frame, content: view)
      surface = RecordingSurface()
      surface.customLinkAtPoint = { [unowned self] _ in under }
      // Laid out first: the header takes room from the terminal, which resizing would reflow.
      chrome.layoutSubtreeIfNeeded()
    }

    var changes: [Zeno_LinkMatchOverlay] {
      core.requests.compactMap {
        if case .linkMatchOverlay(let change) = $0.payload { change } else { nil }
      }
    }

    var ends: [Zeno_LinkMatchEndReason] {
      changes.compactMap { if case .ended(let ended) = $0.change { ended.reason } else { nil } }
    }
  }

  /// A pane with the pointer over `REF-42`, which the rule in place matches, hovered once.
  private func hovered(
    rule: Zeno_TerminalLinkRule? = nil,
    core: RecordingDispatcher = RecordingDispatcher(), captured: Bool = false
  ) -> Pane {
    seam(core)
    Core.useLinkRules([rule ?? self.rule()], revision: 5)
    let pane = Pane(core: core)
    pane.surface.gridInfo = grid()
    pane.surface.linkRuleRevision = 3
    pane.view.attach(pane.surface, typeable: true)
    pane.view.pane = paneKey
    pane.view.onFollowLinkMatch = { [unowned pane] in pane.followed.append($0) }
    // As the window wires it: a Cmd-click is the card's when it pins.
    pane.view.onCustomLinkClick = { [unowned pane] matched in
      if pane.view.linkMatchClicked(matched) { return }
      pane.followed.append(matched)
    }
    guard !captured else {
      // The renderer reports no hover while the program has the mouse.
      pane.surface.mouseCaptured = true
      pane.under = match()
      pane.view.mouseMoved(with: event(.mouseMoved))
      return pane
    }
    pane.view.mouseMoved(with: event(.mouseMoved))
    pane.under = match()
    pane.surface.onCustomLinkHover?(match())
    return pane
  }

  @Test("hovering a rule with a card starts a handle with the match, in place of the line preview")
  func hoverStarts() throws {
    let pane = hovered()
    let change = try #require(pane.changes.first)
    guard case .started(let started) = change.change else {
      Issue.record("expected a start, got \(pane.changes)")
      return
    }
    #expect(started.daemonID == "local")
    #expect(started.paneID == "p1")
    #expect(started.revision == 5)
    #expect(started.rule == "ticket")
    #expect(started.matched.text == Data("REF-42".utf8))
    #expect(started.matched.captures.map(\.value) == [Data("42".utf8)])
    #expect(pane.view.linkMatches.live?.handle == change.handle)
    #expect(LinkMatchTracker.holding(change.handle) === pane.view.linkMatches)
    pane.chrome.layoutSubtreeIfNeeded()
    #expect(pane.chrome.shownLink == nil)

    pane.surface.onCustomLinkHover?(match())
    #expect(pane.changes.count == 1, "the same match under a still pointer is the same handle")
  }

  @Test("a rule without a card, or a card the core refuses, keeps the line preview")
  func noCard() {
    for refused in [false, true] {
      let core = RecordingDispatcher { request in
        switch request.payload {
        case .linkMatchOverlay where refused:
          var failure = Zeno_Failure()
          failure.reason = "no handler yet"
          return .failure(failure)
        case .expandLinkPreview:
          var preview = Zeno_TerminalLinkPreview()
          preview.text = "https://tickets.example/42"
          return .terminalLinkPreview(preview)
        default: return nil
        }
      }
      let pane = hovered(rule: rule(card: refused), core: core)
      #expect(pane.view.linkMatches.live == nil)
      #expect(pane.changes.count == (refused ? 1 : 0))
      pane.chrome.layoutSubtreeIfNeeded()
      #expect(pane.chrome.shownLink == "https://tickets.example/42")
    }
  }

  @Test("output replacing the text under a still pointer ends the card")
  func outputUnderAStillPointer() {
    let pane = hovered()
    pane.view.sampleLinkMatch()
    #expect(pane.ends.isEmpty, "nothing changed yet")

    pane.under = match("REF-43", capture: "43")
    pane.view.sampleLinkMatch()
    #expect(pane.ends == [.output])
    #expect(pane.view.linkMatches.live == nil)
  }

  @Test("each way a card's text can move ends it with its own reason")
  func reasons() {
    let cases: [(Zeno_LinkMatchEndReason, (Pane) -> Void)] = [
      (.scrolled, { $0.view.scrollWheel(with: wheel(deltaY: 3)!) }),
      (
        .scrolled,
        {
          $0.surface.gridInfo = self.grid(top: 90)
          $0.view.sampleLinkMatch()
        }
      ),
      (
        .output,
        {
          $0.surface.gridInfo = self.grid(top: 101, total: 125)
          $0.view.sampleLinkMatch()
        }
      ),
      (
        .output,
        {
          $0.surface.gridInfo = self.grid(alternate: true)
          $0.view.sampleLinkMatch()
        }
      ),
      (.reflowed, { $0.view.setFrameSize(NSSize(width: 300, height: 300)) }),
      (
        .reflowed,
        {
          $0.surface.gridInfo = self.grid(cols: 60)
          $0.view.sampleLinkMatch()
        }
      ),
      (.rulesChanged, { $0.surface.onLinkRulesChanged?() }),
      (
        .rulesChanged,
        {
          $0.surface.linkRuleRevision += 1
          $0.view.sampleLinkMatch()
        }
      ),
      (.tabHidden, { $0.view.apply(parked: true) }),
      (.tabHidden, { $0.view.apply(covered: true) }),
      (.surfaceGone, { $0.view.attach(RecordingSurface(), typeable: true) }),
      (.surfaceGone, { $0.view.tearDown() }),
      (
        .surfaceGone,
        {
          $0.surface.gridInfo = nil
          $0.view.sampleLinkMatch()
        }
      ),
      (.left, { $0.view.mouseExited(with: self.event(.mouseMoved)) }),
      (.left, { $0.surface.onCustomLinkHover?(nil) }),
    ]
    for (index, (reason, gesture)) in cases.enumerated() {
      let pane = hovered()
      gesture(pane)
      #expect(pane.ends == [reason], "case \(index)")
      #expect(pane.view.linkMatches.live == nil, "case \(index)")
    }
  }

  @Test("a Cmd-click on a rule that pins pins its card, and only its button follows the link")
  func pinning() throws {
    let pane = hovered(rule: rule(pin: true))
    pane.surface.onCustomLinkClick?(match())
    #expect(pane.followed.isEmpty)
    #expect(pane.view.linkMatches.live?.pinned == true)
    guard case .pinned? = pane.changes.last?.change else {
      Issue.record("expected a pin, got \(pane.changes)")
      return
    }
    #expect(pane.view.linkMatches.hostActionTitle == "Open")

    pane.surface.onCustomLinkHover?(nil)
    #expect(pane.view.linkMatches.live != nil, "the pointer may cross to the card")

    pane.view.linkMatches.activate()
    #expect(pane.followed == [match()])
  }

  @Test("a Cmd-click on a pinning rule pins even before the hover, and again after a dismissal")
  func pinningWithoutAHover() {
    let pane = hovered(rule: rule(pin: true))
    pane.view.linkMatches.end(.dismissed)
    pane.surface.onCustomLinkClick?(match())
    #expect(pane.followed.isEmpty)
    #expect(pane.view.linkMatches.live?.pinned == true)

    pane.view.linkMatches.end(.dismissed)
    pane.surface.onCustomLinkClick?(match())
    #expect(pane.followed.isEmpty, "a second click on the same link pins it again")
    #expect(pane.view.linkMatches.live?.pinned == true)
  }

  @Test("a pinning rule whose card the core refuses follows the link on Cmd-click")
  func pinningRefused() {
    let core = RecordingDispatcher { request in
      guard case .linkMatchOverlay = request.payload else { return nil }
      var failure = Zeno_Failure()
      failure.reason = "no handler yet"
      return .failure(failure)
    }
    let pane = hovered(rule: rule(pin: true), core: core)
    pane.surface.onCustomLinkClick?(match())
    #expect(pane.followed == [match()])
  }

  @Test("a pinned card's button checks the match again, and follows nothing that moved")
  func pinnedButtonRevalidates() {
    let pane = hovered(rule: rule(pin: true))
    #expect(pane.view.linkMatches.clicked(match()))
    pane.under = match("REF-7", capture: "7")
    pane.view.linkMatches.activate()
    #expect(pane.followed.isEmpty)
    #expect(pane.ends == [.output])
  }

  @Test("Escape dismisses a pinned card and does not reach the program")
  func escapeDismisses() throws {
    let pane = hovered(rule: rule(pin: true))
    #expect(pane.view.linkMatches.clicked(match()))
    let escape = try #require(
      NSEvent.keyEvent(
        with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0, windowNumber: 0,
        context: nil, characters: "\u{1b}", charactersIgnoringModifiers: "\u{1b}",
        isARepeat: false, keyCode: 0x35))
    pane.view.keyDown(with: escape)
    #expect(pane.ends == [.dismissed])
    #expect(pane.surface.presses.isEmpty)
  }

  @Test("without pin a Cmd-click follows the link directly and the card is left alone")
  func noPin() {
    let pane = hovered()
    pane.surface.onCustomLinkClick?(match())
    #expect(pane.followed == [match()])
    #expect(pane.view.linkMatches.live?.pinned == false)
    #expect(pane.view.linkMatches.hostActionTitle == nil)
  }

  @Test("a pinned card stays through a hover elsewhere; an unpinned one is replaced")
  func replacing() {
    let pane = hovered()
    let first = pane.view.linkMatches.live?.handle
    pane.under = match("REF-9", capture: "9")
    pane.surface.onCustomLinkHover?(match("REF-9", capture: "9"))
    #expect(pane.ends == [.left])
    #expect(pane.view.linkMatches.live?.handle != first)
  }

  @Test("a card shows while the program has the mouse, until the pointer or Command leaves")
  func capturedHover() throws {
    let gestures: [(Pane) throws -> Void] = [
      {
        $0.under = nil
        $0.view.mouseMoved(with: self.event(.mouseMoved, x: 200))
      },
      { $0.view.mouseMoved(with: self.event(.mouseMoved, flags: [])) },
      {
        $0.view.flagsChanged(
          with: try #require(
            NSEvent.keyEvent(
              with: .flagsChanged, location: .zero, modifierFlags: [], timestamp: 0,
              windowNumber: 0, context: nil, characters: "", charactersIgnoringModifiers: "",
              isARepeat: false, keyCode: 0x37)))
      },
      { $0.view.mouseExited(with: self.event(.mouseMoved)) },
    ]
    for (index, leave) in gestures.enumerated() {
      let pane = hovered(captured: true)
      #expect(pane.view.linkMatches.live?.match == match(), "case \(index)")
      pane.chrome.layoutSubtreeIfNeeded()
      #expect(pane.chrome.shownLink == nil, "case \(index)")
      pane.surface.onCustomLinkHover?(nil)
      pane.view.mouseMoved(with: event(.mouseMoved, x: 11))
      #expect(pane.changes.count == 1, "case \(index): the same match is the same handle")

      try leave(pane)
      #expect(pane.ends == [.left], "case \(index)")
      #expect(pane.view.linkMatches.live == nil, "case \(index)")
    }
  }

  @Test("while the program has the mouse, another match takes the card over")
  func capturedReplacing() {
    let pane = hovered(captured: true)
    pane.under = match("REF-9", capture: "9")
    pane.view.mouseMoved(with: event(.mouseMoved, x: 60))
    #expect(pane.ends == [.left])
    #expect(pane.view.linkMatches.live?.match == match("REF-9", capture: "9"))
  }

  @Test("a card the program's output ended comes back as the pointer moves over its match")
  func capturedOutput() {
    let pane = hovered(captured: true)
    pane.surface.gridInfo = grid(top: 101, total: 125)
    pane.view.sampleLinkMatch()
    #expect(pane.ends == [.output])
    pane.view.mouseMoved(with: event(.mouseMoved, x: 11))
    #expect(pane.view.linkMatches.live?.match == match())
  }

  @Test("a card stays as the program gives the mouse back, with the pointer still on its match")
  func capturedReleased() {
    let pane = hovered(captured: true)
    pane.surface.mouseCaptured = false
    pane.surface.onCustomLinkHover?(match())
    pane.view.mouseMoved(with: event(.mouseMoved, x: 11))
    #expect(pane.view.linkMatches.live?.match == match())
  }

  @Test("a Cmd-click pins the card while the program has the mouse, and it stays as they leave")
  func capturedPinning() {
    let pane = hovered(rule: rule(pin: true), captured: true)
    pane.view.mouseDown(with: event(.leftMouseDown))
    pane.view.mouseUp(with: event(.leftMouseUp))
    #expect(pane.followed.isEmpty)
    #expect(pane.view.linkMatches.live?.pinned == true)

    pane.view.mouseMoved(with: event(.mouseMoved, x: 200, flags: []))
    #expect(pane.view.linkMatches.live?.pinned == true)
    pane.view.linkMatches.activate()
    #expect(pane.followed == [match()])
  }
}
