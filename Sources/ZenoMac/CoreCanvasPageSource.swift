import Foundation

@MainActor
final class CoreCanvasPageSource: CanvasPageSource {
  private struct Observer {
    let id: UUID
    let receive: (UInt64, Bool) -> Void
  }

  private let window: String
  private let dispatcher: Dispatcher
  private var observers: [PaneKey: Observer] = [:]

  init(window: String, dispatcher: Dispatcher = Core.dispatcher) {
    self.window = window
    self.dispatcher = dispatcher
  }

  func observeRevisions(
    for pane: PaneKey, receive: @escaping (UInt64, Bool) -> Void
  ) -> @MainActor () -> Void {
    let id = UUID()
    observers[pane] = Observer(id: id, receive: receive)
    return { [weak self] in
      guard let self, observers[pane]?.id == id else { return }
      observers.removeValue(forKey: pane)
    }
  }

  func publish(pane: PaneKey, revision: UInt64, reset: Bool) {
    observers[pane]?.receive(revision, reset)
  }

  nonisolated func page(for pane: PaneKey, revision: UInt64) async throws -> CanvasPage {
    try Task.checkCancellation()
    return try Core.readCanvasPage(pane, window: window, through: dispatcher)
  }
}

extension CanvasInfo.Kind {
  init?(_ kind: Zeno_CanvasKind) {
    switch kind {
    case .markdown: self = .markdown
    case .html: self = .html
    case .image: self = .image
    case .url: self = .url
    default: return nil
    }
  }
}

extension CanvasScrollTarget {
  init?(_ target: Zeno_ScrollCanvasPage.OneOf_Target?) {
    switch target {
    case .yCssPx(let cssPx): self = .y(cssPx: cssPx)
    case .selector(let selector): self = .selector(selector)
    case .pages(let pages): self = .pages(pages)
    case nil: return nil
    }
  }
}

extension CanvasStep {
  init?(_ step: Zeno_CanvasStep) {
    switch step {
    case .focusURL: self = .focusURL
    case .reload: self = .reload
    case .back: self = .back
    case .forward: self = .forward
    case .unspecified, .UNRECOGNIZED: return nil
    }
  }

  var wire: Zeno_CanvasStep {
    switch self {
    case .focusURL: .focusURL
    case .reload: .reload
    case .back: .back
    case .forward: .forward
    }
  }
}

extension CanvasInfo {
  init(_ info: Zeno_CanvasInfo) {
    self.init(revision: info.revision, kind: Kind(info.kind), title: info.title)
  }
}
