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
/// allows any origin, and keeps what it was asked.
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
    var connections: [Int32: Connection] = [:]
    var stopped = false
  }

  let port: UInt16
  var pages: [String: Page] {
    get { storage.withLock { $0.pages } }
    set { storage.withLock { $0.pages = newValue } }
  }
  private let storage = OSAllocatedUnfairLock(initialState: Storage())
  private let source: any DispatchSourceRead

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
    self.source = Self.startAcceptSource(descriptor: descriptor, storage: storage)
  }

  deinit { source.cancel() }

  private nonisolated static func startAcceptSource(
    descriptor: Int32, storage: OSAllocatedUnfairLock<Storage>
  ) -> any DispatchSourceRead {
    let queue = DispatchQueue(label: "zeno.test.loopback", qos: .userInitiated)
    let source = DispatchSource.makeReadSource(fileDescriptor: descriptor, queue: queue)
    source.setEventHandler {
      while true {
        let socket = accept(descriptor, nil, nil)
        if socket < 0 && errno == EINTR { continue }
        guard socket >= 0 else { return }
        var noSigpipe: Int32 = 1
        guard fcntl(socket, F_SETFL, O_NONBLOCK) == 0,
          setsockopt(
            socket, SOL_SOCKET, SO_NOSIGPIPE, &noSigpipe, socklen_t(MemoryLayout<Int32>.size))
            == 0
        else {
          close(socket)
          continue
        }
        let connection = Connection(descriptor: socket, queue: queue, storage: storage)
        let serving = storage.withLock { state in
          guard !state.stopped else { return false }
          state.connections[socket] = connection
          return true
        }
        guard serving else {
          close(socket)
          return
        }
        connection.start()
      }
    }
    source.setCancelHandler {
      close(descriptor)
      let connections = storage.withLock { Array($0.connections.values) }
      for connection in connections { connection.stop() }
    }
    source.activate()
    return source
  }

  func stop() {
    storage.withLock { $0.stopped = true }
    source.cancel()
  }

  // All connection state is confined to the listener's serial queue.
  private final class Connection: @unchecked Sendable {
    private let descriptor: Int32
    private let queue: DispatchQueue
    private let storage: OSAllocatedUnfairLock<Storage>
    private var source: (any DispatchSourceProtocol)?
    private var stopped = false
    private var request = Data()
    private var requestSizeBytes: Int?
    private var reply: Data?
    private var sentBytes = 0

    init(descriptor: Int32, queue: DispatchQueue, storage: OSAllocatedUnfairLock<Storage>) {
      self.descriptor = descriptor
      self.queue = queue
      self.storage = storage
    }

    func start() {
      // A speculative connection can stay open without occupying a worker thread.
      let reader = DispatchSource.makeReadSource(fileDescriptor: descriptor, queue: queue)
      reader.setEventHandler { self.readRequest() }
      reader.setCancelHandler { self.startWriting() }
      source = reader
      reader.activate()
    }

    func stop() {
      stopped = true
      source?.cancel()
    }

    private func readRequest() {
      var buffer = [UInt8](repeating: 0, count: 4096)
      while true {
        let receivedBytes = recv(descriptor, &buffer, buffer.count, 0)
        if receivedBytes < 0 {
          if errno == EINTR { continue }
          if errno == EAGAIN || errno == EWOULDBLOCK { return }
        }
        guard receivedBytes > 0 else {
          stop()
          return
        }
        request.append(buffer, count: receivedBytes)
        if requestSizeBytes == nil,
          let headersEnd = request.range(of: Data("\r\n\r\n".utf8))?.upperBound
        {
          let headers = String(decoding: request[..<headersEnd], as: UTF8.self).lowercased()
          let bodySizeBytes =
            headers.components(separatedBy: "\r\n")
            .first { $0.hasPrefix("content-length:") }
            .flatMap {
              Int($0.dropFirst("content-length:".count).trimmingCharacters(in: .whitespaces))
            } ?? 0
          guard bodySizeBytes >= 0, bodySizeBytes <= Int.max - headersEnd else {
            stop()
            return
          }
          requestSizeBytes = headersEnd + bodySizeBytes
        }
        if let requestSizeBytes, request.count >= requestSizeBytes {
          reply = LoopbackServer.response(to: request.prefix(requestSizeBytes), storage: storage)
          source?.cancel()
          return
        }
      }
    }

    private func startWriting() {
      guard !stopped, let reply else {
        closeSocket()
        return
      }
      // Switch sources after cancellation so only one watches the descriptor at a time.
      let writer = DispatchSource.makeWriteSource(fileDescriptor: descriptor, queue: queue)
      writer.setEventHandler { self.write(reply) }
      writer.setCancelHandler { self.closeSocket() }
      source = writer
      writer.activate()
    }

    private func write(_ reply: Data) {
      while sentBytes < reply.count {
        let writtenBytes = reply.withUnsafeBytes { bytes in
          send(descriptor, bytes.baseAddress?.advanced(by: sentBytes), bytes.count - sentBytes, 0)
        }
        if writtenBytes < 0 {
          if errno == EINTR { continue }
          if errno == EAGAIN || errno == EWOULDBLOCK { return }
        }
        guard writtenBytes > 0 else { break }
        sentBytes += writtenBytes
      }
      stop()
    }

    private func closeSocket() {
      source = nil
      storage.withLock { _ = $0.connections.removeValue(forKey: descriptor) }
      close(descriptor)
    }
  }

  private nonisolated static func response(
    to request: Data, storage: OSAllocatedUnfairLock<Storage>
  ) -> Data? {
    let text = String(decoding: request, as: UTF8.self)
    let asked = text.split(separator: " ", maxSplits: 2).dropFirst().first.map(String.init)
    let page: Page? = storage.withLock { state in
      guard !state.stopped else { return nil }
      state.requests.append(text)
      return asked.flatMap { state.pages[String($0.prefix { $0 != "?" && $0 != "#" })] }
        ?? Page(body: "ok", type: "text/plain")
    }
    guard let page else { return nil }
    let headers = page.headers.sorted { $0.key < $1.key }.map { "\($0.key): \($0.value)\r\n" }
    let reply =
      "HTTP/1.1 200 OK\r\nAccess-Control-Allow-Origin: *\r\nContent-Type: \(page.type)\r\n"
      + headers.joined()
      + "Content-Length: \(page.body.utf8.count)\r\nConnection: close\r\n\r\n\(page.body)"
    return Data(reply.utf8)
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

/// Asks every 20 ms until `ready`, and gives up once `within` has passed on the clock and in asks.
///
/// Other tests can hold the main actor for longer than `within`. What is waited for often needs
/// the main actor too, as each step of a page's load does, so time in which nothing ran there is
/// no reason to give up. Twenty times `within` is the end of it however few asks there were.
@MainActor
func eventually(
  _ what: String, within: Duration = .seconds(15), _ ready: @MainActor () async -> Bool
) async throws {
  let interval = Duration.milliseconds(20)
  let started = ContinuousClock.now
  var asksLeft = Int(within / interval)
  while true {
    // Read before asking, so that only an ask made after the deadline can time out.
    let waited = ContinuousClock.now - started
    if await ready() { return }
    if waited >= within * 20 || (waited >= within && asksLeft <= 0) { break }
    asksLeft -= 1
    try await Task.sleep(for: interval)
  }
  Issue.record("timed out after \(within) waiting for \(what)")
  throw CancellationError()
}
