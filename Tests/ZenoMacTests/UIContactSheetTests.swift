import AppKit
import Testing
import ZenoRenderer

@testable import ZenoMac

// A contact sheet of the window, drawn offscreen for an agent or a reviewer to look at.
//
// Each keyframe pair comes from the same run. Comparing them keeps the check independent of the
// reference image differences that macOS updates, font smoothing and display scale can cause.
//
// Each tile is a real `ZenoWindow` composed from a roster and a view as the core would send them,
// with a stand-in surface and a busy terminal grid in place of libghostty. Its window is never put
// on screen, and its frame view is drawn into a bitmap with `cacheDisplay(in:to:)`, so it asks for
// no Screen Recording permission (docs/testing.md, the UI contact sheet).
//
// **Out of the default gate and out of CI**: `./dev --ui-sheet` sets `ZENO_UI_SHEET` to the PNG
// it writes, and without that this skips, as SurfaceGUITests does without `ZENO_GUI_TESTS`.

private let sheetPath = ProcessInfo.processInfo.environment["ZENO_UI_SHEET"].flatMap {
  $0.isEmpty ? nil : $0
}

@Suite("the UI contact sheet", .serialized, .ownsTheSeam)
@MainActor
struct UIContactSheetTests {
  @Test(
    "draws every variant into one PNG",
    .enabled(if: sheetPath != nil, "draws only when ./dev --ui-sheet asks"))
  func drawsTheContactSheet() async throws {
    let out = URL(fileURLWithPath: try #require(sheetPath))
    _ = NSApplication.shared
    let renderer = try sharedRenderer(installAsCurrent: false)
    var tiles: [SheetTile] = []
    for variant in SheetVariant.all {
      tiles.append(try await variant.draw(renderer: renderer))
    }
    let written = try ContactSheet.write(tiles, to: out)
    print("ui contact sheet: \(written.sheet.path)")
    for tile in written.tiles { print("  tile: \(tile.path)") }

    let dim = try #require(tiles.first { $0.slug == "halo-dim" })
    let bright = try #require(tiles.first { $0.slug == "halo-bright" })
    let samplePt = try #require(dim.haloSamplePt)
    try #require(bright.haloSamplePt == samplePt)
    let dimPixels = try dim.luminances(in: samplePt)
    let brightPixels = try bright.luminances(in: samplePt)
    let haloDelta =
      zip(brightPixels, dimPixels).map { $0 - $1 }.reduce(0, +) / Double(dimPixels.count)
    #expect(haloDelta > 0.02, "halo luminance increased by \(haloDelta)")

    let start = try #require(tiles.first { $0.slug == "split-start" })
    let end = try #require(tiles.first { $0.slug == "split-end" })
    let splitPt = CGRect(
      x: start.sizePt.width * 0.76, y: start.sizePt.height * 0.55,
      width: start.sizePt.width * 0.24, height: start.sizePt.height * 0.45)
    let firstPixels = try start.luminances(in: splitPt)
    let lastPixels = try end.luminances(in: splitPt)
    let splitDelta =
      zip(firstPixels, lastPixels).map { abs($0 - $1) }.reduce(0, +)
      / Double(firstPixels.count)
    #expect(splitDelta > 0.008, "mean absolute split luminance change was \(splitDelta)")
    print("  luminance deltas: halo \(haloDelta), split \(splitDelta)")
  }
}
