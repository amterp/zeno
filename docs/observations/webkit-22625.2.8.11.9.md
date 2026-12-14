# WebKit canvas pages on a custom scheme, macOS 27.2.1

Measured on 2026-12-13, on macOS 27.2.1 (26B131) and WebKit 22625.2.8.11.9, with
`Tests/MusterMacTests/CanvasWebKitTests.swift`. Each test there loads a page in the shipped
`WKCanvasBrowser` with no window and repeats its row below in the Swift suite, so there are no
separate transcripts. Sections 9 to 11 were measured the next day. Listeners and the one HTTP
server were on 127.0.0.1. The earlier file,
[webkit-21624.1.16.11.4.md](webkit-21624.1.16.11.4.md), covers pages loaded from a string.

## 1. A page served from `muster-canvas://<pane-id>/`

The shell registers a `WKURLSchemeHandler` for `muster-canvas` and navigates to
`muster-canvas://p1w3r07bsd/`. The handler answers that URL once with the page.

| Question | Measured |
|---|---|
| `location.origin` | `muster-canvas://p1w3r07bsd` |
| `document.URL` | `muster-canvas://p1w3r07bsd/` |
| `localStorage.setItem` then `getItem`, on a non-persistent data store | returns the value; nothing throws |
| `fetch("/other")` and `fetch(location.href)` from the page | reach the handler; both get its 404 |
| `fetch("muster-canvas://another-pane/")` from the page | rejects with `TypeError`; the handler's 404 is never seen |
| The `Origin` header a loopback HTTP server sees on a `fetch` from the page | `muster-canvas://p1w3r07bsd` |

The server answered with `Access-Control-Allow-Origin: *`, and the page read the response.

## 2. The scheme under Lockdown Mode and the content rules

With `isLockdownModeEnabled` set and a rule list that blocks every URL except those starting
`muster-canvas:`, `data:`, `blob:` or `about:`, the main document loaded from the scheme handler
and its inline script ran. The page still had no `WebAssembly` and no `RTCPeerConnection`.

The probe from section 6 of the earlier file ran again from this origin, with an image and a
frame at `muster-canvas://another-pane/` added. Its listeners saw no TCP connection and no UDP
datagram. A page with scripts off that named a listener in a stylesheet, a script, an image, a
frame and a link also reached nothing, whether the shell was told the page was HTML, Markdown or
an image.

## 3. Navigations

| Page does | What the navigation delegate sees | Result |
|---|---|---|
| A click on `<a href="#target">` | a main-frame action for the shown URL plus the fragment | allowed; `location.hash` becomes `#target` and nothing loads |
| A click on `<a href="">` | nothing: the shell's click script cancels it | the page is not reloaded |
| `location.href = "http://127.0.0.1:<port>/early"` in a script during parsing, scripts under Lockdown Mode | a main-frame action, which the shell cancels | no connection; elements after the script are missing from the document; a later link click still reaches no listener |
| `location.href = "http://127.0.0.1:<port>/away"` in a page allowed the network | a main-frame action, which the shell cancels | the page stays; `document.URL` is unchanged |

The third row is the case the earlier fix for `form.submit()` during load guarded: a navigation
canceled while the page is still parsing. Here it did not cost the page its click handling.

## 4. A page allowed the network

With no rule list and Lockdown Mode not set, a page loaded an image and a frame from the loopback
server and fetched from it. A `srcdoc` frame ran its script. `typeof WebAssembly` was `object`,
`HTMLFormElement.prototype.submit` was native, and a file input was enabled.
`isLockdownModeEnabled` read back false.

A page load does not finish until its images and frames are answered: `didFinish` did not arrive
while the test server left those requests waiting.

`alert`, `confirm` and `prompt` in an inline script each reached the UI delegate in order, and the
page received what the delegate answered.

## 5. The connection WebKit makes for a link before the navigation is decided

When a link is activated, WebKit opens a TCP connection to its server before the navigation
delegate is asked, and keeps it when the delegate cancels. No HTTP request follows. The content
rule list and Lockdown Mode do not stop it. Canceling the click in a listener does, which is what
the shell's click script is for, but these clicks never reach a listener on the window:

| Click | Why the window's listener misses it |
|---|---|
| a script calls `click()` on an `<a>` that is not in the document | the event has no path to the window |
| a link in a closed shadow root, clicked by a script or a person; with scripts off, one in `<template shadowrootmode="closed">` | the event's path hides the link |
| a link clicked after `document.open()`, or after `document.write()` once the page has loaded | reopening removes every listener on the window, in every script world; the shell's script puts its own back when WebKit runs it again (section 9) |

Each gave one accepted connection on a loopback listener in three runs of three, with the data
store `WKWebsiteDataStore.nonPersistent()`. The first two rows gave the same at the commit before
the custom scheme, so they do not come from it. These runs used the shell's `WKCanvasBrowser`
built into a scratch app; the suite does not hold them.

