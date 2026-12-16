import AppKit
import Carbon
import Testing

@Suite("the test process's main event loop")
struct MainEventLoopTests {
  private nonisolated static func ownsMainEventLoop() -> Bool {
    GetCurrentEventLoop() == GetMainEventLoop()
  }

  @MainActor
  @Test("belongs to the main thread, even when a worker asks for it first")
  func mainThreadOwnsIt() async {
    _ = await Task.detached { Self.ownsMainEventLoop() }.value

    #expect(Self.ownsMainEventLoop())
  }
}
