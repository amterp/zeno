// The UI map: what a person can do on the board, and the pages beside it.
import { board, measureFrames, pictureUrl, wordPanel } from "./board.js";
import { data, el, groupsOf } from "./data.js";
import { begin, boundsOf, drawMarks, extend, finish, pictureOf } from "./marks.js";

const $ = (selector) => document.querySelector(selector);
const icon = (path) => `<svg viewBox="0 0 24 24" aria-hidden="true">${path}</svg>`;
const TOOLS = [
  { id: "move", key: "v", label: "Move", icon: '<path d="M5 3l6 16 2.3-6.7L20 10z"/>' },
  { id: "pin", key: "c", label: "Comment", icon: '<path d="M4 5h16v11H11l-5 4v-4H4z"/>' },
  { id: "circle", key: "o", label: "Circle", icon: '<ellipse cx="12" cy="12" rx="9" ry="7"/>' },
  { id: "box", key: "r", label: "Box", icon: '<rect x="4" y="5" width="16" height="14" rx="1.5"/>' },
  { id: "arrow", key: "a", label: "Arrow", icon: '<path d="M5 19L19 5M10 5h9v9"/>' },
  { id: "pen", key: "p", label: "Draw", icon: '<path d="M3 17c4-9 6-9 6-3s3 5 5 0 4-6 7-4"/>' },
];
const KINDS = ["change", "bug", "question", "like"];
/** A press that travels less than this is a click, in pixels. */
const CLICK_SLOP = 4;
/** A shape smaller than this is dropped as a slip, in pixels. */
const SMALLEST_SHAPE = 8;
const PANEL_WIDTH = 350;

const state = {
  view: "map", tool: "move", picked: null, activeNote: null, query: "",
  openArea: null, spaceHeld: false, ready: false,
  /** The note being written: { id, target, marks, kind, text, basedOnMs }. */
  draft: null,
  /** Show only what the map's last update changed. */
  onlyChanged: false,
  /** Replies begun and not sent, by note. */
  replies: new Map(),
};

/**
 * Notes the server does not have yet, by id, so that a reload or a stopped server loses none.
 * One the person has moved on from is `left`, and is saved once the server answers.
 */
const unsaved = {
  all() { return JSON.parse(localStorage.getItem("ui-map.unsaved") ?? "{}"); },
  write(drafts) { localStorage.setItem("ui-map.unsaved", JSON.stringify(drafts)); },
  keep(draft) { this.write({ ...this.all(), [draft.id]: draft }); },
  drop(id) {
    const { [id]: _, ...rest } = this.all();
    this.write(rest);
  },
};
const saysNothing = (draft) => !draft.text.trim() && !draft.marks.length;

// Items: screens, strings and the bare board of an area

const isScreen = (id) => board.frames.has(id);
const itemOf = (id) => data.byId.get(id);
const titleOf = (target) => target.kind === "area"
  ? `${data.areas.find((area) => area.id === target.id)?.title ?? target.id}, on the board`
  : itemOf(target.id)?.title ?? itemOf(target.id)?.text ?? target.id;

function boxOf(target) {
  if (target.kind !== "screen") return { w: 1, h: 1 };
  const frame = board.frames.get(target.id);
  return frame ? { w: frame.w, h: frame.h } : { w: 1, h: 1 };
}

/** Where a target's top left corner is on the board. */
function originOf(target) {
  return target.kind === "screen" ? board.frames.get(target.id) : board.areaRect(target.id);
}

function pointOn(target, event) {
  const glass = board.viewport.getBoundingClientRect();
  const { x, y, k } = board.view, box = boxOf(target), origin = originOf(target);
  return {
    x: ((event.clientX - glass.left - x) / k - origin.x) / box.w,
    y: ((event.clientY - glass.top - y) / k - origin.y) / box.h,
  };
}

function targetUnder(event) {
  const under = document.elementFromPoint(event.clientX, event.clientY);
  const frame = under?.closest(".frame");
  if (frame) return { kind: "screen", id: frame.parentElement.dataset.screen };
  const area = under?.closest(".area");
  return area && { kind: "area", id: area.dataset.area };
}

// Choosing and moving

function pick(id, { go = false } = {}) {
  state.picked = id;
  if (id && !data.notesOn(id).some((note) => note.id === state.activeNote)) state.activeNote = null;
  const area = itemOf(id)?.area;
  if (area) state.openArea = area;
  paint();
  if (go && id) goTo(id);
}

function goTo(id) {
  const frame = board.frames.get(id);
  if (!itemOf(id)) return toast("That screen or string is no longer on the map.");
  if (!frame) {
    if (state.view !== "copy") setView("copy");
    return document.querySelector(`#pages [data-word="${CSS.escape(id)}"]`)?.scrollIntoView({ block: "center" });
  }
  if (state.view !== "map") setView("map");
  board.show({ x: frame.x, y: frame.y, w: frame.w, h: frame.h }, { right: PANEL_WIDTH });
}

