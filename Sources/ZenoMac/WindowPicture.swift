import AppKit
import CoreImage
import IOSurface
import WebKit

/// A PNG of a whole window, at the window's scale.
struct WindowScreenshot: Equatable, Sendable {
  let png: Data
  let widthPx: UInt32
  let heightPx: UInt32
  let widthPoints: Double
  let heightPoints: Double
}

/// Why no picture of a window was taken, in words for the program that asked.
struct WindowScreenshotRefusal: Error, Equatable {
  let reason: String
}

/// Draws a window as the person sees it: its title bar and chrome, its terminals and web pages,
/// and the panels, sheets and menu over it.
///
/// Drawn by this process from its own views rather than read off the screen, so it needs no
/// Screen Recording permission and works for a window that is covered or never shown. AppKit
/// draws a view hierarchy into a bitmap but leaves out what the GPU and WebKit draw. Those pixels
/// are read separately and stood in the hierarchy for the length of the drawing, so that whatever
/// lies over them is drawn over them.
@MainActor
enum WindowPicture {
  /// How long a terminal that has drawn nothing yet, or stopped drawing while its window was
  /// covered, has to draw a frame.
  private static let frameWait: Duration = .milliseconds(500)
  /// How long a window's web pages have to give their pictures. A page that hangs never does.
  private static let pageWait: Duration = .seconds(3)

