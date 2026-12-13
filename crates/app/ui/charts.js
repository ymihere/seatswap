// The statistics and burn-plan charts (`heat` and `lanes`). Plain elements,
// no chart library. Every colour is a CSS token or the colour the caller hands
// in (an account's colour is its view's colour). The one tooltip of every chart
// lives here: a mark with a `tip` shows it on hover and on keyboard focus.

import { WEEKDAYS, clear, h } from "./common.js";

// ---------------------------------------------------------------------------
// the one tooltip
// ---------------------------------------------------------------------------

let tipNode = null;

function ensureTip() {
  if (!tipNode && typeof document !== "undefined") {
    tipNode = h("div", { class: "chart-tip", role: "tooltip", hidden: true });
    document.body.appendChild(tipNode);
  }
  return tipNode;
}

function placeTip(anchor, event) {
  const node = ensureTip();
  if (!node) return;
  const gap = 10;
  let x;
  let y;
  if (event && Number.isFinite(event.clientX) && Number.isFinite(event.clientY)) {
    x = event.clientX + gap;
    y = event.clientY + gap;
  } else if (anchor && typeof anchor.getBoundingClientRect === "function") {
    const box = anchor.getBoundingClientRect();
    x = box.left + box.width / 2;
    y = box.top;
  } else {
    x = gap;
    y = gap;
  }
  node.style.left = `${x}px`;
  node.style.top = `${y}px`;
  const box = node.getBoundingClientRect();
  const width = typeof window === "undefined" ? 280 : window.innerWidth;
  const height = typeof window === "undefined" ? 800 : window.innerHeight;
  if (box.right > width - gap) node.style.left = `${Math.max(gap, width - box.width - gap)}px`;
  if (box.bottom > height - gap) node.style.top = `${Math.max(gap, y - box.height - gap * 2)}px`;
}

function showTip(text, anchor, event) {
  if (text === null || text === undefined || text === "") return;
  const node = ensureTip();
  if (!node) return;
  clear(node);
  const parts = String(text).split("|");
  for (const [index, part] of parts.entries()) {
    node.appendChild(
      h("div", {
        class: index === 0 ? "chart-tip-title" : "chart-tip-line",
        text: part.trim(),
      })
    );
  }
  node.hidden = false;
  placeTip(anchor, event);
}

export function hideTip() {
  if (tipNode) tipNode.hidden = true;
}

// A mark that carries a tip: hover and keyboard focus both show it.
function attachTip(node, text) {
  if (text === null || text === undefined || text === "") return node;
  if (!node.hasAttribute("tabindex")) node.setAttribute("tabindex", "0");
  node.addEventListener("mouseenter", (event) => showTip(text, node, event));
  node.addEventListener("mousemove", (event) => placeTip(node, event));
  node.addEventListener("mouseleave", hideTip);
  node.addEventListener("focus", () => showTip(text, node));
  node.addEventListener("blur", hideTip);
  return node;
}

function finite(value) {
  return typeof value === "number" && Number.isFinite(value);
}

function clampPercent(value) {
  if (!finite(value)) return 0;
  return Math.max(0, Math.min(100, value));
}

function timeOf(value) {
  const time = value instanceof Date ? value.getTime() : Date.parse(value);
  if (!Number.isFinite(time)) {
    throw new Error(`chart time is not a date: ${JSON.stringify(value)}`);
  }
  return time;
}

// ---------------------------------------------------------------------------
// heat — Activity's weekday × hour heat map
// ---------------------------------------------------------------------------

// `values` is row-major, 7 rows of 24 columns, Monday first. The colour strength
// is the value over the largest one. `tip(row, col, value)` writes the tooltip;
// the page knows the weekday and hour names. Optional `right` adds one right-hand
// text column per row (`{ head, headTip, rows: [{ text, className, tip }] }`)
// using the chart's one tooltip.
export function heat({ rows = 7, cols = 24, values, tip, right = null } = {}) {
  if (!Array.isArray(values)) throw new Error("heat needs a list of values");
  const expected = rows * cols;
  if (values.length !== expected) {
    throw new Error(`heat needs ${expected} values, got ${values.length}`);
  }
  const hasRight = right !== null && right !== undefined;
  if (hasRight) {
    if (typeof right !== "object" || !Array.isArray(right.rows) || right.rows.length !== rows) {
      throw new Error(`heat right column needs ${rows} rows`);
    }
  }
  let max = 0;
  for (const value of values) {
    if (finite(value) && value > max) max = value;
  }
  const root = h("div", {
    class: `chart chart-heat${hasRight ? " chart-heat-has-right" : ""}`,
  });
  root.style.setProperty("--chart-heat-columns", `repeat(${cols}, minmax(0, 1fr))`);

  const axis = h("div", { class: "chart-heat-row chart-heat-axis" });
  axis.appendChild(h("span", { class: "chart-heat-day" }));
  for (let col = 0; col < cols; col += 1) {
    axis.appendChild(
      h("span", {
        class: "chart-heat-hour",
        text: col % 3 === 0 ? String(col).padStart(2, "0") : "",
      })
    );
  }
  if (hasRight) {
    const headEl = h("span", {
      class: "chart-heat-right-head",
      text: typeof right.head === "string" ? right.head : "",
    });
    if (typeof right.headTip === "string" && right.headTip !== "") {
      attachTip(headEl, right.headTip);
    }
    axis.appendChild(headEl);
  }
  root.appendChild(axis);

  for (let row = 0; row < rows; row += 1) {
    const line = h("div", { class: "chart-heat-row" });
    line.appendChild(
      h("span", { class: "chart-heat-day", text: WEEKDAYS[row] !== undefined ? WEEKDAYS[row] : "" })
    );
    for (let col = 0; col < cols; col += 1) {
      const value = values[row * cols + col];
      const strength = finite(value) && max > 0 ? clampPercent((value / max) * 100) : 0;
      const cell = h("div", {
        class: "chart-heat-cell chart-heat-tone",
        style: { "--chart-heat-strength": `${strength}%` },
      });
      if (typeof tip === "function") attachTip(cell, tip(row, col, value));
      line.appendChild(cell);
    }
    if (hasRight) {
      const entry = right.rows[row];
      const cls =
        entry && typeof entry.className === "string" && entry.className !== ""
          ? `chart-heat-right ${entry.className}`
          : "chart-heat-right";
      const cellEl = h("span", {
        class: cls,
        text: entry && typeof entry.text === "string" ? entry.text : "",
      });
      if (entry && typeof entry.tip === "string" && entry.tip !== "") {
        attachTip(cellEl, entry.tip);
      }
      line.appendChild(cellEl);
    }
    root.appendChild(line);
  }
  return root;
}

