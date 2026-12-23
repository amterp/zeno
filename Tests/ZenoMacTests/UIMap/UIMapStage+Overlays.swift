import AppKit
import SwiftProtobuf
import Testing

@testable import ZenoMac

/// Pictures of a window with what Zeno itself put over it: pickers, sheets, alerts and web pages.
///
/// `HeadlessScreen` stands in for the window server, so the code under test shows its panels as it
/// would for a person while nothing reaches this Mac's screen.
extension MapStage {
  /// Shows a window to Zeno's own code, with the keyboard.
  func front(_ window: NSWindow) {
    for stale in HeadlessScreen.shared.windows where stale !== window { stale.close() }
    window.makeKeyAndOrderFront(nil)
  }

  /// A window with its open panels over it, and the sheet if it has one, dimmed behind the sheet.
  func pictureWithOverlays(
    of window: NSWindow, panelRadiusPt: CGFloat = 12, milliseconds: Int = 200
  ) async throws -> NSBitmapImageRep {
    settle(window)
    try await turn(milliseconds: milliseconds)
    let content = try #require(window.contentView)
    let shown = window.convertToScreen(content.convert(content.bounds, to: nil))
    let sheet = window.attachedSheet
    let panels = (window.childWindows ?? []).filter { $0.isVisible && $0 !== sheet }
    let base = try SheetCapture.draw(window)
    let drawnPanels = try panels.map { ($0.frame, try drawnWithBackground($0)) }
    sheet?.contentView.map(showZenoIcon)
    let drawnSheet = try sheet.map { try drawnWithBackground($0) }
    // Closing the window under an alert whose text field has the keyboard ends the process.
    if let sheet {
      sheet.makeFirstResponder(nil)
      window.endSheet(sheet)
    }
    return try paint(sizePt: base.size) { bounds in
      base.draw(in: bounds)
      for (frame, picture) in drawnPanels {
        place(
          picture, at: frame.offsetBy(dx: -shown.minX, dy: -shown.minY), radiusPt: panelRadiusPt)
      }
      if let drawnSheet {
        NSColor.black.withAlphaComponent(0.3).setFill()
        bounds.fill(using: .sourceOver)
        let size = drawnSheet.size
        place(
          drawnSheet,
          at: NSRect(
            x: (bounds.width - size.width) / 2, y: bounds.height - 56 - size.height,
            width: size.width, height: size.height), radiusPt: 12)
      }
    }
  }

  /// Puts Zeno's icon where an alert shows the icon of the app it runs in, here the test runner's.
  private func showZenoIcon(in view: NSView) {
    if let icon = view as? NSImageView, icon.bounds.width >= 48 {
      icon.image = NSImage(contentsOf: MapTool.root.appendingPathComponent("packaging/Zeno.icns"))
    }
    view.subviews.forEach(showZenoIcon)
  }

  /// A window drawn over its background color, which AppKit otherwise leaves to the window server.
  func drawnWithBackground(_ window: NSWindow) throws -> NSBitmapImageRep {
    window.contentView?.layoutSubtreeIfNeeded()
    let picture = try SheetCapture.draw(window)
    return try paint(sizePt: picture.size) { bounds in
      window.backgroundColor.setFill()
      bounds.fill()
      drawOver(picture, in: bounds)
    }
  }

  /// A window with its title bar and its web pages, as `zeno window screenshot` draws it.
  func screenshot(of window: NSWindow) async throws -> NSBitmapImageRep {
    settle(window)
    try await turn()
    let taken = try await WindowPicture.take(of: window)
    let rep = try #require(NSBitmapImageRep(data: taken.png))
    rep.size = NSSize(width: taken.widthPoints, height: taken.heightPoints)
    return rep
  }

  /// A window with a sheet that may be wider than it is, on a canvas wide enough for both.
  func picture(of window: NSWindow, under sheet: NSWindow) async throws -> NSBitmapImageRep {
    let drawnSheet = try drawnWithBackground(sheet)
    window.endSheet(sheet)
    let base = try await screenshot(of: window)
    let sizePt = CGSize(
      width: max(base.size.width, drawnSheet.size.width) + 48, height: base.size.height + 48)
    return try paint(sizePt: sizePt) { bounds in
      let at = NSRect(
        x: (bounds.width - base.size.width) / 2, y: 24, width: base.size.width,
        height: base.size.height)
      place(base, at: at, radiusPt: 12)
      NSColor.black.withAlphaComponent(0.3).setFill()
      NSBezierPath(roundedRect: at, xRadius: 12, yRadius: 12).fill()
      let size = drawnSheet.size
      place(
        drawnSheet,
        at: NSRect(
          x: (bounds.width - size.width) / 2, y: at.maxY - 56 - size.height, width: size.width,
          height: size.height), radiusPt: 12)
    }
  }

