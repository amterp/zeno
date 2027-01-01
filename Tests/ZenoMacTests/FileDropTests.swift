import AppKit
import Testing

@testable import ZenoMac

// Files dropped from the Finder on a pane, and links cmd-clicked in a pane on an SSH machine.
//
// The shell reads the drag and hands the core the paths; escaping, copying and forwarding are the
// core's, and are tested there. What is left here is reading a Finder drag the way Ghostty does,
// keeping a pane dragged by its header out of it, and the requests the shell sends.

@MainActor private let devenv = PaneKey(daemon: "devenv", pane: "p9")

private func pasteboard() -> NSPasteboard {
  NSPasteboard(name: NSPasteboard.Name("file-drop-\(UUID().uuidString)"))
}

@Test @MainActor func aFinderDragCarriesItsFilesPathsInOrder() {
  let board = pasteboard()
  board.clearContents()
  board.writeObjects([
    URL(fileURLWithPath: "/Users/me/My Shots/a (1).png") as NSURL,
    URL(fileURLWithPath: "/tmp/b.txt") as NSURL,
  ])
  #expect(SurfaceView.droppedPaths(board) == ["/Users/me/My Shots/a (1).png", "/tmp/b.txt"])
}

@Test @MainActor func aPaneDraggedByItsHeaderIsNotAFileDrop() {
  let board = pasteboard()
  board.clearContents()
  let item = NSPasteboardItem()
  item.setString(PaneDrop.payload(devenv), forType: PaneDrop.type)
  board.writeObjects([item])
  #expect(SurfaceView.droppedPaths(board).isEmpty)

  board.clearContents()
  board.setString("https://example.com", forType: .string)
  #expect(SurfaceView.droppedPaths(board).isEmpty)
}

@Test(.ownsTheSeam) @MainActor func droppedFilesGoToTheCoreForThePaneTheyLandedOn() {
  let recorder = RecordingDispatcher { request in
    guard case .dropFiles(let dropped) = request.payload else { return nil }
    if dropped.paths.contains("/refused") {
      var failure = Zeno_Failure()
      failure.reason = "the pane's daemon is disconnected; nothing was copied"
      return .failure(failure)
    }
    return nil
  }
  seam(recorder)
  #expect(Core.dropFiles(["/tmp/a.png", "/tmp/b c.txt"], on: devenv, at: nil) == nil)
  let drops = {
    recorder.requests.compactMap { request -> Zeno_DropFiles? in
      if case .dropFiles(let dropped) = request.payload { return dropped }
      return nil
    }
  }
  let sent = drops()
  #expect(sent.count == 1)
  #expect(sent.first?.daemonID == "devenv")
  #expect(sent.first?.paneID == "p9")
  #expect(sent.first?.paths == ["/tmp/a.png", "/tmp/b c.txt"])
  #expect(sent.first?.hasRow == false)

  let cell = SurfaceView.Cell(row: 2, column: 3)
  let refused = Core.dropFiles(["/refused"], on: devenv, at: cell)
  #expect(refused?.reason.contains("disconnected") == true)
  #expect(drops().last?.row == 2)
  #expect(drops().last?.col == 3)
}

@Test(.ownsTheSeam) @MainActor func aLinkIsForwardedOnlyWhenTheCoreSaysSo() {
  let recorder = RecordingDispatcher { request in
    guard case .openPaneLink(let link) = request.payload else { return nil }
    var opening = Zeno_PaneLinkOpening()
    opening.forwarding = link.url.contains("localhost")
    return .paneLinkOpening(opening)
  }
  seam(recorder)
  #expect((try? Core.openPaneLink("http://localhost:3000/", in: devenv).get()) == true)
  #expect((try? Core.openPaneLink("https://example.com/", in: devenv).get()) == false)
  let asked = recorder.requests.compactMap { request -> Zeno_OpenPaneLink? in
    if case .openPaneLink(let link) = request.payload { return link }
    return nil
  }
  #expect(asked.map(\.paneID) == ["p9", "p9"])
}