function step(by) {
  const wanted = data.screens.filter(isWanted);
  const at = wanted.findIndex((screen) => screen.id === state.picked);
  const next = wanted[(at + by + wanted.length) % wanted.length];
  if (next) pick(next.id, { go: true });
}

function nextUnseen() {
  const at = data.screens.findIndex((screen) => screen.id === state.picked);
  const inOrder = [...data.screens.slice(at + 1), ...data.screens.slice(0, at + 1)];
  const next = inOrder.find((screen) => isWanted(screen) && !data.isSeen(screen.id));
  if (next) pick(next.id, { go: true });
  else toast(state.onlyChanged ? "You have been through every screen that changed." : "You have been through every screen.");
}

async function toggleGood(id) {
  if (!id) return;
  const good = !data.isGood(id);
  await attempt(() => data.setGood(id, good));
  if (good && isScreen(id)) nextUnseen();
}

function setTool(tool) {
  state.tool = tool;
  board.viewport.dataset.tool = tool;
  for (const button of document.querySelectorAll("#toolbar [data-tool]")) {
    button.setAttribute("aria-pressed", button.dataset.tool === tool);
  }
}

function setView(view) {
  if (state.draft && saysNothing(state.draft)) closeComposer();
  state.view = view;
  board.viewport.hidden = view !== "map";
  $("#toolbar").hidden = view !== "map";
  $("#pages").hidden = view === "map";
  paint();
}

function setTheme(theme) {
  board.theme = theme;
  document.documentElement.dataset.theme = theme;
  localStorage.setItem("ui-map.theme", theme);
  board.apply();
  if (state.view === "notes") paintPages();
}

// The pointer on the board

board.viewport.addEventListener("pointerdown", (event) => {
  if (event.button > 1) return;
  const moving = state.tool === "move" || state.spaceHeld || event.button === 1;
  if (moving && event.target.closest(".badge")) return;
  event.preventDefault();
  if (document.activeElement !== $("#composer textarea")) board.viewport.focus({ preventScroll: true });
  board.viewport.setPointerCapture(event.pointerId);
  if (moving) panWith(event); else drawWith(event);
});

function follow(event, onMove, onEnd) {
  const move = (next) => { if (next.pointerId === event.pointerId) onMove(next); };
  const end = (last) => {
    if (last.pointerId !== event.pointerId) return;
    for (const [name, listener] of [["pointermove", move], ["pointerup", end], ["pointercancel", end]]) {
      board.viewport.removeEventListener(name, listener);
    }
    onEnd(last);
  };
  board.viewport.addEventListener("pointermove", move);
  board.viewport.addEventListener("pointerup", end);
  board.viewport.addEventListener("pointercancel", end);
}

function panWith(event) {
  let at = event, travelled = 0;
  board.viewport.classList.add("dragging");
  follow(event, (next) => {
    travelled += Math.hypot(next.clientX - at.clientX, next.clientY - at.clientY);
    board.pan(next.clientX - at.clientX, next.clientY - at.clientY);
    at = next;
  }, (last) => {
    board.viewport.classList.remove("dragging");
    if (travelled > CLICK_SLOP || last.type === "pointercancel") return;
    const stroke = document.elementFromPoint(last.clientX, last.clientY)?.closest("[data-note]");
    if (stroke) return openNote(stroke.dataset.note);
    const title = event.target.closest(".group > h3 > span");
    if (title) return board.showGroup(title.closest(".area").dataset.area, title.textContent);
    const target = targetUnder(last);
    pick(target && target.kind !== "area" ? target.id : null);
  });
}

function drawWith(event) {
  const target = targetUnder(event), pressedNote = event.target.closest(".badge")?.dataset.note;
  if (!target) return;
  const mark = begin(state.tool, pointOn(target, event));
  const sameTarget = state.draft?.target.id === target.id;
  if (state.draft && !sameTarget) settleDraft();
  const draft = state.draft ?? newDraft(target);
  state.draft = draft;
  draft.marks.push(mark);
  $("#composer").hidden = true;
  paintMarksOf(target);
  follow(event, (next) => {
    for (const point of next.getCoalescedEvents?.() ?? [next]) extend(mark, pointOn(target, point));
    paintMarksOf(target);
  }, () => {
    finish(mark);
    const box = boxOf(target), size = boundsOf(mark), { k } = board.view;
    const small = Math.hypot(size.w * box.w * k, size.h * box.h * k) < SMALLEST_SHAPE;
    if (small && pressedNote) {
      draft.marks.pop();
      openNote(pressedNote);
      return saysNothing(draft) ? closeComposer() : openComposer();
    }
    // A click with a shape tool is taken as a pin, so that no press is lost.
    if (mark.type !== "pin" && small) draft.marks[draft.marks.indexOf(mark)] = begin("pin", size);
    if (target.kind === "screen") state.picked = target.id;
    paint();
    openComposer();
  });
}