  /// `NSImageRep.draw(in:)` replaces what is under it, so a clear background would leave a hole.
  private func drawOver(_ picture: NSBitmapImageRep, in frame: NSRect) {
    picture.draw(
      in: frame, from: .zero, operation: .sourceOver, fraction: 1, respectFlipped: false,
      hints: nil)
  }

  private func place(_ picture: NSBitmapImageRep, at frame: NSRect, radiusPt: CGFloat) {
    let outline = NSBezierPath(roundedRect: frame, xRadius: radiusPt, yRadius: radiusPt)
    NSGraphicsContext.saveGraphicsState()
    let shadow = NSShadow()
    shadow.shadowBlurRadius = 24
    shadow.shadowOffset = NSSize(width: 0, height: -8)
    shadow.shadowColor = NSColor.black.withAlphaComponent(0.45)
    shadow.set()
    NSColor.windowBackgroundColor.setFill()
    outline.fill()
    NSGraphicsContext.restoreGraphicsState()
    NSGraphicsContext.saveGraphicsState()
    outline.addClip()
    drawOver(picture, in: frame)
    NSGraphicsContext.restoreGraphicsState()
    NSColor.separatorColor.setStroke()
    outline.stroke()
  }

  /// Answers from the real core what needs no daemon, such as the default bindings and how a
  /// picker ranks what it lists, and everything else from `answer`.
  func answerFromCore(
    _ answer: @escaping @Sendable (Zeno_Request) -> Zeno_Response.OneOf_Payload? = { _ in nil }
  ) {
    answerRequests { request in
      if let scripted = answer(request) { return scripted }
      switch request.payload {
      case .readBindings, .searchPluginPrompt, .searchOmniBar: return MapCore.answer(request)
      default: return nil
      }
    }
  }
}

/// The real core, asked directly.
enum MapCore {
  static func answer(_ request: Zeno_Request) -> Zeno_Response.OneOf_Payload? {
    guard let bytes: [UInt8] = try? request.serializedBytes() else { return nil }
    return (try? Zeno_Response(serializedBytes: CoreDispatcher().dispatch(bytes)))?.payload
  }

  /// The bindings of a config file that says nothing.
  static var defaultBindings: [Core.Binding] {
    let asked = Zeno_Request.with { $0.readBindings = Zeno_ReadBindings() }
    guard case .bindings(let answer)? = answer(asked) else { return [] }
    return Core.read(answer)
  }

  /// The machines a window says it is attached to.
  static func machines(
    _ all: [(daemon: String, host: String, panes: Int, directories: [String], own: Bool)]
  ) -> Zeno_Response.OneOf_Payload {
    .window(
      .with { window in
        window.daemons = all.map { machine in
          .with {
            $0.daemonID = machine.daemon
            $0.host = machine.host
            $0.socket = "/Users/me/.zeno/state/\(machine.daemon).sock"
            $0.startedByZeno = machine.own
            $0.panes = numericCast(machine.panes)
            $0.directories = machine.directories
          }
        }
      })
  }
}

// MARK: Menus

extension MapStage {
  /// A menu with one of its submenus open beside it, and one of that one's, by title.
  func picture(of menu: NSMenu, opening titles: [String]) throws -> NSBitmapImageRep {
    var menus = [(menu: menu, picture: try picture(of: menu), at: CGPoint.zero)]
    for title in titles {
      let (parent, drawn, at) = menus[menus.count - 1]
      let item = try #require(
        parent.items.first { $0.title == title }, "\(parent.title) has no item \(title)")
      let submenu = try #require(item.submenu, "\(title) opens no submenu")
      submenu.delegate?.menuNeedsUpdate?(submenu)
      let top = at.y + MenuSheet(menu: parent).topPt(of: item) - 5
      menus.append(
        (submenu, try picture(of: submenu), CGPoint(x: at.x + drawn.size.width - 3, y: top)))
    }
    let width = menus.map { $0.at.x + $0.picture.size.width }.max() ?? 0
    let height = menus.map { $0.at.y + $0.picture.size.height }.max() ?? 0
    return try paint(sizePt: CGSize(width: width + 32, height: height + 32)) { bounds in
      theme.palette.background.setFill()
      bounds.fill()
      for (_, picture, at) in menus {
        let size = picture.size
        picture.draw(
          in: NSRect(
            x: at.x + 16, y: bounds.height - 16 - at.y - size.height, width: size.width,
            height: size.height), from: .zero, operation: .sourceOver, fraction: 1,
          respectFlipped: false, hints: nil)
      }
    }
  }
}
