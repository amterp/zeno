import AppKit
import Testing
import ZenoRenderer

@testable import ZenoMac

// The contact sheet's drawing: a stand-in terminal, the capture of a window offscreen, and the
// sheet the captures are stitched into.

/// The colors the mock grid paints in, for one theme.
struct MockTerminalPalette {
  let background: NSColor
  let foreground: NSColor
  let dim: NSColor
  let red: NSColor
  let green: NSColor
  let yellow: NSColor
  let blue: NSColor
  let magenta: NSColor
  let cyan: NSColor

  static let dark = MockTerminalPalette(
    background: NSColor(hex: "#1d1f21")!, foreground: NSColor(hex: "#c5c8c6")!,
    dim: NSColor(hex: "#707880")!, red: NSColor(hex: "#cc6666")!,
    green: NSColor(hex: "#b5bd68")!, yellow: NSColor(hex: "#f0c674")!,
    blue: NSColor(hex: "#81a2be")!, magenta: NSColor(hex: "#b294bb")!,
    cyan: NSColor(hex: "#8abeb7")!)

  static let light = MockTerminalPalette(
    background: NSColor(hex: "#fdf6e3")!, foreground: NSColor(hex: "#3b4252")!,
    dim: NSColor(hex: "#93a1a1")!, red: NSColor(hex: "#dc322f")!,
    green: NSColor(hex: "#859900")!, yellow: NSColor(hex: "#b58900")!,
    blue: NSColor(hex: "#268bd2")!, magenta: NSColor(hex: "#d33682")!,
    cyan: NSColor(hex: "#2aa198")!)
}

/// A renderer that draws nothing and answers everything, standing in for libghostty's surface.
///
/// The pane's view only has to believe it is attached; the grid it shows is `MockTerminalView`,
/// drawn by AppKit like the chrome around it, so that one capture takes both.
@MainActor
final class MockTerminalSurface: PaneSurface {
  var onSearch: (@MainActor (SearchReport) -> Void)?
  var onOpenLink: (@MainActor (OpenedLink) -> Void)?
  var onPointerShape: (@MainActor (PointerShape) -> Void)?
  var onHoverLink: (@MainActor (String?) -> Void)?
  var onCustomLinkHover: (@MainActor (CustomLinkMatch?) -> Void)?
  var onCustomLinkClick: (@MainActor (CustomLinkMatch) -> Void)?
  var onLinkRulesChanged: (@MainActor () -> Void)?
  var onPointerVisibility: (@MainActor (Bool) -> Void)?
  var onProcessExited: (@MainActor (Bool) -> Void)?
  var mouseCaptured: Bool { false }
  var linkRuleRevision: UInt64 { 0 }
  var cursorCell: NSRect { .zero }
  var selectedText: String? { nil }
  var cellPixelSize: (width: UInt32, height: UInt32)? { (14, 30) }
  var textPixelSize: (width: UInt32, height: UInt32)? { nil }
  var padding: Double { 4 }

  func setSize(width: UInt32, height: UInt32) {}
  func setContentScale(_ scale: Double) {}
  func setDisplayID(_ id: CGDirectDisplayID) {}
  func setFocus(_ focused: Bool) {}
  func setOcclusion(visible: Bool) {}
  func setFontSizeOffset(_ points: Int32) -> [String] { [] }
  func search(_ needle: String?) -> [String] { [] }
  func navigateSearch(next: Bool) {}
  func pressKey(_ event: NSEvent, committed: String?, composing: Bool) {}
  func releaseKey(_ event: NSEvent) {}
  func changeModifiers(_ event: NSEvent) {}
  func mouseMoved(to point: NSPoint, modifiers: NSEvent.ModifierFlags) {}
  func refreshPointer(at point: NSPoint, modifiers: NSEvent.ModifierFlags) {}
  func linkMatch(at point: NSPoint) -> SurfaceLink? { nil }
  func mouseButton(
    _ number: Int, pressed: Bool, modifiers: NSEvent.ModifierFlags, at point: NSPoint?
  ) -> Bool { false }
  func scroll(dx: Double, dy: Double, precise: Bool, momentum: UInt32) {}
  func perform(_ action: SurfaceAction) -> [String] { [] }
  func setPreedit(_ text: String?) {}
}

@MainActor
enum MockTerminal {
  /// Gives every terminal pane in the window a stand-in surface and a busy grid over it.
  ///
  /// Each pane gets a different stretch of the script, so neighboring panes do not read as one
  /// image repeated.
  static func paint(_ window: NSWindow, palette: MockTerminalPalette) {
    guard let root = window.contentView else { return }
    for (index, terminal) in root.descendants(SurfaceView.self).enumerated() {
      if terminal.descendants(MockTerminalView.self).isEmpty {
        terminal.attach(MockTerminalSurface(), typeable: false)
        let grid = MockTerminalView(frame: terminal.bounds, palette: palette, offset: index * 11)
        grid.autoresizingMask = [.width, .height]
        terminal.addSubview(grid, positioned: .below, relativeTo: nil)
      }
    }
  }
}

