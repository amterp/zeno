// The shapes a person draws. Each is kept as fractions of the screen it was drawn on, so that it
// stays put when the screen is drawn again at another size. Marks on the bare board are in points
// from their area's corner, which is a box of 1 by 1.

const SVG = "http://www.w3.org/2000/svg";

export function begin(tool, at) {
  switch (tool) {
    case "pin": return { type: "pin", x: at.x, y: at.y };
    case "box": case "circle": return { type: tool, x: at.x, y: at.y, w: 0, h: 0 };
    case "arrow": return { type: "arrow", x1: at.x, y1: at.y, x2: at.x, y2: at.y };
    case "pen": return { type: "pen", points: [[at.x, at.y]] };
  }
}

export function extend(mark, at) {
  switch (mark.type) {
    case "box": case "circle": mark.w = at.x - mark.x; mark.h = at.y - mark.y; break;
    case "arrow": mark.x2 = at.x; mark.y2 = at.y; break;
    case "pen": mark.points.push([at.x, at.y]); break;
  }
}

/** A box dragged up or left has a negative size until it is finished. */
export function finish(mark) {
  if (mark.type === "box" || mark.type === "circle") {
    if (mark.w < 0) { mark.x += mark.w; mark.w = -mark.w; }
    if (mark.h < 0) { mark.y += mark.h; mark.h = -mark.h; }
  }
  return mark;
}

export function boundsOf(mark) {
  switch (mark.type) {
    case "pin": return { x: mark.x, y: mark.y, w: 0, h: 0 };
    case "box": case "circle": return mark;
    case "arrow": return {
      x: Math.min(mark.x1, mark.x2), y: Math.min(mark.y1, mark.y2),
      w: Math.abs(mark.x2 - mark.x1), h: Math.abs(mark.y2 - mark.y1),
    };
    case "pen": {
      const xs = mark.points.map((point) => point[0]);
      const ys = mark.points.map((point) => point[1]);
      const x = Math.min(...xs), y = Math.min(...ys);
      return { x, y, w: Math.max(...xs) - x, h: Math.max(...ys) - y };
    }
  }
}

/** Where a note's numbered badge goes: the pin itself, an arrow's tail, or a shape's corner, which
 *  for a circle is outside it, clear of what it is around. */
export function badgeAt(mark) {
  if (mark.type === "arrow") return { x: mark.x1, y: mark.y1 };
  if (mark.type === "pen") return { x: mark.points[0][0], y: mark.points[0][1] };
  return { x: mark.x, y: mark.y };
}

/** The mark as an SVG path in points. `headPt` is the size of an arrow's head. */
export function pathOf(mark, box, headPt) {
  const at = (x, y) => `${(x * box.w).toFixed(2)} ${(y * box.h).toFixed(2)}`;
  switch (mark.type) {
    case "pin": return "";
    case "box": {
      const { x, y, w, h } = finish({ ...mark });
      return `M${at(x, y)} L${at(x + w, y)} L${at(x + w, y + h)} L${at(x, y + h)} Z`;
    }
    case "circle": {
      const { x, y, w, h } = finish({ ...mark });
      const radii = `${(w * box.w) / 2} ${(h * box.h) / 2} 0 1 1`;
      return `M${at(x, y + h / 2)} A${radii} ${at(x + w, y + h / 2)} A${radii} ${at(x, y + h / 2)}`;
    }
    case "arrow": {
      const from = [mark.x1 * box.w, mark.y1 * box.h], to = [mark.x2 * box.w, mark.y2 * box.h];
      const angle = Math.atan2(to[1] - from[1], to[0] - from[0]);
      const barb = (turn) =>
        `${(to[0] - headPt * Math.cos(angle + turn)).toFixed(2)} ${(to[1] - headPt * Math.sin(angle + turn)).toFixed(2)}`;
      return `M${from.join(" ")} L${to.join(" ")} M${barb(0.5)} L${to.join(" ")} L${barb(-0.5)}`;
    }
    case "pen": return "M" + mark.points.map(([x, y]) => at(x, y)).join(" L");
  }
}

/** Fills an overlay with every note's marks. The badges are buttons beside the drawing. */
export function drawMarks(host, box, notes, { active, number, zoom, onPick }) {
  host.querySelector(":scope > .marks")?.remove();
  for (const badge of host.querySelectorAll(":scope > .badge")) badge.remove();
  if (!notes.some((note) => note.marks.length)) return;
  const svg = document.createElementNS(SVG, "svg");
  svg.classList.add("marks");
  if (box.w > 1) svg.setAttribute("viewBox", `0 0 ${box.w} ${box.h}`);
  for (const note of notes) {
    const group = document.createElementNS(SVG, "g");
    group.setAttribute("class", [note.status, note.id === active ? "active" : ""].join(" "));
    if (note.id) group.dataset.note = note.id;
    for (const mark of note.marks) {
      for (const layer of ["halo", "shape"]) {
        const path = document.createElementNS(SVG, "path");
        path.setAttribute("class", layer);
        path.setAttribute("d", pathOf(mark, box, 16 / zoom));
        group.append(path);
      }
    }
    svg.append(group);
    if (!note.marks.length) continue;
    const at = badgeAt(note.marks[0]);
    const badge = document.createElement("button");
    badge.className = `badge ${note.status} ${note.id === active ? "active" : ""}`;
    badge.textContent = number(note) || "+";
    badge.style.left = `${at.x * box.w}px`;
    badge.style.top = `${at.y * box.h}px`;
    badge.title = note.text ?? "";
    badge.dataset.note = note.id;
    badge.addEventListener("click", () => onPick(note.id));
    host.append(badge);
  }
  host.append(svg);
}

/** The screen with one note's marks painted on it, as a PNG for whoever reads the note. */
export async function pictureOf(source, box, note, number) {
  const image = new Image();
  image.src = source;
  await image.decode();
  const width = Math.min(image.naturalWidth, 1800);
  const scale = width / box.w;
  // Room for a mark that runs over the screen's edge.
  const margin = Math.round(28 * Math.max(1, scale));
  const canvas = document.createElement("canvas");
  canvas.width = width + margin * 2;
  canvas.height = Math.round(box.h * scale) + margin * 2;
  const paint = canvas.getContext("2d");
  paint.fillStyle = "#808080";
  paint.fillRect(0, 0, canvas.width, canvas.height);
  paint.translate(margin, margin);
  paint.drawImage(image, 0, 0, width, box.h * scale);
  paint.scale(scale, scale);
  paint.lineCap = paint.lineJoin = "round";
  for (const mark of note.marks) {
    const path = new Path2D(pathOf(mark, box, 14));
    for (const [color, wide] of [["#000a", 6], ["#ff5a36", 3]]) {
      paint.strokeStyle = color;
      paint.lineWidth = wide / Math.max(1, scale / 2);
      paint.stroke(path);
    }
  }
  if (note.marks.length) {
    const at = badgeAt(note.marks[0]);
    const radius = 22 / scale;
    paint.beginPath();
    paint.arc(at.x * box.w, at.y * box.h, radius, 0, 7);
    paint.fillStyle = "#ff5a36";
    paint.fill();
    paint.fillStyle = "#fff";
    paint.font = `700 ${radius * 1.15}px system-ui`;
    paint.textAlign = "center";
    paint.textBaseline = "middle";
    paint.fillText(String(number), at.x * box.w, at.y * box.h);
  }
  return new Promise((done) => canvas.toBlob(done, "image/png"));
}
