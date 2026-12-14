import CryptoKit
import Foundation
import WebKit

/// The website data every URL canvas of one install shares: cookies, local storage, caches.
///
/// WebKit keeps an identified store under `~/Library/WebKit/<bundle id>/WebsiteDataStore/<id>`
/// and lets an app choose the identifier but not the directory, so the identifier is derived
/// from the install's home: two installs on one machine never read each other's cookies.
struct CanvasWebsiteData: Equatable, Sendable {
  let identifier: UUID

  /// This install's, or nil where there is no home to name it by.
  static let install: CanvasWebsiteData? = musterHome().map {
    CanvasWebsiteData(identifier: identifier(forHome: $0.resolvingSymlinksInPath().path))
  }

  static func identifier(forHome path: String) -> UUID {
    var bytes = Array(
      SHA256.hash(data: Data("muster canvas website data\n\(path)".utf8)).prefix(16))
    // Marked as a name-based UUID, so it is one a UUID parser accepts.
    bytes[6] = (bytes[6] & 0x0f) | 0x50
    bytes[8] = (bytes[8] & 0x3f) | 0x80
    return UUID(
      uuid: (
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
      ))
  }

  @MainActor var store: WKWebsiteDataStore { WKWebsiteDataStore(forIdentifier: identifier) }

  /// Removes every record of every type, for every site.
  @MainActor
  func clear() async {
    await store.removeData(
      ofTypes: WKWebsiteDataStore.allWebsiteDataTypes(), modifiedSince: .distantPast)
  }
}
