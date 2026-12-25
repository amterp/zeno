import AppKit
import UserNotifications

/// What a banner about a pane says, decided apart from the framework that posts it.
///
/// Pure and separate from the delivery below, on the same terms as `PaneAppearance`: these
/// are the words somebody reads at the moment they are deciding whether to get up, and a
/// decision inside a `UNUserNotificationCenter` delegate is a decision no test can reach.
///
/// The three lines are the roster's two plus the reason. That is not a coincidence and is
/// the reason the core sends a label at all: a notification naming an agent differently
/// from the row it appears on is two names for one thing, and the person reading the banner
/// is about to go looking for that row.
public enum PaneNotification {
  /// The one line that has to be enough on its own, because a banner is often all somebody
  /// sees. The pane's id stands in when the core sent no label, which is a pane the mirror
  /// had already let go of - rare, and better than a blank line.
  public static func title(label: String, paneID: String) -> String {
    label.isEmpty ? paneID : label
  }

  /// Why this pane is asking, in the fewest words that are still true.
  ///
  /// `done` says only that the agent finished, not that nobody saw it. That it is being
  /// said at all is what "nobody saw it" means here, and spelling out Zeno's own rule
  /// would explain the product to somebody who wants to know whether their build is done.
  ///
  /// `failed` is a command that ended with an error, which the core raises as `done` too.
  public static func reason(state: String, failed: Bool = false) -> String {
    switch state {
    case "blocked": return "is waiting on you"
    case "stuck": return "has stopped reading its input"
    case "done": return failed ? "has failed" : "has finished"
    case "notified": return "has something for you"
    // Never sent by the core for a pane, which raises only those four; a message for the
    // human is worded by `MessageNotification`. A banner is the wrong place to report a seam
    // disagreement, so this says the honest minimum rather than nothing.
    default: return "needs you"
    }
  }

  /// The banner's body: what a program said, when a program asked, and otherwise the reason.
  /// A program that notifies somebody has already said why, better than Zeno could.
  public static func body(state: String, noteBody: String, failed: Bool = false) -> String {
    state == "notified" && !noteBody.isEmpty ? noteBody : reason(state: state, failed: failed)
  }

  /// The banner's second line: a program's own title when it gave one, since that names what
  /// its message is about, and otherwise the roster's.
  public static func subtitle(state: String, subtitle: String, noteTitle: String) -> String {
    state == "notified" && !noteTitle.isEmpty ? noteTitle : subtitle
  }

  /// One banner per pane, so a pane that asks again replaces its own rather than stacking,
  /// and a withdrawal has something to find. Two daemons hand out the same pane ids, which
  /// is why the machine is in it.
  public static func identifier(daemon: String, pane: String) -> String {
    "\(daemon)/\(pane)"
  }

  /// Where a posted banner carries the pane it is about, so an activated one can be turned
  /// back into a focus request. Here rather than beside the poster because they are part of
  /// what a notification *is*, and because the delegate reading them is not on the main actor.
  public static let daemonKey = "daemon"
  public static let paneKey = "pane"
}

/// What a banner about messages for the human says (MIP-4, section 10; Fencil:
/// messaging-human-participant-and-home): no pane asks it, so it
/// names the group they wait in and who wrote them.
public enum MessageNotification {
  public static func title(group: String) -> String {
    group
  }

  /// How many wait and from whom. Every one of them woke the human, whether addressed to them
  /// or rung to them by the group, so "for you" is true of each.
  ///
  /// A lone message from Zeno says its own words instead, `said`, which the daemon sends for
  /// no other author: what Zeno has to say, such as an agent closing with its helpers still
  /// running, is the reason for the banner, and a count from `@zeno` says nothing of it.
  public static func body(count: UInt64, from: [String], said: String = "") -> String {
    if !said.isEmpty { return said }
    let messages = count == 1 ? "1 message" : "\(count) messages"
    let authors = from.joined(separator: ", ")
    return authors.isEmpty ? "\(messages) for you" : "\(messages) for you from \(authors)"
  }

  /// One banner per group, so a new message replaces the group's banner rather than stacking
  /// on it. `msg/` keeps a group from ever sharing an identifier with a pane.
  public static func identifier(daemon: String, group: String) -> String {
    "\(daemon)/msg/\(group)"
  }

