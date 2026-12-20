import AppKit
import Testing
import ZenoRenderer

@testable import ZenoMac

// A contact sheet of the window, drawn offscreen for an agent or a reviewer to look at.
//
// Not a test of anything: it asserts no pixels, because pixels move with every macOS point release,
// font smoothing and display scale (docs/testing.md, never pixels). What it gives is the one thing
// geometric assertions cannot, which is a look at the result. A dashed ring that vanished into dense
// terminal text, or a header whose text lost its contrast in the light theme, passed every check
// here and was caught only once somebody opened the app.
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
    let slugs = Set(tiles.map(\.slug))
    #expect(slugs.isSuperset(of: ["halo-dim", "halo-bright", "split-start", "split-end"]))
    let written = try ContactSheet.write(tiles, to: out)
    print("ui contact sheet: \(written.sheet.path)")
    for tile in written.tiles { print("  tile: \(tile.path)") }
  }
}