/// A terminal's worth of colored text: prompts, a build, a diff and an agent's transcript.
///
/// Dense on purpose. Rings, cards, headers and their contrast are what the sheet is for, and a
/// blank pane flatters all of them.
final class MockTerminalView: NSView {
  private let palette: MockTerminalPalette
  private let offset: Int

  init(frame: NSRect, palette: MockTerminalPalette, offset: Int) {
    self.palette = palette
    self.offset = offset
    super.init(frame: frame)
  }

  required init?(coder: NSCoder) { fatalError("built in code") }

  override var isFlipped: Bool { true }

  override func draw(_ dirtyRect: NSRect) {
    palette.background.setFill()
    bounds.fill()
    let font = NSFont.monospacedSystemFont(ofSize: 12, weight: .regular)
    let bold = NSFont.monospacedSystemFont(ofSize: 12, weight: .bold)
    let lineHeight: CGFloat = 15
    let lines = Self.script(palette)
    var y: CGFloat = 4
    var index = offset
    while y < bounds.height {
      let line = lines[index % lines.count]
      let text = NSMutableAttributedString()
      for (span, color, strong) in line {
        text.append(
          NSAttributedString(
            string: span, attributes: [.font: strong ? bold : font, .foregroundColor: color]))
      }
      text.draw(at: NSPoint(x: 6, y: y))
      y += lineHeight
      index += 1
    }
  }

  private typealias Line = [(String, NSColor, Bool)]

  private static func script(_ p: MockTerminalPalette) -> [Line] {
    [
      [
        ("~/src/atlas", p.cyan, true), (" on ", p.dim, false), (" main4", p.magenta, true),
        (" [!+?] ", p.red, false), ("❯ ", p.green, true),
        ("cargo build --release", p.foreground, false),
      ],
      [
        ("   Compiling ", p.green, true),
        ("atlas-core v0.37.0 (/Users/me/src/atlas/core)", p.foreground, false),
      ],
      [
        ("   Compiling ", p.green, true),
        ("atlas-server v0.37.0 (/Users/me/src/atlas/server)", p.foreground, false),
      ],
      [("warning", p.yellow, true), (": unused variable: `revision`", p.foreground, true)],
      [
        ("  --> ", p.blue, true), ("server/src/overlays.rs:412:9", p.foreground, false),
      ],
      [
        ("    Finished ", p.green, true),
        ("`release` profile [optimized] target(s) in 41.82s", p.foreground, false),
      ],
      [
        ("⏺ ", p.foreground, false),
        (
          "I'll read the overlay host first, then trace where rings are drawn.", p.foreground, false
        ),
      ],
      [
        ("  ⎿  ", p.dim, false), ("Read ", p.foreground, true),
        ("app/overlays/OverlayHost.swift", p.cyan, false),
        (" (612 lines)", p.dim, false),
      ],
      [
        ("⏺ ", p.green, false), ("Update", p.foreground, true),
        ("(app/overlays/OverlayBackdrop.swift)", p.dim, false),
      ],
      [
        ("  ⎿  ", p.dim, false), ("Updated with ", p.foreground, false),
        ("4 additions", p.green, true), (" and ", p.foreground, false), ("2 removals", p.red, true),
      ],
      [
        ("     ", p.dim, false), ("118 ", p.dim, false),
        ("-    ring.lineDashPattern = [4, 4]", p.red, false),
      ],
      [
        ("     ", p.dim, false), ("118 ", p.dim, false),
        ("+    ring.lineDashPattern = [6, 4]", p.green, false),
      ],
      [
        ("     ", p.dim, false), ("119 ", p.dim, false),
        ("+    halo.lineWidth = ring.lineWidth + 3", p.green, false),
      ],
      [("$ ", p.green, true), ("git log --oneline -6", p.foreground, false)],
      [
        ("750f77856 ", p.yellow, false),
        ("chore(board): record top-row header drag decision", p.foreground, false),
      ],
      [
        ("88bc93f07 ", p.yellow, false),
        ("fix(mac): match header cursors to presses", p.foreground, false),
      ],
      [
        ("51480c1df ", p.yellow, false), ("(", p.yellow, false), ("HEAD -> main4", p.cyan, true),
        (") ", p.yellow, false), ("fix(mac): keep header presses", p.foreground, false),
      ],
      [
        ("test ", p.foreground, false), ("overlay::rings_are_dashed ... ", p.foreground, false),
        ("ok", p.green, true),
      ],
      [
        ("test ", p.foreground, false), ("overlay::spotlight_cutout ... ", p.foreground, false),
        ("ok", p.green, true),
      ],
      [
        ("test ", p.foreground, false), ("seam::handoff_keeps_presence ... ", p.foreground, false),
        ("FAILED", p.red, true),
      ],
      [
        ("error[E0308]", p.red, true),
        (": mismatched types: expected `u64`, found `i64`", p.foreground, true),
      ],
      [
        ("✻ ", p.magenta, false), ("Thinking… ", p.magenta, false),
        ("(esc to interrupt · 38s · ↓ 2.1k tokens)", p.dim, false),
      ],
      [
        ("drwxr-xr-x  ", p.dim, false), ("amterp  staff  ", p.yellow, false),
        ("app/", p.blue, true), ("   core/", p.blue, true), ("   server/", p.blue, true),
        ("   notes/", p.blue, true),
      ],
      [
        (
          "{\"pane\":\"otter\",\"state\":\"working\",\"context\":0.42,\"model\":\"fable\"}", p.cyan,
          false
        )
      ],
      [
        ("> ", p.dim, false), ("zeno window", p.foreground, true), ("  ", p.dim, false),
        ("otter ", p.cyan, true), ("working ", p.cyan, false), ("heron ", p.foreground, true),
        ("62% ", p.yellow, false), ("lynx ", p.foreground, true), ("blocked", p.yellow, true),
      ],
    ]
  }
}

