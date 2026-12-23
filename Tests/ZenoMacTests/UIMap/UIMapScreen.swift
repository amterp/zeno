import AppKit
import SwiftUI
import Testing
import ZenoRenderer

@testable import ZenoMac

/// Both looks each screen is drawn in.
enum MapTheme: String, CaseIterable {
  case dark, light

  var sheet: SheetVariant.Theme { self == .dark ? .dark : .light }
  var palette: MockTerminalPalette { sheet.grid }
  var appearance: NSAppearance { NSAppearance(named: self == .dark ? .darkAqua : .aqua)! }
}

/// One picture on the UI map, and what a person walking the map needs to know about it.
@MainActor
struct MapScreen {
  /// `<area>.<name>`, with the areas of `tools/ui-map/CONTRACT.md`. Notes are kept by this id, so
  /// it stays the same when the screen's title or place changes.
  let id: String
  /// The heading it sits under within its area. Groups appear in the order they are first used.
  let group: String
  let title: String
  /// What a person does, or what happens, to see this. One or two plain sentences.
  let when: String
  /// The files that draw it.
  let sources: [String]
  /// The ids of screens a person can go to from here.
  var leadsTo: [String] = []
  let stage: @MainActor (MapStage) async throws -> NSBitmapImageRep

  static var all: [MapScreen] {
    windowScreens + sidebarScreens + paneScreens + canvasScreens + attentionScreens
      + messagingScreens + paletteScreens + dialogScreens + setupScreens + menuScreens
  }

  struct Entry: Encodable {
    let id, area, group, title, when: String
    let sources, leadsTo: [String]
    let widthPt, heightPt: Double
    let order: Int
  }

  func entry(sizePt: CGSize) -> Entry {
    Entry(
      id: id, area: String(id.prefix { $0 != "." }), group: group, title: title, when: when,
      sources: sources, leadsTo: leadsTo, widthPt: sizePt.width, heightPt: sizePt.height,
      order: Self.all.firstIndex { $0.id == id } ?? 0)
  }

  /// Draws the screen in one theme, and puts back the process-wide settings a window takes.
  func draw(in theme: MapTheme, renderer: Renderer) async throws -> NSBitmapImageRep {
    let (chrome, pane) = (PaneAppearance.configured, PaneAppearance.configuredPane)
    let appAppearance = NSApp.appearance
    let sendChord = BannerBoard.shared.sendChord
    defer {
      PaneAppearance.adopt(chrome: chrome, pane: pane)
      NSApp.appearance = appAppearance
      PaneLookBoard.shared.refresh()
      BannerBoard.shared.take(bindings: sendChord.map { [$0] } ?? [])
      BannerBoard.shared.apply(Zeno_BannersChanged())
    }
    PaneAppearance.adopt(chrome: .none, pane: theme.sheet.pane)
    NSApp.appearance = theme.appearance
    PaneLookBoard.shared.refresh()
    let stage = MapStage(theme: theme, renderer: renderer)
    stage.answerRequests { _ in nil }
    defer { stage.close() }
    return try await self.stage(stage)
  }
}

/// What a screen is built with: windows and views that are never shown, and pictures of them.
@MainActor
final class MapStage {
  let theme: MapTheme
  let renderer: Renderer
  private var opened: [NSWindow] = []
  private var kept: [AnyObject] = []

  init(theme: MapTheme, renderer: Renderer) {
    self.theme = theme
    self.renderer = renderer
  }

  /// Stands in for the core. A request answered nil is answered `ok`.
  func answerRequests(
    _ answer: @escaping @Sendable (Zeno_Request) -> Zeno_Response.OneOf_Payload?
  ) {
    seam(RecordingDispatcher(answering: answer))
  }

  func close() {
    for window in opened { window.close() }
    opened = []
  }

  // MARK: Windows

