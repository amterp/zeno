import AppKit

/// Pure formatting and state for the transient notice shown when a program asks Muster to open
/// an `http://` or `https://` URL (`muster open`, `BROWSER=muster-open`).
public enum OpenUrlNotice {
  public struct State: Equatable, Sendable {
    public let text: String
    public let count: Int

    public init(text: String, count: Int) {
      self.text = text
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

  /// Formats one notice, noting how many additional URLs opened while the notice was already up.
  public static func format(origin: String, source: String, priorCount: Int = 0) -> State {
    let cleanOrigin = sanitize(origin)
    let cleanSource = sanitize(source)
    let count = priorCount + 1
    let suffix = count > 1 ? " (+\(count - 1))" : ""
    let base =
      cleanSource.isEmpty
      ? "Opened \(cleanOrigin)"
      : "Opened \(cleanOrigin) from \(cleanSource)"
    return State(text: base + suffix, count: count)
  }
}

/// Non-focus-stealing transient pill anchored over the bottom right of the pane area when
/// `muster open` launches a URL in the system browser.
@MainActor
final class OpenUrlNoticeView: NSView {
  private static let displaySeconds: UInt64 = 6

  private let iconView = NSImageView()
  private let label = NSTextField(labelWithString: "")
  private var visibleCount = 0
  private var hideTask: Task<Void, Never>?

  /// Current displayed text, or nil when hidden (for tests).
  var shownText: String? { isHidden ? nil : label.stringValue }

  override init(frame: NSRect) {
    super.init(frame: frame)
    isHidden = true
    wantsLayer = true
    layer?.cornerRadius = 8
    layer?.borderWidth = 1
    layer?.backgroundColor = NSColor.windowBackgroundColor.withAlphaComponent(0.94).cgColor
    layer?.borderColor = NSColor.separatorColor.withAlphaComponent(0.7).cgColor

    iconView.image = NSImage(
      systemSymbolName: "arrow.up.right.square", accessibilityDescription: "Opened link")
    iconView.contentTintColor = .secondaryLabelColor
    iconView.translatesAutoresizingMaskIntoConstraints = false

    label.font = .systemFont(ofSize: NSFont.smallSystemFontSize, weight: .medium)
    label.textColor = .labelColor
    label.lineBreakMode = .byTruncatingMiddle
    label.maximumNumberOfLines = 1
    label.translatesAutoresizingMaskIntoConstraints = false

    addSubview(iconView)
    addSubview(label)
    NSLayoutConstraint.activate([
      iconView.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 10),
      iconView.centerYAnchor.constraint(equalTo: centerYAnchor),
      iconView.widthAnchor.constraint(equalToConstant: 14),
      iconView.heightAnchor.constraint(equalToConstant: 14),
      label.leadingAnchor.constraint(equalTo: iconView.trailingAnchor, constant: 6),
      label.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -10),
      label.topAnchor.constraint(equalTo: topAnchor, constant: 6),
      label.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -6),
      widthAnchor.constraint(lessThanOrEqualToConstant: 460),
    ])
  }

  required init?(coder: NSCoder) {
    fatalError("muster builds its views in code")
  }

  override func hitTest(_ point: NSPoint) -> NSView? { nil }

  func show(origin: String, source: String) {
    let state = OpenUrlNotice.format(
      origin: origin, source: source, priorCount: isHidden ? 0 : visibleCount)
    visibleCount = state.count
    label.stringValue = state.text
    isHidden = false
    hideTask?.cancel()
    hideTask = Task { [weak self] in
      try? await Task.sleep(nanoseconds: Self.displaySeconds * 1_000_000_000)
      guard !Task.isCancelled else { return }
      self?.dismiss()
    }
  }

  func dismiss() {
    hideTask?.cancel()
    hideTask = nil
    visibleCount = 0
    isHidden = true
  }
}
