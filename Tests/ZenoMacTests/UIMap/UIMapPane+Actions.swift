import AppKit
import Testing
import ZenoRenderer

@testable import ZenoMac

@MainActor private let subject = MapScene.key("p1")

extension MapStage {
  /// One pane of a window holding a script, cut to the pane.
  fileprivate func pane(
    _ script: MapScript, widthPt: CGFloat = 720, heightPt: CGFloat = 300,
    _ act: @MainActor (ZenoWindow, PaneChrome, MapTerminalSurface) async throws -> Void
  ) async throws -> NSBitmapImageRep {
    let shell = panes(
      [MapPane("p1", "otter", MapScene.agent("idle")) { $0.harness = "" }], widthPt: widthPt,
      heightPt: heightPt)
    let chrome = try chrome(subject, in: shell)
    let surface = try show(script, in: chrome, rowsAbove: 412)
    try await act(shell, chrome, surface)
    try await turn(milliseconds: 250)
    return try await picture(of: chrome)
  }
}

/// Forwards copy mode to the real core, which decides where the cursor and the selection go, and
/// answers everything else `ok`.
private final class CopyModeCore: Dispatcher, @unchecked Sendable {
  private let real = CoreDispatcher()

  func dispatch(_ request: [UInt8]) -> [UInt8] {
    if let decoded = try? Zeno_Request(serializedBytes: request),
      case .copyModeStep = decoded.payload
    {
      return real.dispatch(request)
    }
    var response = Zeno_Response()
    response.ok = Zeno_Ok()
    return (try? response.serializedBytes()) ?? []
  }
}

extension MapScreen {
  private static let drags = "Dragging a pane"
  private static let find = "Find"
  private static let copyMode = "Copy mode"
  private static let notices = "Notices in a pane"

  // MARK: Dragging

  static let paneDrags: [MapScreen] = [
    drop("left", "Drop on the left", at: CGPoint(x: 0.1, y: 0.5)),
    drop("right", "Drop on the right", at: CGPoint(x: 0.9, y: 0.5)),
    drop("up", "Drop above", at: CGPoint(x: 0.5, y: 0.9)),
    drop("down", "Drop below", at: CGPoint(x: 0.5, y: 0.1)),
    MapScreen(
      id: "panes.drag-out", group: drags, title: "Dragged out of the window",
      when: "You drag a pane by its header past the edge of its window. What follows the pointer "
        + "turns into the window you would get.",
      sources: ["Sources/ZenoMac/PaneDragOut.swift"], leadsTo: ["panes.drop-right"]
    ) { stage in
      let panes = [
        MapPane("p1", "otter", MapScene.claude("working")),
        MapPane("p2", "heron", MapScene.claude("idle")),
      ]
      let shell = stage.panes(panes, widthPt: 700, heightPt: 400)
      let outline = stage.inTheme {
        PaneDragOut.outline(size: shell.windowSize(for: panes[1].key), label: "heron")
      }
      let window = try await stage.picture(of: shell.window)
      let desktop = CGSize(width: window.size.width + 420, height: window.size.height + 180)
      let base = try stage.paint(sizePt: desktop) { bounds in
        NSColor.underPageBackgroundColor.setFill()
        bounds.fill()
        window.draw(
          in: NSRect(
            x: 24, y: bounds.height - 24 - window.size.height, width: window.size.width,
            height: window.size.height))
      }
      return try stage.adding(
        dragged: outline,
        at: CGPoint(
          x: desktop.width - 24 - outline.size.width / 2,
          y: desktop.height - 24 - outline.size.height / 2),
        to: base)
    },
  ]

  /// Two panes with the first held over a side of the second. `share` is measured from the bottom
  /// left of the pane under the pointer.
  private static func drop(_ side: String, _ title: String, at share: CGPoint) -> MapScreen {
    MapScreen(
      id: "panes.drop-\(side)", group: drags, title: title,
      when: "You drag a pane by its header over another. The half it would take lights up.",
      sources: ["Sources/ZenoMac/PaneDrag.swift", "Sources/ZenoMac/PaneChrome.swift"]
    ) { stage in
      let panes = [
        MapPane("p1", "otter", MapScene.claude("working")),
        MapPane("p2", "heron", MapScene.claude("idle")),
      ]
      let shell = stage.panes(panes, widthPt: 900, heightPt: 400)
      let dragged = try stage.chrome(panes[0].key, in: shell)
      let target = try stage.chrome(panes[1].key, in: shell)
      let point = NSPoint(
        x: target.bounds.width * share.x, y: target.bounds.height * share.y)
      let drag = MapDrag(
        PaneDrop.type, PaneDrop.payload(panes[0].key), from: dragged.header,
        at: target.convert(point, to: nil))
      #expect(target.draggingEntered(drag) == .move)
      let whole = try await stage.picture(of: shell.window)
      let at = try stage.place(CGRect(origin: point, size: .zero), of: target)
      let held = try stage.adding(
        dragged: PaneHeaderView.preview(for: dragged.bounds.size),
        at: CGPoint(x: at.minX, y: at.minY), to: whole)
      return try stage.crop(held, to: CGRect(x: SidebarModel.width, y: 0, width: 900, height: 400))
    }
  }

