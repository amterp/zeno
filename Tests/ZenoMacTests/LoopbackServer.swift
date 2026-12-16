import Darwin
import Foundation
import Testing
import os

/// A port on 127.0.0.1 that counts what reaches it: connections accepted, or datagrams received.
final class LoopbackListener {
  let port: UInt16
  private let descriptor: Int32
  private let isStream: Bool
  private var arrivals = 0

  init(stream: Bool) throws {
    let descriptor = socket(AF_INET, stream ? SOCK_STREAM : SOCK_DGRAM, 0)
    guard descriptor >= 0 else { throw POSIXError(.EIO) }
    var address = sockaddr_in()
    address.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
    address.sin_family = sa_family_t(AF_INET)
    address.sin_addr.s_addr = inet_addr("127.0.0.1")
    var length = socklen_t(MemoryLayout<sockaddr_in>.size)
    let ready = withUnsafeMutablePointer(to: &address) {
      $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { address in
        bind(descriptor, address, length) == 0 && (!stream || listen(descriptor, 64) == 0)
          && fcntl(descriptor, F_SETFL, O_NONBLOCK) == 0
          && getsockname(descriptor, address, &length) == 0
      }
    }
    guard ready else {
      close(descriptor)
      throw POSIXError(.EADDRNOTAVAIL)
    }
    self.descriptor = descriptor
    isStream = stream
    port = UInt16(bigEndian: address.sin_port)
  }

  deinit { close(descriptor) }

  /// How many connections or datagrams have arrived so far, each counted once.
  func count() -> Int {
    while true {
      if isStream {
        let connection = accept(descriptor, nil, nil)
        guard connection >= 0 else { break }
        close(connection)
      } else {
        var byte: UInt8 = 0
        guard recv(descriptor, &byte, 1, 0) >= 0 else { break }
      }
      arrivals += 1
    }
    return arrivals
  }
}

/// A server on 127.0.0.1 that answers a request with the page staged for its path, or `ok`,
/// allows any origin, and keeps what it was asked. Accepts and reads run off the main thread so
/// WebKit's speculative connections never block the main actor or stall subsequent requests.
@MainActor
final class LoopbackServer {
  /// What a path answers with, in place of `ok` as plain text.
  struct Page: Sendable {
    var body: String
    var type = "text/html; charset=utf-8"
    var headers: [String: String] = [:]
  }

  private struct Storage: Sendable {
    var pages: [String: Page] = [:]
    var requests: [String] = []
    var connections: Set<Int32> = []
    var stopped = false
  }

  let port: UInt16
  var pages: [String: Page] {
    get { storage.withLock { $0.pages } }
    set { storage.withLock { $0.pages = newValue } }
  }
  private let storage = OSAllocatedUnfairLock(initialState: Storage())
  private var source: (any DispatchSourceRead)?

  init() throws {
    let descriptor = socket(AF_INET, SOCK_STREAM, 0)
    guard descriptor >= 0 else { throw POSIXError(.EIO) }
    var address = sockaddr_in()
    address.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
    address.sin_family = sa_family_t(AF_INET)
    address.sin_addr.s_addr = inet_addr("127.0.0.1")
    var length = socklen_t(MemoryLayout<sockaddr_in>.size)
    let ready = withUnsafeMutablePointer(to: &address) {
      $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { address in
        bind(descriptor, address, length) == 0 && listen(descriptor, 64) == 0
          && fcntl(descriptor, F_SETFL, O_NONBLOCK) == 0
          && getsockname(descriptor, address, &length) == 0
      }
    }
    guard ready else {
      close(descriptor)
      throw POSIXError(.EADDRNOTAVAIL)
    }
    port = UInt16(bigEndian: address.sin_port)
    // A web view that refuses a response closes its connection, and a write to one would
    // otherwise end the test process.
    signal(SIGPIPE, SIG_IGN)
    self.source = Self.startAcceptSource(descriptor: descriptor, storage: storage)
  }

  private nonisolated static func startAcceptSource(
    descriptor: Int32, storage: OSAllocatedUnfairLock<Storage>
  ) -> any DispatchSourceRead {
    let acceptQueue = DispatchQueue(label: "zeno.test.loopback.accept")
    let source = DispatchSource.makeReadSource(fileDescriptor: descriptor, queue: acceptQueue)
    source.setEventHandler {
      while true {
        let connection = accept(descriptor, nil, nil)
        guard connection >= 0 else { return }
        let serving = storage.withLock { state in
          guard !state.stopped else { return false }
          state.connections.insert(connection)
          return true
        }
        guard serving else {
          close(connection)
          return
        }
        DispatchQueue.global(qos: .userInitiated).async {
          Self.handle(connection: connection, storage: storage)
        }
      }
    }
    source.setCancelHandler {
      close(descriptor)
    }
    source.resume()
    return source
  }

