import AppKit
import Testing

@testable import ZenoMac

@Suite("mocks", .serialized)
@MainActor
struct MockTests {
  @Test("start on what Zeno ships, and each has a sample to show it on")
  func startAsShipped() throws {
    let root = URL(fileURLWithPath: #filePath)
      .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
    for mock in Mocks.all {
      #expect(mock.chosen == 0, "\(mock.name)")
      let sample = root.appendingPathComponent("tools/mocks/\(mock.name)/init.lua").path
      #expect(FileManager.default.fileExists(atPath: sample), "\(mock.name) has no \(sample)")
    }
  }

  private func mock(redraw: @escaping (NSView) -> Void = { _ in }) -> Mock<String> {
    Mock(
      "sample",
      variants: [
        .init(title: "Today", about: "What ships.", look: nil),
        .init(title: "Other", about: "Another look.", look: "other"),
      ],
      countName: "Dots", counts: 1...6, redraw: redraw, area: { _ in nil })
  }

  @Test("choosing a look hands it to the window and draws again, and going back restores it")
  func flipsTheLook() {
    _ = NSApplication.shared
    let window = NSWindow(
      contentRect: CGRect(x: 0, y: 0, width: 100, height: 100), styleMask: [.titled],
      backing: .buffered, defer: false)
    window.isReleasedWhenClosed = false
    let piece = NSView()
    window.contentView?.addSubview(piece)
    defer { window.close() }
    var drawn = 0
    let mock = mock { if $0 === piece { drawn += 1 } }
    #expect(mock.look == nil)
    mock.choose(1)
    #expect(mock.look == "other")
    #expect(drawn == 1)
    mock.choose(2)
    #expect(mock.chosen == 1, "there is no third look")
    mock.choose(0)
    #expect(mock.look == nil)
    #expect(drawn == 2)
  }

  @Test("the counter stays in its range")
  func countsWithinItsRange() {
    _ = NSApplication.shared
    let mock = mock()
    for (asked, kept) in [(0, 1), (1, 1), (6, 6), (7, 6)] {
      mock.setCount(asked)
      #expect(mock.count == kept)
    }
  }
}