// ---------------------------------------------------------------------------
// lanes — the Burn plan's timeline of the next 7 days
// ---------------------------------------------------------------------------

// One lane per account: `blocks` are [from, to] pairs, `marks` single times.
// `color` on a lane paints its blocks; `blockTips` and `markTips` (parallel
// lists) write their tooltips. `ticks` are { at, label } day ticks.
export function lanes({ lanes, from, to, ticks } = {}) {
  if (!Array.isArray(lanes)) throw new Error("lanes needs a list of lanes");
  const start = timeOf(from);
  const end = timeOf(to);
  if (end <= start) {
    throw new Error("lanes needs a from before its to");
  }
  const xOf = (time) => clampPercent(((time - start) / (end - start)) * 100);
  const root = h("div", { class: "chart chart-lanes" });

  const axis = h("div", { class: "chart-lanes-row chart-lanes-axis" });
  axis.appendChild(h("span", { class: "chart-lanes-label" }));
  const axisTrack = h("div", { class: "chart-lanes-track" });
  for (const tick of Array.isArray(ticks) ? ticks : []) {
    const at = timeOf(tick && tick.at !== undefined ? tick.at : tick);
    if (at < start || at > end) continue;
    const mark = h("span", {
      class: "chart-lanes-tick",
      style: { left: `${xOf(at)}%` },
      text: String(tick && tick.label !== undefined ? tick.label : ""),
    });
    axisTrack.appendChild(mark);
  }
  axis.appendChild(axisTrack);
  root.appendChild(axis);

  for (const lane of lanes) {
    const row = h("div", { class: `chart-lanes-row${lane.className ? ` ${lane.className}` : ""}` });
    const label = h("span", { class: "chart-lanes-label" });
    if (lane.label !== undefined && lane.label !== null) {
      if (typeof lane.label === "string" || typeof lane.label === "number") {
        label.appendChild(document.createTextNode(String(lane.label)));
      } else {
        label.appendChild(lane.label);
      }
    }
    row.appendChild(label);
    const track = h("div", { class: "chart-lanes-track" });
    const blocks = Array.isArray(lane.blocks) ? lane.blocks : [];
    for (const [index, block] of blocks.entries()) {
      if (!Array.isArray(block) || block.length < 2) {
        throw new Error(`a lane block is a from and a to, not ${JSON.stringify(block)}`);
      }
      const blockStart = timeOf(block[0]);
      const blockEnd = timeOf(block[1]);
      if (blockEnd <= blockStart) {
        throw new Error(`a lane block ends before it starts: ${JSON.stringify(block)}`);
      }
      // A block shorter than the axis's width still gets a visible sliver.
      const left = xOf(Math.max(start, blockStart));
      const width = Math.max(0.35, xOf(Math.min(end, blockEnd)) - left);
      const piece = h("i", {
        style: { left: `${left}%`, width: `${width}%`, background: lane.color },
      });
      const tip = Array.isArray(lane.blockTips) ? lane.blockTips[index] : undefined;
      attachTip(piece, tip);
      track.appendChild(piece);
    }
    const marks = Array.isArray(lane.marks) ? lane.marks : [];
    for (const [index, mark] of marks.entries()) {
      const at = timeOf(mark);
      if (at < start || at > end) continue;
      const line = h("u", { style: { left: `${xOf(at)}%` } });
      const tip = Array.isArray(lane.markTips) ? lane.markTips[index] : undefined;
      attachTip(line, tip);
      track.appendChild(line);
    }
    row.appendChild(track);
    root.appendChild(row);
  }
  return root;
}
