import Foundation
import GhosttyKit

public enum SurfaceLink: Equatable, Sendable {
  case url(OpenedLink)
  case custom(CustomLinkMatch)
}

public struct CustomLinkMatch: Equatable, Sendable {
  /// Zero-based position in the ordered pattern list.
  public let ruleIndex: Int
  public let textBytes: Data
  public let captureBytes: [Data?]

  public var text: String { String(decoding: textBytes, as: UTF8.self) }
  /// Starts at capture one. An unmatched group is nil.
  public var captures: [String?] {
    captureBytes.map { $0.map { String(decoding: $0, as: UTF8.self) } }
  }

  init(_ match: ghostty_link_match_s) {
    self.init(
      ruleIndex: Int(match.rule_index), textBytes: linkBytes(match.text) ?? Data(),
      captureBytes: UnsafeBufferPointer(
        start: match.captures, count: Int(match.capture_count)
      ).map(linkBytes))
  }

  init(ruleIndex: Int, textBytes: Data, captureBytes: [Data?]) {
    self.ruleIndex = ruleIndex
    self.textBytes = textBytes
    self.captureBytes = captureBytes
  }
}

private func linkBytes(_ bytes: ghostty_link_bytes_s) -> Data? {
  guard let pointer = bytes.ptr else { return nil }
  return Data(bytes: pointer, count: Int(bytes.len_bytes))
}

func linkText(_ bytes: ghostty_link_bytes_s) -> String? {
  guard let pointer = bytes.ptr else { return nil }
  return String(
    decoding: UnsafeRawBufferPointer(start: pointer, count: Int(bytes.len_bytes)), as: UTF8.self)
}

@MainActor
func registerCustomLinkPatterns(
  _ patterns: [String], labels: [String] = [], in config: ghostty_config_t
) -> String? {
  var storage: [UInt8] = []
  let ranges = patterns.map { pattern in
    let start = storage.count
    storage.append(contentsOf: pattern.utf8)
    return start..<storage.count
  }
  return storage.withUnsafeBytes { bytes in
    let start = bytes.bindMemory(to: CChar.self).baseAddress
    let inputs = ranges.map { range in
      ghostty_link_bytes_s(ptr: start?.advanced(by: range.lowerBound), len_bytes: range.count)
    }
    return inputs.withUnsafeBufferPointer { buffer in
      var ruleIndex: Int32 = -1
      guard
        let message = ghostty_config_set_links(
          config, buffer.baseAddress, buffer.count, &ruleIndex)
      else { return nil }
      let reason = String(cString: message)
      let index = Int(ruleIndex)
      guard index >= 0 else { return reason }
      let label = labels.indices.contains(index) ? labels[index] : "Custom link rule \(index + 1)"
      return "\(label) failed to register (\(reason))"
    }
  }
}
