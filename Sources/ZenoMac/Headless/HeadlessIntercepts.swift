import AppKit

/// Replaces the AppKit methods through which this process could reach the person, for a headless
/// Zeno only.
///
/// Replaced on AppKit's classes rather than checked for at each of Zeno's calls, so that AppKit's
/// own calls and any added later are covered too.
///
/// Once a pair is exchanged, calling `headlessX` runs AppKit's original `x`. So nothing here
/// calls another `headless` method except to reach an original on purpose.
@MainActor
enum HeadlessIntercepts {
  private static var installed = false

  static func install() {
    guard !installed else { return }
    installed = true
    for (original, replacement) in windowMethods {
      exchange(NSWindow.self, original, replacement)
    }
    // Not one of `windowMethods`, because a panel rightly has an answer of its own.
    exchange(
      NSWindow.self, #selector(getter: NSWindow.canBecomeMain),
      #selector(getter: NSWindow.headlessCanBecomeMain))
    // Nor this, which Zeno's windows extend: theirs run first and end in this one.
    exchange(
      NSWindow.self, #selector(NSWindow.sendEvent(_:)),
      #selector(NSWindow.headlessSendEvent(_:)))
    exchange(
      NSView.self, #selector(NSView.beginDraggingSession(with:event:source:)),
      #selector(NSView.headlessBeginDraggingSession(with:event:source:)))
    exchange(
      NSView.self, #selector(NSView.rightMouseDown(with:)),
      #selector(NSView.headlessRightMouseDown(with:)))
    exchange(
      NSMenu.self, #selector(NSMenu.popUp(positioning:at:in:)),
      #selector(NSMenu.headlessPopUp(positioning:at:in:)))
    exchangeClass(
      NSMenu.self, #selector(NSMenu.popUpContextMenu(_:with:for:)),
      #selector(NSMenu.headlessPopUpContextMenu(_:with:for:)))
    exchangeClass(
      NSMenu.self, #selector(NSMenu.popUpContextMenu(_:with:for:with:)),
      #selector(NSMenu.headlessPopUpContextMenu(_:with:for:with:)))
    exchange(
      NSAlert.self, #selector(NSAlert.beginSheetModal(for:completionHandler:)),
      #selector(NSAlert.headlessBeginSheetModal(for:completionHandler:)))
    exchange(
      NSAlert.self, #selector(NSAlert.runModal), #selector(NSAlert.headlessRunModal))
    exchangeClass(
      NSPasteboard.self, #selector(getter: NSPasteboard.general),
      #selector(getter: NSPasteboard.headlessGeneral))
    exchangeClass(
      NSPasteboard.self, #selector(NSPasteboard.init(name:)),
      #selector(NSPasteboard.headlessNamed(_:)))
    keepPrivateMenusClosed()
    for (original, replacement) in openingMethods {
      exchange(NSWorkspace.self, original, replacement)
    }
    for (original, replacement) in inputReadings {
      exchangeClass(NSEvent.self, original, replacement)
    }
    exchange(NSSound.self, #selector(NSSound.play), #selector(NSSound.headlessPlay))
    exchange(NSCursor.self, #selector(NSCursor.set), #selector(NSCursor.headlessSet))
    exchangeClass(
      NSCursor.self, #selector(NSCursor.setHiddenUntilMouseMoves(_:)),
      #selector(NSCursor.headlessSetHiddenUntilMouseMoves(_:)))
  }

  static let windowMethods: [(Selector, Selector)] = [
    (
      #selector(NSWindow.makeKeyAndOrderFront(_:)),
      #selector(NSWindow.headlessMakeKeyAndOrderFront(_:))
    ),
    (#selector(NSWindow.orderFront(_:)), #selector(NSWindow.headlessOrderFront(_:))),
    (
      #selector(NSWindow.orderFrontRegardless),
      #selector(NSWindow.headlessOrderFrontRegardless)
    ),
    (#selector(NSWindow.orderBack(_:)), #selector(NSWindow.headlessOrderBack(_:))),
    (#selector(NSWindow.orderOut(_:)), #selector(NSWindow.headlessOrderOut(_:))),
    (
      #selector(NSWindow.order(_:relativeTo:)),
      #selector(NSWindow.headlessOrder(_:relativeTo:))
    ),
    (#selector(NSWindow.makeKey), #selector(NSWindow.headlessMakeKey)),
    (#selector(NSWindow.makeMain), #selector(NSWindow.headlessMakeMain)),
    (#selector(NSWindow.close), #selector(NSWindow.headlessClose)),
    (
      #selector(NSWindow.addChildWindow(_:ordered:)),
      #selector(NSWindow.headlessAddChildWindow(_:ordered:))
    ),
    (
      #selector(NSWindow.removeChildWindow(_:)),
      #selector(NSWindow.headlessRemoveChildWindow(_:))
    ),
    (
      #selector(NSWindow.beginSheet(_:completionHandler:)),
      #selector(NSWindow.headlessBeginSheet(_:completionHandler:))
    ),
    (
      #selector(NSWindow.beginCriticalSheet(_:completionHandler:)),
      #selector(NSWindow.headlessBeginCriticalSheet(_:completionHandler:))
    ),
    (
      NSSelectorFromString("endSheet:"), #selector(NSWindow.headlessEndSheet(_:))
    ),
    (
      NSSelectorFromString("endSheet:returnCode:"),
      #selector(NSWindow.headlessEndSheet(_:returnCode:))
    ),
    (#selector(NSWindow.toggleFullScreen(_:)), #selector(NSWindow.headlessToggleFullScreen(_:))),
    (#selector(NSWindow.miniaturize(_:)), #selector(NSWindow.headlessMiniaturize(_:))),
    (#selector(NSWindow.performDrag(with:)), #selector(NSWindow.headlessPerformDrag(with:))),
    (#selector(getter: NSWindow.isVisible), #selector(getter: NSWindow.headlessIsVisible)),
    (#selector(getter: NSWindow.isKeyWindow), #selector(getter: NSWindow.headlessIsKeyWindow)),
    (#selector(getter: NSWindow.isMainWindow), #selector(getter: NSWindow.headlessIsMainWindow)),
    (
      #selector(getter: NSWindow.occlusionState),
      #selector(getter: NSWindow.headlessOcclusionState)
    ),
    (#selector(getter: NSWindow.childWindows), #selector(getter: NSWindow.headlessChildWindows)),
    (#selector(getter: NSWindow.parent), #selector(getter: NSWindow.headlessParent)),
    (#selector(getter: NSWindow.sheets), #selector(getter: NSWindow.headlessSheets)),
    (
      #selector(getter: NSWindow.attachedSheet),
      #selector(getter: NSWindow.headlessAttachedSheet)
    ),
    (#selector(getter: NSWindow.isSheet), #selector(getter: NSWindow.headlessIsSheet)),
    (#selector(getter: NSWindow.sheetParent), #selector(getter: NSWindow.headlessSheetParent)),
    (
      #selector(getter: NSWindow.backingScaleFactor),
      #selector(getter: NSWindow.headlessBackingScaleFactor)
    ),
    (
      #selector(getter: NSWindow.mouseLocationOutsideOfEventStream),
      #selector(getter: NSWindow.headlessMouseLocationOutsideOfEventStream)
    ),
  ]

  /// What AppKit reads off the person's own mouse and keyboard, whichever app they are using.
  static let inputReadings: [(Selector, Selector)] = [
    (
      #selector(getter: NSEvent.mouseLocation), #selector(getter: NSEvent.headlessMouseLocation)
    ),
    // By name, since an event has a property spelled the same.
    (
      NSSelectorFromString("modifierFlags"), #selector(getter: NSEvent.headlessModifierFlags)
    ),
    (
      #selector(getter: NSEvent.pressedMouseButtons),
      #selector(getter: NSEvent.headlessPressedMouseButtons)
    ),
  ]

  static let openingMethods: [(Selector, Selector)] = [
    (NSSelectorFromString("openURL:"), #selector(NSWorkspace.headlessOpen(_:))),
    (
      NSSelectorFromString("openURL:configuration:completionHandler:"),
      #selector(NSWorkspace.headlessOpen(_:configuration:completionHandler:))
    ),
    (
      NSSelectorFromString("openURLs:withApplicationAtURL:configuration:completionHandler:"),
      #selector(NSWorkspace.headlessOpen(_:withApplicationAt:configuration:completionHandler:))
    ),
    (
      NSSelectorFromString("openApplicationAtURL:configuration:completionHandler:"),
      #selector(NSWorkspace.headlessOpenApplication(at:configuration:completionHandler:))
    ),
  ]

  /// Replaces what a web page's `<select>` and a pop-up button call to open their menus: private
  /// methods of the object behind an `NSMenu`, which none of its public ones pass through. They
  /// wait for a choice, so the menu is left closed rather than handed to `HeadlessScreen`.
  private static func keepPrivateMenusClosed() {
    let stayClosed: @convention(block) (AnyObject) -> Bool = { _ in
      Headless.swallowed("popup_menu", ["answered": "nothing chosen"])
      return false
    }
    let closed = imp_implementationWithBlock(stayClosed)
    let methods = privateMenuMethods()
    guard !methods.isEmpty else {
      fatalError("headless: found no private menu methods, so nothing would keep them off screen")
    }
    for method in methods { method_setImplementation(method, closed) }
  }

  static func privateMenuMethods() -> [Method] {
    let behind = NSMenu().perform(NSSelectorFromString("_menuImpl"))?.takeUnretainedValue()
    var type: AnyClass? = object_getClass(behind)
    var found: [Method] = []
    while let current = type {
      var count: UInt32 = 0
      let list = class_copyMethodList(current, &count)
      defer { free(list) }
      found += (0..<Int(count)).compactMap { list?[$0] }.filter {
        let name = NSStringFromSelector(method_getName($0))
        return ["popUpMenu:", "_popUpMenu", "_popUpContextMenu"].contains(where: name.hasPrefix)
      }
      type = class_getSuperclass(current)
    }
    return found
  }

  private static func exchange(_ type: AnyClass, _ original: Selector, _ replacement: Selector) {
    guard let from = class_getInstanceMethod(type, original),
      let to = class_getInstanceMethod(type, replacement)
    else { fatalError("headless: \(type) has no \(original), so nothing would keep it off screen") }
    method_exchangeImplementations(from, to)
  }

  private static func exchangeClass(
    _ type: AnyClass, _ original: Selector, _ replacement: Selector
  ) {
    guard let from = class_getClassMethod(type, original),
      let to = class_getClassMethod(type, replacement)
    else { fatalError("headless: \(type) has no \(original), so nothing would keep it off screen") }
    method_exchangeImplementations(from, to)
  }
}

extension NSWindow {
  private var screenStandIn: HeadlessScreen { .shared }

  @objc fileprivate func headlessMakeKeyAndOrderFront(_ sender: Any?) {
    screenStandIn.front(self)
    screenStandIn.makeKey(self)
  }
  @objc fileprivate func headlessOrderFront(_ sender: Any?) { screenStandIn.front(self) }
  @objc fileprivate func headlessOrderFrontRegardless() { screenStandIn.front(self) }
  @objc fileprivate func headlessOrderBack(_ sender: Any?) { screenStandIn.back(self) }
  @objc fileprivate func headlessOrderOut(_ sender: Any?) { screenStandIn.out(self) }
  @objc fileprivate func headlessOrder(_ place: OrderingMode, relativeTo other: Int) {
    switch place {
    case .out: screenStandIn.out(self)
    case .below: screenStandIn.back(self)
    default: screenStandIn.front(self)
    }
  }
  @objc fileprivate func headlessMakeKey() { screenStandIn.makeKey(self) }
  @objc fileprivate func headlessMakeMain() { screenStandIn.makeKey(self) }
  @objc fileprivate func headlessClose() {
    // Taken off first: closing can release the window.
    screenStandIn.closed(self)
    headlessClose()
  }

  @objc fileprivate func headlessAddChildWindow(
    _ child: NSWindow, ordered place: OrderingMode
  ) { screenStandIn.add(child, to: self, ordered: place) }
  @objc fileprivate func headlessRemoveChildWindow(_ child: NSWindow) {
    screenStandIn.remove(child, from: self)
  }
  @objc fileprivate var headlessChildWindows: [NSWindow]? {
    let children = screenStandIn.children(of: self)
    return children.isEmpty ? nil : children
  }
  @objc fileprivate var headlessParent: NSWindow? { screenStandIn.parent(of: self) }

  @objc fileprivate func headlessBeginSheet(
    _ sheet: NSWindow, completionHandler: ((NSApplication.ModalResponse) -> Void)?
  ) { screenStandIn.begin(sheet, on: self, ended: completionHandler) }
  @objc fileprivate func headlessBeginCriticalSheet(
    _ sheet: NSWindow, completionHandler: ((NSApplication.ModalResponse) -> Void)?
  ) { screenStandIn.begin(sheet, on: self, isCritical: true, ended: completionHandler) }
  @objc fileprivate func headlessEndSheet(_ sheet: NSWindow) {
    screenStandIn.end(sheet, returning: .stop)
  }
  @objc fileprivate func headlessEndSheet(
    _ sheet: NSWindow, returnCode: NSApplication.ModalResponse
  ) { screenStandIn.end(sheet, returning: returnCode) }
  @objc fileprivate var headlessSheets: [NSWindow] {
    screenStandIn.sheets.filter { $0.host === self }.map(\.sheet)
  }
  @objc fileprivate var headlessAttachedSheet: NSWindow? { screenStandIn.sheet(on: self) }
  @objc fileprivate var headlessIsSheet: Bool { screenStandIn.host(of: self) != nil }
  @objc fileprivate var headlessSheetParent: NSWindow? { screenStandIn.host(of: self) }

  @objc fileprivate func headlessToggleFullScreen(_ sender: Any?) {
    Headless.swallowed("full_screen", ["window": title])
  }
  @objc fileprivate func headlessMiniaturize(_ sender: Any?) {
    Headless.swallowed("minimize", ["window": title])
  }
  @objc fileprivate func headlessPerformDrag(with event: NSEvent) {
    Headless.swallowed("window_drag", ["window": title])
  }

  @objc fileprivate var headlessIsVisible: Bool { screenStandIn.shows(self) }
  @objc fileprivate var headlessIsKeyWindow: Bool { screenStandIn.key === self }
  @objc fileprivate var headlessIsMainWindow: Bool { screenStandIn.main === self }
  /// AppKit's rule, which it otherwise applies to what the window server is showing.
  @objc fileprivate var headlessCanBecomeMain: Bool {
    screenStandIn.shows(self) && !styleMask.isDisjoint(with: [.titled, .resizable])
  }
  @objc fileprivate var headlessOcclusionState: OcclusionState {
    screenStandIn.shows(self) ? .visible : []
  }
  /// A Retina display's, whatever is attached, so pictures compare from one machine to another.
  /// Off the main actor, since AppKit may have a view draw on another thread.
  @objc nonisolated fileprivate var headlessBackingScaleFactor: CGFloat { 2 }

  @objc fileprivate var headlessMouseLocationOutsideOfEventStream: NSPoint {
    convertPoint(fromScreen: screenStandIn.pointer)
  }

  /// AppKit drops a mouse event for a window the window server is not showing.
  @objc fileprivate func headlessSendEvent(_ event: NSEvent) {
    if !HeadlessPointer.deliver(event, in: self) { headlessSendEvent(event) }
  }
}

// None of these is on the main actor, since AppKit's own may be called on any thread.
extension NSEvent {
  @objc fileprivate class var headlessMouseLocation: NSPoint {
    HeadlessScreen.input.withLock { $0.pointer }
  }
  @objc fileprivate class var headlessModifierFlags: ModifierFlags {
    HeadlessScreen.input.withLock { $0.heldModifiers }
  }
  @objc fileprivate class var headlessPressedMouseButtons: Int {
    HeadlessScreen.input.withLock { $0.pressedButtons }
  }
}

extension NSView {
  /// What AppKit's own does, with the menu recorded: a view with a menu opens it, and one with
  /// none passes the press on.
  @objc fileprivate func headlessRightMouseDown(with event: NSEvent) {
    guard let menu = menu(for: event) else {
      nextResponder?.rightMouseDown(with: event)
      return
    }
    HeadlessScreen.shared.open(menu, at: convert(event.locationInWindow, from: nil), in: self)
  }

  @objc fileprivate func headlessBeginDraggingSession(
    with items: [NSDraggingItem], event: NSEvent, source: NSDraggingSource
  ) -> NSDraggingSession {
    HeadlessDrag.begin(items, source: source)
  }
}

extension NSMenu {
  @objc @MainActor fileprivate func headlessPopUp(
    positioning item: NSMenuItem?, at location: NSPoint, in view: NSView?
  ) -> Bool {
    HeadlessScreen.shared.open(self, at: location, in: view)
    return false
  }

  @objc @MainActor fileprivate class func headlessPopUpContextMenu(
    _ menu: NSMenu, with event: NSEvent, for view: NSView
  ) {
    HeadlessScreen.shared.open(menu, at: view.convert(event.locationInWindow, from: nil), in: view)
  }

  @objc @MainActor fileprivate class func headlessPopUpContextMenu(
    _ menu: NSMenu, with event: NSEvent, for view: NSView, with font: NSFont?
  ) {
    HeadlessScreen.shared.open(menu, at: view.convert(event.locationInWindow, from: nil), in: view)
  }
}

extension NSAlert {
  /// AppKit's alert ends its sheet through private calls, so its buttons are pointed at this
  /// process's own and end it here.
  @objc fileprivate func headlessBeginSheetModal(
    for host: NSWindow, completionHandler: ((NSApplication.ModalResponse) -> Void)?
  ) {
    layout()
    let answers = AlertAnswers(sheet: window)
    if buttons.isEmpty { addButton(withTitle: "OK") }
    for (index, button) in buttons.enumerated() {
      button.tag = NSApplication.ModalResponse.alertFirstButtonReturn.rawValue + index
      button.target = answers
      button.action = #selector(AlertAnswers.answer(_:))
    }
    HeadlessScreen.shared.begin(window, on: host) { [self] response in
      // Both are held until the answer: nothing else keeps an alert or its buttons' target.
      withExtendedLifetime((self, answers)) { completionHandler?(response) }
    }
  }

  @objc fileprivate func headlessRunModal() -> NSApplication.ModalResponse {
    Headless.swallowed("alert", ["title": messageText, "text": informativeText])
    return .cancel
  }
}

@MainActor
private final class AlertAnswers: NSObject {
  private let sheet: NSWindow

  init(sheet: NSWindow) { self.sheet = sheet }

  @objc func answer(_ sender: NSButton) {
    HeadlessScreen.shared.end(sheet, returning: NSApplication.ModalResponse(sender.tag))
  }
}

extension NSPasteboard {
  /// This process's stand-in for a pasteboard every app shares.
  private class func standIn(_ name: NSPasteboard.Name) -> NSPasteboard {
    let own = "dev.zeno.headless.\(ProcessInfo.processInfo.processIdentifier).\(name.rawValue)"
    return headlessNamed(NSPasteboard.Name(own))
  }

  @objc fileprivate class var headlessGeneral: NSPasteboard { standIn(.general) }

  @objc fileprivate class func headlessNamed(_ name: NSPasteboard.Name) -> NSPasteboard {
    let shared: [NSPasteboard.Name] = [.general, .find, .drag, .font, .ruler]
    return shared.contains(name) ? standIn(name) : headlessNamed(name)
  }
}

extension NSWorkspace {
  @objc fileprivate func headlessOpen(_ url: URL) -> Bool {
    Headless.swallowed("open_url", ["url": url.absoluteString])
    return true
  }

  @objc fileprivate func headlessOpen(
    _ url: URL, configuration: OpenConfiguration,
    completionHandler: ((NSRunningApplication?, Error?) -> Void)?
  ) {
    Headless.swallowed("open_url", ["url": url.absoluteString])
    completionHandler?(nil, nil)
  }

  @objc fileprivate func headlessOpen(
    _ urls: [URL], withApplicationAt application: URL, configuration: OpenConfiguration,
    completionHandler: ((NSRunningApplication?, Error?) -> Void)?
  ) {
    Headless.swallowed(
      "open_url",
      [
        "url": urls.map(\.absoluteString).joined(separator: " "), "application": application.path,
      ])
    completionHandler?(nil, nil)
  }

  @objc fileprivate func headlessOpenApplication(
    at url: URL, configuration: OpenConfiguration,
    completionHandler: ((NSRunningApplication?, Error?) -> Void)?
  ) {
    Headless.swallowed("open_application", ["application": url.path])
    completionHandler?(nil, nil)
  }
}

extension NSSound {
  @objc fileprivate func headlessPlay() -> Bool {
    Headless.swallowed("sound", ["name": name ?? "(unnamed)"])
    return true
  }
}

extension NSCursor {
  @objc fileprivate func headlessSet() {}
  @objc fileprivate class func headlessSetHiddenUntilMouseMoves(_ hidden: Bool) {}
}
