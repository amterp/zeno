import AppKit
import ZenoRenderer

@testable import ZenoMac

private let problemFiles = ["Sources/ZenoMac/Problems.swift", "Sources/ZenoMac/Sidebar.swift"]

/// One kind of problem, in the words the core or the shell writes it in.
private struct Trouble {
  let name: String
  let title: String
  let when: String
  let severity: Problem.Severity
  let detail: String
  var remedy = ""

  var problem: Problem {
    Problem(
      key: name, severity: severity, detail: detail,
      remedy: remedy.isEmpty ? nil : Problem.Remedy(title: remedy, request: Zeno_Request()))
  }
}

@MainActor private let configTroubles = [
  Trouble(
    name: "config-refused", title: "Config file refused",
    when: "You save a config file with a mistake in it. Zeno keeps the settings it had.",
    severity: .error,
    detail: "`goto_split` in the config file's [keymap] is Ghostty's name, and Zeno's is "
      + "`core.focus_left`, `core.focus_right`, `core.focus_up`, `core.focus_down`, "
      + "`core.next_pane` and `core.previous_pane`. None of [keymap] was applied."),
  Trouble(
    name: "config-unreadable", title: "Config file unreadable",
    when: "Zeno's config file exists and cannot be opened, for example because of its permissions.",
    severity: .error,
    detail: "Zeno could not read its config file at /Users/me/.zeno/config.toml: Permission denied "
      + "(os error 13). Check that the path exists and is readable."),
  Trouble(
    name: "config-long", title: "A very long refusal",
    when: "You misspell an action in the config file and Zeno lists every action there is.",
    severity: .error,
    detail: "`splitt_right` in the config file's [keymap] is not something Zeno does, so none of "
      + "[keymap] was applied. What it does: "
      + (1...9).map { "core.numbered_chord_\($0), " }.joined()
      + "core.new_window, core.reopen_window, core.close_window, core.new_tab, core.next_tab, "
      + "core.previous_tab, core.rename_tab, core.close_tab, core.hide_tab, core.split_right, "
      + "core.split_down, core.split_left, core.split_up, core.new_floating_pane, core.float_pane, "
      + "core.tile_pane, core.rename_pane, core.compact_pane, core.clear_pane, core.restart_agent."),
  Trouble(
    name: "font-missing", title: "Font not installed",
    when: "The config file names a font this Mac does not have.", severity: .warning,
    detail: "`Fira Cod` in the config file's [font] family is not a font family this machine has, "
      + "so panes are painted with the renderer's own default instead. Check the spelling, and "
      + "whether the font is installed for this user rather than for another one."),
  Trouble(
    name: "font-proportional", title: "Font not monospaced",
    when: "The config file names a font whose letters have different widths.", severity: .warning,
    detail: "`Helvetica` in the config file's [font] family is installed but is not monospaced, so "
      + "columns will not line up and the grid will look wrong. That is the font rather than Zeno "
      + "- a terminal needs every cell the same width. Name a monospace family, or leave `family` "
      + "out for the renderer's own."),
  Trouble(
    name: "daemons-changed", title: "A machine taken out of the config",
    when: "You remove a machine from the config file while its panes are open.", severity: .warning,
    detail: "The config no longer names build at /Users/me/.zeno/build.sock as Zeno attached it, "
      + "and taking a daemon out while Zeno runs would take the tabs of agents still running on it "
      + "out of the window. So it stays attached, with its panes where they are, until Zeno is "
      + "relaunched; a daemon added to the file is attached as soon as it is saved."),
]

