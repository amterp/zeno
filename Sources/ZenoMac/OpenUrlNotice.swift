import AppKit

/// Pure formatting and state for the transient notice shown when a program asks Zeno to open
/// an `http://` or `https://` URL (`zeno open`, `BROWSER=zeno-open`).
public enum OpenUrlNotice {
  /// Cap source labels so an attacker-chosen pane name cannot dominate or displace the origin.
  public static let maxSourceCharacters = 32

  public struct State: Equatable, Sendable {
    /// Always holds `"Opened <origin>"`, rendered in its own label so source text cannot push it
    /// out or replace it under truncation.
    public let originText: String
    /// Optional `"from <capped-source>"` and/or `"(+N)"` burst counter.
    public let detailText: String
    public let count: Int

    public var text: String {
      detailText.isEmpty ? originText : "\(originText) \(detailText)"
    }

    public init(originText: String, detailText: String, count: Int) {
      self.originText = originText
      self.detailText = detailText
      self.count = count
    }
  }

  /// Privacy-safe origin (`scheme://host[:port]`, omitting default 80/443) derived from a validated
  /// URL so query parameters and path tokens are never shown or logged.
  public static func origin(from url: URL) -> String {
    let scheme = (url.scheme ?? "").lowercased()
    let rawHost = (url.host ?? "").lowercased()
    let host = rawHost.contains(":") && !rawHost.hasPrefix("[") ? "[\(rawHost)]" : rawHost
    let defaultPort = scheme == "https" ? 443 : 80
    if let port = url.port, port != defaultPort {
      return "\(scheme)://\(host):\(port)"
    }
    return "\(scheme)://\(host)"
  }

  /// Strips control, newline, and bidi/invisible scalars from display strings so an attacker-chosen
  /// pane label or host cannot inject line breaks or spoof text in the notice.
  public static func sanitize(_ value: String) -> String {
    String(
      value.unicodeScalars.filter { scalar in
        switch scalar.value {
        case 0x00...0x1F, 0x7F...0x9F: false
        case 0x061C, 0x200B...0x200F, 0x202A...0x202E, 0x2066...0x2069: false
        case 0x2028...0x2029, 0x2060, 0xFEFF: false
        default: true
        }
      })
  }

  /// Formats one notice, keeping the origin intact in its own field and capping the source label
  /// separately so a long pane name cannot spoof a domain.
  public static func format(origin: String, source: String, priorCount: Int = 0) -> State {
    let cleanOrigin = sanitize(origin)
    let cleanSource = sanitize(source)
    let cappedSource =
      cleanSource.count > maxSourceCharacters
      ? String(cleanSource.prefix(maxSourceCharacters - 1)) + "…"
      : cleanSource
    let count = priorCount + 1
    var parts: [String] = []
    if !cappedSource.isEmpty {
      parts.append("from \(cappedSource)")
    }
    if count > 1 {
      parts.append("(+\(count - 1))")
    }
    return State(
      originText: "Opened \(cleanOrigin)", detailText: parts.joined(separator: " "), count: count)
  }
}

/// Non-focus-stealing transient pill anchored over the bottom right of the pane area when
/// `zeno open` launches a URL in the system browser.
@MainActor
final class OpenUrlNoticeView: NSView {
  private static let displaySeconds: UInt64 = 6

  private let iconView = NSImageView()
  private let originLabel = NSTextField(labelWithString: "")
  private let detailLabel = NSTextField(labelWithString: "")
  private var visibleCount = 0
  private var hideTask: Task<Void, Never>?
  private(set) var awaitingVisibility = false

  /// Combined displayed text, or nil when hidden (for tests).
  var shownText: String? {
    guard !isHidden else { return nil }
    let detail = detailLabel.stringValue
    return detail.isEmpty ? originLabel.stringValue : "\(originLabel.stringValue) \(detail)"
  }

  /// Origin label text alone, or nil when hidden (for tests).
  var shownOriginText: String? { isHidden ? nil : originLabel.stringValue }

