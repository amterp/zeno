# WebKit canvas isolation on macOS 26.4.1

Measured on 2026-11-18, on macOS 26.4.1 (25E253) and WebKit 21624.1.16.11.4. The spike used
an accessory app with a non-persistent data store, a content rule list installed before
loading, and a navigation delegate that allowed only the host's initial document load.
Listeners on loopback counted HTTP requests, TCP connections, and UDP datagrams separately.
Run names below identify the evidence in the spike report, `report-4.md`. The repository keeps
these observations. The raw transcripts were not checked in because the gate has no spike driver.

## 1. Page scripts and network traffic

The spike tested the proposed rules with scripts on and off, using controls that reached
the listener. Protected runs observed each vector for 3 to 12 seconds. These are measurements
of the named fixtures on one OS release.

| Observation | Evidence in the spike report |
|---|---|
| The resource rules blocked the tested remote images, stylesheets, fonts, preloads, and media. The controls reached those endpoints. | Network results, `run-1/resources-strict`, `run-1/resources-off`, and `run-2/resources-control-off`. |
| The same rules blocked the tested fetch, XHR, EventSource, beacon, and WebSocket requests with scripts on. | Network results, `run-1/api-strict` and `run-4/ws-strict`, compared with their controls. |
| With scripts on, WebRTC sent a UDP datagram to the STUN listener. The scripts-off run recorded zero datagrams. | Network results, `run-1/rtc-strict` and `run-1/rtc-off`. |
| Clicking a plain HTTP link with scripts off opened a TCP connection even though the delegate canceled navigation. The listener saw no HTTP request. A document-start click handler that prevented the default action produced zero accepts in the fixture. | Link activation, `run-3/link-off` and `run-3/link-cancel-click-off`. |

The WebRTC result informed the decision to keep page scripts off. The link result informed
the shell's click interception. The shell also cancels navigation and opens allowed destinations
through the system when the person clicks them. The spike used loopback listeners and host-driven
clicks. It measured neither system DNS traffic nor interactive foreground activation.
See the [canvas web view decision](../../.fencil/decisions/canvas-web-view.toml) and the
[macOS browser implementation](../../Sources/MusterMac/WKCanvasBrowser.swift).

## 2. Rules must be installed before loading

Malformed rules returned `WKErrorDomain 6` and the probe recorded `NO_LOAD`. A deliberate
late install let the first image request reach the listener. The same page produced zero
accepts when the probe waited for the compiled rules to be installed before starting the
load. Evidence comes from the spike report's rule-list readiness section, `smoke-gui.log`
and `run-2/resources-pending`.

## 3. Keyboard routing

The test window saw Cmd-W before WebKit. It consumed the chord while Down and Space reached
the page and scrolled it. The host identified a mouse-down over the view in the inactive
window. A direct Copy action reached the focused test view. The foreground Cmd-C chord and
pasteboard contents remained unverified. Evidence comes from the keyboard routing section,
`run-4/keys.log`, `run-4/keys-off.log`, and `keys-appkit-key-window.log`.

## 4. Rendering time and memory

Three fresh app processes each created five web views with page scripts off. The views shared
one non-persistent data store and used compiled rules. The stopwatch stopped when the new
page color appeared in a WebKit snapshot. The measurement excludes daemon and SSH reads and
physical display presentation. The machine was running other jobs under the job scheduler.
Evidence comes from the cost section, `bench-steady-1.log` through `bench-steady-3.log` and
`bench-summary.txt`.

| Operation | Samples | Median | Range |
|---|---:|---:|---:|
| First web view in a fresh process | 3 | 249 ms | 239–630 ms |
| Additional web view in the same process | 12 | 55 ms | 53–60 ms |
| Replace a 100,000-byte HTML page | 36 | 53 ms | 51–59 ms |

Each view had a separate WebContent process. Median WebContent footprint was 11.00 MiB for
one view and 53.63 MiB summed across five views. The footprint totals exclude the app, GPU,
and networking processes. Evidence comes from the same three raw benchmark runs and their
computed summary.

## 5. What a page can start without a click