  func stop() {
    storage.withLock { state in
      state.stopped = true
      for connection in state.connections {
        shutdown(connection, SHUT_RDWR)
      }
    }
    source?.cancel()
    source = nil
  }

  private nonisolated static func handle(
    connection: Int32, storage: OSAllocatedUnfairLock<Storage>
  ) {
    defer {
      storage.withLock { _ = $0.connections.remove(connection) }
      close(connection)
    }
    // WebKit can open a connection before it is ready to send a request.
    // Leave it open until the client closes it or the test stops the server.
    guard fcntl(connection, F_SETFL, 0) != -1 else { return }
    var request = Data()
    var buffer = [UInt8](repeating: 0, count: 4096)
    while request.range(of: Data("\r\n\r\n".utf8)) == nil {
      let count = recv(connection, &buffer, buffer.count, 0)
      if count < 0 && errno == EINTR { continue }
      guard count > 0 else { return }
      request.append(buffer, count: count)
    }
    // A posted form's body follows its headers, and may trail them.
    if let headersEnd = request.range(of: Data("\r\n\r\n".utf8))?.upperBound {
      let headers = String(decoding: request[..<headersEnd], as: UTF8.self).lowercased()
      let length =
        headers.components(separatedBy: "\r\n")
        .first { $0.hasPrefix("content-length:") }
        .flatMap {
          Int($0.dropFirst("content-length:".count).trimmingCharacters(in: .whitespaces))
        }
      while request.count < headersEnd + (length ?? 0) {
        let count = recv(connection, &buffer, buffer.count, 0)
        if count < 0 && errno == EINTR { continue }
        guard count > 0 else { return }
        request.append(buffer, count: count)
      }
    }
    let text = String(decoding: request, as: UTF8.self)
    guard !text.isEmpty else { return }
    let asked = text.split(separator: " ", maxSplits: 2).dropFirst().first.map(String.init)
    let page: Page? = storage.withLock { state in
      guard !state.stopped else { return nil }
      state.requests.append(text)
      return asked.flatMap { state.pages[String($0.prefix { $0 != "?" && $0 != "#" })] }
        ?? Page(body: "ok", type: "text/plain")
    }
    guard let page else { return }
    let headers = page.headers.sorted { $0.key < $1.key }.map { "\($0.key): \($0.value)\r\n" }
    let reply =
      "HTTP/1.1 200 OK\r\nAccess-Control-Allow-Origin: *\r\nContent-Type: \(page.type)\r\n"
      + headers.joined()
      + "Content-Length: \(page.body.utf8.count)\r\nConnection: close\r\n\r\n\(page.body)"
    _ = reply.withCString { send(connection, $0, strlen($0), 0) }
  }

  /// The path of each request so far, in the order they arrived.
  func paths() -> [String] {
    storage.withLock { $0.requests }.compactMap { request in
      request.split(separator: " ", maxSplits: 2).dropFirst().first.map(String.init)
    }
  }

  /// The method and body of each request for `path`, in the order they arrived.
  func posts(to path: String) -> [String] {
    storage.withLock { $0.requests }.compactMap { request in
      let parts = request.split(separator: " ", maxSplits: 2).map(String.init)
      guard parts.count == 3, parts[1] == path else { return nil }
      let body = request.range(of: "\r\n\r\n").map { String(request[$0.upperBound...]) } ?? ""
      return "\(parts[0]) \(body)"
    }
  }

  /// A header of the first request for `path`, by its lowercased name.
  func header(_ name: String, of path: String) -> String? {
    let request = storage.withLock { $0.requests }.first { $0.hasPrefix("GET \(path) ") }
    for line in request?.components(separatedBy: "\r\n").dropFirst() ?? [] {
      let parts = line.split(separator: ":", maxSplits: 1)
      if parts.count == 2, parts[0].lowercased() == name {
        return parts[1].trimmingCharacters(in: .whitespaces)
      }
    }
    return nil
  }
}

@MainActor
func eventually(
  _ what: String, within: Duration = .seconds(15), _ ready: @MainActor () async -> Bool
) async throws {
  let deadline = ContinuousClock.now + within
  while ContinuousClock.now < deadline {
    if await ready() { return }
    try await Task.sleep(for: .milliseconds(20))
  }
  Issue.record("timed out after \(within) waiting for \(what)")
  throw CancellationError()
}