  override init(frame: NSRect) {
    super.init(frame: frame)
    isHidden = true
    wantsLayer = true
    layer?.cornerRadius = 8
    layer?.borderWidth = 1
    paint()

    iconView.image = NSImage(
      systemSymbolName: "arrow.up.right.square", accessibilityDescription: "Opened link")
    iconView.contentTintColor = .secondaryLabelColor
    iconView.translatesAutoresizingMaskIntoConstraints = false

    // Head truncation keeps the registrable domain and port intact if a very long host is clipped.
    originLabel.font = .systemFont(ofSize: NSFont.smallSystemFontSize, weight: .semibold)
    originLabel.textColor = .labelColor
    originLabel.lineBreakMode = .byTruncatingHead
    originLabel.maximumNumberOfLines = 1
    originLabel.setContentCompressionResistancePriority(.required, for: .horizontal)
    originLabel.translatesAutoresizingMaskIntoConstraints = false

    detailLabel.font = .systemFont(ofSize: NSFont.smallSystemFontSize, weight: .regular)
    detailLabel.textColor = .secondaryLabelColor
    detailLabel.lineBreakMode = .byTruncatingTail
    detailLabel.maximumNumberOfLines = 1
    detailLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
    detailLabel.translatesAutoresizingMaskIntoConstraints = false

    let stack = NSStackView(views: [iconView, originLabel, detailLabel])
    stack.orientation = .horizontal
    stack.alignment = .centerY
    stack.spacing = 6
    stack.translatesAutoresizingMaskIntoConstraints = false

    addSubview(stack)
    NSLayoutConstraint.activate([
      iconView.widthAnchor.constraint(equalToConstant: 14),
      iconView.heightAnchor.constraint(equalToConstant: 14),
      stack.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 10),
      stack.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -10),
      stack.topAnchor.constraint(equalTo: topAnchor, constant: 6),
      stack.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -6),
      widthAnchor.constraint(lessThanOrEqualToConstant: 520),
    ])
  }

  required init?(coder: NSCoder) {
    fatalError("zeno builds its views in code")
  }

  override func hitTest(_ point: NSPoint) -> NSView? { nil }

  /// A layer keeps the colors it was given, so ones resolved for macOS's appearance would stay
  /// under text drawn for the window's.
  private func paint() {
    effectiveAppearance.performAsCurrentDrawingAppearance {
      layer?.backgroundColor = NSColor.windowBackgroundColor.withAlphaComponent(0.94).cgColor
      layer?.borderColor = NSColor.separatorColor.withAlphaComponent(0.7).cgColor
    }
  }

  override func viewDidChangeEffectiveAppearance() {
    super.viewDidChangeEffectiveAppearance()
    paint()
  }

  func show(origin: String, source: String, windowVisible: Bool? = nil) {
    let state = OpenUrlNotice.format(
      origin: origin, source: source, priorCount: isHidden ? 0 : visibleCount)
    visibleCount = state.count
    originLabel.stringValue = state.originText
    detailLabel.stringValue = state.detailText
    detailLabel.isHidden = state.detailText.isEmpty
    isHidden = false
    hideTask?.cancel()
    hideTask = nil

    let visible =
      windowVisible
      ?? (window.map {
        $0.isVisible && !$0.isMiniaturized && $0.occlusionState.contains(.visible)
      } ?? false)
    if visible {
      awaitingVisibility = false
      scheduleHide()
    } else {
      // Hold the notice until the window is actually visible so a minimized or background window
      // never expires the attribution notice before the person sees it.
      awaitingVisibility = true
    }
  }

  func windowBecameVisible() {
    guard !isHidden, awaitingVisibility else { return }
    awaitingVisibility = false
    scheduleHide()
  }

  func dismiss() {
    hideTask?.cancel()
    hideTask = nil
    awaitingVisibility = false
    visibleCount = 0
    isHidden = true
  }

  private func scheduleHide() {
    hideTask?.cancel()
    hideTask = Task { [weak self] in
      try? await Task.sleep(nanoseconds: Self.displaySeconds * 1_000_000_000)
      guard !Task.isCancelled else { return }
      self?.dismiss()
    }
  }
}
