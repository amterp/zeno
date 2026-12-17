import Carbon
import Testing

@testable import ZenoMac

@MainActor
@Suite("Global hotkeys", .ownsTheSeam)
struct GlobalHotkeysTests {
  private let quick = GlobalHotkeys.toggleQuickTerminal
  private let split = "core.split_right"
  private let notepad = "notepad.toggle"

  @MainActor
  private final class Recorder {
    var attempts: [UInt32] = []
    var releases: [UInt32] = []
    var refused: [UInt32: OSStatus] = [:]
    var ran: [String] = []
    var quickProblem = ""
    var keymapProblem = ""

    lazy var hotkeys = GlobalHotkeys(
      register: { [unowned self] _, id in
        attempts.append(id)
        if let status = refused[id] { return .failure(.init(status: status)) }
        return .success { [unowned self] in releases.append(id) }
      },
      report: { [unowned self] in
        quickProblem = $0
        keymapProblem = $1
      },
      run: { [unowned self] in ran.append($0) })
  }

  private func binding(_ action: String, _ key: String) -> Core.Binding {
    .init(action: action, key: key, modifiers: ["control", "alt"])
  }

  @Test("adds and removes chords and keeps a separate press state for each")
  func registration() {
    let held = Recorder()
    let hotkeys = held.hotkeys
    let n = binding(notepad, "KeyN")
    let s = binding(split, "KeyS")
    hotkeys.apply(quickTerminal: nil, globalKeymap: [n, s])
    #expect(hotkeys.receive(id: 1, pressed: true))
    #expect(hotkeys.receive(id: 1, pressed: true))
    #expect(hotkeys.receive(id: 2, pressed: true))
    #expect(hotkeys.receive(id: 1, pressed: false))
    #expect(hotkeys.receive(id: 1, pressed: true))
    #expect(held.ran == [notepad, split, notepad])

    hotkeys.apply(quickTerminal: nil, globalKeymap: [s, binding(notepad, "KeyG")])
    #expect(held.attempts == [1, 2, 3])
    #expect(held.releases == [1])
    #expect(!hotkeys.receive(id: 1, pressed: true))
    #expect(hotkeys.receive(id: 3, pressed: true))
    #expect(held.ran.last == notepad)

    hotkeys.unregisterAll()
    #expect(held.releases.sorted() == [1, 2, 3])
    #expect(!hotkeys.receive(id: 2, pressed: false))
  }

  @Test("swapping chords and moving the Quick Terminal chord between tables reuses Carbon IDs")
  func reassignments() {
    let held = Recorder()
    held.hotkeys.apply(
      quickTerminal: binding(quick, "Space"), globalKeymap: [binding(notepad, "KeyN")])
    held.hotkeys.apply(
      quickTerminal: nil, globalKeymap: [binding(quick, "KeyN"), binding(notepad, "Space")])
    #expect(held.attempts == [1, 2])
    #expect(held.releases.isEmpty)
    #expect(held.hotkeys.receive(id: 1, pressed: true))
    #expect(held.hotkeys.receive(id: 2, pressed: true))
    #expect(held.ran == [notepad, quick])
  }

  @Test("reports OS conflicts, retries on save, and retains the dedicated Quick Terminal fallback")
  func refusedRegistration() {
    let held = Recorder()
    held.refused = [3: OSStatus(eventHotKeyExistsErr), 4: OSStatus(paramErr)]
    let initialQuick = binding(quick, "Space")
    let initialNote = binding(notepad, "KeyN")
    let nextQuick = binding(quick, "KeyQ")
    let nextNote = binding(notepad, "KeyM")
    held.hotkeys.apply(quickTerminal: initialQuick, globalKeymap: [initialNote])
    held.hotkeys.apply(quickTerminal: nextQuick, globalKeymap: [nextNote])
    #expect(held.quickProblem.contains("already in use"))
    #expect(held.quickProblem.contains("still active"))
    #expect(held.keymapProblem.contains(notepad))
    #expect(held.keymapProblem.contains("status \(paramErr)"))
    #expect(held.releases == [2])
    #expect(held.hotkeys.receive(id: 1, pressed: true))
    #expect(!held.hotkeys.receive(id: 4, pressed: true))
    #expect(held.ran == [quick])

    held.hotkeys.apply(quickTerminal: nextQuick, globalKeymap: [nextNote])
    #expect(held.quickProblem.isEmpty)
    #expect(held.keymapProblem.isEmpty)
    #expect(held.releases == [2, 1])
    #expect(held.hotkeys.receive(id: 6, pressed: true))
    #expect(held.ran == [quick, notepad])
  }

  @Test("reports a duplicate without replacing the first target or calling Carbon again")
  func duplicate() {
    let held = Recorder()
    held.hotkeys.apply(
      quickTerminal: binding(quick, "Space"), globalKeymap: [binding(notepad, "Space")])
    #expect(held.attempts == [1])
    #expect(held.keymapProblem.contains("also assigned"))
    #expect(held.hotkeys.receive(id: 1, pressed: true))
    #expect(held.ran == [quick])
    held.hotkeys.apply(quickTerminal: nil, globalKeymap: [])
    #expect(held.releases == [1])
    #expect(held.keymapProblem.isEmpty)
  }

  @Test("raises the chosen window before a background plugin action")
  func backgroundDispatch() {
    let focused = Window()
    let other = Window()
    var front = focused
    GlobalHotkeys.dispatch(
      notepad, frontWindow: { front }, isAppActive: false,
      activate: {
        front = other
        focused.events.append("activate")
      }, toggleQuickTerminal: { Issue.record("ran Quick Terminal") })
    #expect(focused.events == ["activate", "raise", notepad])
    #expect(other.events.isEmpty)
  }

  @Test(
    "dispatches foreground built-ins without raising and toggles Quick Terminal without a window")
  func foregroundAndQuickDispatch() {
    let focused = Window()
    GlobalHotkeys.dispatch(
      split, frontWindow: { focused }, isAppActive: true,
      activate: { Issue.record("activated again") },
      toggleQuickTerminal: { Issue.record("ran Quick Terminal") })
    #expect(focused.events == ["split_right"])

    var toggles = 0
    for active in [true, false] {
      GlobalHotkeys.dispatch(
        quick,
        frontWindow: {
          Issue.record("looked for a window")
          return nil
        },
        isAppActive: active, activate: { Issue.record("activated for Quick Terminal") },
        toggleQuickTerminal: { toggles += 1 })
    }
    #expect(toggles == 2)
  }

  private final class Window: GlobalHotkeyWindow {
    var events: [String] = []
    func raise() { events.append("raise") }
    func runCoreHotkeyAction(_ name: String) { events.append(name) }
    func runPluginAction(_ id: String, daemonID: String) {
      #expect(daemonID.isEmpty)
      events.append(id)
    }
  }
}