  // MARK: Find

  static let paneFind: [MapScreen] = [
    finding(
      "empty", "Nothing typed yet", when: "You press cmd+f in a pane.", needle: "",
      leadsTo: ["panes.find-matches"]),
    finding(
      "matches", "Matches counted",
      when: "You type a word. Every match is marked and counted before you go to one.",
      needle: "total", leadsTo: ["panes.find-step"]),
    finding(
      "step", "On the second match", when: "You press Return twice to go through the matches.",
      needle: "total", steps: 2),
    finding(
      "none", "No matches", when: "You type a word the pane does not hold.", needle: "refund"),
    finding(
      "narrow", "In a narrow pane", when: "You open find in a pane narrower than the bar.",
      needle: "total", steps: 1, widthPt: 270),
  ]

  private static func finding(
    _ name: String, _ title: String, when: String, needle: String, steps: Int = 0,
    widthPt: CGFloat = 720, leadsTo: [String] = []
  ) -> MapScreen {
    MapScreen(
      id: "panes.find-\(name)", group: find, title: title, when: when,
      sources: ["Sources/ZenoMac/FindBar.swift"], leadsTo: leadsTo
    ) { stage in
      // Held until the picture is taken: the pane holds the bar's view and not the bar.
      let bar = FindBar()
      let picture = try await stage.pane(.checkoutTests, widthPt: widthPt) { _, chrome, _ in
        bar.open(over: chrome)
        try await stage.turn()
        bar.state.needle = needle
        try await stage.turn(milliseconds: 250)
        for _ in 0..<steps { bar.step(forward: true) }
      }
      withExtendedLifetime(bar) {}
      return picture
    }
  }

  // MARK: Copy mode

  static let paneCopyMode: [MapScreen] = [
    copying(
      "start", "Just entered",
      when: "You press cmd+shift+c. A cursor appears on the last line, with the line count.",
      keys: "", leadsTo: ["panes.copy-characters", "panes.copy-lines", "panes.copy-block"]),
    copying(
      "characters", "Selecting characters",
      when: "You move up to a line, press v and then w to select word by word.", keys: "kkkkkkwvwwe"
    ),
    copying(
      "lines", "Selecting lines", when: "You press V and move up. Whole lines are selected.",
      keys: "kkkkkkVkk"),
    copying(
      "block", "Selecting a block",
      when: "You press ctrl+v and move. A rectangle of columns is selected.",
      keys: "kkkkkkw^llllllllkk"
    ),
  ]

