import Foundation

// What a command line asked this launch to be. Out of the executable target because it is a
// decision, and decisions in an entry point cannot be reached by a test (docs/testing.md).

/// The three things a launch can be.
public enum LaunchRequest: Equatable {
  /// Show whatever the attached daemons hold. A bare `zeno`, and the ordinary case.
  case open

  /// Point the window's keyboard at one named pane, and show its tab.
  case pane(String)

  /// The renderer with no daemon behind it, running the user's shell.
  ///
  /// The only thing that separates "the renderer works" from "the daemon works", which is
  /// worth being able to reach - but behind a flag, because it renders and drops every
  /// keystroke and that is not what somebody who double-clicked an app wants.
  case rendererCheck

  /// A flag Zeno does not know.
  ///
  /// Its own case rather than being folded into `open`, because a mistyped flag that silently
  /// opened an ordinary window is a flag nobody finds out did nothing.
  case unknown(String)
}

/// Reads the arguments after the program name.
public func launchRequest(arguments: [String]) -> LaunchRequest {
  let arguments = withoutLaunchOptions(arguments)
  guard let first = arguments.first else { return .open }
  if first == "--renderer-check" { return .rendererCheck }
  // Anything else beginning with a dash is a flag, and Zeno has two.
  if first.hasPrefix("-") { return .unknown(first) }
  return .pane(first)
}

/// Whether somebody asked for this window, rather than it being the one Zeno comes back to.
///
/// `zeno window new` and the New Window menu item both pass this; a launch from the Dock, from
/// Spotlight, or by opening the bundle does not. What turns on it is where the window starts: a
/// window Zeno comes back to opens onto the tabs it was left on, and a window somebody asked
/// for opens onto tabs of its own, because a daemon lets one bridge draw a pane and the tabs the
/// other window is showing are tabs this one would render as dead surfaces.
///
/// An argument for the same reason `--home` is one: this window is started through Launch
/// Services, which hands a new app launchd's environment rather than the asking process's, so
/// nothing set here would survive.
public func launchIsFresh(arguments: [String]) -> Bool {
  arguments.contains(freshFlag)
}

/// Where a launch was told to keep Zeno's own files, if it was told.
///
/// An argument rather than only `$ZENO_HOME`, because of how a second window gets made.
/// `zeno window new` starts the app through `open` with the environment cleared, and a
/// menu item starts it through Launch Services, which gives a new app launchd's environment
/// rather than this one's. Either way the new window is handed what a Dock-launched Zeno
/// gets, which says nothing about where this one was told to keep its files. Passed on the
/// command line, it survives.
///
/// Clearing rather than forwarding is deliberate and is not this file's decision: `open`
/// hands the app its own environment, so a window opened from a pane would otherwise inherit
/// that pane's `ZENO_PANE`, `ZENO_SOCKET` and `ZENO_DAEMON_SOCKET`
/// (`observations/macos-26.4.1.md` section 8).
///
/// The environment still wins where it is set on this process directly, because that is the
/// case somebody set up deliberately - see `applicationDidFinishLaunching`, which is the one
/// place the two are reconciled.
public func launchHome(arguments: [String]) -> String? {
  guard let at = arguments.firstIndex(of: "--home"), at + 1 < arguments.count else { return nil }
  let home = arguments[at + 1]
  return home.isEmpty ? nil : home
}

/// Which closed window this launch reopens, by name, if it was told.
///
/// What going to a closed window's tab from another window passes - a notification about a
/// blocked agent there, or `zeno tab focus` naming its tab. The window is its arrangement
/// record, so this is which record to take (kan a_2Mhi0EZlv). An argument for the reason `--home`
/// is one.
public func launchWindow(arguments: [String]) -> String? {
  valueOf(windowFlag, in: arguments)
}

/// What this launch should go to once it is open, a pane's name or a tab's, if it was told.
public func launchShow(arguments: [String]) -> String? {
  valueOf(showFlag, in: arguments)
}

private func valueOf(_ flag: String, in arguments: [String]) -> String? {
  guard let at = arguments.firstIndex(of: flag), at + 1 < arguments.count else { return nil }
  let value = arguments[at + 1]
  return value.isEmpty ? nil : value
}

/// Whether this launch reopens every window that was open when Zeno last ended, rather than
/// opening one (mip/0006-one-process.md, section 4; Fencil: quitting-is-not-closing).
///
/// A plain launch does: from the Dock, from Spotlight, or by opening the bundle. One that was told
/// what to be does not - a window somebody asked for, a closed window by name, a pane to start
/// on, a renderer check - and neither does one pointed at an arrangement outright by
/// `ZENO_STATE`, which is a test or a script asking for exactly one window.
public func launchReopensEveryWindow(arguments: [String], environment: [String: String]) -> Bool {
  launchRequest(arguments: arguments) == .open && !launchIsFresh(arguments: arguments)
    && launchWindow(arguments: arguments) == nil && environment["ZENO_STATE"] == nil
}

/// What this launch asks of the app when another process of its install already is the app, or
/// nil for a launch that claims no app at all (mip/0006-one-process.md, section 5; Fencil:
/// one-process-for-all-windows).
///
/// A launch asking for nothing in particular - the Dock, Finder, a second `open` - means any
/// window will do, which brings the one in front forward. `--renderer-check` runs no daemon and is
/// a diagnostic, and an unknown flag opens nothing, so neither claims anything.
public func handOver(arguments: [String]) -> Core.WindowAsked? {
  let show = launchShow(arguments: arguments) ?? ""
  switch launchRequest(arguments: arguments) {
  case .rendererCheck, .unknown:
    return nil
  case .pane(let pane):
    return Core.WindowAsked(name: "", show: pane, fresh: false, any: true)
  case .open:
    if launchIsFresh(arguments: arguments) {
      return Core.WindowAsked(name: "", show: show, fresh: true)
    }
    if let window = launchWindow(arguments: arguments) {
      return Core.WindowAsked(name: window, show: show, fresh: false)
    }
    return Core.WindowAsked(name: "", show: show, fresh: false, any: true)
  }
}

/// What `launchIsFresh` looks for, here so that the reader and the stripper cannot disagree.
public let freshFlag = "--fresh"
public let windowFlag = "--window"
public let showFlag = "--show"

/// The arguments with the options above taken out, so the rest reads as it did before they
/// existed.
///
/// Both are about how this launch was arranged rather than about what it should do, which is
/// why neither can reach `launchRequest`: a window opened by `zeno window new` still means
/// "show whatever the daemons hold", and a bare `--fresh` left in would read as a flag Zeno
/// does not know.
private func withoutLaunchOptions(_ arguments: [String]) -> [String] {
  var rest = arguments.filter { $0 != freshFlag && $0 != "--no-onboarding" && $0 != Headless.flag }
  for flag in ["--home", windowFlag, showFlag] {
    guard let at = rest.firstIndex(of: flag) else { continue }
    // The flag and its value, or just the flag when nothing followed it - which then falls
    // through to `.unknown` and is reported, rather than being silently dropped.
    rest.removeSubrange(at..<min(at + 2, rest.count))
  }
  return rest
}
