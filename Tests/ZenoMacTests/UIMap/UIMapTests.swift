import AppKit
import Foundation
import Testing
import ZenoRenderer

@testable import ZenoMac

// Every state Zeno's window can be in, drawn offscreen for the UI map (`tools/ui-map`).
//
// The contact sheet (`UIContactSheetTests`) is a quick look at the window after a change. This is
// the whole catalog: a person walks through it in a browser and annotates what they see. Each
// screen is Zeno's real view, given the state the core would give it.
//
// Compiled only when `tools/ui-map/ui-map render` sets `ZENO_UI_MAP` to the directory it writes
// (`Package.swift`), so these files fall behind the views they draw until the map is next brought up
// to date (`tools/ui-map/UPDATING.md`).

private let environment = ProcessInfo.processInfo.environment

/// Prefixes of the screen ids to draw, separated by commas, or every screen when unset.
private let onlyPrefixes = (environment["ZENO_UI_MAP_ONLY"] ?? "")
  .split(separator: ",").map(String.init)

@Suite("the UI map", .serialized, .ownsTheSeam)
@MainActor
struct UIMapTests {
  @Test("draws every screen")
  func drawsEveryScreen() async throws {
    let out = URL(fileURLWithPath: try #require(environment["ZENO_UI_MAP"]))
    try FileManager.default.createDirectory(at: out, withIntermediateDirectories: true)
    // So that a dialog or a picker opened by Zeno's own code stays off the person's screen.
    HeadlessIntercepts.install()
    // Knows which window has the keyboard, which a menu asks before it enables an item.
    HeadlessApplication.shared.setActivationPolicy(.prohibited)
    let renderer = try sharedRenderer(installAsCurrent: false)

    let ids = MapScreen.all.map(\.id)
    #expect(Set(ids).count == ids.count, "two screens share an id")

    for screen in MapScreen.all where isWanted(screen.id) {
      do {
        var sizePt = CGSize.zero
        for theme in MapTheme.allCases {
          let picture = try await screen.draw(in: theme, renderer: renderer)
          sizePt = picture.size
          let png = try #require(picture.representation(using: .png, properties: [:]))
          try png.write(to: out.appendingPathComponent("\(screen.id).\(theme.rawValue).png"))
        }
        let entry = try JSONEncoder.map.encode(screen.entry(sizePt: sizePt))
        try entry.write(to: out.appendingPathComponent("\(screen.id).json"))
        print("ui map: \(screen.id) \(Int(sizePt.width))x\(Int(sizePt.height))")
      } catch {
        Issue.record("\(screen.id) was not drawn: \(error)")
      }
    }
  }

  private func isWanted(_ id: String) -> Bool {
    onlyPrefixes.isEmpty || onlyPrefixes.contains { id.hasPrefix($0) }
  }
}

extension JSONEncoder {
  fileprivate static var map: JSONEncoder {
    let encoder = JSONEncoder()
    encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
    return encoder
  }
}