  /// A Zeno window showing a scene, laid out and with terminal text in its panes.
  func window(_ scene: MapScene) -> ZenoWindow {
    let shell = ZenoWindow(renderer: renderer, executable: "/unused")
    opened.append(shell.window)
    shell.window.appearance = theme.appearance
    shell.window.setContentSize(scene.sizePt)
    shell.apply(presentation: Presentation(sidebar: scene.sidebar))
    shell.apply(scene.roster)
    for (key, agent) in scene.agents { shell.apply(pane: key, agent: agent) }
    if let contents = scene.contents { shell.apply(contents) }
    settle(shell.window)
    MockTerminal.paint(shell.window, palette: theme.palette)
    settle(shell.window)
    return shell
  }

  func settle(_ window: NSWindow) {
    window.contentView?.needsLayout = true
    window.layoutIfNeeded()
    window.contentView?.layoutSubtreeIfNeeded()
  }

  /// Gives SwiftUI, which draws on later turns of the run loop, time to catch up.
  func turn(milliseconds: Int = 120) async throws {
    try await Task.sleep(for: .milliseconds(milliseconds))
  }

  // MARK: Pictures

  func picture(of window: NSWindow) async throws -> NSBitmapImageRep {
    settle(window)
    try await turn()
    return try SheetCapture.draw(window)
  }

  /// A picture of one view inside a window, with some of what surrounds it.
  func picture(of view: NSView, marginPt: CGFloat = 0) async throws -> NSBitmapImageRep {
    let window = try #require(view.window, "the view is in no window")
    let content = try #require(window.contentView)
    let whole = try await picture(of: window)
    var rect = content.convert(view.bounds, from: view)
    if !content.isFlipped { rect.origin.y = content.bounds.height - rect.maxY }
    rect = rect.insetBy(dx: -marginPt, dy: -marginPt)
    return try crop(whole, to: rect)
  }

