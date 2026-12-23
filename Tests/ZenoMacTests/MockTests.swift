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
    #expect(Mocks.halo.look == nil)
    #expect(Mocks.progress.look == nil)
  }

  @Test("a halo look replaces the shipped one, and going back restores it")
  func flipsTheHalo() {
    let backdrop = OverlayBackdropView(frame: CGRect(x: 0, y: 0, width: 400, height: 300))
    func draw() {
      backdrop.dropHalos()
      backdrop.draw(
        rings: [OverlayRing(rect: CGRect(x: 40, y: 40, width: 200, height: 28), outside: false)],
        spotlight: nil, look: .standard, increasedContrast: false, reduceMotion: false)
    }
    defer { Mocks.halo.choose(0) }
    for index in Mocks.halo.variants.indices {
      Mocks.halo.choose(index)
      draw()
      #expect(backdrop.halos.count == 1)
      #expect(
        backdrop.luminousHalos.count == (index == 0 ? 1 : 0), "\(Mocks.halo.variants[index].title)")
      #expect(backdrop.halos.first?.isHidden == false)
    }
    Mocks.halo.choose(0)
    draw()
    #expect(backdrop.luminousHalos.count == 1)
  }

  @Test("the counter stays in its range")
  func countsWithinItsRange() {
    let halo = Mocks.halo
    let before = halo.count
    defer { halo.setCount(before) }
    for (asked, kept) in [(0, 1), (1, 1), (6, 6), (7, 6)] {
      halo.setCount(asked)
      #expect(halo.count == kept)
    }
  }
}
