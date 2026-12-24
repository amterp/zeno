// What the map shows and the notes on it, as the server keeps them.

const HEADERS = { "Content-Type": "application/json", "X-UI-Map": "1" };

async function ask(method, path, body) {
  const raw = body instanceof Blob;
  const answer = await fetch(path, {
    method,
    headers: raw ? { "X-UI-Map": "1" } : HEADERS,
    body: raw ? body : body === undefined ? undefined : JSON.stringify(body),
  });
  if (!answer.ok) {
    const why = (await answer.json().catch(() => ({}))).error ?? answer.statusText;
    throw Object.assign(new Error(why), { status: answer.status });
  }
  return answer.json();
}

export const data = {
  areas: [], screens: [], words: [], asOf: null, update: { since: "", marks: {} }, byId: new Map(),
  notes: {}, good: {}, revision: -1,
  onChange: () => {},

  async load() {
    const map = await ask("GET", "/api/map");
    this.areas = map.areas;
    this.screens = map.screens;
    this.words = map.copy;
    this.asOf = map.asOf;
    this.update = map.update;
    this.byId = new Map([...map.screens, ...map.copy].map((item) => [item.id, item]));
    this.take(await ask("GET", "/api/state"));
  },
  take(state) {
    // An answer can arrive after a newer one.
    if (state.revision <= this.revision) return;
    Object.assign(this, { notes: state.notes, good: state.good, revision: state.revision });
    this.onChange();
  },
  async refresh() { this.take(await ask("GET", "/api/state")); },
  async saveNote(note) { this.take(await ask("PUT", `/api/notes/${note.id}`, note)); },
  async deleteNote(id) { this.take(await ask("DELETE", `/api/notes/${id}`)); },
  async restoreNote(id) { this.take(await ask("POST", `/api/notes/${id}/restore`)); },
  async setStatus(id, status) { this.take(await ask("POST", `/api/notes/${id}/status`, { status })); },
  async reply(id, text) { this.take(await ask("POST", `/api/notes/${id}/replies`, { text })); },
  async savePicture(id, blob) { await ask("PUT", `/api/snapshots/${id}`, blob); },
  async setGood(id, good) { this.take(await ask("PUT", `/api/good/${id}`, good)); },
  async handOver() {
    const { sent } = await ask("POST", "/api/send");
    await this.refresh();
    return sent;
  },

  notesOldestFirst() {
    return Object.values(this.notes).sort((a, b) => a.createdAtMs - b.createdAtMs);
  },
  notesOn(id) { return this.notesOldestFirst().filter((note) => note.target.id === id); },
  numberOf(id) { return this.notesOldestFirst().findIndex((note) => note.id === id) + 1; },
  waitingToSend() {
    return Object.values(this.notes).filter((note) => this.isWaitingToSend(note));
  },
  isWaitingToSend(note) {
    return note.status === "open" && note.askedAtMs > Math.max(note.answeredAtMs, note.sentAtMs);
  },
  /** "new" or "changed" when the map's last update made it so. */
  changeOf(id) { return this.update.marks[id]?.what; },
  /** Looking at a screen counts until an update changes it. */
  isGood(id) { return id in this.good && this.good[id] > (this.update.marks[id]?.atMs ?? 0); },
  isSeen(id) {
    return this.isGood(id) || this.notesOn(id).some((note) => note.askedAtMs > (this.update.marks[id]?.atMs ?? 0));
  },
};

export function groupsOf(items) {
  const groups = new Map();
  for (const item of items) {
    if (!groups.has(item.group)) groups.set(item.group, []);
    groups.get(item.group).push(item);
  }
  return groups;
}

export function el(tag, attributes = {}, ...children) {
  const made = document.createElement(tag);
  for (const [name, value] of Object.entries(attributes)) {
    if (value === undefined || value === null || value === false) continue;
    if (name.startsWith("on")) made.addEventListener(name.slice(2), value);
    else if (name === "class") made.className = value;
    else made.setAttribute(name, value === true ? "" : value);
  }
  made.append(...children.flat().filter((child) => child !== null && child !== undefined && child !== false));
  return made;
}