  /// Cuts a rectangle out of a picture, in points from its top left corner.
  func crop(_ picture: NSBitmapImageRep, to rectPt: CGRect) throws -> NSBitmapImageRep {
    let scale = CGFloat(picture.pixelsWide) / picture.size.width
    let rect = rectPt.intersection(CGRect(origin: .zero, size: picture.size))
    let image = try #require(picture.cgImage)
    let cut = try #require(
      image.cropping(to: rect.applying(.init(scaleX: scale, y: scale)).integral))
    let rep = NSBitmapImageRep(cgImage: cut)
    rep.size = NSSize(width: CGFloat(cut.width) / scale, height: CGFloat(cut.height) / scale)
    return rep
  }

  /// A SwiftUI view on its own, at the size it asks for or a width it is given, over a backdrop
  /// of the pane's color.
  func picture(
    of view: some View, widthPt: CGFloat? = nil, heightPt: CGFloat? = nil, paddingPt: CGFloat = 24
  ) async throws -> NSBitmapImageRep {
    let look = PaneLook(surface: ChromePalette.current(for: theme.appearance).list)
    let hosted = NSHostingView(
      rootView: view.frame(width: widthPt, height: heightPt).padding(paddingPt)
        .environment(\.paneLook, look).environment(\.colorScheme, look.colorScheme))
    hosted.safeAreaRegions = []
    return try await picture(ofLoose: hosted, sizePt: hosted.fittingSize)
  }

  /// An AppKit view that is in no window, at a size.
  func picture(ofLoose view: NSView, sizePt: CGSize) async throws -> NSBitmapImageRep {
    let window = bareWindow(sizePt: sizePt)
    let backdrop = NSView(frame: NSRect(origin: .zero, size: sizePt))
    backdrop.wantsLayer = true
    backdrop.layer?.backgroundColor = theme.palette.background.cgColor
    view.frame = backdrop.bounds
    backdrop.addSubview(view)
    window.contentView = backdrop
    return try await picture(of: window)
  }

  /// A borderless window that is never shown, closed with the stage.
  func bareWindow(sizePt: CGSize) -> NSWindow {
    let window = NSWindow(
      contentRect: NSRect(origin: .zero, size: sizePt), styleMask: [.borderless],
      backing: .buffered, defer: false)
    window.isReleasedWhenClosed = false
    window.appearance = theme.appearance
    opened.append(window)
    return window
  }

  /// Holds something the code under test refers to weakly for as long as the stage stands.
  func keep(_ object: AnyObject) { kept.append(object) }

  /// Closes a window the code under test made, such as a panel, when the stage is taken down.
  func own(_ window: NSWindow) { opened.append(window) }

  /// Where something is drawn over a window.
  enum Place {
    /// Centered, this far below the top edge.
    case top(CGFloat)
    case center
    /// Its top left corner, from the window's top left.
    case at(CGPoint)
  }

  /// A picture of a window with a panel, sheet or menu over it, dimmed as macOS dims a window
  /// behind a sheet when asked.
  func picture(
    of window: NSWindow, under overlay: NSBitmapImageRep, at place: Place, dimmed: Bool = false,
    cornerRadiusPt: CGFloat = 10
  ) async throws -> NSBitmapImageRep {
    let base = try await picture(of: window)
    return try paint(sizePt: base.size) { bounds in
      base.draw(in: bounds)
      if dimmed {
        NSColor.black.withAlphaComponent(0.25).setFill()
        bounds.fill(using: .sourceOver)
      }
      let size = overlay.size
      let topLeft: CGPoint =
        switch place {
        case .top(let inset): CGPoint(x: bounds.midX - size.width / 2, y: inset)
        case .center:
          CGPoint(x: bounds.midX - size.width / 2, y: bounds.midY - size.height / 2)
        case .at(let point): point
        }
      let frame = NSRect(
        x: topLeft.x, y: bounds.height - topLeft.y - size.height, width: size.width,
        height: size.height)
      let outline = NSBezierPath(
        roundedRect: frame, xRadius: cornerRadiusPt, yRadius: cornerRadiusPt)
      NSGraphicsContext.saveGraphicsState()
      let shadow = NSShadow()
      shadow.shadowBlurRadius = 24
      shadow.shadowOffset = NSSize(width: 0, height: -8)
      shadow.shadowColor = NSColor.black.withAlphaComponent(0.45)
      shadow.set()
      theme.palette.background.setFill()
      outline.fill()
      NSGraphicsContext.restoreGraphicsState()
      NSGraphicsContext.saveGraphicsState()
      outline.addClip()
      overlay.draw(in: frame)
      NSGraphicsContext.restoreGraphicsState()
    }
  }

  /// A menu as macOS lays one out: checks, shortcuts, submenu arrows, and disabled items dim.
  func picture(of menu: NSMenu) throws -> NSBitmapImageRep {
    menu.update()
    let sheet = MenuSheet(menu: menu)
    return try paint(sizePt: sheet.sizePt) { sheet.draw(in: $0) }
  }

  /// Draws into a new picture at the map's scale.
  func paint(sizePt: CGSize, _ draw: (NSRect) -> Void) throws -> NSBitmapImageRep {
    let scale = SheetCapture.scale
    let made = NSBitmapImageRep(
      bitmapDataPlanes: nil, pixelsWide: Int(sizePt.width * scale),
      pixelsHigh: Int(sizePt.height * scale), bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true,
      isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)
    let rep = try #require(made)
    rep.size = sizePt
    NSGraphicsContext.saveGraphicsState()
    defer { NSGraphicsContext.restoreGraphicsState() }
    NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
    theme.appearance.performAsCurrentDrawingAppearance {
      draw(NSRect(origin: .zero, size: sizePt))
    }
    return rep
  }
}

/// A drawing of an `NSMenu`, which macOS otherwise draws only in a window of its own.
@MainActor
struct MenuSheet {
  let menu: NSMenu
  private let font = NSFont.menuFont(ofSize: 13)
  private let rowPt: CGFloat = 22
  private let separatorPt: CGFloat = 11
  private let insetPt: CGFloat = 5

  private var items: [NSMenuItem] { menu.items.filter { !$0.isHidden } }

