import Foundation
import Testing

@testable import ZenoMac

@Suite("what a notification about a pane says")
struct NotificationsTests {
  @Test("the title is what the agent list calls the pane")
  func titleIsTheRosterLabel() {
    // The same string the row carries, because the person reading this is about to go and
    // look for that row. Two names for one agent is the failure worth spending a test on.
    #expect(
      PaneNotification.title(label: "🔥 payments spike", paneID: "p1w3r07bsd")
        == "🔥 payments spike")
  }

  @Test("a pane the core could not name still says which pane it is")
  func titleFallsBackToTheID() {
    // A pane the mirror had already let go of by the time the notification was built. Rare,
    // and an id somebody can type into `zeno focus` beats a blank banner.
    #expect(PaneNotification.title(label: "", paneID: "p1w3r07bsd") == "p1w3r07bsd")
  }

  @Test("the reason distinguishes being waited on from having finished")
  func reasonSaysWhich() {
    // The two are opposite calls on the reader's time - one is somebody held up right now -
    // so a banner that read the same for both would be a banner nobody could triage.
    #expect(PaneNotification.reason(state: "blocked") == "is waiting on you")
    #expect(PaneNotification.reason(state: "done") == "has finished")
    #expect(PaneNotification.reason(state: "blocked") != PaneNotification.reason(state: "done"))
    // Held up too, but not by a question a keystroke answers: its program has to be freed.
    #expect(PaneNotification.reason(state: "stuck") == "has stopped reading its input")
  }

  @Test("a command that ended with an error has failed, not finished")
  func aFailedCommandSaysSo() {
    #expect(PaneNotification.body(state: "done", noteBody: "", failed: true) == "has failed")
    // A pane asking for something else says that, whatever its last command did.
    #expect(PaneNotification.reason(state: "blocked", failed: true) == "is waiting on you")
  }

  @Test("a state the core never raises still says something true")
  func anUnknownStateIsNotBlank() {
    // The core raises `blocked`, `stuck`, `notified` and `done` for a pane and nothing else, so
    // this is a seam disagreement.
    // A banner is the wrong place to report one, and an empty body is worse than a vague one.
    #expect(!PaneNotification.reason(state: "compacting").isEmpty)
  }

  @Test("a program's notification says what the program said")
  func aProgramsNotificationCarriesItsWords() {
    // The program already said why it wants somebody, which is the banner's whole job.
    #expect(PaneNotification.body(state: "notified", noteBody: "tests passed") == "tests passed")
    #expect(
      PaneNotification.subtitle(state: "notified", subtitle: "fixing auth", noteTitle: "build")
        == "build")
    // OSC 9 carries no title, so the roster's second line stays.
    #expect(
      PaneNotification.subtitle(state: "notified", subtitle: "fixing auth", noteTitle: "")
        == "fixing auth")
    // An agent's own states keep Zeno's words, whatever a note once said.
    #expect(PaneNotification.body(state: "done", noteBody: "stale") == "has finished")
    #expect(!PaneNotification.body(state: "notified", noteBody: "").isEmpty)
  }

  @Test("a banner is identified by machine and pane, not pane alone")
  func identifierNamesTheMachine() {
    // A window showing a laptop and a devenv holds two panes called w1:p1. Keyed by pane
    // alone, one machine's agent going quiet would take down the other machine's banner -
    // and posting the second would silently replace the first.
    #expect(
      PaneNotification.identifier(daemon: "local", pane: "w1:p1")
        != PaneNotification.identifier(daemon: "devenv", pane: "w1:p1"))
  }
}

@Suite("when a pane notification posts")
@MainActor
struct NotificationDeliveryTests {
  @Test("a 55 ms finish followed by work never posts")
  func aBriefFinishDoesNotPost() {
    let notifications = Notifications()
    notifications.receive("done", for: "remote/p1")
    notifications.advance(bySeconds: 0.055)
    notifications.receive("", for: "remote/p1")
    notifications.advance(bySeconds: 1)
    #expect(notifications.posted.isEmpty)
  }