@MainActor private let paneTroubles = [
  Trouble(
    name: "pane-taken-over", title: "A pane shown in another window",
    when: "Another Zeno opens the same machine and takes over drawing one of your panes.",
    severity: .warning,
    detail: "Another bridge took over the pane laptop/p3 - most often another Zeno window showing "
      + "the same machine - so this window has stopped drawing it. Nothing is broken: the daemon "
      + "lets one bridge draw a pane at a time, the agent behind it is untouched, and every other "
      + "pane in this window is unaffected. Work in the window that is showing it now, or bring it "
      + "back here with Reattach or `zeno pane reattach --pane p3`, which takes it from that "
      + "window.", remedy: "Reattach"),
  Trouble(
    name: "pane-connection-lost", title: "A pane lost its connection",
    when: "The network drops while a pane on another machine is on screen.", severity: .error,
    detail: "The pane devenv/p1 lost the connection carrying it and has not got one back within "
      + "5s. It shows what it last painted and takes no keystrokes; the agent behind it is "
      + "untouched, and panes on other machines in this window are unaffected. Check that the "
      + "machine holding it is reachable - the run log says `tunnel.down` when the connection is "
      + "the reason, and Zeno keeps asking for a bridge until one dials. `zeno pane reattach "
      + "--pane p1` asks now, once the machine is back.", remedy: "Reattach"),
  Trouble(
    name: "pane-not-painting", title: "A pane stopped drawing",
    when: "You type into a pane and nothing in it changes for a long time.", severity: .warning,
    detail: "Input reached the pane laptop/p1 over 10s ago and it has painted nothing since. It "
      + "shows whatever it painted last, so it reads as a program that has stopped rather than a "
      + "pane that has - the agent behind it goes on working and every other pane in the window is "
      + "unaffected. Usual causes: the bridge carrying this pane's output has wedged or gone "
      + "without saying so, or its daemon has stopped sending this one pane's output while it goes "
      + "on answering everything else. The run log carries `bridge.painted` for as long as output "
      + "arrives, and `bridge.ended` or `link.bridge.gone` when a bridge ends; output the daemon "
      + "did not send is explained in the daemon's own log on its own machine. `zeno pane reattach "
      + "--pane p1` starts a new bridge and leaves the agent alone. A pane that is fine says this "
      + "too if what is running in it turned echo off - a password prompt - and takes it back the "
      + "moment anything paints.", remedy: "Reattach"),
  Trouble(
    name: "pane-not-reading", title: "An agent stopped reading",
    when: "An agent's program hangs and no longer takes what you type.", severity: .warning,
    detail: "Input reached the pane laptop/p1 over 10s ago and nothing has painted since, because "
      + "its program, claude (pid 48213), has stopped reading its input: it has left 212 bytes "
      + "unread. The pane, its bridge and its daemon are fine, so a reattach would change nothing. "
      + "Interrupting the program frees it, and Restart ends it and resumes its session; this goes "
      + "the moment it reads again. Its daemon's log carries `daemon.pane.unread_input` from when "
      + "it stopped.", remedy: "Restart…"),
  Trouble(
    name: "pane-unconfirmed", title: "A new pane not confirmed",
    when: "You split a pane on a slow machine and it does not answer.", severity: .warning,
    detail: "Zeno asked devenv for a pane beside devenv/p1, to be called p206y9rm8s, and has not "
      + "heard back, so it may still appear. The window shows it as soon as devenv says so. "
      + "Splitting the same pane again before then may make two; `zeno window` lists what the "
      + "machine holds once it answers, and `zeno pane close --pane p206y9rm8s` ends a pane that "
      + "was made after all."),
]

