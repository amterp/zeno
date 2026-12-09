import AppKit
import Testing

@testable import MusterMac

@Suite("the title bar takes the agent list's color")
@MainActor
struct WindowLookTests {
  @Test("a theme's word on dark or light wins, and the painted color decides when it says none")
  func resolves() {
    let navy = RGB(hex: "#21252b")!
    let cream = RGB(hex: "#e6e9ef")!
    #expect(
      WindowLook.resolve(declaredDark: true, sidebar: navy)
        == WindowLook(dark: true, titlebar: navy))
    #expect(WindowLook.resolve(declaredDark: nil, sidebar: navy).dark == true)
    #expect(WindowLook.resolve(declaredDark: nil, sidebar: cream).dark == false)
    #expect(
      WindowLook.resolve(declaredDark: nil, sidebar: nil)
        == WindowLook(dark: nil, titlebar: nil), "an unpainted list follows the system")
  }

  @Test("each built-in theme's sidebar is on the side of the middle its theme declares")
  func builtInThemesAgree() {
    let declared = [("#21252b", true), ("#16161e", true), ("#e6e9ef", false)]
    for (hex, dark) in declared {
      #expect(WindowLook.resolve(declaredDark: nil, sidebar: RGB(hex: hex)).dark == dark, "\(hex)")
    }
  }

  @Test("the config in force paints the title bar, and a reload repaints it")
  func followsTheConfig() {
    defer { adoptChrome(Core.read(Muster_Appearance())) }
    var dark = Muster_Appearance()
    dark.background = "#282c34"
    dark.foreground = "#abb2bf"
    dark.themedSidebar = true
    dark.sidebarColors.background = "#21252b"
    dark.dark = true
    adoptChrome(Core.read(dark))
    #expect(WindowLook.current == WindowLook(dark: true, titlebar: RGB(hex: "#21252b")))

    var light = Muster_Appearance()
    light.background = "#eff1f5"
    light.foreground = "#4c4f69"
    light.themedSidebar = true
    light.dark = false
    adoptChrome(Core.read(light))
    #expect(WindowLook.current == WindowLook(dark: false, titlebar: RGB(hex: "#eff1f5")))

    adoptChrome(Core.read(Muster_Appearance()))
    #expect(WindowLook.current == WindowLook(dark: nil, titlebar: nil))
  }

  @Test("applying it changes the title bar's color and appearance and moves nothing")
  func appliesWithoutMovingTheContent() throws {
    let window = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: 400, height: 300),
      styleMask: [.titled, .closable, .resizable, .miniaturizable], backing: .buffered,
      defer: true)
    let before = window.contentLayoutRect

    WindowLook(dark: true, titlebar: RGB(hex: "#21252b")).apply(to: window)
    #expect(window.titlebarAppearsTransparent)
    #expect(window.titlebarSeparatorStyle == .none)
    #expect(window.appearance?.name == .darkAqua)
    #expect(window.backgroundColor.usingColorSpace(.sRGB).map { RGB($0).hex } == "#21252b")
    #expect(window.contentLayoutRect == before)
    #expect(!window.styleMask.contains(.fullSizeContentView))

    WindowLook(dark: false, titlebar: RGB(hex: "#eff1f5")).apply(to: window)
    #expect(window.appearance?.name == .aqua)

    WindowLook(dark: nil, titlebar: nil).apply(to: window)
    #expect(window.appearance == nil)
    #expect(window.backgroundColor == .windowBackgroundColor)
  }
}
