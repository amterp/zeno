import MusterRenderer

/// What a click on a custom link does, in whichever window its pane is drawn.
@MainActor
enum CustomLinks {
  /// Opens the URL the clicked rule expands to, or runs the rule's plugin action and has
  /// `prompts` ask what it asks. `request` is `Core.terminalLinkClick`'s.
  static func follow(
    _ request: Muster_Request, prompts: @autoclosure () -> PluginPrompts,
    open: (OpenedLink) -> Void, refused: (String) -> Void
  ) {
    switch request.terminalLinkClick.target {
    case .urlTemplate:
      switch Core.expandTerminalLink(request) {
      case .success(let link):
        if let link { open(link) }
      case .failure(let failure):
        refused(failure.reason)
      }
    case .action:
      let prompts = prompts()
      Core.runTerminalLinkAction(request) { prompts.follow($0) }
    case nil:
      break
    }
  }
}