@MainActor private let machineTroubles = [
  Trouble(
    name: "ssh-slow", title: "A slow connection",
    when: "An SSH machine takes more than half a second to answer, three times in a row.",
    severity: .warning,
    detail: "devenv has been slow to answer, over 500 ms 3 times in a row, so what you type in its "
      + "panes shows late. SSH takes 820 ms and its daemon adds 30 ms. A new connection helps when "
      + "this machine has changed networks.", remedy: "Reconnect SSH"),
  Trouble(
    name: "daemon-unreached", title: "A machine cannot be reached",
    when: "You open Zeno while one of its machines is off or out of reach.", severity: .warning,
    detail: "Zeno could not reach the daemon devenv on devenv.example.com: ssh: connect to host "
      + "devenv.example.com port 22: Operation timed out. Its panes are absent from this window, "
      + "and every other daemon's are unaffected. Zeno keeps trying about every 30 seconds and its "
      + "panes arrive on their own once it answers, so relaunching is not necessary. Check that "
      + "the daemon is running and that the machine it is on is reachable."),
  Trouble(
    name: "daemon-restarted", title: "A machine's daemon restarted",
    when: "The program that runs your panes stopped and started again, and one agent did not "
      + "come back.", severity: .warning,
    detail: "laptop restarted, so its 4 panes came back from its saved state with new processes: "
      + "each shell starts again in its directory, under the scrollback it had unless "
      + "`persist_scrollback` is off. The daemon resumed 2 agents in their sessions (otter, lynx). "
      + "1 agent stopped and has to be started again (heron)."),
  Trouble(
    name: "daemon-kept-old", title: "An older daemon stayed",
    when: "You update Zeno and the running daemon declines to hand your panes to the new one.",
    severity: .warning,
    detail: "The daemon laptop is version 0.38.0 and this Zeno carries 0.39.0, and it did not hand "
      + "its panes to the newer one: a pane is being made. Its panes keep running and nothing in "
      + "them is lost; the newer daemon's fixes, and the plugins in your config, reach them only "
      + "once it hands over, which Zeno asks for again at its next launch."),
  Trouble(
    name: "app-gone", title: "Panes started by a deleted app",
    when: "You delete or move the Zeno that started your panes and open another copy.",
    severity: .warning,
    detail: "macOS may refuse files to panes on this machine. Their daemon was started by "
      + "/Users/me/Downloads/Zeno.app, which is no longer there, so programs in them may get "
      + "\"Operation not permitted\" on an external drive or in a protected folder, with no "
      + "prompt. Quit Zeno and open it again: it asks that daemon to hand its panes to this "
      + "Zeno's, which ends nothing."),
  Trouble(
    name: "other-install", title: "Another Zeno holds panes",
    when: "You open a second build of Zeno while the first one's agents are still running.",
    severity: .error,
    detail: "Another Zeno install's daemon on this machine holds panes this window cannot show: "
      + "zeno (0.39.0, 6 pane(s)) at /Users/me/.zeno/zeno.sock. This Zeno is install atlas-dev and "
      + "runs a daemon of its own, so the agents in those panes keep running out of its sight. "
      + "Open the Zeno they belong to to see them; `zeno daemons` lists every daemon here and how "
      + "to end one."),
]

@MainActor private let hotkeyTroubles = [
  Trouble(
    name: "hotkey-taken", title: "Quick terminal shortcut taken",
    when: "The shortcut you chose for the quick terminal already belongs to another app.",
    severity: .warning,
    detail: "Quick Terminal shortcut. macOS reports that ⌥Space is already in use. ⌃` is still "
      + "active."),
  Trouble(
    name: "hotkeys-several", title: "Several global shortcuts refused",
    when: "Two of the shortcuts in the config file's [global_keymap] cannot be used.",
    severity: .warning,
    detail: "[global_keymap] core.new_window. macOS reports that ⌃⌥N is already in use.\n"
      + "[global_keymap] core.omni_bar. ⌥Space is also assigned to another global shortcut."),
]

extension MapStage {
  /// A window whose agent list says what is wrong at its foot.
  fileprivate func window(
    troubledBy problems: [Problem], sidebar: Bool = true, heightPt: CGFloat = 860
  ) -> ZenoWindow {
    var scene = MapScene.busy.sized(1000, heightPt)
    scene.sidebar = sidebar
    let shell = window(scene)
    shell.apply(problems: problems)
    settle(shell.window)
    return shell
  }

  /// A picture of the foot of the agent list, with a few rows above it.
  fileprivate func pictureOfFoot(of shell: ZenoWindow) async throws -> NSBitmapImageRep {
    guard let area = shell.window.contentView?.descendants(ProblemsView.self).first,
      !area.isHidden
    else { throw MapMissing(what: "the problems area") }
    return try await picture(of: area, marginPt: 72)
  }
}

@MainActor private func screens(_ troubles: [Trouble], group: String) -> [MapScreen] {
  troubles.map { trouble in
    MapScreen(
      id: "attention.problem-\(trouble.name)", group: group, title: trouble.title,
      when: trouble.when, sources: problemFiles
    ) { stage in
      try await stage.pictureOfFoot(of: stage.window(troubledBy: [trouble.problem]))
    }
  }
}