  /// `keys` are typed one by one, with `^` standing for ctrl+v.
  private static func copying(
    _ name: String, _ title: String, when: String, keys: String, leadsTo: [String] = []
  ) -> MapScreen {
    MapScreen(
      id: "panes.copy-\(name)", group: copyMode, title: title, when: when,
      sources: ["Sources/ZenoMac/CopyModeOverlay.swift"], leadsTo: leadsTo
    ) { stage in
      try await stage.pane(.checkoutTests) { _, chrome, _ in
        seam(CopyModeCore())
        let terminal = try #require(chrome.terminal)
        stage.inTheme { terminal.enterCopyMode() }
        let codes: [Character: UInt16] = [
          "k": 0x28, "j": 0x26, "l": 0x25, "w": 0x0D, "e": 0x0E, "v": 0x09, "V": 0x09, "^": 0x09,
        ]
        for key in keys {
          let typed = key == "^" ? "v" : String(key)
          let event = NSEvent.keyEvent(
            with: .keyDown, location: .zero,
            modifierFlags: key == "^" ? .control : key == "V" ? .shift : [], timestamp: 0,
            windowNumber: 0, context: nil, characters: typed,
            charactersIgnoringModifiers: typed, isARepeat: false,
            keyCode: try #require(codes[key]))
          let press = try #require(event)
          stage.inTheme { terminal.keyDown(with: press) }
        }
        #expect(terminal.isCopyModeActive)
      }
    }
  }

  // MARK: Notices

  static let paneNotices: [MapScreen] = [
    notice(
      "link", "Pointer over a link",
      when: "You hold cmd over a link. Its whole address shows at the bottom left."
    ) { _, _, surface in
      surface.onHoverLink?("https://ci.example.com/atlas/runs/1842")
    },
    notice(
      "link-long", "Pointer over a very long link",
      when: "You hold cmd over a link whose address is wider than the pane."
    ) { _, _, surface in
      surface.onHoverLink?(
        "https://ci.example.com/atlas/runs/1842/jobs/checkout/logs?step=integration&attempt=3"
          + "&highlight=rounds-the-total-to-whole-cents&from=notification&expanded=true")
    },
    notice(
      "pasting-image", "Pasting an image",
      when: "You paste an image into an agent on an SSH machine, and it is still being sent."
    ) { shell, _, _ in shell.apply(pane: subject, imagePasting: true, error: "") },
    notice(
      "copying-files", "Copying dropped files",
      when: "You drop files from the Finder on a pane of an SSH machine, and they are being sent."
    ) { shell, _, _ in shell.apply(pane: subject, fileCopying: true, error: "") },
    notice(
      "opened-link", "A program opened a link",
      when: "A program in the pane asked for a web page, which Zeno opened in your browser."
    ) { shell, _, _ in
      shell.openUrlNotice.show(
        origin: "https://github.com", source: "otter", windowVisible: false)
    },
    notice(
      "opened-links", "A program opened several links",
      when: "A pane with a long name opened three web pages in a row."
    ) { shell, _, _ in
      for _ in 0..<3 {
        shell.openUrlNotice.show(
          origin: "https://preview-1842.checkout.staging.example.com:8443",
          source: "Integer cents migration for checkout and refunds", windowVisible: false)
      }
    },
    MapScreen(
      id: "panes.opposite-appearance", group: notices,
      title: "Theme the opposite of macOS",
      when: "Your Mac is in light mode and Zeno's theme is dark, or the reverse. You hold cmd over "
        + "a link while a program opens a page.",
      sources: ["Sources/ZenoMac/PaneChrome.swift", "Sources/ZenoMac/OpenUrlNotice.swift"],
      leadsTo: ["panes.link", "panes.opened-link"]
    ) { stage in
      let macOS = NSAppearance(named: stage.theme == .dark ? .aqua : .darkAqua)
      let pane = MapPane("p1", "kestrel", MapScene.claude("unreachable") { $0.lastState = "idle" })
      let scene = MapScene.holding([MapTab(label: "atlas", panes: [pane])])
      let shell = stage.drawing(in: macOS) {
        stage.window(scene.sized(720 + SidebarModel.width, 300))
      }
      let chrome = try stage.chrome(pane.key, in: shell)
      let surface = try stage.show(.checkoutTests, in: chrome)
      stage.drawing(in: macOS) {
        surface.onHoverLink?("https://ci.example.com/atlas/runs/1842")
        shell.openUrlNotice.show(
          origin: "https://github.com", source: "kestrel", windowVisible: false)
      }
      chrome.needsLayout = true
      stage.settle(shell.window)
      return try await stage.picture(of: chrome)
    },
    MapScreen(
      id: "panes.held-paste", group: notices, title: "Paste held back",
      when: "You paste several lines into a program that would run each one as it arrives.",
      sources: ["Sources/ZenoMac/HeldPastes.swift", "Sources/ZenoMac/ConfirmSheet.swift"]
    ) { stage in
      let shell = stage.panes(
        [MapPane("p1", "otter", MapScene.agent("idle")) { $0.harness = "" }], heightPt: 480)
      let sheet = try stage.sheet {
        shell.hold(
          HeldPaste(
            pane: subject,
            text: "git checkout main\ngit pull --rebase\nnpm ci\nnpm run migrate -- --staging\n"))
      }
      let drawn = try await stage.picture(of: sheet)
      return try await stage.picture(of: shell.window, under: drawn, at: .top(60), dimmed: true)
    },
  ]

  private static func notice(
    _ name: String, _ title: String, when: String,
    _ act: @escaping @MainActor (ZenoWindow, PaneChrome, MapTerminalSurface) -> Void
  ) -> MapScreen {
    MapScreen(
      id: "panes.\(name)", group: notices, title: title, when: when,
      sources: ["Sources/ZenoMac/PaneChrome.swift", "Sources/ZenoMac/OpenUrlNotice.swift"]
    ) { stage in
      try await stage.pane(.checkoutTests) { shell, chrome, surface in
        stage.inTheme { act(shell, chrome, surface) }
        chrome.needsLayout = true
        stage.settle(shell.window)
      }
    }
  }
}
