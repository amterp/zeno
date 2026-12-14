import Darwin
import Foundation
import Testing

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
/// allows any origin, and keeps what it was asked. It answers from a task on the main actor
/// rather than a thread: a page's load does not finish until its images and frames are
/// answered, so the test cannot be the one to prompt it.
@MainActor
final class LoopbackServer {
  /// What a path answers with, in place of `ok` as plain text.
  struct Page {
    var body: String
    var type = "text/html; charset=utf-8"
    var headers: [String: String] = [:]
  }

  let port: UInt16
  var pages: [String: Page] = [:]
  private let descriptor: Int32
  private var requests: [String] = []
  private var answering: Task<Void, Never>?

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
    self.descriptor = descriptor
    port = UInt16(bigEndian: address.sin_port)
    // A web view that refuses a response closes its connection, and a write to one would
    // otherwise end the test process.
    signal(SIGPIPE, SIG_IGN)
    answering = Task { [weak self] in
      while !Task.isCancelled, let self {
        self.answerWaiting()
        try? await Task.sleep(for: .milliseconds(5))
      }
    }
  }

  func stop() {
    answering?.cancel()
    answering = nil
    close(descriptor)
  }

  private func answerWaiting() {
    while true {
      let connection = accept(descriptor, nil, nil)
      guard connection >= 0 else { return }
      // The listener is nonblocking and macOS hands that on; a request's bytes may trail its
      // connection, so wait for them, and not forever.
      _ = fcntl(connection, F_SETFL, 0)
      var patience = timeval(tv_sec: 2, tv_usec: 0)
      setsockopt(
        connection, SOL_SOCKET, SO_RCVTIMEO, &patience, socklen_t(MemoryLayout<timeval>.size))
      var request = Data()
      var buffer = [UInt8](repeating: 0, count: 4096)
      while request.range(of: Data("\r\n\r\n".utf8)) == nil {
        let count = recv(connection, &buffer, buffer.count, 0)
        guard count > 0 else { break }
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
          guard count > 0 else { break }
          request.append(buffer, count: count)
        }
      }
      let text = String(decoding: request, as: UTF8.self)
      requests.append(text)
      let asked = text.split(separator: " ", maxSplits: 2).dropFirst().first.map(String.init)
      let page =
        asked.flatMap { pages[String($0.prefix { $0 != "?" && $0 != "#" })] }
        ?? Page(body: "ok", type: "text/plain")
      let headers = page.headers.sorted { $0.key < $1.key }.map { "\($0.key): \($0.value)\r\n" }
      let reply =
        "HTTP/1.1 200 OK\r\nAccess-Control-Allow-Origin: *\r\nContent-Type: \(page.type)\r\n"
        + headers.joined()
        + "Content-Length: \(page.body.utf8.count)\r\nConnection: close\r\n\r\n\(page.body)"
      _ = reply.withCString { send(connection, $0, strlen($0), 0) }
      close(connection)
    }
  }

  /// The path of each request so far, in the order they arrived.
  func paths() -> [String] {
    requests.compactMap { request in
      request.split(separator: " ", maxSplits: 2).dropFirst().first.map(String.init)
    }
  }

  /// The method and body of each request for `path`, in the order they arrived.
  func posts(to path: String) -> [String] {
    requests.compactMap { request in
      let parts = request.split(separator: " ", maxSplits: 2).map(String.init)
      guard parts.count == 3, parts[1] == path else { return nil }
      let body = request.range(of: "\r\n\r\n").map { String(request[$0.upperBound...]) } ?? ""
      return "\(parts[0]) \(body)"
    }
  }

  /// A header of the first request for `path`, by its lowercased name.
  func header(_ name: String, of path: String) -> String? {
    let request = requests.first { $0.hasPrefix("GET \(path) ") }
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
