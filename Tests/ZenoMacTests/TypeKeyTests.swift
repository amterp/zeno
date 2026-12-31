import AppKit
import Testing

@testable import ZenoMac

@MainActor
private func key(
  _ characters: String, code: UInt16, modifiers: NSEvent.ModifierFlags = .option,
  repeated: Bool = false
) -> NSEvent {
  NSEvent.keyEvent(
    with: .keyDown, location: .zero, modifierFlags: modifiers, timestamp: 0, windowNumber: 0,
    context: nil, characters: characters, charactersIgnoringModifiers: characters,
    isARepeat: repeated, keyCode: code)!
}

/// A core whose pane's type takes `code` when it is offered.
private func recorder(taking code: String) -> RecordingDispatcher {
  RecordingDispatcher { request in
    guard case .keyDown(let down) = request.payload else { return nil }
    let taken = down.beforeInputMethod && down.key.key == code
    return .keyHandled(
      .with {
        $0.toType = taken
        $0.toPane = !down.beforeInputMethod
      })
  }
}

@MainActor
private func surfaceView(_ recorder: RecordingDispatcher) -> SurfaceView {
  seam(recorder)
  let view = SurfaceView(frame: NSRect(x: 0, y: 0, width: 100, height: 100))
  view.attach(typeable: true)
  return view
}

@MainActor
private func presses(_ recorder: RecordingDispatcher) -> [Zeno_KeyDown] {
  recorder.requests.compactMap {
    if case .keyDown(let down) = $0.payload { down } else { nil }
  }
}

@Test(
  "a key the pane's type takes is not given to the input method or to the pane's program",
  .ownsTheSeam)
@MainActor func aTypesKeyIsOfferedFirst() {
  let recorder = recorder(taking: "KeyE")
  let view = surfaceView(recorder)
  view.typeTakesKeys = true
  // ⌥E starts an accent when the input method sees it.
  view.keyDown(with: key("´", code: 0x0E))
  #expect(presses(recorder).map(\.beforeInputMethod) == [true])
  #expect(!view.hasMarkedText())

  // A reload that declares no keys leaves the one held with the type.
  view.typeTakesKeys = false
  view.keyDown(with: key("´", code: 0x0E, repeated: true))
  #expect(presses(recorder).map(\.beforeInputMethod) == [true, true])
}

@Test(
  "a key the pane's type leaves goes on as any key does, and none is offered without a type",
  .ownsTheSeam)
@MainActor func aKeyTheTypeLeavesGoesOn() {
  let recorder = recorder(taking: "KeyE")
  let view = surfaceView(recorder)
  view.keyDown(with: key("j", code: 0x26, modifiers: []))
  #expect(presses(recorder).map(\.beforeInputMethod) == [false])
  view.typeTakesKeys = true
  view.keyDown(with: key("j", code: 0x26, modifiers: []))
  #expect(presses(recorder).map(\.beforeInputMethod) == [false, true, false])
}

@Test("a type's key held as another pane takes the keyboard never reaches that pane", .ownsTheSeam)
@MainActor func aTypesKeyIsHeldAcrossPanes() {
  let recorder = recorder(taking: "KeyE")
  let typed = surfaceView(recorder)
  let plain = SurfaceView(frame: typed.frame)
  plain.attach(typeable: true)
  typed.typeTakesKeys = true
  typed.keyDown(with: key("´", code: 0x0E))
  plain.keyDown(with: key("´", code: 0x0E, repeated: true))
  #expect(presses(recorder).map(\.beforeInputMethod) == [true, true])
  #expect(!plain.hasMarkedText())

  plain.setMarkedText(
    "に", selectedRange: NSRange(location: 1, length: 0),
    replacementRange: NSRange(location: NSNotFound, length: 0))
  plain.keyDown(with: key("´", code: 0x0E, repeated: true))
  #expect(presses(recorder).map(\.beforeInputMethod) == [true, true, true])
  #expect(plain.hasMarkedText())
  plain.unmarkText()

  plain.keyDown(with: key("j", code: 0x26, modifiers: []))
  #expect(presses(recorder).last?.beforeInputMethod == false)
}
