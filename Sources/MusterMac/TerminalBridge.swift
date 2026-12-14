import AppKit
import MusterRenderer

@MainActor
enum TerminalBridge {
  static func start(
    _ terminal: SurfaceView, on machine: WindowContents.Machine?, pane: PaneTree.Leaf,
    renderer: Renderer, executable: String
  ) {
    let paneID = pane.paneID
    let daemonID = pane.daemon
    guard let linkSocketPath = pane.linkSocketPath else {
      // No link is bound for this pane yet, and a bridge the window cannot hear from is one
      // whose death nobody notices. The core binds one and republishes, and the surface is
      // built on that pass instead.
      Core.warn(
        "pane.surface.deferred",
        [
          "daemon": daemonID,
          "pane": paneID,
          "impact": "this pane is blank until the core binds its link and republishes",
          "check": "a record above this saying why the pane's link socket could not be bound",
        ])
      return
    }
    guard let machine, let daemonSocket = machine.socket else {
      // Rebuilt once the view names one: a surface that was never given a bridge for want of a
      // socket is not reused (PaneSurfaces.borrow).
      Core.warn(
        "pane.surface.deferred",
        [
          "daemon": daemonID,
          "pane": paneID,
          "impact": "this pane is blank until the core reaches its daemon and republishes",
          "check": "the daemon's attach records above this, which say why it was not reached",
        ])
      return
    }
    // Reported rather than acted on here: the core is what can find out whether a bridge
    // ending means the daemon has dropped the pane, which is the commonest reason.
    terminal.onProcessExited = { processAlive in
      Core.bridgeExited(daemonID: daemonID, paneID: paneID, processAlive: processAlive)
    }
    attachSurface(
      to: terminal, renderer: renderer, paneID: paneID,
      command: PaneCommand.bridge(
        executable: executable, paneID: paneID, daemonSocket: daemonSocket,
        linkSocketPath: linkSocketPath, remote: machine.remote,
        reattaching: pane.bridgeRestarts > 0),
      typeable: true)
    Core.bridgeStarted(daemonID: daemonID, paneID: paneID, bridgeRestarts: pane.bridgeRestarts)
  }

  static func attachSurface(
    to terminal: SurfaceView, renderer: Renderer, paneID: String?, command: String?, typeable: Bool
  ) {
    Core.info(
      "surface.create",
      ["pane": paneID ?? "(none)", "command": command ?? "(none)"])
    do {
      terminal.attach(try renderer.makeSurface(in: terminal, command: command), typeable: typeable)
    } catch {
      // One pane, not the window: the rest keep rendering, and a bug report needs to say
      // which one went missing rather than that something failed.
      Core.error(
        "pane.surface.failed",
        [
          "pane": paneID ?? "(none)",
          "error": "\(error)",
          "impact": "this pane renders nothing; every other pane in the window is unaffected",
        ])
    }
  }
}
