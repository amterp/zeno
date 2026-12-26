import AppKit
import SwiftUI

// A card's answers and reply field, and what became of sending them (Fencil
// `lua-ui-and-cli-surfaces`). The words and the pick stay in this app: Lua hears a submission and
// nothing typed before it, and a draft belongs to one card's generation and is never handed to
// the next.

/// What the person has written and picked in one card, and what became of sending it.
@MainActor
final class OverlayDraft: ObservableObject {
  enum Delivery: Equatable {
    case editing
    case pending
    /// Not delivered, with the publisher's or the host's reason.
    case refused(String)
    /// It may have reached the publisher, which went away before saying so.
    case uncertain(String)
    /// The card's generation ended before the words were delivered. They stay here to be
    /// copied or discarded, and are never sent anywhere.
    case orphaned
  }

  struct Payload: Equatable {
    var choice: String?
    var text: String?

    /// Byte for byte, as the daemon compares a retry with what it was first sent: Swift's own
    /// String equality takes canonically equivalent text, "é" and "e" with a combining accent,
    /// as equal, and a retry of either would reuse the other's id.
    static func == (a: Payload, b: Payload) -> Bool {
      a.choice.map { Array($0.utf8) } == b.choice.map { Array($0.utf8) }
        && a.text.map { Array($0.utf8) } == b.text.map { Array($0.utf8) }
    }
  }

  /// The card as it was last drawn, to draw its words again should it end somewhere else.
  var card: OverlayCardModel?

  /// The words, which cannot change while a submission of them is pending or orphaned.
  var text: String {
    get { written }
    set { if !isLocked { written = newValue } }
  }
  @Published private var written = ""
  @Published private(set) var pick: String?
  @Published private(set) var delivery: Delivery = .editing
  /// The id of the submission being sent or last refused, which an explicit retry of the same
  /// payload sends again.
  private(set) var submission: String?
  private var sent: Payload?
  var mint: () -> String = { UUID().uuidString.lowercased() }

  /// The choice picked, and the words when they are not all blank.
  var payload: Payload {
    let blank = text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    return Payload(choice: pick, text: blank ? nil : text)
  }

  var isLocked: Bool { delivery == .pending || delivery == .orphaned }
  var canSend: Bool { !isLocked && (payload.choice != nil || payload.text != nil) }
  /// Whether anything here would be lost with the card: words or a pick not delivered.
  var hasUnsent: Bool { !text.isEmpty || pick != nil }
  /// Whether the last send failed in a way an explicit retry may fix.
  var failed: Bool {
    switch delivery {
    case .refused, .uncertain: true
    default: false
    }
  }

  /// Picks `choice`, or takes it back when it is the one picked.
  func toggle(_ choice: String) {
    guard !isLocked else { return }
    pick = pick == choice ? nil : choice
  }

  /// The submission to send now, or nil when there is nothing to send or one is on its way. An
  /// explicit retry of exactly what failed reuses its id, so the publisher can tell it is the
  /// same; anything edited since is a new submission.
  func beginSubmit() -> Zeno_OverlaySubmit? {
    guard canSend else { return nil }
    let now = payload
    if !(failed && sent == now && submission != nil) { submission = mint() }
    sent = now
    delivery = .pending
    var submit = Zeno_OverlaySubmit()
    submit.submission = submission ?? ""
    if let choice = now.choice { submit.choice = choice }
    if let text = now.text { submit.text = text }
    return submit
  }

  /// Takes what the publisher's daemon said became of a submission of this draft.
  func receive(_ state: Zeno_OverlaySubmissionState, submission id: String, reason: String) {
    guard id == submission, delivery != .orphaned else { return }
    switch state {
    case .pending: delivery = .pending
    case .delivered:
      delivery = .editing
      written = ""
      pick = nil
      submission = nil
      sent = nil
    case .refused: delivery = .refused(reason)
    case .uncertain: delivery = .uncertain(reason)
    case .orphaned: delivery = .orphaned
    default: break
    }
  }

