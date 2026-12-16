import Carbon

struct QuickTerminalChord: Equatable {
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
final class QuickTerminalHotkey {
  struct RegistrationFailure: Error {
    let status: OSStatus
  }

  typealias Release = @MainActor () -> Void
  typealias Register =
    @MainActor (QuickTerminalChord, UInt32) -> Result<Release, RegistrationFailure>

  private struct Registration {
    let chord: QuickTerminalChord
    let id: UInt32
    let release: Release
  }

  private let register: Register
  private let report: @MainActor (String) -> Void
  private let toggle: @MainActor () -> Void
  private var active: Registration?
  private var nextID: UInt32 = 0
  private var pressed = false

  init(
    register: @escaping Register, report: @escaping @MainActor (String) -> Void,
    toggle: @escaping @MainActor () -> Void
  ) {
    self.register = register
    self.report = report
    self.toggle = toggle
  }

  func apply(_ binding: Core.Binding?) {
    guard let binding else {
      stop()
      report("")
      return
    }
    guard let chord = QuickTerminalChord(binding: binding) else {
      refuse("macOS has no virtual key for \(Shortcuts.spell(binding)).")
      return
    }
    if chord == active?.chord {
      report("")
      return
    }

    nextID &+= 1
    switch register(chord, nextID) {
    case .success(let release):
      stop()
      active = Registration(chord: chord, id: nextID, release: release)
      report("")
    case .failure(let failure):
      let reason =
        failure.status == eventHotKeyExistsErr
        ? "macOS reports that \(chord.label) is already in use."
        : "macOS refused \(chord.label) (status \(failure.status))."
      Core.warn(
        "quick_terminal.hotkey.refused",
        ["chord": chord.label, "status": String(failure.status)])
      refuse(reason)
    }
  }

  private func refuse(_ reason: String) {
    let previous = active.map { " \($0.chord.label) is still active." } ?? ""
    report("Quick Terminal shortcut. " + reason + previous)
  }

  func stop() {
    active?.release()
    active = nil
    pressed = false
  }

  func receive(id: UInt32, pressed: Bool) -> Bool {
    guard active?.id == id else { return false }
    let newlyPressed = pressed && !self.pressed
    self.pressed = pressed
    if newlyPressed { toggle() }
    return true
  }
}

@MainActor
final class CarbonHotkeyRegistry {
  private static let signature: OSType = 0x4d73_5154
  private var handler: EventHandlerRef?
  var receive: ((UInt32, Bool) -> Bool)?

  func register(
    _ chord: QuickTerminalChord, id: UInt32
  ) -> Result<QuickTerminalHotkey.Release, QuickTerminalHotkey.RegistrationFailure> {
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
