import Foundation

/// How this app upgrades itself, worked out at launch for `Startup.upgrade_command`.
public enum Upgrading {
  public enum Plan: Equatable {
    case run(String)
    case refused(String)
  }

  private static let installedApp = "/Applications/Muster.app"

  static func plan(
    bundle: URL?,
    isExecutable: (String) -> Bool,
    resolve: (URL) -> String = resolved
  ) -> Plan {
    guard let bundle else {
      return .refused(
        "Muster was not upgraded: this one runs from an unknown place, which is not an app "
          + "bundle. A build from a checkout is upgraded by pulling and building it again.")
    }
    let running = resolve(bundle)
    guard URL(fileURLWithPath: running).pathExtension == "app" else {
      return .refused(
        "Muster was not upgraded: this one runs from \(running), which is not an app bundle. "
          + "A build from a checkout is upgraded by pulling and building it again.")
    }
    guard running == installedApp else {
      return .refused(
        "Muster was not upgraded: this one runs from \(running), not \(installedApp), so the "
          + "release installer would not upgrade it in place. Upgrade from \(installedApp), or "
          + "rebuild a checkout.")
    }
    let resources = URL(fileURLWithPath: installedApp).appendingPathComponent("Contents/Resources")
    for script in ["install-release", "install-main"] {
      let url = resources.appendingPathComponent(script)
      let expected = url.standardizedFileURL.path
      guard isExecutable(expected), resolve(url) == expected else {
        return .refused(
          "Muster was not upgraded: \(expected) is missing or not executable in this bundle. "
            + "Only a packaged release at \(installedApp) carries the release installer; "
            + "install a release with tools/install-release or rebuild from a checkout.")
      }
    }
    return .run("'\(installedApp)/Contents/Resources/install-release' --yes")
  }

  public static func here() -> Plan {
    let files = FileManager.default
    return plan(
      bundle: Bundle.main.bundleURL,
      isExecutable: { path in
        var directory: ObjCBool = false
        return files.fileExists(atPath: path, isDirectory: &directory)
          && !directory.boolValue
          && files.isExecutableFile(atPath: path)
      },
      resolve: resolved)
  }

  private static func resolved(_ url: URL) -> String {
    url.resolvingSymlinksInPath().standardizedFileURL.path
  }
}