  var sizePt: CGSize {
    let widest = items.map { title($0).size().width + trailing($0).size().width }.max() ?? 0
    let height = items.reduce(insetPt * 2) { $0 + ($1.isSeparatorItem ? separatorPt : rowPt) }
    return CGSize(width: ceil(widest + 76), height: height)
  }

  /// How far below the menu's top edge an item starts.
  func topPt(of item: NSMenuItem) -> CGFloat {
    items.prefix { $0 !== item }.reduce(insetPt) {
      $0 + ($1.isSeparatorItem ? separatorPt : rowPt)
    }
  }

  func draw(in bounds: NSRect) {
    let outline = NSBezierPath(
      roundedRect: bounds.insetBy(dx: 0.5, dy: 0.5), xRadius: 7, yRadius: 7)
    NSColor.windowBackgroundColor.setFill()
    outline.fill()
    NSColor.separatorColor.setStroke()
    outline.stroke()
    var top = bounds.maxY - insetPt
    for item in items {
      let height = item.isSeparatorItem ? separatorPt : rowPt
      top -= height
      if item.isSeparatorItem {
        NSColor.separatorColor.setFill()
        NSRect(x: 12, y: top + height / 2, width: bounds.width - 24, height: 1).fill()
        continue
      }
      if item.state != .off {
        text(item.state == .on ? "✓" : "–", item).draw(at: NSPoint(x: 9, y: top + 3))
      }
      var x: CGFloat = 24
      if let image = item.image {
        let tinted = image.isTemplate ? Self.tinted(image, isEnabled: item.isEnabled) : image
        tinted.draw(in: NSRect(x: x, y: top + 4, width: 14, height: 14))
        x += 20
      }
      title(item).draw(at: NSPoint(x: x, y: top + 3))
      let trailing = trailing(item)
      trailing.draw(at: NSPoint(x: bounds.maxX - 14 - trailing.size().width, y: top + 3))
    }
  }

  private func title(_ item: NSMenuItem) -> NSAttributedString {
    item.attributedTitle ?? text(item.title, item)
  }

  private func trailing(_ item: NSMenuItem) -> NSAttributedString {
    if item.hasSubmenu { return text("›", item) }
    guard !item.keyEquivalent.isEmpty else { return NSAttributedString() }
    let marks: [(NSEvent.ModifierFlags, String)] = [
      (.control, "⌃"), (.option, "⌥"), (.shift, "⇧"), (.command, "⌘"),
    ]
    var modifiers = item.keyEquivalentModifierMask
    // An uppercase key equivalent is AppKit's spelling of shift held.
    if item.keyEquivalent != item.keyEquivalent.lowercased() { modifiers.insert(.shift) }
    let held = marks.filter { modifiers.contains($0.0) }.map(\.1).joined()
    return text(held + Self.name(of: item.keyEquivalent), item, dim: true)
  }

  private static func tinted(_ image: NSImage, isEnabled: Bool) -> NSImage {
    NSImage(size: image.size, flipped: false) { bounds in
      image.draw(in: bounds)
      (isEnabled ? NSColor.labelColor : .tertiaryLabelColor).set()
      bounds.fill(using: .sourceIn)
      return true
    }
  }

  private static func name(of key: String) -> String {
    switch key.unicodeScalars.first?.value {
    case 0xF700: "↑"
    case 0xF701: "↓"
    case 0xF702: "←"
    case 0xF703: "→"
    case 0xF729: "↖"
    case 0xF72B: "↘"
    case 0xF72C: "⇞"
    case 0xF72D: "⇟"
    case 0x0D: "↩"
    case 0x1B: "⎋"
    case 0x08, 0x7F: "⌫"
    case 0x09: "⇥"
    case 0x20: "Space"
    default: key.uppercased()
    }
  }

  private func text(_ string: String, _ item: NSMenuItem, dim: Bool = false) -> NSAttributedString {
    let color: NSColor =
      !item.isEnabled ? .tertiaryLabelColor : dim ? .secondaryLabelColor : .labelColor
    return NSAttributedString(string: string, attributes: [.font: font, .foregroundColor: color])
  }
}