board.viewport.addEventListener("dblclick", (event) => {
  if (state.tool !== "move") return;
  const target = targetUnder(event);
  if (target && target.kind !== "area") pick(target.id, { go: true });
  else if (target) board.showArea(target.id);
});

board.viewport.addEventListener("wheel", (event) => {
  event.preventDefault();
  cancelAnimationFrame(board.gliding);
  const glass = board.viewport.getBoundingClientRect();
  if (event.ctrlKey || event.metaKey) {
    const notch = event.deltaMode === 1 || Math.abs(event.deltaY) >= 100;
    board.zoomAt(event.clientX - glass.left, event.clientY - glass.top,
      Math.exp(-event.deltaY * (notch ? 0.002 : 0.012)));
  } else if (event.shiftKey && !event.deltaX) board.pan(-event.deltaY, 0);
  else board.pan(-event.deltaX, -event.deltaY);
}, { passive: false });

// WebKit reports a trackpad pinch as gestures rather than as a wheel with ctrl held.
let pinched = 1;
board.viewport.addEventListener("gesturestart", (event) => { event.preventDefault(); pinched = event.scale; });
board.viewport.addEventListener("gesturechange", (event) => {
  event.preventDefault();
  const glass = board.viewport.getBoundingClientRect();
  board.zoomAt(event.clientX - glass.left, event.clientY - glass.top, event.scale / pinched);
  pinched = event.scale;
});

// Writing a note

function newDraft(target) {
  return { id: `n${Date.now().toString(36)}${Math.random().toString(36).slice(2, 5)}`, target, marks: [], kind: "change", text: "" };
}

function compose({ target, marks, note }) {
  if (state.draft && state.draft.id === note?.id) return openComposer();
  if (state.draft) settleDraft();
  state.draft = note
    ? { id: note.id, target: note.target, marks: structuredClone(note.marks), kind: note.kind, text: note.text, basedOnMs: note.askedAtMs }
    : { ...newDraft(target), marks };
  state.picked = target?.id ?? note.target.id;
  paint();
  openComposer();
}

/** Saves a note when the person moves on from it, and drops an empty one. */
function settleDraft() {
  if (saysNothing(state.draft)) closeComposer();
  else saveDraft();
}

function openComposer() {
  const form = $("#composer"), { draft } = state;
  if (!saysNothing(draft)) unsaved.keep(draft);
  form.hidden = false;
  form.querySelector(".kinds").replaceChildren(...KINDS.map((kind) => el("button", {
    type: "button", role: "radio", "aria-checked": String(draft.kind === kind),
    onclick: () => { draft.kind = kind; openComposer(); },
  }, kind[0].toUpperCase() + kind.slice(1))));
  const field = form.querySelector("textarea");
  if (field.value !== draft.text) field.value = draft.text;
  form.querySelector(".hint").textContent = draft.target.kind === "word"
    ? `On “${short(titleOf(draft.target), 60)}”`
    : "Draw again to add another mark to this note.";
  placeComposer();
  field.focus({ preventScroll: true });
}

function placeComposer() {
  const form = $("#composer"), { draft } = state;
  if (!draft || form.hidden) return;
  const stage = $("#stage").getBoundingClientRect();
  let near;
  if (state.view === "map" && originOf(draft.target)) {
    const origin = originOf(draft.target), box = boxOf(draft.target), { x, y, k } = board.view;
    const last = draft.marks.at(-1);
    const bounds = last ? boundsOf(last) : { x: 0, y: 0, w: (origin.w ?? 0) / box.w, h: (origin.h ?? 0) / box.h };
    near = {
      left: (origin.x + bounds.x * box.w) * k + x, top: (origin.y + bounds.y * box.h) * k + y,
      right: (origin.x + (bounds.x + bounds.w) * box.w) * k + x,
    };
  } else {
    const row = document.querySelector(`#pages [data-word="${CSS.escape(draft.target.id)}"]`)?.getBoundingClientRect();
    near = row
      ? { left: row.left - stage.left, top: row.bottom - stage.top + 4, right: row.left - stage.left + 90 }
      : { left: 40, top: 40, right: 40 };
  }
  const { offsetWidth: w, offsetHeight: h } = form;
  const room = stage.width - ($("#panel").hidden ? 0 : PANEL_WIDTH);
  let left = near.right + 16;
  if (left + w > room) left = near.left - w - 16;
  if (left < 8) left = Math.max(8, room - w - 16);
  form.style.left = `${left}px`;
  form.style.top = `${Math.min(Math.max(8, near.top), stage.height - h - 100)}px`;
}

