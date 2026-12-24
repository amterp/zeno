// The board: where every screen lies, and the pan and zoom over it.
import { data, el, groupsOf } from "./data.js";

const AREA_WIDTH = 5600;
const AREA_GAP = 700;
const TITLE_HEIGHT = 380;
/** What a title leaves empty above it when it is not grown. */
const TITLE_HEADROOM = 170;
const MOST_COLUMNS = 6;
const GROUP_TITLE_HEIGHT = 120;
const LEAST_GROUP_WIDTH = 620;
const CAPTION_HEIGHT = 96;
const GAP = { x: 80, y: 90 };
const ZOOM = { least: 0.02, most: 4 };

export const board = {
  viewport: document.getElementById("viewport"),
  world: document.getElementById("world"),
  view: { x: 0, y: 0, k: 0.1 },
  size: { w: 0, h: 0 },
  frames: new Map(),
  theme: "dark",
  onView: () => {},

  build() {
    this.world.replaceChildren();
    this.frames.clear();
    const areas = data.areas.map((area) => buildArea(area)).filter(Boolean);
    this.world.append(...areas.map((area) => area.node));
    for (const area of areas) layOutArea(area);

    const { width, height } = this.viewport.getBoundingClientRect();
    const zoomThatFits = ({ size }) => Math.min(width / size.w, height / size.h);
    const { size, places } = Array.from({ length: Math.min(MOST_COLUMNS, areas.length) }, (_, more) => inColumns(areas, more + 1))
      .reduce((best, one) => zoomThatFits(one) > zoomThatFits(best) ? one : best);
    areas.forEach((area, at) => {
      area.node.style.left = `${places[at].x}px`;
      area.node.style.top = `${places[at].y}px`;
    });
    this.size = size;
  },

  apply() {
    const { x, y, k } = this.view;
    this.world.style.transform = `translate(${x}px, ${y}px) scale(${k})`;
    this.world.style.setProperty("--inv", 1 / k);
    this.viewport.style.backgroundPosition = `${x % 26}px ${y % 26}px`;
    this.loadPictures();
    this.onView();
  },

  /** Gives each screen near the window a picture big enough for how it is shown. */
  loadPictures() {
    const { width, height } = this.viewport.getBoundingClientRect();
    for (const frame of this.frames.values()) {
      const box = this.boxOnGlass(frame);
      const near = box.x < width * 1.5 && box.x + box.w > -width / 2
        && box.y < height * 1.5 && box.y + box.h > -height / 2;
      if (!near) continue;
      const sharp = box.w * devicePixelRatio > 900;
      const source = pictureUrl(frame.screen, this.theme, sharp);
      if (frame.shown === source || (frame.shownSharp && frame.shownTheme === this.theme)) continue;
      Object.assign(frame, { shown: source, shownSharp: sharp, shownTheme: this.theme });
      frame.image.src = source;
    }
  },

  boxOnGlass(frame) {
    const { x, y, k } = this.view;
    return { x: frame.x * k + x, y: frame.y * k + y, w: frame.w * k, h: frame.h * k };
  },

  pan(dx, dy) {
    this.view.x += dx;
    this.view.y += dy;
    this.apply();
  },

  zoomAt(px, py, factor) {
    const k = Math.min(ZOOM.most, Math.max(ZOOM.least, this.view.k * factor));
    const ratio = k / this.view.k;
    this.view = { x: px - (px - this.view.x) * ratio, y: py - (py - this.view.y) * ratio, k };
    this.apply();
  },

  zoomBy(factor) {
    const { width, height } = this.viewport.getBoundingClientRect();
    this.zoomAt(width / 2, height / 2, factor);
  },

  fitAll({ atOnce = false } = {}) { this.show({ x: 0, y: 0, ...this.size }, { padding: 50, atOnce }); },

  /** Moves so that a rectangle of the world fills the window, less room for what floats over it. */
  show(rect, { padding = 60, right = 0, bottom = 90, most = 1.6, fromTop = false, atOnce = false } = {}) {
    const { width, height } = this.viewport.getBoundingClientRect();
    const roomX = width - padding * 2 - right, roomY = height - padding - bottom;
    const fit = fromTop ? roomX / rect.w : Math.min(roomX / rect.w, roomY / rect.h);
    const k = Math.max(ZOOM.least, Math.min(most, fit));
    const spareY = roomY - rect.h * k;
    this.glide({
      k,
      x: padding + (roomX - rect.w * k) / 2 - rect.x * k,
      y: padding / 2 + (fromTop ? Math.max(0, spareY / 2) : spareY / 2) - rect.y * k,
    }, { atOnce });
  },

  /** An area is often far taller than the window, so it is shown across its width, from its top. */
  showArea(id) {
    const { x, y, w, h } = this.areaRect(id);
    this.show({ x, y: y + TITLE_HEADROOM, w, h: h - TITLE_HEADROOM }, { fromTop: true });
  },

  showGroup(areaId, title) {
    const area = this.areaRect(areaId);
    const group = [...this.world.querySelectorAll(`.area[data-area="${areaId}"] > .group`)]
      .find((node) => node.dataset.group === title);
    this.show({ x: area.x + group.offsetLeft, y: area.y + group.offsetTop, w: group.offsetWidth, h: group.offsetHeight });
  },

  glide(to, { atOnce = false } = {}) {
    cancelAnimationFrame(this.gliding);
    if (atOnce || matchMedia("(prefers-reduced-motion: reduce)").matches || document.hidden) {
      this.view = to;
      return this.apply();
    }
    const from = { ...this.view }, began = performance.now();
    const step = (now) => {
      const t = Math.min(1, (now - began) / 260), eased = 1 - (1 - t) ** 3;
      const k = from.k * (to.k / from.k) ** eased;
      // Position follows scale, so that the target stays on a straight path while it grows.
      const along = Math.abs(to.k - from.k) < 1e-6 ? eased : (k - from.k) / (to.k - from.k);
      this.view = { k, x: from.x + (to.x - from.x) * along, y: from.y + (to.y - from.y) * along };
      if (t === 1) this.view = to;
      this.apply();
      if (t < 1) this.gliding = requestAnimationFrame(step);
    };
    this.gliding = requestAnimationFrame(step);
  },

  areaRect(id) {
    const node = this.world.querySelector(`.area[data-area="${id}"]`);
    return node && { x: node.offsetLeft, y: node.offsetTop, w: node.offsetWidth, h: node.offsetHeight };
  },
};

