-- The page the tour's demo agent opens as an HTML canvas. Its slider works on its own; its reply
-- button runs `tour.canvas_reply` and its two Widen buttons run `tour.canvas_resize` through
-- `window.zeno`, which a page has only under `canvas_policy = "unrestricted"`, so under any other
-- policy the page says to use Skip instead.

local M = {}

M.title = "Auth Refresh Audit"

local template = [=[<!doctype html>
<html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>Auth Refresh Audit</title>
<style>
:root { color-scheme: light dark; --fg: #1d1f23; --dim: #646b78; --bg: #fff; --card: #f1f2f5;
  --accent: #4f46e5; --ok: #15803d; --warn: #b45309; --bad: #b91c1c; }
@media (prefers-color-scheme: dark) { :root { --fg: #e6e8ec; --dim: #9aa1ad; --bg: #17191e;
  --card: #23262d; --accent: #8b8ff8; --ok: #4ade80; --warn: #fbbf24; --bad: #f87171; } }
body { margin: 0; padding: clamp(8px, 4vw, 16px); font: 13px/1.45 -apple-system, system-ui, sans-serif;
  background: var(--bg); color: var(--fg); overflow-wrap: anywhere; }
h1 { font-size: 16px; margin: 0 0 2px; }
.sub { margin: 0 0 12px; color: var(--dim); }
.stats { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(100%, 76px), 1fr));
  gap: 6px; margin-bottom: 12px; }
.stat { background: var(--card); border-radius: 8px; padding: 8px; }
.stat b { display: block; font-size: 18px; }
.stat span { color: var(--dim); font-size: 11px; }
label { display: flex; flex-wrap: wrap; justify-content: space-between; gap: 2px 8px;
  font-weight: 600; margin-bottom: 6px; }
input[type=range] { box-sizing: border-box; display: block; width: 100%; margin: 0;
  accent-color: var(--accent); }
.meter { height: 8px; border-radius: 4px; background: var(--card); overflow: hidden;
  margin: 10px 0 4px; }
.meter i { display: block; height: 100%; width: 25%; background: var(--ok); }
.dim { color: var(--dim); font-size: 12px; }
button { box-sizing: border-box; margin-top: 10px; min-width: 0; width: 100%; padding: 8px 10px;
  overflow-wrap: anywhere; border: 0; border-radius: 8px;
  background: var(--accent); color: #fff; font: 600 13px system-ui, sans-serif; cursor: pointer; }
button:disabled { opacity: .6; cursor: default; }
#note { margin-top: 8px; min-height: 1.4em; }
h2 { font-size: 13px; margin: 18px 0 2px; }
.pair { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(100%, 104px), 1fr));
  gap: 8px; }
.pair button { margin-top: 8px; background: var(--card); color: var(--fg); }
@media (max-width: 180px) {
  body { line-height: 1.25; }
  h1 { font-size: 14px; }
  .sub { font-size: 11px; margin-bottom: 8px; }
  .stats { gap: 4px; margin-bottom: 8px; }
  .stat { display: flex; flex-wrap: wrap; align-items: baseline; gap: 1px 5px; padding: 5px; }
  .stat b { font-size: 15px; }
}
</style></head><body>
<h1>Auth Refresh Audit</h1>
<p class="sub">Findings from __AGENT__'s offline demo review</p>
<div class="stats">
  <div class="stat"><b>14</b><span>Callers</span></div>
  <div class="stat"><b>0</b><span>Regressions</span></div>
  <div class="stat"><b id="ttl-stat">__TTL_HOURS__h</b><span id="risk-stat"></span></div>
</div>
<label for="ttl">Token TTL <span id="ttl-out">__TTL_HOURS__h</span></label>
<input id="ttl" type="range" min="4" max="48" step="any" value="__TTL_HOURS__">
<button id="reply" type="button">Reply __TTL_HOURS__h TTL to __AGENT__</button>
<div class="meter"><i id="bar"></i></div>
<div id="note" class="dim"></div>
<div id="risk" class="dim"></div>
<h2>Resize the panes beside this one</h2>
<div class="dim">A page can drive the workspace too. This canvas keeps its width.</div>
<div class="pair">
  <button id="widen-first" type="button">Widen __FIRST__</button>
  <button id="widen-agent" type="button">Widen __AGENT__</button>
</div>
<div id="resize-note" class="dim"></div>
<noscript><p class="dim">Scripts are off for canvases here, so this page cannot change.
Use Skip on the tour card to go on.</p></noscript>
<script>
(() => {
  const agent = "__AGENT_ID__";
  const name = "__AGENT__";
  const $ = (id) => document.getElementById(id);
  // Each level's color is the bar's at its hours. Between two levels the bar blends theirs.
  const levels = [
    [12, "Low risk", "var(--ok)"],
    [24, "Medium risk", "var(--warn)"],
    [48, "High risk", "var(--bad)"],
  ];
  function color(at) {
    const above = levels.findIndex(([hours]) => at <= hours);
    if (above === 0) return levels[0][2];
    const [from, , low] = levels[above - 1];
    const [to, , high] = levels[above];
    const share = ((at - from) / (to - from)) * 100;
    return "color-mix(in oklab, " + high + " " + share + "%, " + low + ")";
  }
  const bridge = window.zeno;
  let sending = false;
  let sent = null;
  function hours() { return Math.round(Number($("ttl").value)); }
  function update() {
    const h = hours();
    const at = Number($("ttl").value);
    const [, label] = levels.find(([max]) => h <= max);
    $("ttl-out").textContent = h + "h";
    $("ttl-stat").textContent = h + "h";
    $("risk-stat").textContent = label;
    $("bar").style.width = (at / 48) * 100 + "%";
    $("bar").style.background = color(at);
    $("risk").textContent = "A stolen refresh token keeps working for up to " + h + " hours.";
    $("reply").disabled = !bridge || sending || h === sent;
    $("reply").textContent = (h === sent ? "Sent " : "Reply ") + h + "h TTL to " + name;
  }
  $("ttl").addEventListener("input", update);
  $("reply").addEventListener("click", async () => {
    if (!bridge) return;
    const h = hours();
    sending = true;
    $("note").textContent = "Sending...";
    update();
    try {
      await bridge.action("tour.canvas_reply", { pane: agent, args: { ttl_hours: h } });
      sent = h;
      $("note").textContent = "";
    } catch (error) {
      $("note").textContent = (error && error.message) || String(error);
    }
    sending = false;
    update();
  });
  for (const widen of ["first", "agent"]) {
    $("widen-" + widen).addEventListener("click", async () => {
      if (!bridge || $("widen-" + widen).disabled) return;
      $("widen-first").disabled = true;
      $("widen-agent").disabled = true;
      try {
        await bridge.action("tour.canvas_resize", { pane: agent, args: { widen } });
        $("resize-note").textContent = "";
      } catch (error) {
        $("resize-note").textContent = (error && error.message) || String(error);
      } finally {
        $("widen-first").disabled = false;
        $("widen-agent").disabled = false;
      }
    });
  }
  if (!bridge) {
    $("widen-first").disabled = true;
    $("widen-agent").disabled = true;
    $("note").textContent = "This canvas cannot reach Zeno under the current canvas_policy, "
      + "so the reply cannot be sent. The slider still works. Use Skip on the tour card.";
  }
  update();
})();
</script>
</body></html>
]=]

-- `agent` is the demo agent's pane and `first` the practice pane beside it. Zeno minted the id
-- and both callsigns, so none holds anything that needs escaping in HTML or JavaScript; anything
-- else is refused rather than escaped.
function M.page(agent, first, hours)
  local id, callsign = tostring(agent.id or ""), tostring(agent.callsign or "")
  local beside = tostring(first.callsign or "")
  for _, name in ipairs({ id, callsign, beside }) do
    if not name:match("^[%w_-]+$") then return nil end
  end
  return (template:gsub("__AGENT_ID__", id):gsub("__AGENT__", callsign):gsub("__FIRST__", beside)
    :gsub("__TTL_HOURS__", tostring(hours)))
end

return M