  /// `posing` is handed each window's root layer once it is laid out, right before it is drawn,
  /// and what it returns is run right after.
  static func take(
    of window: NSWindow, posing: (CALayer) -> () -> Void = { _ in {} }
  ) async throws -> WindowScreenshot {
    guard !window.isMiniaturized, window.isVisible else {
      throw WindowScreenshotRefusal(
        reason: "the window is minimized or closed, so it is drawing nothing")
    }
    let terminals = stack(over: window).flatMap { visible(SurfaceView.self, in: $0) }
    await freshen(terminals)
    let pages = await pictures(of: stack(over: window).flatMap { visible(WKWebView.self, in: $0) })
    // Read again after the waits: a sheet may have closed, or the window itself.
    guard window.isVisible else { throw WindowScreenshotRefusal(reason: "the window closed") }

    let size = window.frame.size
    let scale = window.backingScaleFactor
    let bitmap = try self.bitmap(size: size, scale: scale)
    for layer in stack(over: window) {
      let drawn = try draw(layer, scale: scale, pages: pages, posing: posing)
      let origin = NSPoint(
        x: layer.frame.minX - window.frame.minX, y: layer.frame.minY - window.frame.minY)
      within(bitmap) {
        // `draw(in:)` alone copies, which makes a hole in the picture where this window is clear.
        _ = drawn.draw(
          in: NSRect(origin: origin, size: layer.frame.size), from: .zero, operation: .sourceOver,
          fraction: 1, respectFlipped: false, hints: nil)
      }
    }
    if let menu = HeadlessScreen.shared.menu {
      window.effectiveAppearance.performAsCurrentDrawingAppearance {
        within(bitmap) { MenuPicture(menu).draw(over: window) }
      }
    }
    guard let image = bitmap.cgImage else {
      throw WindowScreenshotRefusal(reason: "the picture had no pixels")
    }
    // A large window takes a good part of a second to encode, which the main thread has not got.
    let encoded = await Task.detached {
      NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:])
    }.value
    guard let encoded else {
      throw WindowScreenshotRefusal(reason: "the picture could not be encoded as PNG")
    }
    return WindowScreenshot(
      png: encoded, widthPx: UInt32(clamping: image.width),
      heightPx: UInt32(clamping: image.height),
      widthPoints: size.width, heightPoints: size.height)
  }

  /// The window and what is over it, back to front.
  static func stack(over window: NSWindow) -> [NSWindow] {
    var found: [NSWindow] = []
    func add(_ window: NSWindow) {
      guard window.isVisible, !found.contains(where: { $0 === window }) else { return }
      found.append(window)
      let sheet = window.attachedSheet
      for child in window.childWindows ?? [] where child !== sheet { add(child) }
      if let sheet { add(sheet) }
    }
    add(window)
    return found
  }

  // MARK: One window

  private static func draw(
    _ window: NSWindow, scale: CGFloat, pages: [ObjectIdentifier: NSImage?],
    posing: (CALayer) -> () -> Void
  ) throws -> NSBitmapImageRep {
    guard let content = window.contentView else {
      throw WindowScreenshotRefusal(reason: "the window has no content to draw")
    }
    // The frame view, since the title bar and its buttons belong to it.
    let root = content.superview ?? content
    root.layoutSubtreeIfNeeded()
    root.displayIfNeeded()

    // Both are taken out again before the run loop turns, so nothing of them reaches the screen.
    CATransaction.begin()
    CATransaction.setDisableActions(true)
    var standIns: [NSView] = []
    defer {
      for view in standIns { view.removeFromSuperview() }
      CATransaction.commit()
    }
    for terminal in visible(SurfaceView.self, in: window) {
      guard let image = pixels(of: terminal) else { continue }
      let view = StandIn(frame: terminal.bounds) { bounds in
        // From the top left at its own size, as the terminal places a frame that has not caught
        // up with a resize.
        let size = NSSize(
          width: CGFloat(image.width) / image.scale, height: CGFloat(image.height) / image.scale)
        NSGraphicsContext.current?.cgContext.draw(
          image.image,
          in: NSRect(x: 0, y: bounds.maxY - size.height, width: size.width, height: size.height))
      }
      terminal.addSubview(view, positioned: .below, relativeTo: nil)
      standIns.append(view)
    }
    for page in visible(WKWebView.self, in: window) {
      let picture = pages[ObjectIdentifier(page)] ?? nil
      let view = StandIn(frame: page.frame) { bounds in
        if let picture { picture.draw(in: bounds) } else { drawMissingPage(in: bounds) }
      }
      page.superview?.addSubview(view, positioned: .above, relativeTo: page)
      standIns.append(view)
    }

    let drawn = try bitmap(size: root.bounds.size, scale: scale)
    let unpose = root.layer.map(posing)
    root.cacheDisplay(in: root.bounds, to: drawn)
    unpose?()
    return drawn
  }

  private static func bitmap(size: NSSize, scale: CGFloat) throws -> NSBitmapImageRep {
    let made = NSBitmapImageRep(
      bitmapDataPlanes: nil, pixelsWide: Int((size.width * scale).rounded()),
      pixelsHigh: Int((size.height * scale).rounded()), bitsPerSample: 8, samplesPerPixel: 4,
      hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)
    guard let bitmap = made?.retagging(with: .sRGB) else {
      throw WindowScreenshotRefusal(
        reason: "no \(Int(size.width)) by \(Int(size.height)) point picture could be made")
    }
    bitmap.size = size
    return bitmap
  }

  private static func within(_ bitmap: NSBitmapImageRep, _ draw: () -> Void) {
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: bitmap)
    draw()
    NSGraphicsContext.restoreGraphicsState()
  }

  /// Every view of a type that is drawn in the window, however deep.
  static func visible<View: NSView>(_ type: View.Type, in window: NSWindow) -> [View] {
    func descend(_ view: NSView) -> [View] {
      guard !view.isHidden, view.alphaValue > 0 else { return [] }
      if let found = view as? View { return found.visibleRect.isEmpty ? [] : [found] }
      return view.subviews.flatMap(descend)
    }
    return window.contentView.map(descend) ?? []
  }

  // MARK: Terminals

  private struct Pixels {
    let image: CGImage
    let scale: CGFloat
    var width: Int { image.width }
    var height: Int { image.height }
  }

  private static let converter = CIContext()

  /// The frame a terminal last drew. libghostty leaves it on the view's layer as an IOSurface.
  private static func pixels(of terminal: SurfaceView) -> Pixels? {
    guard let layer = terminal.layer, let contents = layer.contents,
      CFGetTypeID(contents as CFTypeRef) == IOSurfaceGetTypeID()
    else { return nil }
    let surface = unsafeDowncast(contents as AnyObject, to: IOSurface.self)
    let frame = CIImage(ioSurface: surface)
    guard let image = converter.createCGImage(frame, from: frame.extent) else { return nil }
    return Pixels(image: image, scale: max(layer.contentsScale, 1))
  }

  /// Has the terminals of a covered window draw what they hold now, and gives one that was only
  /// just made the time to draw at all.
  private static func freshen(_ terminals: [SurfaceView]) async {
    let covered = terminals.filter { $0.window?.occlusionState.contains(.visible) == false }
    let before = covered.map { $0.layer?.contents as AnyObject? }
    for terminal in covered {
      // AppKit reports a window's occlusion only when it changes, so a terminal whose window was
      // covered from the start still takes itself for visible, and telling it so would draw nothing.
      terminal.apply(windowIsVisible: false)
      terminal.apply(windowIsVisible: true)
    }
    defer {
      for terminal in covered {
        terminal.apply(
          windowIsVisible: terminal.window?.occlusionState.contains(.visible) ?? false)
      }
    }
    let deadline = ContinuousClock.now + frameWait
    while ContinuousClock.now < deadline {
      let redrawn = zip(covered, before).allSatisfy { $0.layer?.contents as AnyObject? !== $1 }
      if redrawn, terminals.allSatisfy({ $0.layer?.contents != nil }) { return }
      try? await Task.sleep(for: .milliseconds(10))
    }
  }

  // MARK: Web pages

  /// Each page's picture, or nil for one that gave none.
  private static func pictures(of pages: [WKWebView]) async -> [ObjectIdentifier: NSImage?] {
    // Asked for together, so that several that hang cost one wait.
    let asked = pages.map { page in (page, Task { await picture(of: page) }) }
    var taken: [ObjectIdentifier: NSImage?] = [:]
    for (page, picture) in asked { taken[ObjectIdentifier(page)] = await picture.value }
    return taken
  }

  private static func picture(of page: WKWebView) async -> NSImage? {
    await withCheckedContinuation { continuation in
      let answer = Once { continuation.resume(returning: $0) }
      page.takeSnapshot(with: nil) { image, _ in answer.give(image) }
      Task {
        try? await Task.sleep(for: pageWait)
        answer.give(nil)
      }
    }
  }

  /// Passes on the first answer and drops the rest.
  @MainActor
  private final class Once {
    private var pass: ((NSImage?) -> Void)?
    init(_ pass: @escaping (NSImage?) -> Void) { self.pass = pass }
    func give(_ image: NSImage?) {
      pass?(image)
      pass = nil
    }
  }

  private static func drawMissingPage(in bounds: NSRect) {
    NSColor.windowBackgroundColor.setFill()
    bounds.fill()
    let text = NSAttributedString(
      string: "(this web page gave no picture)",
      attributes: [
        .font: NSFont.systemFont(ofSize: 13), .foregroundColor: NSColor.secondaryLabelColor,
      ])
    let size = text.size()
    text.draw(at: NSPoint(x: bounds.midX - size.width / 2, y: bounds.midY - size.height / 2))
  }
}

