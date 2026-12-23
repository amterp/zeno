#if DEBUG
  import AppKit
  import SwiftUI

  /// Flips a mock's variants in a running Zeno: a small floating panel listing them, with a counter
  /// when the mock has one, chords that work wherever the keyboard is, and for a script, SIGUSR1 to
  /// show the next one and SIGUSR2 to record how the one shown moves.
  @MainActor
  public final class MockControls {
    private static var running: MockControls?

    private let mock: any MockChoices
    private let state: MockPanelState
    private var panel: NSPanel?
    private var keys: Any?
    private var signals: [any DispatchSourceSignal] = []

    /// Opens the controls for the mock `ZENO_MOCK` names, or does nothing without it.
    public static func startIfAsked() {
      guard let name = ProcessInfo.processInfo.environment["ZENO_MOCK"], !name.isEmpty else {
        return
      }
      guard let mock = Mocks.all.first(where: { $0.name == name }) else {
        let known = Mocks.all.map(\.name).joined(separator: ", ")
        Core.warn(
          "mock.unknown",
          [
            "name": name, "known": known,
            "impact": "the window draws every piece as it ships, and there is nothing to flip",
            "fix": "set ZENO_MOCK to a known name, or add the mock to Mocks.all",
          ])
        return
      }
      running = MockControls(mock)
    }

    private init(_ mock: any MockChoices) {
      self.mock = mock
      if let asked = ProcessInfo.processInfo.environment["ZENO_MOCK_COUNT"].flatMap(Int.init) {
        mock.setCount(asked)
      }
      state = MockPanelState(mock)
      state.onChoose = { [weak self] in self?.choose($0) }
      state.onCount = { [weak self] in self?.setCount($0) }
      listen(for: SIGUSR1) { [weak self] in self?.step(1) }
      listen(for: SIGUSR2) { [weak self] in Task { await self?.record() } }
      writeShown()
      guard !Headless.isOn else { return }
      watchKeys()
      showPanel()
    }

    private func choose(_ index: Int) {
      mock.choose(index)
      state.chosen = mock.chosen
      writeShown()
      Core.info(
        "mock.shown", ["mock": mock.name, "variant": mock.choices[mock.chosen].title])
    }

    private func setCount(_ wanted: Int) {
      mock.setCount(wanted)
      state.count = mock.count
      Core.info("mock.counted", ["mock": mock.name, "count": String(mock.count)])
    }

    private func step(_ by: Int) {
      let count = mock.choices.count
      choose((mock.chosen + by + count) % count)
    }

    /// Tells `tools/mock` which looks there are and which is drawn, in `mock.json` in the home.
    private func writeShown() {
      struct Shown: Encodable {
        let looks: [String]
        let chosen: Int
      }
      let shown = Shown(looks: mock.choices.map(\.title), chosen: mock.chosen)
      guard let home = zenoHome(environment: ProcessInfo.processInfo.environment) else { return }
      do {
        try JSONEncoder().encode(shown).write(
          to: home.appendingPathComponent("mock.json"), options: .atomic)
      } catch {
        Core.warn(
          "mock.unwritten",
          [
            "error": String(describing: error),
            "impact": "tools/mock --pictures cannot tell which look is drawn, and gives up",
            "check": "that the home is a directory this Zeno can write to",
          ])
      }
    }

    /// Records what `mock-record.json` in the home asks for. A headless window only, since the
    /// recording holds the window's animations still.
    private func record() async {
      guard Headless.isOn, let home = zenoHome(environment: ProcessInfo.processInfo.environment)
      else { return }
      do {
        let asked = try JSONDecoder().decode(
          MotionRecorder.Request.self,
          from: Data(contentsOf: home.appendingPathComponent("mock-record.json")))
        guard let place = mock.place() else {
          throw WindowScreenshotRefusal(reason: "no window draws the mocked piece")
        }
        try await MotionRecorder(window: place.window, areaPt: place.areaPt).record(asked)
      } catch {
        Core.warn(
          "mock.unrecorded",
          [
            "error": String(describing: error),
            "impact": "tools/mock --record waits for a recording that will not come, and gives up",
            "check": "that the sample draws the piece, and that its directory can be written to",
          ])
      }
    }

    private func listen(for number: Int32, _ act: @escaping @MainActor () -> Void) {
      signal(number, SIG_IGN)
      let source = DispatchSource.makeSignalSource(signal: number, queue: .main)
      source.setEventHandler { MainActor.assumeIsolated(act) }
      source.resume()
      signals.append(source)
    }

    /// A local monitor sees a key before the window does, so no pane is typed into and no chord
    /// of the person's own is run.
    private func watchKeys() {
      keys = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
        let taken = MainActor.assumeIsolated { self?.take(event) ?? false }
        return taken ? nil : event
      }
    }

    private func take(_ event: NSEvent) -> Bool {
      let held = event.modifierFlags.intersection([.control, .option, .command, .shift])
      guard held == [.control, .option] else { return false }
      switch event.specialKey {
      case .leftArrow?: step(-1)
      case .rightArrow?: step(1)
      case .upArrow? where mock.countName != nil: setCount(mock.count + 1)
      case .downArrow? where mock.countName != nil: setCount(mock.count - 1)
      default:
        guard let typed = event.charactersIgnoringModifiers, let digit = Int(typed),
          mock.choices.indices.contains(digit - 1)
        else { return false }
        choose(digit - 1)
      }
      return true
    }

    private func showPanel() {
      let hosting = NSHostingView(rootView: MockPanelView(state: state))
      let panel = NSPanel(
        contentRect: NSRect(origin: .zero, size: hosting.fittingSize),
        styleMask: [.titled, .nonactivatingPanel, .utilityWindow], backing: .buffered,
        defer: false)
      panel.title = "Mock: \(mock.name)"
      panel.contentView = hosting
      panel.isFloatingPanel = true
      panel.becomesKeyOnlyIfNeeded = true
      panel.hidesOnDeactivate = false
      panel.isReleasedWhenClosed = false
      if let screen = NSScreen.main?.visibleFrame {
        panel.setFrameOrigin(
          NSPoint(x: screen.maxX - panel.frame.width - 24, y: screen.minY + 24))
      }
      panel.orderFrontRegardless()
      self.panel = panel
    }
  }

  @MainActor
  @Observable
  private final class MockPanelState {
    let name: String
    let choices: [(title: String, about: String)]
    let countName: String?
    let counts: ClosedRange<Int>
    var chosen = 0
    var count: Int
    @ObservationIgnored var onChoose: (Int) -> Void = { _ in }
    @ObservationIgnored var onCount: (Int) -> Void = { _ in }

    init(_ mock: any MockChoices) {
      name = mock.name
      choices = mock.choices
      countName = mock.countName
      counts = mock.counts
      count = mock.count
    }
  }

  private struct MockPanelView: View {
    let state: MockPanelState

    var body: some View {
      VStack(alignment: .leading, spacing: 4) {
        ForEach(Array(state.choices.enumerated()), id: \.offset) { index, choice in
          Button {
            state.onChoose(index)
          } label: {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
              Text("\(index + 1)").monospacedDigit().foregroundStyle(.secondary)
              VStack(alignment: .leading, spacing: 1) {
                Text(choice.title).fontWeight(.medium)
                Text(choice.about).font(.caption).foregroundStyle(.secondary)
                  .fixedSize(horizontal: false, vertical: true)
              }
              Spacer(minLength: 0)
            }
            .padding(.horizontal, 8).padding(.vertical, 5)
            .background(
              state.chosen == index ? Color.accentColor.opacity(0.22) : .clear,
              in: RoundedRectangle(cornerRadius: 6)
            )
            .contentShape(Rectangle())
          }
          .buttonStyle(.plain)
        }
        if let countName = state.countName {
          Stepper(
            value: Binding(get: { state.count }, set: { state.onCount($0) }), in: state.counts
          ) {
            Text("\(countName): \(state.count)").fontWeight(.medium).monospacedDigit()
          }
          .padding(.horizontal, 8).padding(.top, 6)
          Text("⌃⌥↑ and ⌃⌥↓ change it").font(.caption).foregroundStyle(.secondary)
            .padding(.horizontal, 8)
        }
        Text("⌃⌥← and ⌃⌥→ flip, ⌃⌥1 to ⌃⌥\(state.choices.count) pick")
          .font(.caption).foregroundStyle(.secondary).padding(.horizontal, 8).padding(.top, 4)
      }
      .padding(10)
      .frame(width: 320)
    }
  }
#endif