function closeComposer({ keep = false } = {}) {
  const { draft } = state;
  if (!draft) return;
  if (!keep) unsaved.drop(draft.id);
  state.draft = null;
  $("#composer").hidden = true;
  paint();
}

async function saveDraft() {
  const { draft } = state;
  if (saysNothing(draft)) return toast("Write something, or draw on the screen.");
  unsaved.keep(draft);
  closeComposer({ keep: true });
  state.activeNote = draft.id;
  try {
    await store(draft);
  } catch (error) {
    if (error.status === 409) return reopenAfterConflict(draft);
    toast(`Not saved yet: ${error.message}. It is kept here. Is ui-map serve still running?`);
    if (state.draft) return unsaved.keep({ ...draft, left: true });
    state.draft = draft;
    openComposer();
  }
}

async function store(draft) {
  const { left, ...said } = draft;
  const note = { ...said, text: draft.text.trim(), theme: board.theme };
  await data.saveNote(note);
  unsaved.drop(note.id);
  const screen = itemOf(note.target.id);
  if (note.target.kind !== "screen" || !screen) return;
  await attempt(async () => data.savePicture(note.id, await pictureOf(
    pictureUrl(screen, board.theme), boxOf(note.target), note, data.numberOf(note.id))));
}

/**
 * Shows a note that another tab changed meanwhile, and lets the next save replace that. While another note
 * is being written it stays `left` and still based on the older one, so that no save replaces it unseen.
 */
async function reopenAfterConflict(draft) {
  unsaved.keep({ ...draft, left: true });
  await data.refresh().catch(() => {});
  if (state.draft) return;
  state.draft = { ...draft, left: false, basedOnMs: data.notes[draft.id]?.askedAtMs };
  openComposer();
  toast("This note was changed in another tab. Saving again replaces that.");
}

let savingLeftBehind = false;
async function saveLeftBehind() {
  if (savingLeftBehind) return;
  savingLeftBehind = true;
  await saveEachLeftBehind().finally(() => { savingLeftBehind = false; });
}

async function saveEachLeftBehind() {
  for (const draft of Object.values(unsaved.all()).filter((one) => one.left)) {
    try {
      await store(draft);
    } catch (error) {
      if (error.status !== 409) return;
      // Every open tab gets here, and the person is looking at one of them.
      if (!state.draft && !document.hidden) return reopenAfterConflict(draft);
    }
  }
}

$("#composer").addEventListener("submit", (event) => { event.preventDefault(); saveDraft(); });
$("#composer").addEventListener("input", (event) => {
  if (!event.target.matches("textarea")) return;
  state.draft.text = event.target.value;
  unsaved.keep(state.draft);
});
$("#composer").addEventListener("keydown", (event) => {
  event.stopPropagation();
  if (event.key === "Enter" && event.metaKey) { event.preventDefault(); saveDraft(); }
  if (event.key === "Escape") {
    if (state.draft.text.trim()) toast("⌘↩ saves this note. Discard throws it away.");
    else closeComposer();
  }
  if (event.key === "z" && event.metaKey && !state.draft.text && state.draft.marks.length) {
    event.preventDefault();
    state.draft.marks.pop();
    unsaved.keep(state.draft);
    if (state.draft.marks.length || state.draft.target.kind === "word") paint();
    else closeComposer();
  }
});
$("#composer [data-do=discard]").addEventListener("click", () => closeComposer());

function openNote(id) {
  const note = data.notes[id];
  if (!note) return;
  state.activeNote = id;
  state.picked = note.target.id;
  state.openArea = itemOf(note.target.id)?.area ?? note.target.id;
  paint();
  $(`#panel [data-thread="${id}"]`)?.scrollIntoView({ block: "nearest" });
}

function showNote(id) {
  const { target } = data.notes[id];
  openNote(id);
  if (target.kind !== "area") goTo(target.id);
  else {
    setView("map");
    const area = board.areaRect(target.id), first = data.notes[id].marks[0];
    const at = first ? boundsOf(first) : { x: 0, y: 0, w: 0, h: 0 };
    board.show({ x: area.x + at.x - 500, y: area.y + at.y - 300, w: at.w + 1000, h: at.h + 600 }, { right: PANEL_WIDTH });
  }
}

// Painting

function paint() {
  paintNav();
  for (const [id, { node }] of board.frames) {
    node.classList.toggle("picked", id === state.picked);
    node.classList.toggle("good", data.isGood(id));
    node.classList.toggle("aside", !isWanted(itemOf(id)));
  }
  paintAllMarks();
  paintPanel();
  if (state.view !== "map") paintPages();
  paintWords(document);
  placeComposer();
}

