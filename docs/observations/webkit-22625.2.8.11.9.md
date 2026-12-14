# WebKit canvas pages on a custom scheme, macOS 27.2.1

Measured on 2026-12-13, on macOS 27.2.1 (26B131) and WebKit 22625.2.8.11.9, with
`Tests/MusterMacTests/CanvasWebKitTests.swift`. Each test there loads a page in the shipped
`WKCanvasBrowser` with no window and repeats its row below in the Swift suite, so there are no
separate transcripts. Listeners and the one HTTP server were on 127.0.0.1. The earlier file,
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

## 5. Not measured

- `isSecureContext` for this origin, and so which APIs limited to secure contexts are missing.
- `WebSocket`, `EventSource` and `sendBeacon` from a page allowed the network.
- The sheets themselves, the file chooser, a right-click and a person's click on a link: each
  needs a key window, and the tests have none.
- DNS, as in the earlier file: a loopback listener cannot see a lookup.
- A Mac in system-wide Lockdown Mode, where a page allowed the network would still run under it.