extension MapScreen {
  static let problemScreens: [MapScreen] =
    screens(configTroubles, group: "Problems: settings")
    + screens(paneTroubles, group: "Problems: panes")
    + screens(machineTroubles, group: "Problems: machines")
    + screens(hotkeyTroubles, group: "Problems: global shortcuts")

  static let problemAreaScreens: [MapScreen] = [
    MapScreen(
      id: "attention.problems-in-window", group: "The problems area",
      title: "Where a problem shows",
      when: "Something is wrong. It is said at the foot of the agent list.",
      sources: problemFiles, leadsTo: ["attention.problems-dismissed"]
    ) { stage in
      try await stage.picture(of: stage.window(troubledBy: [configTroubles[0].problem]).window)
    },
    MapScreen(
      id: "attention.problems-several", group: "The problems area", title: "Several problems",
      when: "Three things are wrong. The worst is spelled out and the others are counted.",
      sources: problemFiles, leadsTo: ["attention.problems-dismissed"]
    ) { stage in
      let shell = stage.window(
        troubledBy: [configTroubles[0], machineTroubles[0], hotkeyTroubles[0]].map(\.problem))
      return try await stage.pictureOfFoot(of: shell)
    },
    MapScreen(
      id: "attention.problems-dismissed", group: "The problems area", title: "Hidden, but counted",
      when: "You hide the problems. A count stays until each one is fixed. Click it to read them.",
      sources: problemFiles, leadsTo: ["attention.problems-several"]
    ) { stage in
      let shell = stage.window(
        troubledBy: [configTroubles[0], machineTroubles[0], hotkeyTroubles[0]].map(\.problem))
      shell.window.contentView?.descendants(ProblemsView.self).first?.onDismiss?()
      stage.settle(shell.window)
      return try await stage.pictureOfFoot(of: shell)
    },
    MapScreen(
      id: "attention.problems-dismissed-warnings", group: "The problems area",
      title: "Only warnings, hidden",
      when: "You hide a problem that may clear by itself. Its dot is yellow, not red.",
      sources: problemFiles
    ) { stage in
      let shell = stage.window(troubledBy: [machineTroubles[0].problem])
      shell.window.contentView?.descendants(ProblemsView.self).first?.onDismiss?()
      stage.settle(shell.window)
      return try await stage.pictureOfFoot(of: shell)
    },
    MapScreen(
      id: "attention.problems-short-window", group: "The problems area",
      title: "A long problem in a short window",
      when: "A long problem is shown in a small window, where it takes most of the agent list.",
      sources: problemFiles
    ) { stage in
      let shell = stage.window(troubledBy: [paneTroubles[2].problem], heightPt: 440)
      return try await stage.picture(of: shell.window)
    },
    MapScreen(
      id: "attention.problems-sidebar-hidden", group: "The problems area",
      title: "A problem with the agent list hidden",
      when: "Something goes wrong while the agent list is hidden. A warning sign shows at the top "
        + "left, and clicking it says what is wrong.",
      sources: ["Sources/ZenoMac/WindowLook.swift", "Sources/ZenoMac/ZenoWindow.swift"]
    ) { stage in
      let shell = stage.window(troubledBy: [configTroubles[0].problem], sidebar: false)
      return try await stage.crop(
        stage.picture(of: shell.window), to: CGRect(x: 0, y: 0, width: 560, height: 220))
    },
    MapScreen(
      id: "attention.machine-disconnected", group: "The problems area",
      title: "A machine disconnected",
      when: "The connection to a machine drops while Zeno is open. The same sign shows at the top.",
      sources: ["Sources/ZenoMac/WindowLook.swift", "Sources/ZenoMac/ZenoWindow.swift"]
    ) { stage in
      let shell = stage.window(troubledBy: [])
      shell.apply(daemon: MapScene.devenv, health: "disconnected", detail: "")
      stage.settle(shell.window)
      return try await stage.crop(
        stage.picture(of: shell.window), to: CGRect(x: 0, y: 0, width: 560, height: 220))
    },
  ]
}