function paintWords(within) {
  const noted = new Set(Object.values(data.notes).map((note) => note.target.id));
  for (const row of within.querySelectorAll(".word")) {
    const id = row.dataset.word;
    row.classList.toggle("picked", id === state.picked);
    row.classList.toggle("noted", noted.has(id));
    row.classList.toggle("good", data.isGood(id));
  }
}

function paintAllMarks() {
  for (const id of board.frames.keys()) paintMarksOf({ kind: "screen", id });
  for (const area of data.areas) paintMarksOf({ kind: "area", id: area.id });
}

function paintMarksOf(target) {
  const host = target.kind === "screen"
    ? board.frames.get(target.id)?.frame
    : target.kind === "area" ? board.world.querySelector(`.area[data-area="${target.id}"]`) : null;
  if (!host) return;
  const { draft } = state;
  const notes = data.notesOn(target.id).filter((note) => note.id !== draft?.id);
  if (draft?.target.id === target.id) notes.push({ ...draft, status: "draft" });
  drawMarks(host, boxOf(target), notes, {
    active: draft?.id ?? state.activeNote, number: (note) => data.numberOf(note.id), zoom: board.view.k, onPick: openNote,
  });
}

function matches(item, query) {
  const said = `${item.id} ${item.group} ${item.title ?? ""} ${item.text ?? ""} ${item.when}`.toLowerCase();
  return query.toLowerCase().split(/\s+/).every((part) => said.includes(part));
}

/** Whether an item is one of those on show, which the switch narrows to what the last update changed. */
const isWanted = (item) => !state.onlyChanged || Boolean(data.changeOf(item.id));

function changeTag(id) {
  const change = data.changeOf(id);
  return change ? el("i", { class: "change" }, change) : null;
}

function navItem(item) {
  const noted = data.notesOn(item.id).length > 0;
  return el("button", {
    class: `nav-item ${noted ? "noted" : data.isGood(item.id) ? "good" : ""}`, "aria-current": String(item.id === state.picked),
    title: item.when, onclick: () => pick(item.id, { go: true }),
  }, el("span", {}, item.title ?? item.text), changeTag(item.id));
}

function paintNav() {
  const list = $("#nav-list"), kept = list.scrollTop, { query } = state;
  if (query || state.onlyChanged) {
    const found = [...data.screens, ...data.words].filter((item) => isWanted(item) && matches(item, query));
    list.replaceChildren(
      el("p", { class: "empty", style: "margin:4px 8px" }, found.length ? `${found.length} found` : "Nothing says that."),
      ...(state.onlyChanged ? found : found.slice(0, 150)).map(navItem));
  } else {
    list.replaceChildren(...data.areas.flatMap((area) => {
      const screens = data.screens.filter((screen) => screen.area === area.id);
      const words = data.words.filter((word) => word.area === area.id);
      const counted = state.view === "copy" ? [] : screens;
      if (!screens.length && !words.length) return [];
      const goToWords = (id) => {
        if (state.view !== "copy") setView("copy");
        document.getElementById(id)?.scrollIntoView();
      };
      const seen = screens.filter((screen) => data.isSeen(screen.id)).length;
      return [
        el("button", {
          class: "nav-area", "aria-expanded": String(state.openArea === area.id),
          onclick: () => {
            state.openArea = area.id;
            if (state.view === "copy" || !screens.length) goToWords(`copy-${area.id}`);
            else { setView("map"); board.showArea(area.id); }
            paintNav();
          },
        }, area.title, el("span", { class: "count" }, counted.length ? `${seen}/${counted.length}` : `${words.length} strings`)),
        ...(state.openArea !== area.id ? [] : counted.length ? [...groupsOf(screens)].flatMap(([group, items]) => [
          el("button", { class: "nav-group", onclick: () => { setView("map"); board.showGroup(area.id, group); } }, group),
          ...items.map(navItem),
        ])
          : [...groupsOf(words).keys()].map((group) => el("button", {
            class: "nav-item", onclick: () => goToWords(`copy-${area.id}-${group}`),
          }, el("span", {}, group)))),
      ];
    }));
  }
  list.scrollTop = kept;

  const wanted = data.screens.filter(isWanted), seen = wanted.filter((screen) => data.isSeen(screen.id)).length;
  const changed = Object.keys(data.update.marks).length;
  $("#changed").hidden = !changed;
  $("#changed span").textContent = `Only the ${changed} new or changed since ${data.update.since}`;
  $("#as-of").textContent = describeAsOf(data.asOf);
  $("#progress span").textContent = `${seen} of ${wanted.length} ${state.onlyChanged ? "changed screens" : "screens"} looked at`;
  $("#progress i").style.setProperty("--done", `${wanted.length ? (100 * seen) / wanted.length : 0}%`);
  const waiting = data.waitingToSend().length;
  $("#send").disabled = !waiting;
  $("#send").textContent = waiting ? `Hand over ${waiting} ${waiting === 1 ? "note" : "notes"}` : "No new notes to hand over";
  $("#note-total").textContent = Object.values(data.notes).filter((note) => note.status === "open").length || "";
  for (const tab of document.querySelectorAll(".view-switch button")) {
    tab.setAttribute("aria-selected", tab.dataset.view === state.view);
  }
}