/// Pixels AppKit cannot draw itself, held in the view hierarchy while a window is drawn.
private final class StandIn: NSView {
  private let paint: (NSRect) -> Void

  init(frame: NSRect, paint: @escaping (NSRect) -> Void) {
    self.paint = paint
    super.init(frame: frame)
    clipsToBounds = true
  }

  required init?(coder: NSCoder) { fatalError("zeno builds its views in code") }

  override func hitTest(_ point: NSPoint) -> NSView? { nil }
  override func draw(_ dirtyRect: NSRect) { paint(bounds) }
}

/// The open menu of a headless Zeno as a plain list. macOS draws a real one in a window of its
/// own, which a headless Zeno never opens.
@MainActor
struct MenuPicture {
  private let menu: NSMenu
  private let corner: NSPoint
  private weak var host: NSWindow?

  private static let rowHeight: CGFloat = 22
  private static let separatorHeight: CGFloat = 9
  private static let inset: CGFloat = 5
  private static let textInset: CGFloat = 20
  private static let font = NSFont.menuFont(ofSize: 13)

  init(_ open: HeadlessScreen.OpenMenu) {
    menu = open.menu
    corner = open.corner
    host = open.host
  }

  private var items: [NSMenuItem] { menu.items.filter { !$0.isHidden } }