Measured the same day, after the canvas view was built, with the shipped `WKCanvasBrowser`
compiled unchanged into a scratch host and the policy the core ships: loads from `data`, `blob`
and `about`, scripts off, links to `http`, `https` and `mailto`. Each row was one page, a fresh
listener on 127.0.0.1 and a fresh port, observed for 3 seconds (5 for the delayed refresh). A TCP
accept counted as a connection whether or not a request followed. The control column is the same
page in a web view with no rule list and a delegate that allows everything, to show the fixture
could reach the listener. The screen was locked, so clicks were `HTMLElement.click()` run from the
host and Return was a key event sent through the window.

| Page construct | Shipped view | Control |
|---|---|---|
| `<meta http-equiv="refresh">`, at 0 s and at 2 s | 0, 0 | 1, 1 |
| A form submitted by its button, by Return, and through `formaction` | 0, 0, 0 | 1, 1, 1 |
| `<link rel>`: preconnect, preload, modulepreload, stylesheet | 0 each | 1 each |
| `<link rel>`: dns-prefetch, prefetch, prerender, icon | 0 each | 0 each |
| A clicked link with `ping`, a relative link under `<base href>`, an `<area>` | 0, 0, 0 | 3, 1, 2 |
| `iframe`, `object`, `embed`, video poster, `audio`, `img srcset`, image input, `@import`, CSS background, `@font-face`, SVG `image` | 0 each | 1 each |
| SVG `use` | 0 | 0 |

A refresh, a form submission and a frame each reached the navigation delegate and were canceled,
and none opened a connection. A canceled link click is the one navigation that did: with the rule
list and the canceling delegate but without the document-start click handler, each of the three
link rows opened one TCP connection and sent no request, as section 1 found. A control row that
reads 0 shows nothing either way; dns-prefetch in particular cannot be seen from a loopback listener.

Two alternatives were measured and not built. A `Content-Security-Policy` meta element first in the
head (`default-src data: blob:`, `form-action 'none'`, `base-uri 'none'`), in the control view,
stopped forms, `ping`, `base` and every subresource, and did not stop a refresh, a link navigation
or a preconnect hint. A sandboxed `srcdoc` frame holding the document cannot be used with scripts
off: WebKit never loaded a `srcdoc` document while `allowsContentJavaScript` was false, with or
without the `sandbox` attribute.

Not measured: scrolling by arrow keys and Space, and what Copy puts on the pasteboard, with the
window key. The window cannot become key while the screen is locked. The transcripts were not
checked in.

## 6. Page scripts under Lockdown Mode

Measured on 2026-12-09, on the same macOS 26.4.1 (25E253), first with a scratch probe built by
Xcode 26.2 and then with `Tests/MusterMacTests/CanvasWebKitTests.swift`, which runs the shipped
`WKCanvasBrowser` with scripts on and repeats the network rows below in the Swift suite.

`WKWebpagePreferences.isLockdownModeEnabled`, available since macOS 13, and
`securityRestrictionMode`, new in macOS 26.4, are one setting. Setting either to lockdown made
the other read back as lockdown (`isLockdownModeEnabled` true, `securityRestrictionMode` 2).
Either way the page had no `RTCPeerConnection`, no `WebAssembly` and no WebGL context, and its
inline script still ran. The shell sets `isLockdownModeEnabled`, because the newer name compiles
only against the macOS 26.4 SDK and the Xcode this repository builds with ships the 26.2 SDK.

With scripts on and Lockdown Mode set, one page tried each of these against a listener on
127.0.0.1, then waited half a second more. Three runs each saw no TCP connection and no UDP
datagram. A web view with no rule list reached the same kind of listener from an `<img>`.

| Page construct | Connections and datagrams |
|---|---|
| A stylesheet, a preconnect hint, a `<script src>` and an `<img>` | 0 |
| `fetch`, `XMLHttpRequest`, `WebSocket`, `EventSource` and `sendBeacon` | 0 |
| An `iframe` with a URL, and one with `srcdoc` | 0; the shell refused both loads |
| A form's `submit()`, `window.open`, a scripted `a.click()` and setting `location.href` | 0 |
| `RTCPeerConnection` with a STUN server on the UDP listener | 0; the constructor is undefined |

The navigation delegate refuses every frame load, `about:srcdoc` included, so no script runs in
a frame. A loopback listener cannot see DNS. Whether WebKit looks up a host that a page names,
through a `dns-prefetch` hint or a refused navigation, was not measured, and nothing in the rule
list or Lockdown Mode is known to stop it.