function describeAsOf(asOf) {
  if (!asOf) return "";
  const { commit, date, filesChanged } = asOf;
  const since = filesChanged === undefined ? "" : filesChanged
    ? `, ${filesChanged} ${filesChanged === 1 ? "file" : "files"} changed since` : ", up to date";
  return `As of ${date ?? "commit"} ${commit}${since}`;
}

function paintPanel() {
  const panel = $("#panel"), item = itemOf(state.picked);
  const areaNotes = !item && state.activeNote && data.notes[state.activeNote]?.target.kind === "area";
  panel.hidden = state.view !== "map" || !(item || areaNotes);
  if (panel.hidden) return;
  if (panel.contains(document.activeElement) && document.activeElement.matches("textarea")) return;
  const close = el("button", { class: "close quiet", "aria-label": "Close", onclick: () => { state.activeNote = null; pick(null); } }, "✕");
  if (areaNotes) {
    const note = data.notes[state.activeNote];
    return panel.replaceChildren(close, el("h2", {}, titleOf(note.target)), thread(note));
  }
  const notes = data.notesOn(item.id), good = data.isGood(item.id);
  const area = data.areas.find((one) => one.id === item.area);
  const comesFrom = data.screens.filter((screen) => screen.leadsTo.includes(item.id));
  const link = (screen) => el("button", { onclick: () => pick(screen.id, { go: true }) }, screen.title);
  const leadsTo = (item.leadsTo ?? []).map(itemOf).filter(Boolean);
  panel.replaceChildren(...[
    close,
    el("h2", {}, short(item.title ?? item.text, 140)),
    el("p", { class: "where" }, `${area.title}, ${item.group}`, changeTag(item.id) ?? ""),
    el("p", {}, item.when),
    el("div", { class: "row" },
      el("button", { class: "verdict", "aria-pressed": String(good), onclick: () => toggleGood(item.id) }, good ? "✓ Looks good" : "Looks good", " ", el("kbd", {}, "G")),
      el("button", { onclick: () => compose({ target: { kind: item.title ? "screen" : "word", id: item.id }, marks: [] }) }, "Add a note")),
    notes.length ? el("h3", {}, "Notes") : null,
    ...notes.map(thread),
    leadsTo.length ? el("h3", {}, "Leads to") : null,
    leadsTo.length ? el("div", { class: "links" }, leadsTo.map(link)) : null,
    comesFrom.length ? el("h3", {}, "Comes from") : null,
    comesFrom.length ? el("div", { class: "links" }, comesFrom.map(link)) : null,
    el("h3", {}, "In the source"),
    ...(item.sources ?? [item.source]).map((source) => el("code", {}, source)),
  ].filter(Boolean));
}

function thread(note) {
  const answer = el("textarea", { rows: "2", placeholder: "Reply", "aria-label": "Reply" });
  answer.value = state.replies.get(note.id) ?? "";
  answer.addEventListener("input", () => state.replies.set(note.id, answer.value));
  answer.addEventListener("keydown", async (event) => {
    event.stopPropagation();
    if (event.key !== "Enter" || !event.metaKey || event.repeat || !answer.value.trim() || answer.readOnly) return;
    answer.readOnly = true;
    const sent = await attempt(() => data.reply(note.id, answer.value.trim()));
    answer.readOnly = false;
    if (!sent) return;
    state.replies.delete(note.id);
    answer.blur();
    paint();
  });
  const setStatus = (status) => attempt(() => data.setStatus(note.id, status));
  return el("div", { class: `thread ${note.id === state.activeNote ? "active" : ""}`, "data-thread": note.id },
    el("div", { class: "meta" }, el("b", {}, `${data.numberOf(note.id)}`),
      `${note.kind}, ${note.status === "resolved" ? "resolved" : data.isWaitingToSend(note) ? "not handed over yet" : note.answeredAtMs >= note.askedAtMs ? "answered" : "handed over"}`),
    el("div", { class: "body" }, note.text || "(marks only)"),
    ...note.replies.map((reply) => el("div", { class: `reply ${reply.by}` },
      el("div", { class: "meta" }, reply.by === "you" ? "You" : "Agent", el("span", { title: new Date(reply.atMs).toISOString() }, stamp(reply.atMs))),
      el("div", { class: "body" }, reply.text))),
    note.replies.length ? answer : null,
    el("div", { class: "row" },
      el("button", { onclick: () => { showNote(note.id); compose({ note }); } }, "Edit"),
      el("button", { onclick: () => setStatus(note.status === "open" ? "resolved" : "open") }, note.status === "open" ? "Resolve" : "Reopen"),
      el("button", { onclick: () => remove(note) }, "Delete")));
}

