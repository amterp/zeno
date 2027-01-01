import Darwin
import Foundation
import Testing

@MainActor
struct LoopbackServerTests {
  @Test func answersWhileSpeculativeConnectionsAreIdle() async throws {
    let server = try LoopbackServer()
    var idleConnections: [Int32] = []
    defer {
      server.stop()
      for connection in idleConnections { close(connection) }
    }

    // Exceed the worker limit while leaving room under a 256-descriptor limit.
    for _ in 0..<101 {
      idleConnections.append(try connect(to: server.port))
    }

    let url = try #require(URL(string: "http://127.0.0.1:\(server.port)/ready"))
    let configuration = URLSessionConfiguration.ephemeral
    configuration.timeoutIntervalForResource = 3
    let session = URLSession(configuration: configuration)
    defer { session.invalidateAndCancel() }

    let (body, response) = try await session.data(from: url)
    #expect((response as? HTTPURLResponse)?.statusCode == 200)
    #expect(body == Data("ok".utf8))

    let stillIdle = idleConnections.allSatisfy { connection in
      var byte: UInt8 = 0
      let receivedBytes = recv(connection, &byte, 1, MSG_DONTWAIT)
      return receivedBytes == -1 && (errno == EAGAIN || errno == EWOULDBLOCK)
    }
    #expect(stillIdle)

    server.stop()
    try await eventually("the server to close its idle connections") {
      idleConnections.allSatisfy { connection in
        var byte: UInt8 = 0
        let receivedBytes = recv(connection, &byte, 1, MSG_DONTWAIT)
        return receivedBytes == 0 || (receivedBytes == -1 && errno == ECONNRESET)
      }
    }
  }

  @Test func aWaitAsksEvenAfterItsDeadline() async throws {
    try await eventually("what already happened", within: .zero) { true }
  }

  @Test func aWaitKeepsAskingWhenTheMainActorWasHeldPastItsDeadline() async throws {
    var asked = 0
    try await eventually("the fifth ask", within: .milliseconds(200)) {
      asked += 1
      if asked == 1 { usleep(300_000) }
      return asked == 5
    }
  }

  private func connect(to port: UInt16) throws -> Int32 {
    let descriptor = socket(AF_INET, SOCK_STREAM, 0)
    guard descriptor >= 0 else { throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO) }
    var address = sockaddr_in()
    address.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
    address.sin_family = sa_family_t(AF_INET)
    address.sin_port = port.bigEndian
    address.sin_addr.s_addr = inet_addr("127.0.0.1")
    let result = withUnsafePointer(to: &address) {
      $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
        Darwin.connect(descriptor, $0, socklen_t(MemoryLayout<sockaddr_in>.size))
      }
    }
    guard result == 0 else {
      let error = POSIXErrorCode(rawValue: errno) ?? .EIO
      close(descriptor)
      throw POSIXError(error)
    }
    return descriptor
  }
}
