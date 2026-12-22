import AppKit
import Carbon

struct GlobalHotkeyChord: Hashable {
  let keyCode: UInt32
  let modifiers: UInt32
  let label: String

  @MainActor init?(binding: Core.Binding) {
    guard
      let key = (UInt16(0)...0x7f).first(where: {
        KeyNames.name(forMacOSKeycode: $0) == binding.key
      })
    else { return nil }
    let flags = menuModifiers(binding.modifiers)
    guard !flags.intersection([.command, .control, .option]).isEmpty else { return nil }
    keyCode = UInt32(key)
    var modifiers: UInt32 = 0
    if flags.contains(.command) { modifiers |= UInt32(cmdKey) }
    if flags.contains(.control) { modifiers |= UInt32(controlKey) }
    if flags.contains(.option) { modifiers |= UInt32(optionKey) }
    if flags.contains(.shift) { modifiers |= UInt32(shiftKey) }
    self.modifiers = modifiers
    label = Shortcuts.spell(binding)
  }
}

@MainActor
public final class GlobalHotkeys {
  static let toggleQuickTerminal = "core.toggle_quick_terminal"
  private static let carbon = CarbonHotkeyRegistry()
  static let shared: GlobalHotkeys = {
    let hotkeys = GlobalHotkeys(register: carbon.register, report: Core.reportGlobalHotkeyProblems)
    {
      action in
      Core.actionUsed(action, .chord)
      dispatch(
        action, frontWindow: { KeyWindowActions.window }, isAppActive: NSApp.isActive,
        activate: { NSApp.activate(ignoringOtherApps: true) },
        toggleQuickTerminal: { Core.setQuickTerminal() })
    }
    carbon.receive = { [weak hotkeys] id, pressed in
      hotkeys?.receive(id: id, pressed: pressed) ?? false
    }
    return hotkeys
  }()

  struct RegistrationFailure: Error {
    let status: OSStatus
  }

  typealias Release = @MainActor () -> Void
  typealias Register =
    @MainActor (GlobalHotkeyChord, UInt32) -> Result<Release, RegistrationFailure>

  private struct Registration {
    let id: UInt32
    let release: Release
    var action: String
    var isQuickTerminalSetting: Bool
    var pressed = false
  }

  private let register: Register
  private let report: @MainActor (String, String) -> Void
  private let run: @MainActor (String) -> Void
  private var active: [GlobalHotkeyChord: Registration] = [:]
  private var nextID: UInt32 = 0

  init(
    register: @escaping Register, report: @escaping @MainActor (String, String) -> Void,
    run: @escaping @MainActor (String) -> Void
  ) {
    self.register = register
    self.report = report
    self.run = run
  }

  func apply(quickTerminal: Core.Binding?, globalKeymap: [Core.Binding]) {
    let previousQuick = active.first { $0.value.isQuickTerminalSetting }?.key
    var wanted = Set<GlobalHotkeyChord>()
    var quickProblem = ""
    if let quickTerminal,
      let reason = apply(quickTerminal, isQuickTerminalSetting: true, wanted: &wanted)
    {
      quickProblem = "Quick Terminal shortcut. " + reason
    }
    let globalProblems = globalKeymap.compactMap { binding -> String? in
      guard let reason = apply(binding, isQuickTerminalSetting: false, wanted: &wanted) else {
        return nil
      }
      return "[global_keymap] \(binding.action). \(reason)"
    }
    // An unrelated OS registration failure must not take away the working Quick Terminal chord.
    // Once the file gives that chord to another action, it belongs to that action.
    if !quickProblem.isEmpty, let previousQuick, wanted.insert(previousQuick).inserted {
      quickProblem += " \(previousQuick.label) is still active."
    }
    for chord in active.keys where !wanted.contains(chord) {
      active.removeValue(forKey: chord)?.release()
    }
    report(quickProblem, globalProblems.joined(separator: "\n"))
  }

  private func apply(
    _ binding: Core.Binding, isQuickTerminalSetting: Bool, wanted: inout Set<GlobalHotkeyChord>
  ) -> String? {
    guard let chord = GlobalHotkeyChord(binding: binding) else {
      return "macOS cannot register \(Shortcuts.spell(binding)) as a global shortcut."
    }
    guard wanted.insert(chord).inserted else {
      return "\(chord.label) is also assigned to another global shortcut."
    }
    if var existing = active[chord] {
      existing.action = binding.action
      existing.isQuickTerminalSetting = isQuickTerminalSetting
      active[chord] = existing
      return nil
    }

    nextID &+= 1
    switch register(chord, nextID) {
    case .success(let release):
      active[chord] = Registration(
        id: nextID, release: release, action: binding.action,
        isQuickTerminalSetting: isQuickTerminalSetting)
      return nil
    case .failure(let failure):
      Core.warn(
        "global_hotkey.refused",
        ["action": binding.action, "chord": chord.label, "status": String(failure.status)])
      return failure.status == eventHotKeyExistsErr
        ? "macOS reports that \(chord.label) is already in use."
        : "macOS refused \(chord.label) (status \(failure.status))."
    }
  }

