import Testing

@testable import ZenoMac

@Suite("moving a tab to another window")
struct MoveTabMenuTests {
  /// A window is named by its name, open or closed - the handle `zeno tab move --window` takes,
  /// so what the menu says is what a script would type. Not by pid, which every window in one
  /// process shares.
  @Test("a window is named the way the CLI names it")
  func aWindowIsNamedTheWayTheCLINamesIt() {
    let open = Core.OtherWindow(name: "window-2", pid: 4321, tabs: 3)
    let closed = Core.OtherWindow(name: "window-3", pid: 0, tabs: 1)

    #expect(open.title == "window-2 (3 tabs)")
    #expect(closed.title == "window-3 (closed, 1 tab)")
  }

  /// Reopen lists the closed windows only, each by the name `zeno window reopen` takes: an open
  /// window is not somewhere to go back to.
  @Test("reopen lists the closed windows by name")
  func reopenListsTheClosedWindows() {
    let windows = [
      Core.OtherWindow(name: "window-2", pid: 4321, tabs: 3),
      Core.OtherWindow(name: "window-3", pid: 0, tabs: 1),
    ]

    #expect(ReopenWindowMenu.listed(windows).map(\.title) == ["window-3 (closed, 1 tab)"])
  }
}
