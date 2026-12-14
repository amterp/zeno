import GhosttyKit

public enum SurfaceLink: Equatable, Sendable {
  case url(OpenedLink)
  case custom(CustomLinkMatch)
}

public struct CustomLinkMatch: Equatable, Sendable {
  /// Zero-based position in the ordered pattern list.
  public let ruleIndex: Int
  public let text: String
  /// Starts at capture one. An unmatched group is nil.
  public let captures: [String?]

  init(_ match: ghostty_link_match_s) {
    self.ruleIndex = Int(match.rule_index)
    self.text = linkText(match.text) ?? ""
    self.captures = UnsafeBufferPointer(
      start: match.captures, count: Int(match.capture_count)
    ).map(linkText)
  }
}

func linkText(_ bytes: ghostty_link_bytes_s) -> String? {
  guard let pointer = bytes.ptr else { return nil }
  return String(
    decoding: UnsafeRawBufferPointer(start: pointer, count: Int(bytes.len_bytes)), as: UTF8.self)
}

@MainActor
func registerCustomLinkPatterns(_ patterns: [String], in config: ghostty_config_t) -> String? {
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
      return ruleIndex < 0
        ? reason : "Custom link rule \(ruleIndex + 1) failed to register (\(reason))"
    }
  }
}