  /// Where a posted banner carries its group, beside `PaneNotification.daemonKey`.
  public static let groupKey = "group"
  private static let helpersOfKey = "helpersOf"
  private static let messageSeqKey = "messageSeq"

  static func userInfo(daemon: String, group: String, helpersOf: String, seq: UInt64)
    -> [String: Any]
  {
    var info: [String: Any] = [PaneNotification.daemonKey: daemon, groupKey: group]
    if !helpersOf.isEmpty {
      info[helpersOfKey] = helpersOf
      info[messageSeqKey] = NSNumber(value: seq)
    }
    return info
  }

  struct Activation: Sendable {
    let daemon: String
    let group: String
    let seq: UInt64
    let helpersOf: String

    init?(_ info: [AnyHashable: Any]) {
      guard let daemon = info[PaneNotification.daemonKey] as? String,
        let group = info[groupKey] as? String
      else { return nil }
      self.daemon = daemon
      self.group = group
      seq = info[messageSeqKey] as? UInt64 ?? 0
      helpersOf = info[helpersOfKey] as? String ?? ""
    }

    @MainActor
    func open(requests: BannerRequests = .core) {
      requests.activate(daemon: daemon, group: group, seq: seq, helpersOf: helpersOf)
    }
  }

  /// Whether the operating system is asked to show a message at all. While Zeno is in front it
  /// draws its own banner, which takes a reply (mip/0009-group-conversation.md, section 5; Fencil:
  /// zeno-own-message-ui); the
  /// system's is only a pointer back to Zeno for while it is not - or while Zeno is in front
  /// with no window to draw the banner on, every one closed or minimized, when nothing else would
  /// say a message arrived.
  public static func posts(appActive: Bool, bannerOnScreen: Bool) -> Bool {
    !appActive || !bannerOnScreen
  }

  /// Whether a window draws Zeno's own banner now.
  @MainActor public static var bannerOnScreen: Bool {
    Windows.all.contains { $0.drawsBanners }
  }
}

@MainActor
final class NotificationDelivery {
  typealias Schedule = @MainActor (TimeInterval, @escaping @MainActor () -> Void) -> Timer

  private static let doneSettleSeconds: TimeInterval = 0.4
  private let schedule: Schedule
  private var pending: [String: Timer] = [:]

  init(schedule: @escaping Schedule = NotificationDelivery.scheduleOnMain) {
    self.schedule = schedule
  }

  func apply(
    id: String, state: String, remove: (String) -> Void, post: @escaping @MainActor () -> Void
  ) {
    pending.removeValue(forKey: id)?.invalidate()
    switch state {
    case "":
      remove(id)
    case "done":
      remove(id)
      // A harness can report idle just before it starts a queued prompt.
      pending[id] = schedule(Self.doneSettleSeconds) { [weak self] in
        self?.pending.removeValue(forKey: id)
        post()
      }
    default:
      post()
    }
  }

  private static func scheduleOnMain(
    _ delaySeconds: TimeInterval, _ fire: @escaping @MainActor () -> Void
  ) -> Timer {
    let timer = Timer(timeInterval: delaySeconds, repeats: false) { _ in
      MainActor.assumeIsolated { fire() }
    }
    RunLoop.main.add(timer, forMode: .common)
    return timer
  }
}

/// Posts the core's attention events as macOS notifications, and turns an activated one back
/// into an ordinary focus request.
///
/// The delivery half of attention routing, and nothing more. Which panes are asking, which
/// states are worth interrupting for, and whether the window was already showing this one are
/// all decided in the core (`crates/zeno-core/src/attention.rs`); what is left here is the
/// part that genuinely needs an OS - posting the thing, taking it down, and noticing a click.
///
/// **Needs a bundle, and says so rather than dying.** `UNUserNotificationCenter.current()`
/// wants a bundle identifier to attach a permission grant to, and raises rather than returning
/// nil for a process with none - which is every `swift build` binary out of `.build`. So the
/// whole path is behind one check, and a bare binary keeps working with its notifications off.
///
/// A bundle is necessary and not sufficient: macOS refuses to grant the permission to an
/// ad-hoc signature, which is what `./dev --bundle` produces unless `ZENO_SIGN_IDENTITY`
/// names a Developer ID (`docs/observations/macos-26.4.1.md`). So a contributor sees the same
/// refusal a person who said no would, which is why the log line names both causes.
@MainActor
public final class PaneNotifier: NSObject, UNUserNotificationCenterDelegate {
  public static let shared = PaneNotifier()