  /// The card cannot take this draft any more: it was replaced, withdrawn or answered elsewhere.
  func orphan() {
    delivery = .orphaned
  }

  /// What the person would want back from an orphaned draft: the words, and the answer picked
  /// when there were none.
  func unsentText(choices: [Zeno_OverlayCardChoice]) -> String {
    let picked = pick.flatMap { id in choices.first { $0.id == id }?.label }
    return [picked, text.isEmpty ? nil : text].compactMap { $0 }.joined(separator: "\n\n")
  }
}

/// Every card's draft, by card id, for the whole app. A card in a tab switched away from, or in
/// a tab moved to another window, is still live, and what was written in it waits for it there.
@MainActor
final class OverlayDrafts {
  static let shared = OverlayDrafts()
  var byCard: [String: OverlayDraft] = [:]
}

/// What a card's reply area asks of its host.
struct OverlayReplyActions {
  var submit: () -> Void = {}
  var copy: () -> Void = {}
  var discard: () -> Void = {}
  /// Escape with nothing being composed: the keyboard goes back where it was.
  var leave: () -> Void = {}
  /// Ends an input method's composition in the field holding the keyboard. False when nothing
  /// was being composed.
  var endComposition: () -> Bool = { false }
  /// Whether a key press is the chord that sends.
  var sends: (KeyPress) -> Bool = { _ in false }
}

/// What holds the keyboard inside a card's reply area.
enum OverlayReplyFocus: Hashable {
  case field
  case answer(Int)
}

/// A card's answers, reply field, submit button and the state of what it sent.
///
/// Answers are picked, never sent, by a click, Space or Return; the send chord or the submit
/// button sends. Tab and Shift-Tab walk the answers and come back to the field, and a digit is
/// only ever text.
struct OverlayReplyArea: View {
  let choices: [Zeno_OverlayCardChoice]
  let composer: Zeno_OverlayCardComposer?
  @ObservedObject var draft: OverlayDraft
  /// Whether this window answers the card. Another window draws its answers disabled.
  let answerable: Bool
  /// The send chord as drawn on a keycap.
  let chord: String
  let actions: OverlayReplyActions

  @FocusState private var focus: OverlayReplyFocus?
  @Environment(\.paneLook) private var look

  var body: some View {
    if draft.delivery == .orphaned {
      orphaned
    } else {
      VStack(alignment: .leading, spacing: 6) {
        if !choices.isEmpty {
          AnswerButtons(
            answers: choices.map(\.label), picked: pickedIndex,
            recommended: choices.firstIndex(where: \.recommended),
            enabled: answerable && !draft.isLocked, focus: $focus,
            focusing: { .answer($0) },
            onPick: { draft.toggle(choices[$0].id) },
            onTabOut: { back in
              if composer != nil {
                focus = .field
              } else {
                focus = .answer(back ? choices.count - 1 : 0)
              }
            }
          )
          .onKeyPress(phases: .down) { press in
            guard actions.sends(press) else { return .ignored }
            actions.submit()
            return .handled
          }
          .onExitCommand { actions.leave() }
        }
        HStack(alignment: .bottom, spacing: 6) {
          if let composer { field(composer) } else { Spacer(minLength: 0) }
          submitButton
        }
        outcome
      }
    }
  }

  private var pickedIndex: Int? {
    draft.pick.flatMap { id in choices.firstIndex { $0.id == id } }
  }