function paintPages() {
  const pages = $("#pages");
  if (pages.contains(document.activeElement) && document.activeElement.matches("textarea")) return;
  const kept = pages.scrollTop;
  pages.replaceChildren(el("div", { class: "column" }, state.view === "copy" ? copyPage() : notesPage()));
  pages.scrollTop = kept;
}

function copyPage() {
  const parts = data.areas.flatMap((area) => {
    const words = data.words.filter((word) => word.area === area.id && isWanted(word) && matches(word, state.query));
    if (!words.length) return [];
    return [el("h2", { id: `copy-${area.id}` }, area.title), ...[...groupsOf(words)].map(([title, items]) => {
      const panel = wordPanel(title, items, (word) => data.notesOn(word.id).map(thread));
      panel.id = `copy-${area.id}-${title}`;
      return panel;
    })];
  });
  return parts.length ? parts : el("p", { class: "empty" }, state.query ? "Nothing says that." : "No string changed.");
}

function notesPage() {
  const notes = data.notesOldestFirst().filter((note) => !state.query
    || `${note.text} ${titleOf(note.target)}`.toLowerCase().includes(state.query.toLowerCase()));
  if (!notes.length) {
    return el("p", { class: "empty" }, "No notes yet. On the map, pick a tool from the bar at the bottom and draw on any screen. On the Copy page, click any string.");
  }
  const card = (note) => el("article", { class: `note-card ${note.status} ${note.target.kind === "screen" ? "" : "wordy"}` },
    note.target.kind === "screen"
      ? el("img", { src: `/snapshots/${note.id}.png?v=${note.askedAtMs}`, alt: "The screen with this note's marks", onclick: () => showNote(note.id) }) : null,
    el("div", {}, el("p", { class: "where" }, el("b", {}, short(titleOf(note.target), 160))), thread(note),
      el("button", { onclick: () => showNote(note.id) }, "Go to it")));
  const open = notes.filter((note) => note.status === "open"), done = notes.filter((note) => note.status !== "open");
  return [
    el("h2", {}, `${open.length} open`), ...open.map(card),
    ...(done.length ? [el("h2", {}, `${done.length} resolved`), ...done.map(card)] : []),
  ];
}

$("#pages").addEventListener("click", (event) => {
  const row = event.target.closest(".word");
  if (!row || getSelection().toString()) return;
  compose({ target: { kind: "word", id: row.dataset.word }, marks: [] });
});
$("#pages").addEventListener("scroll", placeComposer);

// Odds and ends

let toasting;
function toast(text, action) {
  const box = $("#toast");
  box.replaceChildren(text, ...(action ? [" ", el("button", { onclick: () => { box.hidden = true; action.run(); } }, action.label)] : []));
  box.hidden = false;
  clearTimeout(toasting);
  toasting = setTimeout(() => { box.hidden = true; }, action ? 7000 : 3500);
}

async function attempt(work) {
  try {
    await work();
    return true;
  } catch (error) {
    toast(`That was not saved: ${error.message}. Is ui-map serve still running?`);
    return false;
  }
}

async function remove(note) {
  if (!await attempt(() => data.deleteNote(note.id))) return;
  toast("Note deleted.", { label: "Undo", run: () => attempt(() => data.restoreNote(note.id)) });
}

const short = (text, most) => text.length > most ? `${text.slice(0, most - 1)}…` : text;

function stamp(ms) {
  const at = new Date(ms), two = (number) => String(number).padStart(2, "0");
  return `${at.getFullYear()}-${two(at.getMonth() + 1)}-${two(at.getDate())} ${two(at.getHours())}:${two(at.getMinutes())}:${two(at.getSeconds())}`;
}

$("#send").addEventListener("click", () => attempt(async () => {
  const sent = await data.handOver();
  toast(`Handed over ${sent} ${sent === 1 ? "note" : "notes"}. Answers show up here.`);
}));
$("#changed input").addEventListener("change", (event) => { state.onlyChanged = event.target.checked; paint(); });
$("#search").addEventListener("input", (event) => { state.query = event.target.value.trim(); paint(); });
for (const tab of document.querySelectorAll(".view-switch button")) {
  tab.addEventListener("click", () => setView(tab.dataset.view));
}