  /// Nil when this process has no bundle to be granted permission as. Held rather than asked
  /// for each time, because asking is what raises.
  private let center: UNUserNotificationCenter?
  private let delivery = NotificationDelivery()

  override init() {
    center =
      Bundle.main.bundleIdentifier == nil || Headless.isOn
      ? nil : UNUserNotificationCenter.current()
    super.init()
    center?.delegate = self
  }

  func authorizationStatus() async -> UNAuthorizationStatus? {
    await center?.notificationSettings().authorizationStatus
  }

  func requestSetupAuthorization() async throws {
    guard let center else { return }
    let granted = try await center.requestAuthorization(options: [.alert, .sound])
    Core.info("notifications.authorized", ["granted": String(granted)])
  }

  /// Asks for permission, once, at a moment somebody can attribute to launching Zeno.
  ///
  /// At launch rather than at the first blocked agent, because the alternative is a system
  /// prompt appearing at an arbitrary moment hours later - and the banner that prompt was
  /// about is lost behind it. macOS asks the person once ever and remembers the answer, so
  /// this is free on every launch after the first.
  public func start() {
    guard !Headless.isOn else { return }
    guard let center else {
      Core.warn(
        "notifications.unbundled",
        [
          "impact": "an agent that needs you will show it on its row and its border and will "
            + "not interrupt you, so a pane no region is showing can wait unnoticed",
          "cause": "this process has no bundle identifier, which is what a notification "
            + "permission is granted against - so it is a binary run straight out of .build",
          "fix": "`./dev --bundle` and launch .build/zeno.app, which is also how a release "
            + "runs",
        ])
      return
    }
    center.requestAuthorization(options: [.alert, .sound]) { granted, error in
      Task { @MainActor in
        if let error {
          Core.warn(
            "notifications.refused",
            [
              "error": "\(error)",
              "impact": "no agent will interrupt you; the roster and the borders still say "
                + "who needs you",
              // Two very different causes and one message from the OS, so both are named.
              // A local `./dev --bundle` is ad-hoc signed, and macOS refuses to grant a
              // notification permission to an ad-hoc signature at all - measured, and the
              // whole of it is in docs/observations/macos-26.4.1.md. That is the one a
              // contributor hits, and it looks exactly like a person having said no.
              "check": "System Settings > Notifications > Zeno, if this build was signed "
                + "with a Developer ID. An ad-hoc `./dev --bundle` cannot be granted this at "
                + "all, whatever the settings say - set ZENO_SIGN_IDENTITY to try it",
            ])
          return
        }
        Core.info("notifications.authorized", ["granted": String(granted)])
      }
    }
  }

