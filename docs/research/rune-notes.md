# Notes from Anomaly's Rune research

Engineering findings from [anomalyco/rune](https://github.com/anomalyco/rune) at commit
`e8b1d8b0aed3aaee7a94bbcfc8876cdeac0eebf1` (2026-12-18; MIT License, Copyright (c) 2026 Anomaly)
that apply to Zeno's macOS shell, UI verification, and future non-macOS shells. Drawn from Rune's
`research/`, `docs/memory.md`, `crates/rune-devtools`, and `crates/rune-shell`. Rune-specific
shader, `wgpu`, mobile, web, and component-kit internals are omitted.

Unlike `docs/observations/`, these are third-party notes rather than first-hand measurements
against Zeno's build. Each item below states whether Rune measured it directly or cited it from
another codebase or paper. Verify against Zeno before relying on a number or workaround.

## macOS frame pacing, display links, and Metal memory

- **ProMotion 30 Hz throttle on `CADisplayLink`** (cited from Makepad `macos_app.rs` in
  `research/11-platform-shells.md`). On macOS 14+, `NSView.displayLink(target:selector:)`
  adaptively throttles to 30 Hz (33.9 ms) when AppKit detects no native Core Animation layer
  animations. Query `window.screen.maximumFramesPerSecond` and pin `preferredFrameRateRange` (for
  example `(80, maxFps, maxFps)` or `(maxFps, maxFps, maxFps)`) while custom animations or gestures
  run.
- **Avoid tearing down `CVDisplayLink` on window close or display change** (cited from Zed
  `gpui_macos`, PR #32116, in `research/11-platform-shells.md`). Stopping and deallocating a
  `CVDisplayLink` races CoreVideo's background IO thread and triggers intermittent crashes inside
  `CVDisplayLink::runIOThread`. Prefer macOS 14+ `CADisplayLink` on the main run loop. If using
  `CVDisplayLink`, keep one immortal instance per `CGDirectDisplayID` with refcounted start/stop.
- **Sample animations at `targetTimestamp`, not wall-clock `now`** (cited from NVIDIA/UCSB IEEE CoG
  2024 in `research/15-research-motion-perception.md`). Frame-time variance around +-12 ms (one
  dropped 120 Hz frame) degrades perceived smoothness far more than average frame rate. Evaluating
  animation curves at `CADisplayLink.targetTimestamp` turns a missed frame into a one-frame
  temporal gap at the right position instead of a velocity hitch.
- **Do not let effects springs overshoot** (cited from Material 3 Expressive in
  `research/15-research-motion-perception.md`). Separate spatial motion (splits, slides) from
  effects channels (opacity, color, blur). Effects channels should settle without overshoot.
- **Keep 3 drawables on 60 Hz macOS main windows** (measured by Rune in `docs/memory.md`). Capping
  a 60 Hz main window's `CAMetalLayer` to 2 drawables (`maximumDrawableCount = 2`; `wgpu`
  `desired_maximum_frame_latency = 1`) stalls `nextDrawable()` for 11-14 ms and drops continuous
  trackpad scrolling to 30 Hz (33.3 ms). WindowServer holds one drawable through VSync scanout and
  compositor handoff while the next renders. Keep 3 drawables with `framebufferOnly = true` (AFBC
  compression) on main windows across all refresh rates; 2 drawables remains fine for auxiliary
  windows or during initial launch before scrolling begins.
- **Avoid `MTLBlitCommandEncoder` on steady Apple Silicon frames** (measured by Rune in
  `docs/memory.md`). Opening a blit encoder on steady frames reserves an unmapped ~42-135 MiB AGX
  blit pool in `phys_footprint`. Route steady-frame texture copies through `textureLoad` render
  passes if Zeno-owned Metal code needs them.

## macOS native backdrop views (`NSGlassEffectView` and `NSVisualEffectView`)

Measured by Rune on macOS 27 with 120 fps ScreenCaptureKit capture
(`research/26-system-material-sync.md`) or cited from Scrawl (`research/11-platform-shells.md`).

- **Sync native backdrop frames with `presentsWithTransaction`.** Moving an `NSGlassEffectView` or
  `NSVisualEffectView` beside a `CAMetalLayer` without `presentsWithTransaction = true` in the same
  `CATransaction` leaves the glass one frame ahead of the Metal edge on ~29% of moving frames (178
  of 605 frames off by >4 px unsynced vs. 26 of 1421 synced).
- **`waitUntilScheduled` alone can still leave a 1-frame lead.** WindowServer can apply the AppKit
  view frame in the transaction while showing the previous Metal drawable if GPU work has not
  finished before present. Waiting for GPU completion closed most remaining misses in Rune's runs,
  at the cost of tighter frame-time headroom.
- **`NSGlassEffectView` costs much more CPU to move than `NSVisualEffectView`.** Moving or changing
  the corner radius of `NSGlassEffectView` runs an internal SwiftUI layout pass (~0.8-2 ms per
  frame, vs. ~0.2 ms for `NSVisualEffectView` popover material). That CPU cost can push frames past
  half a 120 Hz period (4.2 ms) and trigger skipped frames.
- **Park glass views at alpha 0 instead of hiding them.** AppKit builds a glass view's backdrop
  layers on its first visible frame. Toggling `isHidden` from `true` to `false` flashes unrefracted
  for one frame; keeping the view unhidden at `alphaValue = 0` avoids the flash.
- **Check sublayer order.** AppKit can reorder native host sublayers relative to a `CAMetalLayer`;
  verify layer order when mixing backdrop hosts with Metal views.

## AppKit input, live resize, floating panels, and layout reflow

- **Interrupt inertial scroll momentum on `NSEventPhase.mayBegin`** (cited in
  `research/11-platform-shells.md`). Trackpad `scrollWheel` events separate physical finger `phase`
  from synthetic `momentumPhase`. Resting two fingers on the trackpad during an inertial flick
  sends `phase == .mayBegin` before movement starts; custom scroll or spring momentum should cancel
  there.
- **Keep hover active over unfocused windows and panels** (cited from Zed `gpui_macos` in
  `research/11-platform-shells.md`). Installing `NSTrackingArea` with `[.mouseMoved, .activeAlways,
  .inVisibleRect, .mouseEnteredAndExited]` keeps cursor shapes and link hovers accurate over
  non-key windows and floating panels.
- **Synchronous live resize with `CAMetalLayer`** (cited from Zed `gpui_macos` in
  `research/11-platform-shells.md`). Pausing the display link during `displayLayer:`, enabling
  `presentsWithTransaction = true`, rendering at the new size, and committing inside AppKit's
  resize transaction prevents torn edges during drag-resize.
- **Non-activating floating panels** (cited in `research/11-platform-shells.md`). For quick-access
  `NSPanel` windows, set `canBecomeKey = true` and `canBecomeMain = false`, and run an invisible
  warm-up layout and render pass at startup to avoid first-open hitch.
- **Hold landing width during animated panel slides** (cited from OpenCode Desktop in
  `research/18-desktop-timeline-motion.md` and `research/05-text-ime-a11y-layout.md`). Giving text
  rows their final landing width while a sidebar or split slides lets text wrap once instead of
  every frame. For animated single-line labels that do not need an ellipsis, a trailing horizontal
  alpha fade mask (16-24 px) avoids per-frame re-shaping and character popping.

## Headless UI verification and determinism

Distilled from `research/09-agent-native-and-perf-targets.md` (written as proposals),
`research/14-research-determinism-verification.md` (partially recalled from literature without web
checks), and the shipped tooling in `crates/rune-devtools/src/tooling/`.

- **Avoid golden-PNG assertions in CI on OS-rendered toolkits.** Screenshots drift across macOS
  point releases, font smoothing, scale factors, and GPU drivers. Keep CI gates on semantic trees
  and geometric invariants, which stay deterministic.
- **Retained-vs-fresh equivalence catches stale UI state cheaply.** Run a sequence of mutations or
  animations, then assert the settled layout tree matches a freshly built tree for the same final
  state. This catches stale caches and mid-animation layout leaks without enumerating every broken
  transition by hand.
- **Use offscreen contact sheets for agent visual self-review.** Tiling key widths, appearances,
  and animation timestamps into one PNG (Rune's `--strip`) lets an agent or reviewer inspect visual
  craft and contrast in one pass without turning pixels into a flaky CI gate.
- **App-level event logs beat OS record/replay on macOS.** Linux `rr` does not run on macOS or
  Apple Silicon. Recording user inputs, virtual clock ticks, and window metrics as a compact JSONL
  stream gives deterministic replay where OS-level tracing cannot.

## Notes for a future Linux or Windows shell

Relevant to kan `a_26BJbOvpb` (Linux shell feasibility) and `docs/mip/0001-portable-core.md`.

- **Thin per-OS shells vs. `winit`** (measured Oct 2026 in `research/11-platform-shells.md`).
  Rune's audit of `winit 0.31.0-beta.3` found missing document context in macOS `NSTextInputClient`
  and no `presentsWithTransaction` resize sync. Thin per-OS shells were similar in size
  (`gpui_macos` at 9.7k LOC vs. `winit-appkit` at 8.7k LOC) while handling IME, menus, clipboard,
  and drag-and-drop cleanly.
- **Underlay/overlay native-view slots beat general interleaved slicing** (cited from Flutter's
  `FlutterPlatformViewsController.mm` in `research/11-platform-shells.md`). Arbitrary N-layer
  interleaving between custom GPU chrome and native views (`libghostty`, WebView) requires
  intermediate full-screen render targets and touch-delay buffers. Explicit underlay/overlay slots
  with occlusion cutouts or hole-punching avoid those intermediate targets.
- **Wayland `wl_subsurface` limitation for GTK/WebKitGTK** (documented in
  `crates/rune-shell/src/native_view/mod.rs`). Rune's Linux `NativeView` hosts a synchronized
  `wl_subsurface` on the window's shared `wl_display`, which works only for same-connection
  renderers. GTK and WebKitGTK open their own `wl_display` and are unsupported in v1, and
  `wl_subsurface` hides whenever partially clipped or occluded. Any future Rust Linux shell for
  Zeno must solve how `libghostty` and a web view embed under Wayland before adopting a non-GTK
  host.