A data store made from the private `_WKWebsiteDataStoreConfiguration`
(`initNonPersistentConfiguration`, then `-[WKWebsiteDataStore _initWithConfiguration:]`) with
`allowsServerPreconnect` set to false gave no connection in every row, three runs of three, and
the same store with the switch left true gave one, so the switch is what stops it. The delegate
still saw and refused each navigation. The page loaded from `muster-canvas://`, and
`localStorage` worked, as with the public store. `CanvasWebKitTests` holds the zero for the
scripted rows.

Reopening also removes listeners from `performance`. It leaves those on `visualViewport`, which
both script worlds share, so a script in the page's world can tell the shell's script, in its
own world, to listen again.

Whether the connection is preceded by a DNS lookup, and whether the switch stops that too, was
not measured.

## 6. A reply handler in the page's world

For a page allowed the network, the shell registers a `WKScriptMessageHandlerWithReply` in
`WKContentWorld.page` and adds a user script there with `forMainFrameOnly: true`. The page held a
`srcdoc` frame and a frame loaded from a `data:` URL.

| Question | Measured |
|---|---|
| What `postMessage` on the handler returns | a Promise |
| The reply handler is called with a dictionary and no error | the Promise resolves with an object holding its keys; an `NSNumber` arrives as a number and `NSNull` as `null` |
| The reply handler is called with an error string | the Promise rejects with an `Error` whose `message` is that string |
| The user script in the two frames | absent from both |
| The handler in the two frames | present in both: `window.webkit.messageHandlers.<name>` can be called from each |
| `frameInfo` of a message from the main frame | `isMainFrame` true; `securityOrigin` has protocol `muster-canvas` and host the pane id |
| `frameInfo` of a message from the `srcdoc` frame | `isMainFrame` false; `securityOrigin` is the page's own |
| `frameInfo` of a message from the `data:` frame | `securityOrigin` is not the page's: the shell's check of protocol and host fails |
| A script in the `srcdoc` frame calls a function of `parent` | runs as the page's own script; a message it sends has `isMainFrame` true |
| A page under Lockdown Mode, or with scripts off, where the handler was not registered | `window.webkit.messageHandlers.<name>` is `undefined` |
| A one-megabyte string as a message's field | arrives whole |

## 7. A page loaded from the web, with an identified data store

`Tests/MusterMacTests/CanvasURLWebKitTests.swift` loads `http://127.0.0.1:<port>/` pages from a
listener the test starts, in a web view whose configuration has
`WKWebsiteDataStore(forIdentifier:)`, no scheme handler, no user script and no message handler.

| Question | Measured |
|---|---|
| Where an identified store is kept | `~/Library/WebKit/<bundle id>/WebsiteDataStore/<uuid>/`; under `swift test` the bundle id's place is taken by the process name, `swiftpm-testing-helper`. The public API gives no way to choose the directory |
| A cookie set through one web view, read by a later one on the same identifier | sent with the later request |
| The same after `removeData(ofTypes: allWebsiteDataTypes(), modifiedSince: .distantPast)` | not sent |
| `WKWebsiteDataStore.remove(forIdentifier:)` while a web view on that store is alive | fails, `Data store is in use`; it succeeds once the web view has been released |
| `window.webkit.messageHandlers.<name>` with no handler registered | `undefined` |
| A click on `<a target="_blank">` | `decidePolicyFor` is asked with a nil `targetFrame`; cancelling it and loading the request in the same web view shows the page, and `createWebViewWith` is not needed |
| `window.open(url)` from `callAsyncJavaScript` | `createWebViewWith` is called; returning nil after loading the request in the same web view shows the page there |
| A click on `<a download>` | `shouldPerformDownload` is true on the navigation action |
| A response of `application/zip`, and one with `Content-Disposition: attachment` | `canShowMIMEType` is false for the first; cancelling either in `decidePolicyFor navigationResponse` leaves the shown page in place and ends the navigation with `WebKitErrorDomain` 102 |
| A script sets `location` to a `file:` URL | nothing happens, and the delegate is not asked |
| A click on a `mailto:` link | `decidePolicyFor` is asked once, in the main frame |
| A form posted to an address, read in `decidePolicyFor` | `action.request` has the method and the body: canceling it and loading that request at another address sends both there (`redirectedFormKeepsItsBody`) |
| An `https:` address whose certificate nothing vouches for, with no authentication-challenge delegate | `didFailProvisionalNavigation` with `NSURLErrorDomain`; the TLS handshake ends before any request is sent (`untrustedCertificate`) |
| A load of a port nothing listens on | `didFailProvisionalNavigation` with `NSURLErrorDomain`; `reload()` afterwards reloads the page still shown, not the address that failed |