/// One window, drawn.
struct SheetTile {
  let slug: String
  let caption: String
  let sizePt: CGSize
  let image: NSBitmapImageRep
  var haloSamplePt: CGRect?

  func luminances(in regionPt: CGRect? = nil) throws -> [Double] {
    let image = try #require(self.image.cgImage)
    let crop: CGImage
    if let regionPt {
      let scale = CGFloat(image.width) / sizePt.width
      crop = try #require(
        image.cropping(to: regionPt.applying(.init(scaleX: scale, y: scale)).integral))
    } else {
      crop = image
    }

    let widthPx = min(crop.width, 128)
    let heightPx = min(crop.height, 80)
    let space = try #require(CGColorSpace(name: CGColorSpace.sRGB))
    let context = try #require(
      CGContext(
        data: nil, width: widthPx, height: heightPx, bitsPerComponent: 8,
        bytesPerRow: widthPx * 4, space: space,
        bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue))
    context.interpolationQuality = .low
    context.draw(crop, in: CGRect(x: 0, y: 0, width: widthPx, height: heightPx))
    let bytes = try #require(context.data).assumingMemoryBound(to: UInt8.self)
    return (0..<(widthPx * heightPx)).map { index in
      let pixel = bytes + index * 4
      return RGB(
        red: Double(pixel[0]) / 255, green: Double(pixel[1]) / 255, blue: Double(pixel[2]) / 255
      ).luminance
    }
  }
}

enum SheetCaptureError: Error {
  case noContentView
  case noBitmap
  case notAPNGPath(String)
}

@MainActor
enum SheetCapture {
  /// The pixels per point the sheet is drawn at, whatever display this happens to run beside.
  static let scale: CGFloat = 2

  /// Draws a window's content into a bitmap without putting the window on screen.
  ///
  /// `bitmapImageRepForCachingDisplay` sizes the bitmap for the window's own backing scale, which
  /// is 1 on a machine with no Retina display attached; a 2x bitmap is made by hand in that case
  /// so that a header's text is legible at the same size everywhere.
  ///
  /// It draws the window's frame view rather than its content view, because the traffic lights
  /// belong to the frame: a content-only capture shows a hole where they sit over a pane header.
  static func draw(_ window: NSWindow) throws -> NSBitmapImageRep {
    guard let content = window.contentView else { throw SheetCaptureError.noContentView }
    let view = content.superview ?? content
    view.layoutSubtreeIfNeeded()
    view.displayIfNeeded()
    let bounds = view.convert(content.bounds, from: content)
    var rep = view.bitmapImageRepForCachingDisplay(in: bounds)
    if (rep?.pixelsWide ?? 0) < Int(bounds.width * scale) {
      rep = NSBitmapImageRep(
        bitmapDataPlanes: nil, pixelsWide: Int(bounds.width * scale),
        pixelsHigh: Int(bounds.height * scale), bitsPerSample: 8, samplesPerPixel: 4,
        hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0,
        bitsPerPixel: 0)
      rep?.size = bounds.size
    }
    guard let rep else { throw SheetCaptureError.noBitmap }
    view.cacheDisplay(in: bounds, to: rep)
    return rep
  }
}

