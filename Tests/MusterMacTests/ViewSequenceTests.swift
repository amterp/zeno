import Testing

@testable import MusterMac

@Suite("a view with a newer one behind it")
struct ViewSequenceTests {
  @Test("is not applied, and the newest one is")
  func onlyTheNewestViewIsApplied() {
    let views = ViewSequence()
    let first = views.next(for: "window-1")
    let second = views.next(for: "window-1")
    let third = views.next(for: "window-1")
    #expect(!first.shouldApply)
    #expect(!second.shouldApply)
    #expect(third.shouldApply)

    let fourth = views.next(for: "window-1")
    #expect(!third.shouldApply)
    #expect(fourth.shouldApply)
  }

  @Test("for one window does not stop another window's view being applied")
  func eachWindowHasItsOwnNewest() {
    let views = ViewSequence()
    let ours = views.next(for: "window-1")
    let theirs = views.next(for: "window-2")
    #expect(ours.shouldApply, "a view for another window replaced this one")
    #expect(theirs.shouldApply)
  }

  @Test("a conversation update keeps the view that mounted its pane")
  func conversationUpdateKeepsItsView() {
    let views = ViewSequence()
    let outdated = views.next(for: "window-1")
    let mounting = views.next(for: "window-1")
    views.preserve(for: "window-1")
    let resized = views.next(for: "window-1")
    let focused = views.next(for: "window-1")

    #expect(!outdated.shouldApply)
    #expect(mounting.shouldApply)
    #expect(!resized.shouldApply)
    #expect(focused.shouldApply)
  }
}
