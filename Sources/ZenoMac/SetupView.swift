import AppKit
import SwiftUI

struct SetupView: View {
  @Bindable var model: SetupModel
  let dismiss: () -> Void

  var body: some View {
    VStack(spacing: 16) {
      HStack(spacing: 4) {
        ForEach(SetupStep.allCases) { step in
          Button {
            model.go(to: step)
          } label: {
            Text(step.title)
              .font(.callout.weight(step == model.step ? .semibold : .regular))
              .padding(.horizontal, 8)
              .padding(.vertical, 6)
              .frame(maxWidth: .infinity)
              .background {
                if step == model.step {
                  RoundedRectangle(cornerRadius: 7).fill(Color.accentColor.opacity(0.14))
                }
              }
          }
          .buttonStyle(.plain)
          .accessibilityAddTraits(step == model.step ? .isSelected : [])
        }
      }
      Divider()
      content
        .frame(maxWidth: .infinity, alignment: .leading)
      Spacer(minLength: 0)
      footer
    }
    .padding(22)
    .frame(maxHeight: .infinity, alignment: .top)
    .task(id: model.step) { await model.loadStep() }
    .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification))
    {
      _ in
      if model.step == .permissions {
        Task { await model.refreshPermissions() }
      }
    }
  }

  @ViewBuilder var content: some View {
    switch model.step {
    case .welcome: welcome
    case .permissions: permissions
    case .appearance: appearance
    case .agents: agents
    case .importSettings: importSettings
    case .shortcuts: shortcuts
    }
  }

  private var footer: some View {
    HStack(spacing: 8) {
      Button("Skip Setup", action: dismiss)
        .keyboardShortcut(.cancelAction)
      Spacer(minLength: 4)
      if let feedback = model.feedback {
        Text(feedback.title)
          .font(.caption)
          .lineLimit(1)
          .help(feedback.title)
        if let details = feedback.details, !details.isEmpty {
          Button("Details") { model.showingDetails = true }
            .popover(isPresented: $model.showingDetails, arrowEdge: .top) {
              SetupDetails(title: feedback.title, details: details)
            }
        }
      }
      if let previous = SetupStep(rawValue: model.step.rawValue - 1) {
        Button("Back") { model.go(to: previous) }
      }
      Button(primaryTitle) {
        if let next = SetupStep(rawValue: model.step.rawValue + 1) {
          model.go(to: next)
        } else {
          dismiss()
        }
      }
      .keyboardShortcut(.defaultAction)
    }
  }

  private var primaryTitle: String {
    switch model.step {
    case .welcome: "Get Started"
    case .shortcuts: "Done"
    default: "Continue"
    }
  }

  private var welcome: some View {
    VStack(spacing: 14) {
      Image(nsImage: NSApplication.shared.applicationIconImage)
        .resizable()
        .scaledToFit()
        .frame(width: 62, height: 62)
        .accessibilityHidden(true)
      VStack(spacing: 5) {
        Text("Welcome to Zeno").font(.system(size: 28, weight: .semibold))
        Text("Run commands and AI coding agents side by side on your Mac or a remote computer.")
          .font(.subheadline)
          .foregroundStyle(.secondary)
      }
      HStack(alignment: .top, spacing: 10) {
        feature("Track your agents", "See which agents are working, finished, or waiting for you.")
        feature("Keep work running", "Your agents and commands keep running when you quit Zeno.")
        feature("Setup is optional", "Choose Skip Setup to start using Zeno now.")
      }
      Text("Set permissions, choose a theme, connect agents, import settings, and find shortcuts.")
        .font(.callout)
        .foregroundStyle(.secondary)
      Text("To return, choose Help ▸ Set Up Zeno.")
        .font(.caption)
        .foregroundStyle(.secondary)
    }
    .multilineTextAlignment(.center)
    .padding(.top, 12)
    .frame(maxWidth: .infinity)
  }

  private func feature(_ title: String, _ detail: String) -> some View {
    VStack(alignment: .leading, spacing: 4) {
      Text(title).font(.callout.weight(.semibold))
      Text(detail).font(.caption).foregroundStyle(.secondary).fixedSize(
        horizontal: false, vertical: true)
    }
    .multilineTextAlignment(.leading)
    .frame(maxWidth: .infinity, minHeight: 56, alignment: .topLeading)
    .padding(10)
    .background(.quaternary.opacity(0.45), in: RoundedRectangle(cornerRadius: 9))
  }

  private var permissions: some View {
    VStack(alignment: .leading, spacing: 9) {
      heading(
        "Optional permissions",
        "Zeno’s daemon runs your commands and agents. Zeno sends notifications.")
      if let appURL = model.appURL {
        HStack(spacing: 12) {
          BundleDrag(url: appURL)
            .frame(width: 108, height: 56)
            .accessibilityLabel("Drag \(appURL.lastPathComponent) to System Settings")
          Text(
            "Open Settings, drag this app into the list, and turn it on. macOS may ask you to reopen Zeno to apply a change."
          )
          .font(.callout)
          .foregroundStyle(.secondary)
          .fixedSize(horizontal: false, vertical: true)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 8)
        .background(.quaternary.opacity(0.45), in: RoundedRectangle(cornerRadius: 8))
      }
      ForEach(SetupPermission.allCases) { permission in
        HStack(spacing: 10) {
          VStack(alignment: .leading, spacing: 3) {
            HStack(spacing: 7) {
              Text(permission.rawValue).font(.callout.weight(.semibold))
              let status = model.permissions[permission] ?? .check
              badge(status.rawValue, positive: status == .on)
            }
            Text(permission.explanation).font(.caption).foregroundStyle(.secondary)
          }
          Spacer()
          if permission != .notifications || model.permissions[permission] != .on {
            Button(
              permission == .notifications && model.mayAskForNotifications
                ? "Allow…" : "Open Settings"
            ) {
              model.change(permission)
            }
            .controlSize(.small)
            .accessibilityLabel("Change \(permission.rawValue)")
          }
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 5)
        .background(.quaternary.opacity(0.36), in: RoundedRectangle(cornerRadius: 7))
      }
      Button("Refresh permissions") {
        Task { await model.refreshPermissions() }
      }
      .controlSize(.small)
    }
  }

  private var appearance: some View {
    VStack(alignment: .leading, spacing: 10) {
      heading(
        "Choose a theme",
        "Click a theme to preview it. Change it later in \(model.configDisplayPath).")
      if let themes = model.themes {
        let columns = Array(repeating: GridItem(.flexible(), spacing: 10), count: 3)
        LazyVGrid(columns: columns, spacing: 10) {
          ForEach(themes.previews) { theme in
            ThemeTile(theme: theme, selected: model.selectedTheme == theme.id) {
              model.chooseTheme(theme)
            }
          }
        }
      } else if model.feedback == nil {
        ProgressView("Loading themes…")
          .controlSize(.small)
      } else {
        Button("Try Again") { Task { await model.loadStep() } }
      }
    }
  }

  private var agents: some View {
    VStack(alignment: .leading, spacing: 9) {
      HStack(alignment: .top) {
        heading(
          "Connect coding agents",
          "An adapter lets Zeno show an agent’s status and reopen its sessions.")
        Spacer(minLength: 0)
        let candidates = model.agents?.filter(\.canInstall) ?? []
        if !candidates.isEmpty {
          Button("Install All Adapters") { model.install(candidates) }
            .disabled(!model.installing.isEmpty || model.agentsLoading)
        }
      }
      if let agents = model.agents {
        if agents.isEmpty {
          Text("No adapters are available on this Mac.").foregroundStyle(.secondary)
        }
        ForEach(Array(agents.dropFirst(model.agentPage * 4).prefix(4))) { agent in
          agentRow(agent)
        }
        HStack {
          Button("Check Again") { Task { await model.refreshAgents() } }
            .disabled(model.agentsLoading || !model.installing.isEmpty)
          Spacer()
          if agents.count > 4 {
            Button("Previous") { model.agentPage -= 1 }.disabled(model.agentPage == 0)
            Text("\(model.agentPage + 1) of \((agents.count + 3) / 4)")
              .monospacedDigit().foregroundStyle(.secondary)
            Button("Next") { model.agentPage += 1 }
              .disabled((model.agentPage + 1) * 4 >= agents.count)
          }
        }
        .controlSize(.small)
      } else if model.agentsLoading || model.feedback == nil {
        ProgressView("Checking coding agents…").controlSize(.small)
      } else {
        Button("Try Again") { Task { await model.refreshAgents() } }
      }
    }
  }

  private func agentRow(_ agent: SetupAgent) -> some View {
    HStack {
      VStack(alignment: .leading, spacing: 3) {
        HStack(spacing: 7) {
          Text(agent.name).font(.callout.weight(.semibold)).lineLimit(1)
          if agent.found { badge("Found", positive: true) }
          badge(agent.status.label, positive: agent.status == .installed)
        }
        Text("zeno harness install \(agent.id)")
          .font(.system(.caption, design: .monospaced)).foregroundStyle(.secondary)
          .lineLimit(1).textSelection(.enabled)
      }
      Spacer()
      if model.installing.contains(agent.id) {
        ProgressView().controlSize(.small).accessibilityLabel("Installing \(agent.name) adapter")
      } else if agent.canInstall {
        Button(agent.status == .outdated ? "Update Adapter" : "Install Adapter") {
          model.install([agent])
        }
        .disabled(!model.installing.isEmpty || model.agentsLoading)
        .accessibilityLabel("Install \(agent.name) adapter")
      } else if agent.status == .manual, let instructions = agent.manualInstructions {
        Button("Instructions") {
          model.feedback = .init(title: "\(agent.name) adapter setup", details: instructions)
          model.showingDetails = true
        }
      }
    }
    .controlSize(.small)
    .padding(9)
    .background(.quaternary.opacity(0.36), in: RoundedRectangle(cornerRadius: 7))
  }

  private var importSettings: some View {
    VStack(alignment: .leading, spacing: 10) {
      heading(
        "Import terminal settings",
        model.importingMode
          ? "Choose a tool, copy the prompt, then paste it into your coding agent."
          : "If you don’t use another terminal, click Continue.")
      Picker("Import method", selection: $model.importingMode) {
        Text("From Ghostty").tag(false)
        Text("Ask an Agent").tag(true)
      }
      .labelsHidden()
      .pickerStyle(.segmented)
      .fixedSize(horizontal: true, vertical: false)
      if model.importingMode {
        migrationPrompt
      } else {
        ghosttyImport
      }
    }
    .onChange(of: model.importingMode) { _, _ in model.feedback = nil }
  }

  private var migrationPrompt: some View {
    VStack(alignment: .leading, spacing: 10) {
      Picker("Terminal", selection: $model.promptTool) {
        ForEach(MigrationTool.allCases) { tool in Text(tool.rawValue).tag(tool) }
      }
      .labelsHidden()
      .pickerStyle(.segmented)
      .fixedSize(horizontal: true, vertical: false)
      .onChange(of: model.promptTool) { _, _ in
        model.copied = false
        model.copyFailed = false
      }
      Text(model.promptTool.prompt)
        .font(.system(.callout, design: .monospaced))
        .textSelection(.enabled)
        .frame(maxWidth: .infinity, alignment: .leading)
        .fixedSize(horizontal: false, vertical: true)
        .padding(12)
        .background(.quaternary.opacity(0.45), in: RoundedRectangle(cornerRadius: 8))
      HStack {
        Button(model.copied ? "Copied" : "Copy Prompt") { model.copyPrompt() }
        if model.copyFailed {
          Text("Couldn’t copy. Select the prompt above and copy it.").foregroundStyle(.secondary)
        }
      }
    }
  }

  @ViewBuilder private var ghosttyImport: some View {
    if let ghostty = model.ghostty {
      if ghostty.sources.isEmpty {
        Text("No Ghostty config found.").foregroundStyle(.secondary)
      } else {
        let rows = ghostty.settings.rows
        VStack(alignment: .leading, spacing: 7) {
          HStack {
            VStack(alignment: .leading, spacing: 3) {
              Text(ghostty.sourceLabel).font(.callout.weight(.semibold)).lineLimit(1)
                .truncationMode(.middle).help(ghostty.sources.joined(separator: "\n"))
              Text(
                model.imported
                  ? "Copied \(rows.count) settings to Zeno."
                  : (rows.isEmpty
                    ? "No compatible settings found." : "Copy \(rows.count) settings to Zeno.")
              )
              .font(.caption).foregroundStyle(.secondary)
            }
            Spacer()
            if !rows.isEmpty {
              Button(model.imported ? "Imported" : "Import Settings") { model.importGhostty() }
                .disabled(model.imported || model.writingSettings)
            }
          }
          ForEach(rows) { row in
            HStack {
              Text(row.title).foregroundStyle(.secondary)
              Spacer()
              Text(row.detail).lineLimit(1).truncationMode(.middle).help(row.detail)
            }
            .font(.callout)
          }
          if !ghostty.skipped.isEmpty {
            Text("Skipped \(ghostty.skipped.joined(separator: ", ")).")
              .font(.caption).foregroundStyle(.secondary)
          }
          Text("This leaves Ghostty unchanged. For keyboard shortcuts, choose Ask an Agent.")
            .font(.caption).foregroundStyle(.secondary)
        }
        .padding(12)
        .background(.quaternary.opacity(0.45), in: RoundedRectangle(cornerRadius: 8))
      }
    } else if model.feedback == nil {
      ProgressView("Looking for Ghostty settings…").controlSize(.small)
    } else {
      Button("Try Again") { Task { await model.loadStep() } }
    }
  }

  private var shortcuts: some View {
    VStack(alignment: .leading, spacing: 9) {
      heading(
        "Keyboard shortcuts", "A pane is one terminal in a tab. The sidebar shows its shortcut.")
      VStack(spacing: 0) {
        ForEach(SetupShortcut.starter(model.bindings)) { row in
          HStack(alignment: .top, spacing: 12) {
            Text(row.title).frame(maxWidth: .infinity, alignment: .leading)
            Text(row.detail).font(.system(.caption, design: .monospaced))
              .multilineTextAlignment(.trailing)
              .frame(maxWidth: 225, alignment: .trailing)
              .fixedSize(horizontal: false, vertical: true)
          }
          .font(.callout)
          .padding(.horizontal, 9)
          .padding(.vertical, 6)
          Divider()
        }
      }
      .background(.quaternary.opacity(0.34), in: RoundedRectangle(cornerRadius: 8))
    }
  }

  private func heading(_ title: String, _ detail: String) -> some View {
    VStack(alignment: .leading, spacing: 4) {
      Text(title).font(.system(size: 21, weight: .semibold))
      Text(detail).font(.callout).foregroundStyle(.secondary)
        .fixedSize(horizontal: false, vertical: true)
    }
  }

  private func badge(_ title: String, positive: Bool) -> some View {
    Text(title)
      .font(.caption2.weight(.medium))
      .foregroundStyle(positive ? Color(nsColor: .systemGreen) : .secondary)
      .padding(.horizontal, 6)
      .padding(.vertical, 2)
      .background(.quaternary.opacity(0.55), in: Capsule())
      .lineLimit(1)
  }
}