  public static func stop() {
    shared.unregisterAll()
    carbon.stop()
  }

  func unregisterAll() {
    for registration in active.values { registration.release() }
    active.removeAll()
  }

  func receive(id: UInt32, pressed: Bool) -> Bool {
    guard let (chord, registration) = active.first(where: { $0.value.id == id }) else {
      return false
    }
    active[chord]?.pressed = pressed
    if pressed && !registration.pressed { run(registration.action) }
    return true
  }

  static func dispatch(
    _ action: String, frontWindow: () -> (any GlobalHotkeyWindow)?, isAppActive: Bool,
    activate: () -> Void, toggleQuickTerminal: () -> Void
  ) {
    if action == Self.toggleQuickTerminal {
      toggleQuickTerminal()
      return
    }
    guard let window = frontWindow() else { return }
    if !isAppActive {
      activate()
      window.raise()
    }
    if action.hasPrefix("core.") {
      window.runCoreHotkeyAction(String(action.dropFirst("core.".count)))
    } else {
      window.runPluginAction(action, daemonID: "")
    }
  }
}

@MainActor
protocol GlobalHotkeyWindow: AnyObject {
  func raise()
  func runCoreHotkeyAction(_ name: String)
  func runPluginAction(_ id: String, daemonID: String)
}

extension ZenoWindow: GlobalHotkeyWindow {
  func runCoreHotkeyAction(_ name: String) {
    guard let action = MenuActions.byName[name] else { return }
    let item = NSMenuItem(title: action.title, action: action.selector, keyEquivalent: "")
    item.tag = action.tag
    speaking {
      guard validateMenuItem(item) else { return }
      NSApp.sendAction(action.selector, to: self, from: item)
    }
  }
}

@MainActor
private final class CarbonHotkeyRegistry {
  private static let signature: OSType = 0x4d73_5154
  private var handler: EventHandlerRef?
  var receive: ((UInt32, Bool) -> Bool)?

  func register(
    _ chord: GlobalHotkeyChord, id: UInt32
  ) -> Result<GlobalHotkeys.Release, GlobalHotkeys.RegistrationFailure> {
    guard !Headless.isOn else {
      Headless.swallowed("global_hotkey", ["chord": chord.label])
      return .success {}
    }
    let target = GetApplicationEventTarget()
    if handler == nil {
      let events = [
        EventTypeSpec(
          eventClass: OSType(kEventClassKeyboard), eventKind: UInt32(kEventHotKeyPressed)),
        EventTypeSpec(
          eventClass: OSType(kEventClassKeyboard), eventKind: UInt32(kEventHotKeyReleased)),
      ]
      let status = InstallEventHandler(
        target, Self.handle, events.count, events, Unmanaged.passUnretained(self).toOpaque(),
        &handler)
      guard status == noErr else { return .failure(.init(status: status)) }
    }

    var registered: EventHotKeyRef?
    let status = RegisterEventHotKey(
      chord.keyCode, chord.modifiers, EventHotKeyID(signature: Self.signature, id: id),
      target, UInt32(kEventHotKeyExclusive), &registered)
    guard status == noErr, let registered else { return .failure(.init(status: status)) }
    return .success { UnregisterEventHotKey(registered) }
  }

  func stop() {
    if let handler { RemoveEventHandler(handler) }
    handler = nil
  }

  private nonisolated static let handle: EventHandlerUPP = { _, event, context in
    guard let event, let context else { return OSStatus(eventNotHandledErr) }
    var id = EventHotKeyID()
    let status = GetEventParameter(
      event, EventParamName(kEventParamDirectObject), EventParamType(typeEventHotKeyID), nil,
      MemoryLayout<EventHotKeyID>.size, nil, &id)
    guard status == noErr else { return status }
    let signature = id.signature
    let value = id.id
    let pressed = GetEventKind(event) == UInt32(kEventHotKeyPressed)
    let registry = Unmanaged<CarbonHotkeyRegistry>.fromOpaque(context).takeUnretainedValue()
    return MainActor.assumeIsolated {
      if signature == CarbonHotkeyRegistry.signature, registry.receive?(value, pressed) == true {
        return noErr
      }
      return OSStatus(eventNotHandledErr)
    }
  }
}