  /// One pane started asking for somebody, or stopped.
  ///
  /// An empty state is the withdrawal. Taking a delivered banner down matters more here than
  /// in most apps: activating one focuses the pane that raised it, so a stale banner is a
  /// keystroke that lands somebody on an agent which stopped needing them.
  ///
  /// A message for the human carries its `group` and no pane, and says how many wait and who
  /// wrote them rather than what a pane is doing.
  ///
  /// `failed` is asked as the banner posts, since what a command reported can arrive after the
  /// alert that it ended.
  public func apply(
    daemon: String, pane: String, state: String, label: String, subtitle: String,
    noteTitle: String = "", noteBody: String = "", group: String = "", count: UInt64 = 0,
    from: [String] = [], said: String = "", helpersOf: String = "", messageSeq: UInt64 = 0,
    failed: @escaping @MainActor () -> Bool = { false }
  ) {
    if Headless.isOn, !state.isEmpty {
      Headless.swallowed(
        "notification",
        group.isEmpty
          ? [
            "title": PaneNotification.title(label: label, paneID: pane), "pane": pane,
            "state": state,
            "subtitle": PaneNotification.subtitle(
              state: state, subtitle: subtitle, noteTitle: noteTitle),
            "body": PaneNotification.body(state: state, noteBody: noteBody, failed: failed()),
          ]
          : [
            "title": MessageNotification.title(group: group), "group": group,
            "body": MessageNotification.body(count: count, from: from, said: said),
            "banner_on_screen": String(MessageNotification.bannerOnScreen),
          ])
    }
    guard let center else { return }
    let id =
      group.isEmpty
      ? PaneNotification.identifier(daemon: daemon, pane: pane)
      : MessageNotification.identifier(daemon: daemon, group: group)
    let remove: (String) -> Void = { id in
      center.removeDeliveredNotifications(withIdentifiers: [id])
      center.removePendingNotificationRequests(withIdentifiers: [id])
    }
    guard !state.isEmpty else {
      delivery.apply(id: id, state: state, remove: remove, post: {})
      return
    }

    if !group.isEmpty,
      !MessageNotification.posts(
        appActive: NSApp.isActive, bannerOnScreen: MessageNotification.bannerOnScreen)
    {
      return
    }

    let content = UNMutableNotificationContent()
    if group.isEmpty {
      content.title = PaneNotification.title(label: label, paneID: pane)
      content.subtitle = PaneNotification.subtitle(
        state: state, subtitle: subtitle, noteTitle: noteTitle)
      // Read back when somebody activates it. The pane's name alone would do on one machine
      // and would reach the wrong pane on two.
      content.userInfo = [
        PaneNotification.daemonKey: daemon, PaneNotification.paneKey: pane,
      ]
    } else {
      content.title = MessageNotification.title(group: group)
      content.body = MessageNotification.body(count: count, from: from, said: said)
      content.userInfo = MessageNotification.userInfo(
        daemon: daemon, group: group, helpersOf: helpersOf, seq: messageSeq)
    }
    content.sound = .default

    let why = group.isEmpty ? state : "message"
    delivery.apply(id: id, state: why, remove: remove) {
      if group.isEmpty {
        content.body = PaneNotification.body(state: state, noteBody: noteBody, failed: failed())
      }
      // A request with the same identifier replaces the one on screen.
      center.add(UNNotificationRequest(identifier: id, content: content, trigger: nil)) { error in
        guard let error else {
          Task { @MainActor in
            Core.shown(daemonID: daemon, paneID: pane, group: group, as: .notification, why: why)
          }
          return
        }
        Task { @MainActor in
          Core.warn(
            "notifications.post.failed",
            [
              "pane": id,
              "error": "\(error)",
              "impact": "this one agent's request for you went unannounced; its row and its "
                + "border still carry the state",
              "check": "whether notifications are allowed for Zeno in System Settings",
            ])
        }
      }
    }
  }

  /// Shows the banner even while Zeno is the app in front.
  ///
  /// macOS suppresses a foreground app's own notifications by default, which is exactly wrong
  /// here: the core has already decided this window is not showing this pane, and "Zeno is
  /// frontmost" is not the same claim. Somebody reading one agent while fourteen others work
  /// is the ordinary case, and it is the case that suppression would silence.
  ///
  /// Except a message while a window draws Zeno's own banner, which is already showing it.
  nonisolated public func userNotificationCenter(
    _ center: UNUserNotificationCenter,
    willPresent notification: UNNotification
  ) async -> UNNotificationPresentationOptions {
    let info = notification.request.content.userInfo
    guard info[MessageNotification.groupKey] != nil else { return [.banner, .sound] }
    let bannerOnScreen = await MainActor.run { MessageNotification.bannerOnScreen }
    return MessageNotification.posts(appActive: true, bannerOnScreen: bannerOnScreen)
      ? [.banner, .sound] : []
  }

  nonisolated public func userNotificationCenter(
    _ center: UNUserNotificationCenter,
    didReceive response: UNNotificationResponse
  ) async {
    let info = response.notification.request.content.userInfo
    guard let daemon = info[PaneNotification.daemonKey] as? String else { return }
    if let message = MessageNotification.Activation(info) {
      await MainActor.run {
        Core.info("notifications.activated", ["daemon": message.daemon, "group": message.group])
        NSApp.activate(ignoringOtherApps: true)
        message.open()
      }
      return
    }
    guard let pane = info[PaneNotification.paneKey] as? String else { return }
    await MainActor.run {
      Core.info("notifications.activated", ["daemon": daemon, "pane": pane])
      // Before the focus request, so the window is in front by the time the core answers with
      // an arrangement that may have had to change to show this pane at all.
      // A pane in another window's tab is gone to in that window, which the core then raises.
      // The deprecated call for the reason `Core`'s raise gives: it still forces the app forward.
      NSApp.activate(ignoringOtherApps: true)
      Core.focus(daemonID: daemon, paneID: pane)
    }
  }
}