export function pictureUrl(screen, theme, sharp = true) {
  return `/screens/${screen.id}.${theme}${sharp ? "" : ".thumb"}.png?v=${screen.drawnAt}`;
}

/** Puts each area at the foot of the shortest column. */
function inColumns(areas, count) {
  const heights = Array(count).fill(0);
  const places = areas.map((area) => {
    const column = heights.indexOf(Math.min(...heights));
    const place = { x: column * (AREA_WIDTH + AREA_GAP), y: heights[column] };
    heights[column] += area.height + AREA_GAP;
    return place;
  });
  return { places, size: { w: count * (AREA_WIDTH + AREA_GAP) - AREA_GAP, h: Math.max(...heights) - AREA_GAP } };
}

function buildArea(area) {
  const screens = data.screens.filter((screen) => screen.area === area.id);
  if (!screens.length) return null;
  const node = el("section", { class: "area", "data-area": area.id }, el("h2", {}, area.title));
  const groups = [...groupsOf(screens)].map(([title, items]) => {
    const group = el("div", { class: "group", "data-group": title },
      el("h3", {}, el("span", {}, title)));
    const cards = items.map(buildScreen);
    group.append(...cards.map((card) => card.node));
    node.append(group);
    return { group, cards };
  });
  return { node, groups };
}

function buildScreen(screen) {
  const image = el("img", { alt: screen.title, draggable: "false", decoding: "async" });
  const frame = el("div", { class: "frame" }, image);
  frame.style.width = `${screen.widthPt}px`;
  frame.style.height = `${screen.heightPt}px`;
  const node = el("figure", { class: "screen", "data-screen": screen.id, style: "margin:0" }, frame,
    el("figcaption", { class: "caption" },
      data.changeOf(screen.id) ? el("i", { class: "change" }, data.changeOf(screen.id)) : null,
      el("b", {}, screen.title), el("span", {}, screen.when)));
  node.style.width = `${Math.max(screen.widthPt, 260)}px`;
  board.frames.set(screen.id, { screen, node, frame, image, w: screen.widthPt, h: screen.heightPt });
  return { node, screen };
}

export function wordPanel(title, words, below) {
  const panel = el("div", { class: "word-panel" }, el("h4", {}, title));
  for (const word of words) {
    const spoken = el("div", { class: "said" });
    for (const piece of word.text.split(/(\{[^{}\s]+\})/)) {
      spoken.append(/^\{[^{}\s]+\}$/.test(piece) ? el("var", {}, piece.slice(1, -1)) : piece);
    }
    const row = el("div", { class: `word ${word.area === "cli" ? "mono" : ""}`, "data-word": word.id },
      el("div", { class: "kind" }, word.kind.replace("-", " "),
        data.changeOf(word.id) ? el("i", { class: "change" }, data.changeOf(word.id)) : ""), spoken, el("div", { class: "when" }, word.when));
    panel.append(row, ...below(word));
  }
  return panel;
}

/** Fills rows from the left, starting a new row when the next block does not fit. */
function shelve(blocks, maxWidth, gap) {
  let x = 0, y = 0, tallest = 0, widest = 0;
  for (const block of blocks) {
    if (x > 0 && x + block.w > maxWidth) { x = 0; y += tallest + gap.y; tallest = 0; }
    block.place(x, y);
    x += block.w + gap.x;
    tallest = Math.max(tallest, block.h);
    widest = Math.max(widest, x - gap.x);
  }
  return { w: widest, h: y + tallest };
}

function layOutArea(area) {
  const blocks = area.groups.map(({ group, cards }) => {
    const size = shelve(cards.map(({ node, screen }) => ({
      w: Math.max(screen.widthPt, 260), h: screen.heightPt + Math.max(CAPTION_HEIGHT, node.offsetHeight - screen.heightPt),
      place(x, y) { node.style.left = `${x}px`; node.style.top = `${y + GROUP_TITLE_HEIGHT}px`; },
    })), AREA_WIDTH, GAP);
    const width = Math.max(size.w, LEAST_GROUP_WIDTH);
    group.style.width = `${width}px`;
    group.style.height = `${size.h + GROUP_TITLE_HEIGHT}px`;
    return {
      w: width, h: size.h + GROUP_TITLE_HEIGHT,
      place(x, top) { group.style.left = `${x}px`; group.style.top = `${top + TITLE_HEIGHT}px`; },
    };
  });
  area.height = TITLE_HEIGHT + shelve(blocks, AREA_WIDTH, { x: GAP.x * 2, y: GAP.y * 1.4 }).h;
  area.node.style.width = `${AREA_WIDTH}px`;
  area.node.style.height = `${area.height}px`;
}

/** Notes where each screen came to lie, once every area has its place. */
export function measureFrames() {
  for (const frame of board.frames.values()) {
    const group = frame.node.parentElement, area = group.parentElement;
    frame.x = area.offsetLeft + group.offsetLeft + frame.node.offsetLeft;
    frame.y = area.offsetTop + group.offsetTop + frame.node.offsetTop;
  }
}