extension GhosttyImport {
  fileprivate var sourceLabel: String {
    if sources.count > 1 { return "From \(sources.count) Ghostty config files" }
    let path = (sources.first ?? "").replacingOccurrences(
      of: NSHomeDirectory() + "/", with: "~/", options: .anchored)
    return "From \(path)"
  }
}

private struct SetupDetails: View {
  let title: String
  let details: String

  var body: some View {
    VStack(alignment: .leading, spacing: 10) {
      Text(title).font(.headline)
      Text(String(details.prefix(480))).font(.caption).textSelection(.enabled).lineLimit(8)
      Button("Copy Details") {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(details, forType: .string)
      }
    }
    .padding(16)
    .frame(width: 410, alignment: .leading)
  }
}

private struct ThemeTile: View {
  let theme: SetupTheme
  let selected: Bool
  let choose: () -> Void

  var body: some View {
    Button(action: choose) {
      VStack(alignment: .leading, spacing: 5) {
        HStack(spacing: 0) {
          VStack(alignment: .leading, spacing: 4) {
            ForEach(0..<3) { row in
              RoundedRectangle(cornerRadius: 2)
                .fill(color(row == 0 ? theme.accent : theme.raised, .gray))
                .frame(width: 20, height: 5)
            }
          }
          .frame(width: 32, height: 60)
          .background(color(theme.sidebar, .black.opacity(0.65)))
          VStack(alignment: .leading, spacing: 2) {
            Text("❯ app claude").foregroundStyle(color(theme.accent, .cyan))
            Text("14 tests passed").foregroundStyle(color(theme.foreground, .white))
            Text("▸ 42% context used").foregroundStyle(color(theme.palette?[safe: 3], .orange))
          }
          .font(.system(size: 8, design: .monospaced))
          .lineLimit(1)
          .padding(.horizontal, 5)
          Spacer(minLength: 0)
        }
        .background(color(theme.background, .black))
        .clipShape(RoundedRectangle(cornerRadius: 5))
        .accessibilityHidden(true)
        HStack(spacing: 3) {
          Text(theme.name).font(.callout.weight(.semibold)).lineLimit(1)
          Spacer(minLength: 0)
          ForEach(
            [theme.accent, theme.palette?[safe: 2], theme.palette?[safe: 3]].indices, id: \.self
          ) { index in
            let colors = [theme.accent, theme.palette?[safe: 2], theme.palette?[safe: 3]]
            Circle().fill(color(colors[index], .gray)).frame(width: 7, height: 7)
              .accessibilityHidden(true)
          }
        }
        HStack {
          Text(
            theme.id == "tokyo-night" ? "Dark · Default" : (theme.dark == false ? "Light" : "Dark"))
          Spacer()
          if selected { Text("Selected") }
        }
        .font(.caption2)
        .foregroundStyle(.secondary)
      }
      .padding(7)
      .background(.quaternary.opacity(0.34), in: RoundedRectangle(cornerRadius: 8))
      .overlay {
        RoundedRectangle(cornerRadius: 8)
          .strokeBorder(selected ? Color.accentColor : .clear, lineWidth: 1.5)
      }
    }
    .buttonStyle(.plain)
    .disabled(theme.problem != nil)
    .help(theme.problem ?? theme.name)
    .accessibilityAddTraits(selected ? .isSelected : [])
  }

