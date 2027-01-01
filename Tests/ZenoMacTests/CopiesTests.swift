import AppKit
import Testing

@testable import ZenoMac

private func copy(
  _ id: String, title: String = "shot.png", progress: Double? = 0.5, stalled: Bool = false,
  endsWithApp: Bool = true
) -> RunningCopy {
  RunningCopy(
    id: id, title: title, machine: "devenv", progress: progress, stalled: stalled,
    endsWithApp: endsWithApp)
}

@Test @MainActor func quittingAsksOnlyWhenACopyWouldEndWithIt() {
  #expect(Copies.quitQuestion([], asked: 0) == nil)
  #expect(Copies.quitQuestion([copy("a", endsWithApp: false)], asked: 0) == nil)
  #expect(
    Copies.quitQuestion([copy("a"), copy("b", endsWithApp: false)], asked: 1)
      == "Quit and stop copying shot.png?")
  #expect(Copies.quitQuestion([copy("a"), copy("b")], asked: 2) == "Quit and stop 2 copies?")
}

@Test(.ownsTheSeam) @MainActor func quittingAsksAboutADropBeforeItsCopyIsListed() {
  func drop(copying: Bool) {
    var event = Zeno_Event()
    event.fileDropChanged.copying = copying
    Core.deliver(event)
  }
  let before = Copies.drops
  drop(copying: true)
  #expect(Copies.drops == before + 1)
  #expect(Copies.quitQuestion([], asked: 1) == "Quit and stop copying?")
  #expect(Copies.quitQuestion([copy("a")], asked: 2) == "Quit and stop 2 copies?")
  drop(copying: false)
  #expect(Copies.drops == before)
}

@Test @MainActor func aRowKeepsItsButtonWhileItsCopyMovesAndCancelsThatCopy() throws {
  let view = CopiesView(frame: NSRect(x: 0, y: 0, width: 200, height: 100))
  var canceled: [String] = []
  view.onCancel = { canceled.append($0) }
  view.show([copy("a"), copy("b", title: "notes +2")])
  let second = view.rows[1]

  view.show([copy("b", title: "notes +2", progress: 0.9, stalled: true)])
  #expect(view.rows.count == 1 && view.rows[0] === second)
  #expect(view.subviews == [second])
  #expect(second.accessibilityValue() as? String == "stalled")
  let button = try #require(second.subviews.compactMap { $0 as? NSButton }.first)
  #expect(!button.acceptsFirstResponder, "a click would take the keyboard from the pane")
  button.performClick(nil)
  #expect(canceled == ["b"])

  view.show([])
  #expect(view.isHidden && view.heightPoints == 0)
}

@Test @MainActor func aSidebarMakesRoomForCopiesUnderItsList() {
  let sidebar = SidebarView(frame: NSRect(x: 0, y: 0, width: 220, height: 400))
  sidebar.layoutSubtreeIfNeeded()
  let before = sidebar.listFrame
  sidebar.apply(copies: [copy("a")])
  sidebar.layoutSubtreeIfNeeded()
  #expect(sidebar.copies.frame.minY == 0 && sidebar.copies.frame.height > 0)
  #expect(sidebar.listFrame.minY == sidebar.copies.frame.maxY)
  sidebar.apply(copies: [])
  sidebar.layoutSubtreeIfNeeded()
  #expect(sidebar.listFrame == before)
}