/// The tiles laid out two to a row, each under a caption bar, written as one PNG; and each tile
/// on its own at full resolution beside it, for a closer look.
@MainActor
enum ContactSheet {
  static let columns = 2
  /// How wide a tile is drawn on the sheet, in pixels: a standard-width window at one pixel per
  /// point, so the whole sheet stays small enough to open in one look.
  static let tileWidthPx: CGFloat = 1280
  static let captionHeightPx: CGFloat = 44
  static let gutterPx: CGFloat = 24

  struct Written {
    let sheet: URL
    let tiles: [URL]
  }

  /// `sheet` ends in `.png`, and the tiles go to the directory of the same name without it.
  static func write(_ tiles: [SheetTile], to sheet: URL) throws -> Written {
    guard sheet.pathExtension.lowercased() == "png" else {
      throw SheetCaptureError.notAPNGPath(sheet.path)
    }
    let directory = sheet.deletingPathExtension()
    try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
    var tileURLs: [URL] = []
    for (index, tile) in tiles.enumerated() {
      let url = directory.appendingPathComponent(
        String(format: "%02d-%@.png", index + 1, tile.slug))
      try png(tile.image).write(to: url)
      tileURLs.append(url)
    }

    let rows = (tiles.count + columns - 1) / columns
    let heights = (0..<rows).map { row in
      tiles[(row * columns)..<min(tiles.count, row * columns + columns)].map {
        tileWidthPx * $0.sizePt.height / $0.sizePt.width
      }.max() ?? 0
    }
    let widthPx = gutterPx + CGFloat(columns) * (tileWidthPx + gutterPx)
    let heightPx = gutterPx + heights.reduce(0) { $0 + captionHeightPx + $1 + gutterPx }
    guard
      let canvas = NSBitmapImageRep(
        bitmapDataPlanes: nil, pixelsWide: Int(widthPx), pixelsHigh: Int(heightPx),
        bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
        colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)
    else { throw SheetCaptureError.noBitmap }
    let context = NSGraphicsContext(bitmapImageRep: canvas)
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = context
    context?.imageInterpolation = .high
    NSColor(hex: "#3a3a3c")!.setFill()
    NSRect(x: 0, y: 0, width: widthPx, height: heightPx).fill()

    var top = heightPx - gutterPx
    for row in 0..<rows {
      for column in 0..<columns {
        let index = row * columns + column
        guard index < tiles.count else { continue }
        let tile = tiles[index]
        let x = gutterPx + CGFloat(column) * (tileWidthPx + gutterPx)
        let caption = NSRect(
          x: x, y: top - captionHeightPx, width: tileWidthPx, height: captionHeightPx)
        drawCaption("\(index + 1) · \(tile.caption)", size: tile.sizePt, in: caption)
        let tileHeight = tileWidthPx * tile.sizePt.height / tile.sizePt.width
        let tileWidth = tileWidthPx * min(1, tile.sizePt.width / SheetVariant.standard.width)
        let scaledHeight = tileHeight * tileWidth / tileWidthPx
        tile.image.draw(
          in: NSRect(x: x, y: caption.minY - scaledHeight, width: tileWidth, height: scaledHeight),
          from: .zero, operation: .copy, fraction: 1, respectFlipped: false, hints: nil)
      }
      top -= captionHeightPx + heights[row] + gutterPx
    }
    NSGraphicsContext.restoreGraphicsState()
    try png(canvas).write(to: sheet)
    return Written(sheet: sheet, tiles: tileURLs)
  }

  private static func drawCaption(_ text: String, size: CGSize, in rect: NSRect) {
    NSColor.black.setFill()
    rect.fill()
    let title = NSAttributedString(
      string: text,
      attributes: [
        .font: NSFont.systemFont(ofSize: 22, weight: .semibold), .foregroundColor: NSColor.white,
      ])
    let dimensions = NSAttributedString(
      string: "\(Int(size.width))×\(Int(size.height)) pt",
      attributes: [
        .font: NSFont.monospacedSystemFont(ofSize: 18, weight: .regular),
        .foregroundColor: NSColor(white: 0.75, alpha: 1),
      ])
    let titleY = rect.midY - title.size().height / 2
    title.draw(at: NSPoint(x: rect.minX + 14, y: titleY))
    let dimensionsWidth = dimensions.size().width
    dimensions.draw(
      at: NSPoint(
        x: rect.maxX - dimensionsWidth - 14, y: rect.midY - dimensions.size().height / 2))
  }

  private static func png(_ rep: NSBitmapImageRep) throws -> Data {
    guard let data = rep.representation(using: .png, properties: [:]) else {
      throw SheetCaptureError.noBitmap
    }
    return data
  }
}
