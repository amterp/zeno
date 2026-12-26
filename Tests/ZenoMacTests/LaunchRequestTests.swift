import Testing

@testable import ZenoMac

// What a command line means. The bare case is the one that matters: it is what double-clicking
// an app sends, and it used to mean a window that renders and drops every keystroke.

@Test("no arguments opens the window, rather than checking the renderer")
func bareLaunchOpens() {
  #expect(launchRequest(arguments: []) == .open)
}

@Test("a pane id starts the keyboard there")
func aPaneIsNamed() {
  #expect(launchRequest(arguments: ["w1:p1"]) == .pane("w1:p1"))
}

@Test("the renderer check is still reachable, behind its flag")
func theRendererCheckHasAFlag() {
  // The only thing that separates "the renderer works" from "the daemon works". Losing it
  // would mean debugging the two together forever.
  #expect(launchRequest(arguments: ["--renderer-check"]) == .rendererCheck)
}

@Test("a flag Zeno does not read is refused, not ignored")
func anUnknownFlagIsRefused() {
  // A mistyped flag that opened an ordinary window would look exactly like one that worked.
  #expect(launchRequest(arguments: ["--render-check"]) == .unknown("--render-check"))
}

@Test("help does not ask the running app for a window")
func helpDoesNotLaunch() {
  #expect(launchRequest(arguments: ["--help"]) == .help)
  #expect(launchRequest(arguments: [Headless.flag, "--home", "/tmp/somewhere", "-h"]) == .help)
  #expect(handOver(arguments: ["--help"]) == nil)
}

@Test("a launch option cannot consume the next flag as its value")
func aLaunchOptionNeedsAValue() {
  #expect(launchRequest(arguments: ["--window"]) == .missingValue("--window"))
  #expect(launchRequest(arguments: ["--home", "--typo"]) == .missingValue("--home"))
}

@Test("an extra flag after a pane or renderer check is refused")
func anUnknownFlagAfterTheRequestIsRefused() {
  #expect(launchRequest(arguments: ["p1", "--typo"]) == .unknown("--typo"))
  #expect(launchRequest(arguments: ["--renderer-check", "--typo"]) == .unknown("--typo"))
}

@Test("an extra word after a pane is refused")
func anExtraWordIsRefused() {
  #expect(launchRequest(arguments: ["p1", "p2"]) == .unknown("p2"))
}

@Test("the process serial number from Launch Services does not pick a launch")
func launchServicesCanStillOpenTheApp() {
  #expect(launchRequest(arguments: ["-psn_0_1234"]) == .open)
  #expect(launchRequest(arguments: ["-psn_0_1234", "--typo"]) == .unknown("--typo"))
  #expect(launchRequest(arguments: ["-psn_typo"]) == .unknown("-psn_typo"))
}

@Test("a window somebody asked for says so, and still opens")
func aFreshWindowIsStillAnOrdinaryLaunch() {
  // Both options describe how the launch was arranged rather than what it should do, so a
  // window opened by `zeno window new` still means "show whatever the daemons hold". A
  // `--fresh` that reached the request would read as a flag Zeno does not know, and the
  // window would refuse to open at all.
  #expect(launchIsFresh(arguments: ["--fresh", "--home", "/tmp/somewhere"]))
  #expect(launchRequest(arguments: ["--fresh", "--home", "/tmp/somewhere"]) == .open)
  #expect(launchHome(arguments: ["--fresh", "--home", "/tmp/somewhere"]) == "/tmp/somewhere")
}

@Test("a headless launch opens the same window, unshown")
func aHeadlessLaunchIsStillAnOrdinaryLaunch() {
  #expect(launchRequest(arguments: [Headless.flag]) == .open)
  #expect(launchRequest(arguments: ["--home", "/tmp/somewhere", Headless.flag]) == .open)
}

@Test("a launch from the Dock is not one somebody asked for")
func anOrdinaryLaunchIsNotFresh() {
  // The difference decides where the window starts, so the default has to be the launch
  // nobody flagged: that one comes back onto the tabs it was left on.
  #expect(!launchIsFresh(arguments: []))
  #expect(!launchIsFresh(arguments: ["--home", "/tmp/somewhere"]))
}

@Test("a closed window reopened onto a tab is still an ordinary launch")
func aReopenedWindowIsStillAnOrdinaryLaunch() {
  // What going to a closed window's tab from another window passes (kan a_2Mhi0EZlv). Both are
  // about how the launch is arranged, so neither may reach the request and read as a flag Zeno
  // does not know.
  let arguments = ["--window", "window-2", "--show", "t1w3r07bsd", "--home", "/tmp/somewhere"]
  #expect(launchRequest(arguments: arguments) == .open)
  #expect(launchWindow(arguments: arguments) == "window-2")
  #expect(launchShow(arguments: arguments) == "t1w3r07bsd")
  #expect(launchHome(arguments: arguments) == "/tmp/somewhere")
}

@Test("a plain launch reopens every window, and a launch told what to be opens one")
func onlyAPlainLaunchReopensEveryWindow() {
  // mip/0006-one-process.md, section 4: quitting is not closing, so the Dock, Spotlight and a
  // double-click come back to every window. Anything that said which window to be means that one.
  #expect(launchReopensEveryWindow(arguments: [], environment: [:]))
  #expect(launchReopensEveryWindow(arguments: ["--home", "/tmp/somewhere"], environment: [:]))
  #expect(!launchReopensEveryWindow(arguments: [freshFlag], environment: [:]))
  #expect(!launchReopensEveryWindow(arguments: ["--window", "window-2"], environment: [:]))
  #expect(!launchReopensEveryWindow(arguments: ["p1w3r07bsd"], environment: [:]))
  #expect(!launchReopensEveryWindow(arguments: ["--renderer-check"], environment: [:]))
  #expect(!launchReopensEveryWindow(arguments: [], environment: ["ZENO_STATE": ""]))
}

@Test("a second launch asks the running app for what it was launched to be")
func aSecondLaunchHandsOverWhatItWasLaunchedToBe() {
  // mip/0006-one-process.md, section 5: with the app already running, a launch opens nothing of
  // its own. One that asked for nothing in particular means any window will do.
  #expect(
    handOver(arguments: []) == Core.WindowAsked(name: "", show: "", fresh: false, any: true))
  #expect(
    handOver(arguments: [freshFlag, "--home", "/tmp/somewhere"])
      == Core.WindowAsked(name: "", show: "", fresh: true))
  #expect(
    handOver(arguments: ["--window", "window-2", "--show", "t1w3r07bsd"])
      == Core.WindowAsked(name: "window-2", show: "t1w3r07bsd", fresh: false))
  #expect(
    handOver(arguments: ["p1w3r07bsd"])
      == Core.WindowAsked(name: "", show: "p1w3r07bsd", fresh: false, any: true))
  #expect(handOver(arguments: ["--renderer-check"]) == nil)
  #expect(handOver(arguments: ["--nonsense"]) == nil)
}
