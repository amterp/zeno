import AppKit
import Testing

@testable import ZenoMac

// What the window pins to the panes, against a resize. The message stack is placed by the core
// with the overlays (`MessageCardTests`), so the open-URL notice is the one view left pinned.

@MainActor
@Suite("what is pinned to the panes follows the window")
struct BannerLayoutTests {
  @Test("a resized window moves what is pinned to the panes in the same pass as the panes")
  func pinnedViewsFollowAResizeAtOnce() {
    let layout = WindowLayout(frame: NSRect(x: 0, y: 0, width: 1000, height: 600))
    let panes = NSView()
    layout.attach(sidebar: NSView(), strip: panes)
    let notice = Self.fixedSize(width: 200, height: 40)
    layout.attach(openUrlNotice: notice)
    layout.layoutSubtreeIfNeeded()

    layout.setFrameSize(NSSize(width: 1400, height: 900))
    layout.layoutSubtreeIfNeeded()
    #expect(panes.frame.maxX == 1400 && panes.frame.maxY == 900, "the panes: \(panes.frame)")
    #expect(notice.frame.maxX == panes.frame.maxX - 12, "the notice: \(notice.frame)")
    #expect(notice.frame.maxY == panes.frame.maxY - 12, "the notice: \(notice.frame)")
  }

  private static func fixedSize(width: CGFloat, height: CGFloat) -> NSView {
    let view = NSView()
    view.translatesAutoresizingMaskIntoConstraints = false
    NSLayoutConstraint.activate([
      view.widthAnchor.constraint(equalToConstant: width),
      view.heightAnchor.constraint(equalToConstant: height),
    ])
    return view
  }
}
