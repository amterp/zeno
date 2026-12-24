import Foundation
import Testing

@testable import ZenoMac

@Suite("upgrading through the bundled release installer")
struct UpgradingTests {
  struct Machine {
    var executables: Set<String> = [
      "/Applications/Zeno.app/Contents/Resources/install-release",
      "/Applications/Zeno.app/Contents/Resources/install-bundle",
    ]
    var symlinks: [String: String] = [:]

    func plan(_ bundle: String?) -> Upgrading.Plan {
      Upgrading.plan(
        bundle: bundle.map { URL(fileURLWithPath: $0) },
        isExecutable: { executables.contains($0) },
        resolve: { url in
          let standardized = url.standardizedFileURL.path
          return symlinks[standardized] ?? standardized
        })
    }
  }

  @Test("the packaged release at /Applications/Zeno.app runs its bundled installer with --yes")
  func packagedReleaseUpgrades() {
    #expect(
      Machine().plan("/Applications/Zeno.app")
        == .run("'/Applications/Zeno.app/Contents/Resources/install-release' --yes"))
  }

  @Test("a headless Zeno never replaces the app it runs from")
  func headlessIsRefused() {
    let plan = Upgrading.plan(
      bundle: URL(fileURLWithPath: "/Applications/Zeno.app"), isHeadless: true,
      isExecutable: { _ in true }, resolve: \.path)
    #expect(refusal(plan).contains("headless"))
  }

  @Test("launching /Applications/Zeno.app through a symlink still upgrades it")
  func symlinkToCanonicalAppUpgrades() {
    var machine = Machine()
    machine.symlinks["/Users/a/Desktop/Zeno.app"] = "/Applications/Zeno.app"
    #expect(
      machine.plan("/Users/a/Desktop/Zeno.app")
        == .run("'/Applications/Zeno.app/Contents/Resources/install-release' --yes"))
  }

  @Test("a symlink at /Applications/Zeno.app pointing elsewhere is refused")
  func symlinkAtCanonicalPathIsRefused() {
    var machine = Machine()
    machine.symlinks["/Applications/Zeno.app"] = "/src/zeno/.build/zeno.app"
    let refused = refusal(machine.plan("/Applications/Zeno.app"))
    #expect(refused.contains("/src/zeno/.build/zeno.app"))
    #expect(refused.contains("/Applications/Zeno.app"))
  }

  @Test("a build run from a checkout is not an app, and says so")
  func aBuildIsNotAnApp() {
    let refused = refusal(Machine().plan("/src/zeno/.build/debug"))
    #expect(refused.contains("/src/zeno/.build/debug"))
    #expect(refused.contains("not an app bundle"))
  }

  @Test("an unknown bundle location is refused")
  func anUnknownBundleIsRefused() {
    let refused = refusal(Machine().plan(nil))
    #expect(refused.contains("an unknown place"))
    #expect(refused.contains("not an app bundle"))
  }

  @Test("a checkout's bundle beside /Applications/Zeno.app is not upgraded in its place")
  func aCheckoutsBundleIsRefused() {
    let refused = refusal(Machine().plan("/src/zeno/.build/zeno.app"))
    #expect(refused.contains("/Applications/Zeno.app"))
    #expect(refused.contains("/src/zeno/.build/zeno.app"))
  }

  @Test("an app copy outside /Applications/Zeno.app is refused")
  func anUnrelatedAppPathIsRefused() {
    let refused = refusal(Machine().plan("/Users/a/Applications/Zeno.app"))
    #expect(refused.contains("/Users/a/Applications/Zeno.app"))
    #expect(refused.contains("/Applications/Zeno.app"))
  }

  @Test("a bundle without install-release is refused and names what is missing")
  func missingInstallReleaseIsRefused() {
    var machine = Machine()
    machine.executables.remove("/Applications/Zeno.app/Contents/Resources/install-release")
    let refused = refusal(machine.plan("/Applications/Zeno.app"))
    #expect(refused.contains("/Applications/Zeno.app/Contents/Resources/install-release"))
  }

  @Test("a bundle without install-bundle is refused and names what is missing")
  func missingInstallBundleIsRefused() {
    var machine = Machine()
    machine.executables.remove("/Applications/Zeno.app/Contents/Resources/install-bundle")
    let refused = refusal(machine.plan("/Applications/Zeno.app"))
    #expect(refused.contains("/Applications/Zeno.app/Contents/Resources/install-bundle"))
  }

  @Test("a bundled script symlinked outside the bundle is refused")
  func symlinkedBundledScriptIsRefused() {
    var machine = Machine()
    machine.symlinks["/Applications/Zeno.app/Contents/Resources/install-release"] =
      "/tmp/other-installer"
    let refused = refusal(machine.plan("/Applications/Zeno.app"))
    #expect(refused.contains("/Applications/Zeno.app/Contents/Resources/install-release"))
  }

  private func refusal(_ plan: Upgrading.Plan) -> String {
    guard case .refused(let why) = plan else {
      Issue.record("expected a refusal, got \(plan)")
      return ""
    }
    #expect(why.hasPrefix("Zeno was not upgraded: "))
    return why
  }
}