  private func field(_ composer: Zeno_OverlayCardComposer) -> some View {
    let sizing = (draft.text.isEmpty ? " " : draft.text) + (draft.text.hasSuffix("\n") ? " " : "")
    return Text(sizing)
      .font(.callout)
      // NSTextView's default lineFragmentPadding is 5 pt on each side, so match its wrap width.
      .padding(.horizontal, 5)
      .frame(maxWidth: .infinity, minHeight: 22, alignment: .topLeading)
      .fixedSize(horizontal: false, vertical: true)
      .frame(maxHeight: 88, alignment: .topLeading)
      .clipped()
      .opacity(0)
      .accessibilityHidden(true)
      .overlay {
        TextEditor(text: Binding(get: { draft.text }, set: { draft.text = $0 }))
          .font(.callout)
          .scrollContentBackground(.hidden)
          .onKeyPress(phases: .down) { press in
            // Escape while composing ends the composition and nothing else, as in a banner's reply.
            if press.key == .escape, actions.endComposition() { return .handled }
            if press.key == .tab, !choices.isEmpty, answerable, !draft.isLocked {
              focus = .answer(press.modifiers.contains(.shift) ? choices.count - 1 : 0)
              return .handled
            }
            guard actions.sends(press) else { return .ignored }
            actions.submit()
            return .handled
          }
          .onExitCommand { actions.leave() }
          .disabled(!answerable || draft.isLocked)
          .focused($focus, equals: .field)
          .accessibilityLabel(composer.placeholder.isEmpty ? "Reply" : composer.placeholder)
      }
      .padding(4)
      .background(look.raised)
      .clipShape(RoundedRectangle(cornerRadius: 6))
      .overlay(RoundedRectangle(cornerRadius: 6).strokeBorder(look.rule))
      .overlay(alignment: .topLeading) {
        if draft.text.isEmpty {
          Text(composer.placeholder.isEmpty ? "Reply" : composer.placeholder)
            .foregroundStyle(look.dimText)
            .padding(.horizontal, 9)
            .padding(.vertical, 4)
            .allowsHitTesting(false)
        }
      }
  }

  private var submitButton: some View {
    let label = composer.map { $0.submit.isEmpty ? "Send" : $0.submit } ?? "Submit"
    return Button(action: actions.submit) {
      HStack(spacing: 4) {
        Text(label)
        ChordCap(text: chord)
      }
      .opacity(draft.canSend && answerable ? 1 : 0.5)
    }
    .controlSize(.small)
    .disabled(!answerable || !draft.canSend)
    .help("\(label) (\(chord))")
    .accessibilityLabel(label)
  }

  @ViewBuilder private var outcome: some View {
    switch draft.delivery {
    case .pending:
      Text("Sending…").font(.caption).foregroundStyle(look.dimText)
    case .refused(let reason):
      failure("Not delivered: \(reason)", color: look.alert)
    case .uncertain(let reason):
      failure("May not have arrived: \(reason)", color: look.warning)
    case .editing, .orphaned:
      EmptyView()
    }
  }

  private func failure(_ said: String, color: Color) -> some View {
    HStack(alignment: .firstTextBaseline, spacing: 6) {
      Text(said)
        .font(.caption)
        .foregroundStyle(color)
        .fixedSize(horizontal: false, vertical: true)
      Spacer(minLength: 4)
      // Never resent on its own: the person decides, and an unchanged retry reuses its id.
      Button("Retry", action: actions.submit)
        .controlSize(.small)
        .disabled(!answerable || !draft.canSend)
    }
  }

  private var orphaned: some View {
    VStack(alignment: .leading, spacing: 6) {
      Text("This card is gone, so what you wrote was not sent.")
        .font(.caption)
        .foregroundStyle(look.warning)
        .fixedSize(horizontal: false, vertical: true)
      HStack(spacing: 6) {
        Spacer(minLength: 0)
        Button("Copy", action: actions.copy)
        Button("Discard", action: actions.discard)
      }
      .controlSize(.small)
    }
  }
}

/// Whether a key press is `binding`'s chord.
@MainActor
enum SendChord {
  static func matches(_ binding: Core.Binding?, _ press: KeyPress) -> Bool {
    binding?.matches(
      key: String(press.key.character), modifiers: BannerReplyField.flags(press.modifiers))
      ?? false
  }
}