  private func color(_ hex: String?, _ fallback: Color) -> Color {
    guard let rgb = RGB(hex: hex) else { return fallback }
    return Color(red: rgb.red, green: rgb.green, blue: rgb.blue)
  }
}

extension Array {
  fileprivate subscript(safe index: Int) -> Element? { indices.contains(index) ? self[index] : nil }
}

private struct BundleDrag: NSViewRepresentable {
  let url: URL

  func makeNSView(context: Context) -> Icon { Icon(url: url) }
  func updateNSView(_ view: Icon, context: Context) {}

  final class Icon: NSView, NSDraggingSource {
    private let url: URL
    private let icon: NSImage

    init(url: URL) {
      self.url = url
      icon = NSWorkspace.shared.icon(forFile: url.path)
      super.init(frame: .zero)
      let image = NSImageView(image: icon)
      let label = NSTextField(labelWithString: "Drag to Settings")
      label.font = .systemFont(ofSize: 10, weight: .semibold)
      let stack = NSStackView(views: [image, label])
      stack.orientation = .vertical
      stack.alignment = .centerX
      stack.spacing = 0
      stack.translatesAutoresizingMaskIntoConstraints = false
      addSubview(stack)
      NSLayoutConstraint.activate([
        stack.centerXAnchor.constraint(equalTo: centerXAnchor),
        stack.centerYAnchor.constraint(equalTo: centerYAnchor),
        image.widthAnchor.constraint(equalToConstant: 30),
        image.heightAnchor.constraint(equalToConstant: 30),
      ])
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError() }

    override func hitTest(_ point: NSPoint) -> NSView? {
      super.hitTest(point) == nil ? nil : self
    }

    override func mouseDragged(with event: NSEvent) {
      let item = NSDraggingItem(pasteboardWriter: url as NSURL)
      item.setDraggingFrame(NSRect(x: 38, y: 15, width: 32, height: 32), contents: icon)
      beginDraggingSession(with: [item], event: event, source: self)
    }

    func draggingSession(
      _ session: NSDraggingSession, sourceOperationMaskFor context: NSDraggingContext
    ) -> NSDragOperation { .copy }
  }
}