  @Test("a blocked alert posts immediately and cancels only its own pending finish")
  func aBlockedAlertReplacesOnlyItsOwnFinish() {
    let notifications = Notifications()
    notifications.receive("done", for: "remote/p1")
    notifications.receive("done", for: "local/p1")
    notifications.advance(bySeconds: 0.055)
    notifications.receive("blocked", for: "remote/p1")
    #expect(notifications.posted == ["remote/p1 blocked"])

    notifications.advance(bySeconds: 1)
    #expect(notifications.posted == ["remote/p1 blocked", "local/p1 done"])
    notifications.advance(bySeconds: 1)
    #expect(notifications.posted.count == 2)
  }

  @MainActor
  private final class Notifications {
    private var elapsedSeconds: TimeInterval = 0
    private var scheduled: [(deadlineSeconds: TimeInterval, timer: Timer)] = []
    private lazy var delivery = NotificationDelivery { [unowned self] delaySeconds, fire in
      let timer = Timer(timeInterval: delaySeconds, repeats: false) { _ in
        MainActor.assumeIsolated { fire() }
      }
      scheduled.append((elapsedSeconds + delaySeconds, timer))
      return timer
    }
    private(set) var posted: [String] = []

    func receive(_ state: String, for id: String) {
      delivery.apply(
        id: id, state: state, remove: { _ in },
        post: { [unowned self] in posted.append("\(id) \(state)") })
    }

    func advance(bySeconds seconds: TimeInterval) {
      elapsedSeconds += seconds
      for entry in scheduled where entry.deadlineSeconds <= elapsedSeconds {
        entry.timer.fire()
      }
      scheduled.removeAll { $0.deadlineSeconds <= elapsedSeconds }
    }
  }
}

@Suite("what a notification about a message for the human says")
struct MessageNotificationsTests {
  @MainActor
  @Test("notification activation directs a closed-parent notice to its helpers")
  func activationUsesTheNoticeTarget() throws {
    let recorder = BannerRecorder()
    let closed = MessageNotification.userInfo(
      daemon: "local", group: "parent@remote", helpersOf: "parent", seq: 4)
    let ordinary = MessageNotification.userInfo(
      daemon: "local", group: "review", helpersOf: "", seq: 5)
    let helpers = try #require(MessageNotification.Activation(closed))
    let conversation = try #require(MessageNotification.Activation(ordinary))
    helpers.open(requests: recorder.requests)
    conversation.open(requests: recorder.requests)
    #expect(
      recorder.sent == ["show helpers parent from local/parent@remote#4", "open local/review"])
  }

  @Test("it names the group and says who wrote")
  func namesTheGroupAndTheAuthors() {
    #expect(MessageNotification.title(group: "review") == "review")
    #expect(
      MessageNotification.body(count: 1, from: ["director"]) == "1 message for you from director")
    #expect(
      MessageNotification.body(count: 3, from: ["director", "critic"])
        == "3 messages for you from director, critic")
  }

  /// Zeno's own message is the reason for its banner, so the banner says it; the daemon sends
  /// the words for that alone.
  @Test("a lone message from Zeno says its words")
  func aLoneMessageFromZenoSaysItsWords() {
    let said = "🤖 integrator closed; its helper otter is still running, and is no longer quiet."
    #expect(MessageNotification.body(count: 1, from: ["@zeno"], said: said) == said)
  }

  /// Zeno's own banner answers a message while Zeno is in front, so the system's stays out of
  /// its way - unless no window can draw that banner, every one closed or minimized, when the
  /// system's is the only thing that would say a message arrived.
  @Test("the system's notification shows when Zeno is behind or has no banner on screen")
  func postsWhenNoBannerCanShowIt() {
    #expect(MessageNotification.posts(appActive: false, bannerOnScreen: false))
    #expect(MessageNotification.posts(appActive: false, bannerOnScreen: true))
    #expect(!MessageNotification.posts(appActive: true, bannerOnScreen: true))
    #expect(MessageNotification.posts(appActive: true, bannerOnScreen: false))
  }

  @Test("a group's banner is its own, never a pane's")
  func identifierIsTheGroups() {
    // One banner per group, replaced by each message, and a withdrawal has to find it.
    #expect(
      MessageNotification.identifier(daemon: "local", group: "review")
        != PaneNotification.identifier(daemon: "local", pane: "review"))
    #expect(
      MessageNotification.identifier(daemon: "local", group: "review")
        == MessageNotification.identifier(daemon: "local", group: "review"))
  }
}