  func draw(over window: NSWindow) {
    guard host == nil || WindowPicture.stack(over: window).contains(where: { $0 === host }) else {
      return
    }
    let frame = frame(in: window)
    let outline = NSBezierPath(roundedRect: frame.insetBy(dx: 0.5, dy: 0.5), xRadius: 6, yRadius: 6)
    NSColor.windowBackgroundColor.setFill()
    outline.fill()
    NSColor.separatorColor.setStroke()
    outline.stroke()

    for (item, row) in rows(in: frame) {
      if item.isSeparatorItem {
        let line = NSRect(x: frame.minX + 10, y: row.midY, width: frame.width - 20, height: 1)
        NSColor.separatorColor.setFill()
        line.fill()
        continue
      }
      let y = row.minY + 3
      let title = text(item.title, enabled: item.isEnabled)
      title.draw(at: NSPoint(x: frame.minX + Self.textInset, y: y))
      if item.state != .off {
        text(item.state == .on ? "✓" : "–", enabled: item.isEnabled)
          .draw(at: NSPoint(x: frame.minX + 6, y: y))
      }
      let trailing = text(self.trailing(item), enabled: false)
      trailing.draw(at: NSPoint(x: frame.maxX - 10 - trailing.size().width, y: y))
    }
  }

  /// The item drawn at a point of the window, measured from its bottom left corner.
  func item(at point: NSPoint, in window: NSWindow) -> NSMenuItem? {
    rows(in: frame(in: window)).first { $0.row.contains(point) && !$0.item.isSeparatorItem }?.item
  }

  private func frame(in window: NSWindow) -> NSRect {
    let size = NSSize(width: width, height: height)
    // Moved to fit inside the window, as macOS moves a menu to fit on the screen.
    var origin = NSPoint(
      x: corner.x - window.frame.minX, y: corner.y - window.frame.minY - size.height)
    origin.x = max(0, min(origin.x, window.frame.width - size.width))
    origin.y = max(0, min(origin.y, window.frame.height - size.height))
    return NSRect(origin: origin, size: size)
  }

  private func rows(in frame: NSRect) -> [(item: NSMenuItem, row: NSRect)] {
    var top = frame.maxY - Self.inset
    return items.map { item in
      let height = item.isSeparatorItem ? Self.separatorHeight : Self.rowHeight
      top -= height
      return (item, NSRect(x: frame.minX, y: top, width: frame.width, height: height))
    }
  }

  private var height: CGFloat {
    items.reduce(Self.inset * 2) {
      $0 + ($1.isSeparatorItem ? Self.separatorHeight : Self.rowHeight)
    }
  }

  private var width: CGFloat {
    let widest = items.map {
      text($0.title, enabled: true).size().width + text(trailing($0), enabled: true).size().width
    }.max()
    return ceil((widest ?? 0) + Self.textInset + 40)
  }

  private func trailing(_ item: NSMenuItem) -> String {
    if item.hasSubmenu { return "▸" }
    guard !item.keyEquivalent.isEmpty else { return "" }
    let modifiers: [(NSEvent.ModifierFlags, String)] = [
      (.control, "⌃"), (.option, "⌥"), (.shift, "⇧"), (.command, "⌘"),
    ]
    return modifiers.filter { item.keyEquivalentModifierMask.contains($0.0) }.map(\.1).joined()
      + item.keyEquivalent.uppercased()
  }

  private func text(_ string: String, enabled: Bool) -> NSAttributedString {
    NSAttributedString(
      string: string,
      attributes: [
        .font: Self.font,
        .foregroundColor: enabled ? NSColor.labelColor : NSColor.tertiaryLabelColor,
      ])
  }
}