## 8. Not measured

- Whether a message an inline script sends while the page loads reaches the handler before
  `didFinish`. The shell takes the token of a load still pending, so either order works.
- Which APIs limited to secure contexts this origin has. `isSecureContext` read true in the
  scratch app; no test holds it.
- `WebSocket`, `EventSource` and `sendBeacon` from a page allowed the network.
- The sheets themselves, the file chooser, a right-click and a person's click on a link: each
  needs a key window, and the tests have none.
- DNS, as in the earlier file: a loopback listener cannot see a lookup.
- A Mac in system-wide Lockdown Mode, where a page allowed the network would still run under it.
- A URL canvas in a real window: a Cmd-click, and where the store lands
  for the bundled app, which is inferred from the path measured under `swift test`.
- WebKit's own context menu on a web page. The shell removes the items whose identifier starts
  `WKMenuItemIdentifierDownload` as the menu opens; whether those are all of the menu's ways to
  download, and whether one would pass a navigation decision, was not measured.
- Whether a script's `a.click()` on a link arrives as `linkActivated`. The shell does not rely
  on it: a URL canvas's page opens no link of another scheme, whoever clicked.

## 9. A document the page reopens

A page reopens its document with `document.open()`, or by calling `document.write()` once the
document has loaded. The window and both script worlds' globals stay as they were.

| Question | Measured | Test |
|---|---|---|
| The listeners on `window` | removed, in the page's world and in the shell's | `reopenedDocumentKeepsItsListeners` |
| The document-start user scripts | run again, each in its own world, with that world's globals from the first run still set | `scriptErrorsAreReportedAfterReopening` |
| The same when the page calls an `open` and a `write` it took from an empty frame's document | the scripts run again in the page's document all the same | `documentReopenedThroughAFrameKeepsItsListeners` |

A user script therefore has to run twice without failing. One that declares a top-level `const`,
or redefines a property it made unchangeable, throws on its second run, and the throw arrives at
the window as the page's own `Script error.`. A second set of listeners makes every later event
arrive twice.

`documentReopenedThroughAFrameKeepsItsListeners` fails when the shell's document script does
nothing on its second run, which is how the re-run was told apart from the shell's own signal on
`visualViewport` (section 5): a borrowed `open` never sends that signal.

## 10. A frame with no address

`<iframe>` with no `src` and no `srcdoc`, appended by a script, on a page kept off the network
with scripts on.

| Question | Measured | Test |
|---|---|---|
| Whether the frame has a document at once | yes, at `about:blank`, in the same task that appended it | `emptyFrameLinksAreIntercepted` |
| What the navigation delegate sees | one action for `about:blank` in the frame; canceling it leaves the frame its document | `documentReopenedThroughAFrameKeepsItsListeners` |
| User scripts added with `forMainFrameOnly: false` | run in that document before the appending script goes on: the frame's `HTMLFormElement.prototype.submit` is already the shell's replacement, and a click on a link in the frame is already canceled by the shell's listener | `emptyFrameSubmitDoesNotBreakListeners`, `emptyFrameLinksAreIntercepted` |
| The same after the page writes into the frame's document, with or without `open()` first | the same | `emptyFrameLinksAreIntercepted` |
| `submit` taken from the frame's window and called on a form of the page while the page loads | does nothing; the page's click handling and its `DOMContentLoaded` listener stay | `emptyFrameSubmitDoesNotBreakListeners` |

Each of these tests fails when the shell's two scripts are added with `forMainFrameOnly: true`.
An earlier note in the project's board said an empty frame gets no user script. That was not
reproduced on this WebKit with the scripts added for every frame.

WebKit's Cocoa classes offer no switch to inject into a frame's first empty document: none of
`WKPreferences`, `WKWebViewConfiguration`, `WKUserContentController` or `WKUserScript` has a
selector naming one. `forMainFrameOnly: false` is what decides it.

## 11. Script failures as a page's window sees them

| Question | Measured | Test |
|---|---|---|
| `isTrusted` on an `error` event WebKit raised for an uncaught exception | true | `webKitsOwnRejectionEventsAreUntrusted` |
| `isTrusted` on an `unhandledrejection` event WebKit raised | false, so it cannot be told from one a script dispatched | `webKitsOwnRejectionEventsAreUntrusted` |
| An exception a built-in throws when a script calls it at its top level, as `JSON.parse("{")` alone in a `<script>` | the event's message is `Script error.`, with no line, as for a script from another origin | `scriptErrorsAreReported` |
| The same built-in called from inside a function of the script | the real message and line | `scriptErrorsAreReported` |
| A script in the document that does not parse | an `error` event whose `error` is a `SyntaxError` with no stack | `scriptErrorsAreReported` |
| A script the page adds to itself that does not parse | the same, with the adding script's stack | `scriptErrorsAreReported` |