function buildToolbar() {
  const button = (label, key, picture, run, extra = {}) => {
    const made = el("button", { title: `${label} (${key})`, onclick: run, ...extra });
    made.innerHTML = `${icon(picture)}<span>${label}</span>`;
    return made;
  };
  const zoomValue = el("button", { id: "zoom-value", title: "Actual size (1)", onclick: () => board.zoomBy(1 / board.view.k) }, "10%");
  $("#toolbar").append(
    ...TOOLS.map((tool) => button(tool.label, tool.key.toUpperCase(), tool.icon, () => setTool(tool.id), { "data-tool": tool.id })),
    el("hr"),
    button("Out", "-", '<path d="M5 12h14"/>', () => board.zoomBy(1 / 1.4)),
    zoomValue,
    button("In", "+", '<path d="M5 12h14M12 5v14"/>', () => board.zoomBy(1.4)),
    button("Fit all", "0", '<path d="M4 9V4h5M20 9V4h-5M4 15v5h5M20 15v5h-5"/>', () => board.fitAll()),
    el("hr"),
    button("Next new", "N", '<path d="M5 5l8 7-8 7M18 5v14"/>', nextUnseen),
    button("Theme", "T", '<circle cx="12" cy="12" r="8"/><path d="M12 4v16a8 8 0 0 0 0-16z" fill="currentColor"/>', toggleTheme),
  );
}
const toggleTheme = () => setTheme(board.theme === "dark" ? "light" : "dark");

document.addEventListener("keydown", (event) => {
  if (event.target.matches("input, textarea")) {
    if (event.key === "Escape") { event.target.blur(); }
    return;
  }
  if (event.metaKey || event.ctrlKey || event.altKey) return;
  if (event.key === "/") { event.preventDefault(); return $("#search").focus(); }
  if (state.view !== "map") return;
  const tool = TOOLS.find((one) => one.key === event.key.toLowerCase());
  if (tool) return setTool(tool.id);
  const key = event.key.length === 1 ? event.key.toLowerCase() : event.key;
  const run = {
    " ": () => { state.spaceHeld = true; board.viewport.classList.add("dragging"); },
    ArrowRight: () => step(1), ArrowLeft: () => step(-1), n: nextUnseen, t: toggleTheme,
    g: () => toggleGood(state.picked), 0: () => board.fitAll(), 1: () => board.zoomBy(1 / board.view.k),
    "+": () => board.zoomBy(1.4), "=": () => board.zoomBy(1.4), "-": () => board.zoomBy(1 / 1.4),
    Escape: () => {
      if (state.draft && saysNothing(state.draft)) closeComposer();
      else if (state.tool !== "move") setTool("move");
      else { state.activeNote = null; pick(null); }
    },
  }[key];
  if (run) { event.preventDefault(); run(); }
});
document.addEventListener("keyup", (event) => {
  if (event.key !== " ") return;
  state.spaceHeld = false;
  board.viewport.classList.remove("dragging");
});
addEventListener("resize", () => board.apply());

/** Arrowheads are drawn for one zoom, so they are drawn again once a zoom settles. */
let settling, drawnAt = 0;
board.onView = () => {
  $("#zoom-value").textContent = `${Math.round(board.view.k * 100)}%`;
  placeComposer();
  clearTimeout(settling);
  settling = setTimeout(() => {
    sessionStorage.setItem("ui-map.view", JSON.stringify(board.view));
    if (Math.abs(Math.log(board.view.k / (drawnAt || 1))) < 0.1) return;
    drawnAt = board.view.k;
    paintAllMarks();
  }, 160);
};

async function start() {
  buildToolbar();
  setTool("move");
  data.onChange = () => { if (state.ready) paint(); };
  await data.load();
  board.build();
  measureFrames();
  state.ready = true;
  setTheme(localStorage.getItem("ui-map.theme") ?? "dark");
  setView("map");
  const kept = JSON.parse(sessionStorage.getItem("ui-map.view") ?? "null");
  if (kept) { board.view = kept; board.apply(); } else board.fitAll({ atOnce: true });
  const draft = Object.values(unsaved.all()).find((one) => !one.left);
  if (draft) {
    state.draft = draft;
    state.picked = draft.target.id;
    paint();
    if (draft.target.kind !== "area") goTo(draft.target.id);
    openComposer();
  }
  setInterval(() => data.refresh().then(saveLeftBehind).catch(() => {}), 2500);
}

start().catch((error) => {
  $("#stage").append(el("p", { class: "empty", style: "position:absolute;inset:40px" }, `The map did not load: ${error.message}`));
});
