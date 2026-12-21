// SPDX-License-Identifier: LGPL-3.0-only
// Plays back the panel service's refreshes, simulated by the server, with
// the look and timing of the e-paper panel: full and fast refreshes flash
// the whole panel and bring red in last; partial refreshes change only their
// windows and leave faint ghosts until the next full refresh.
"use strict";

const $ = (selector) => document.querySelector(selector);
const main = $("main");
const S = JSON.parse(main.dataset.strings);
// The panel's pixels are composed in `source` at its own size and then
// scaled to the screen's pixels: first by a whole factor without smoothing,
// then the rest with smoothing. A thin stroke so never drops out, as it
// would if the browser scaled the pixels as they are.
const canvas = $("#panel");
const context = canvas.getContext("2d");
const source = document.createElement("canvas");
const sourceContext = source.getContext("2d");
const enlarged = document.createElement("canvas");
const enlargedContext = enlarged.getContext("2d");
const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)");

const PAPER = [236, 233, 224];
const INK = [30, 30, 33];
const RED = [176, 30, 32];
const GREY = [118, 118, 116];
const MID = [150, 148, 142];

let sim = null;
let frames = new Map();
let pending = new Map();
let image = null;
let ghosts = new Map();
let speed = 1;
let playing = true;
let anchorVirtual = 0;
let anchorReal = 0;
let lastKey = "";
let current = -2;

// ---------------------------------------------------------------- clock

function virtualNow() {
  return playing
    ? anchorVirtual + ((performance.now() - anchorReal) / 1000) * speed
    : anchorVirtual;
}

function seek(seconds) {
  anchorVirtual = sim ? Math.min(sim.until, Math.max(sim.from - 5, seconds)) : seconds;
  anchorReal = performance.now();
  lastKey = "";
}

function setSpeed(value) {
  seek(virtualNow());
  speed = value;
  for (const button of document.querySelectorAll("#speeds button")) {
    button.setAttribute("aria-pressed", String(Number(button.dataset.speed) === speed));
  }
}

function setPlaying(value) {
  seek(virtualNow());
  playing = value;
  $("#play").textContent = playing ? S.pause : S.play;
}

// ---------------------------------------------------------------- data

let loadSequence = 0;

// Load a generated timeline. Only the most recent selection can replace the
// active run. On a slow Pi a run can take a minute: the page shows how long
// it has waited and says why when there is nothing to show.
async function load(panel, fresh) {
  const sequence = ++loadSequence;
  const started = performance.now();
  const waiting = () => {
    const seconds = Math.round((performance.now() - started) / 1000);
    $("#state").textContent = seconds < 2 ? S.loading : `${S.loading} ${seconds} ${S.seconds}`;
  };
  waiting();
  const ticker = setInterval(waiting, 1000);
  const query = new URLSearchParams();
  if (panel) query.set("panel", panel);
  if (fresh) query.set("fresh", "true");
  let next = null;
  try {
    for (;;) {
      const response = await fetch(`/api/v1/panel/simulation?${query}`, { cache: "no-store" });
      if (sequence !== loadSequence) return;
      if (response.ok) {
        next = await response.json();
        break;
      }
      const reason = await response.text();
      // Still busy with an earlier run: keep waiting while the page is open.
      if (response.status === 503 && response.headers.has("Retry-After")) {
        await new Promise((resolve) => setTimeout(resolve, 2000));
        if (sequence !== loadSequence) return;
        continue;
      }
      throw new Error(
        /clock/i.test(reason)
          ? S.noClock
          : response.status === 503
            ? S.failed
            : `${S.error} (HTTP ${response.status})`,
      );
    }
    if (sequence !== loadSequence) return;
    show(next);
  } catch (error) {
    if (sequence === loadSequence) {
      $("#state").textContent =
        error instanceof TypeError ? `${S.error}: ${error.message}` : error.message;
      console.error(error);
    }
  } finally {
    clearInterval(ticker);
  }
}

// Make `next` the active run.
function show(next) {
  sim = next;
  frames = new Map();
  pending = new Map();
  ghosts = new Map();
  source.width = sim.width;
  source.height = sim.height;
  image = sourceContext.createImageData(sim.width, sim.height);
  fit();
  sim.accent = sim.palette === "tricolor" ? RED : sim.palette === "grayscale" ? GREY : INK;
  sim.colour = sim.palette === "tricolor";
  buildModels();
  buildTimeline();
  buildLog();
  buildSummary();
  seek(Date.now() / 1000);
  current = -2;
  prefetch();
}

function decode(buffer) {
  const runs = new Uint8Array(buffer);
  const pixels = new Uint8Array(sim.width * sim.height);
  let at = 0;
  for (let i = 0; i + 2 < runs.length; i += 3) {
    const length = runs[i + 1] | (runs[i + 2] << 8);
    pixels.fill(runs[i], at, at + length);
    at += length;
  }
  return pixels;
}

function frame(index) {
  if (frames.has(index)) return frames.get(index);
  if (!pending.has(index)) {
    const generation = sim.generation;
    pending.set(
      index,
      fetch(`/api/v1/panel/frame/${generation}/${index}`)
        .then((response) =>
          response.ok ? response.arrayBuffer() : Promise.reject(response.status),
        )
        .then((buffer) => {
          if (sim.generation === generation) {
            frames.set(index, decode(buffer));
            lastKey = "";
          }
        })
        .catch((status) => {
          if (status === 404) load(sim.panel);
        }),
    );
  }
  return null;
}

// Fetch the frames in the order they are needed, a few at a time.
async function prefetch() {
  const generation = sim.generation;
  const order = [...new Set(sim.events.map((event) => event.frame))];
  for (const index of order) {
    if (sim.generation !== generation) return;
    frame(index);
    await pending.get(index);
  }
}

// ---------------------------------------------------------------- drawing

function eventAt(seconds) {
  let low = 0;
  let high = sim.events.length - 1;
  let found = -1;
  while (low <= high) {
    const middle = (low + high) >> 1;
    if (sim.events[middle].at <= seconds) {
      found = middle;
      low = middle + 1;
    } else {
      high = middle - 1;
    }
  }
  return found;
}

const blank = () => new Uint8Array(sim.width * sim.height);

function before(index) {
  return index > 0 ? frame(sim.events[index - 1].frame) : blank();
}

// Faint ghosts left after the windows of partial refreshes changed, per
// pixel 0 to 3, until a full refresh clears them.
function ghostsAfter(index) {
  if (index < 0 || sim.events[index].kind !== "partial") return null;
  if (ghosts.has(index)) return ghosts.get(index);
  const old = before(index);
  const now = frame(sim.events[index].frame);
  if (!old || !now) return null;
  const previous = ghostsAfter(index - 1);
  const result = previous ? previous.slice() : new Uint8Array(now.length);
  for (const [left, top, right, bottom] of sim.events[index].regions) {
    for (let y = top; y < bottom; y++) {
      for (let i = y * sim.width + left, end = y * sim.width + right; i < end; i++) {
        if (old[i] !== now[i] && result[i] < 3) result[i]++;
      }
    }
  }
  ghosts.set(index, result);
  if (ghosts.size > 24) ghosts.delete(ghosts.keys().next().value);
  return result;
}

function put(i, colour) {
  const o = i * 4;
  image.data[o] = colour[0];
  image.data[o + 1] = colour[1];
  image.data[o + 2] = colour[2];
  image.data[o + 3] = 255;
}

function inkColour(ink) {
  return ink === 0 ? PAPER : ink === 1 ? INK : sim.accent;
}

function mix(a, b, t) {
  return [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t];
}

function paint(pixels, ghost) {
  const shade = [PAPER, mix(PAPER, INK, 0.035), mix(PAPER, INK, 0.06), mix(PAPER, INK, 0.085)];
  for (let i = 0; i < pixels.length; i++) {
    put(i, pixels[i] === 0 && ghost ? shade[ghost[i]] : inkColour(pixels[i]));
  }
}

// Stages of a full or fast refresh as (end, stage), after Waveshare's
// waveforms: the old image flashes inverted, the panel goes black and white,
// the new image appears in black and the red pigment comes in last. Without
// flashing (fast playback, reduced motion) it fades through white instead.
function stages(event, flashing) {
  if (!flashing) {
    return sim.colour
      ? [
          [0.3, "old"],
          [0.5, "white"],
          [0.7, "black-only"],
          [1, "red-in"],
        ]
      : [
          [0.4, "old"],
          [0.6, "white"],
          [1, "new"],
        ];
  }
  if (sim.colour && event.kind === "full") {
    return [
      [0.05, "old-inverted"],
      [0.1, "old"],
      [0.15, "old-inverted"],
      [0.22, "black"],
      [0.29, "white"],
      [0.36, "black"],
      [0.43, "white"],
      [0.55, "black-only"],
      [1, "red-in"],
    ];
  }
  if (sim.colour) {
    return [
      [0.08, "old-inverted"],
      [0.16, "black"],
      [0.24, "white"],
      [0.4, "black-only"],
      [1, "red-in"],
    ];
  }
  if (event.kind === "full") {
    return [
      [0.15, "old-inverted"],
      [0.3, "black"],
      [0.45, "white"],
      [0.65, "new-inverted"],
      [1, "new"],
    ];
  }
  return [
    [0.35, "old-inverted"],
    [0.6, "new-inverted"],
    [1, "new"],
  ];
}

function drawFull(event, old, now, progress, flashing) {
  const list = stages(event, flashing);
  let start = 0;
  let stage = list[list.length - 1][1];
  let local = 1;
  for (const [end, name] of list) {
    if (progress < end) {
      stage = name;
      local = (progress - start) / (end - start);
      break;
    }
    start = end;
  }
  const red = mix(INK, sim.accent, Math.min(1, local * 1.15) ** 0.7);
  const fade = (from, to) => mix(from, to, local);
  for (let i = 0; i < now.length; i++) {
    let colour;
    switch (stage) {
      case "old":
        colour = flashing ? inkColour(old[i]) : fade(inkColour(old[i]), PAPER);
        break;
      case "old-inverted":
        colour = old[i] === 0 ? INK : PAPER;
        break;
      case "black":
        colour = INK;
        break;
      case "white":
        colour = PAPER;
        break;
      case "black-only":
        colour = now[i] === 0 ? PAPER : flashing ? INK : fade(PAPER, INK);
        break;
      case "new-inverted":
        colour = now[i] === 0 ? INK : PAPER;
        break;
      case "red-in":
        colour = now[i] === 0 ? PAPER : now[i] === 1 ? INK : red;
        break;
      default:
        colour = inkColour(now[i]);
    }
    put(i, colour);
  }
}

function drawPartial(event, old, now, progress, ghost) {
  paint(old, ghost);
  for (const [left, top, right, bottom] of event.regions) {
    for (let y = top; y < bottom; y++) {
      for (let i = y * sim.width + left, end = y * sim.width + right; i < end; i++) {
        if (old[i] === now[i]) continue;
        put(i, progress < 0.25 ? inkColour(old[i]) : progress < 0.6 ? MID : inkColour(now[i]));
      }
    }
  }
}

// Sizes the canvas to the screen pixels it covers.
function fit() {
  if (!sim) return;
  const width = Math.max(1, Math.round(canvas.getBoundingClientRect().width * devicePixelRatio));
  const height = Math.round((width * sim.height) / sim.width);
  if (canvas.width !== width || canvas.height !== height) {
    canvas.width = width;
    canvas.height = height;
  }
  lastKey = "";
}

function present() {
  const factor = Math.max(1, Math.floor(canvas.width / sim.width));
  let scaled = source;
  if (factor > 1) {
    if (enlarged.width !== sim.width * factor) {
      enlarged.width = sim.width * factor;
      enlarged.height = sim.height * factor;
    }
    enlargedContext.imageSmoothingEnabled = false;
    enlargedContext.drawImage(source, 0, 0, enlarged.width, enlarged.height);
    scaled = enlarged;
  }
  context.imageSmoothingEnabled = true;
  context.imageSmoothingQuality = "high";
  context.drawImage(scaled, 0, 0, canvas.width, canvas.height);
}

function drawWindows(event, active) {
  if (!$("#windows").checked || !event || event.kind !== "partial") return;
  context.save();
  context.scale(canvas.width / sim.width, canvas.height / sim.height);
  context.strokeStyle = active ? "rgba(37, 99, 235, .95)" : "rgba(37, 99, 235, .45)";
  context.fillStyle = active ? "rgba(37, 99, 235, .08)" : "rgba(0, 0, 0, 0)";
  context.lineWidth = 2;
  context.setLineDash([6, 4]);
  for (const [left, top, right, bottom] of event.regions) {
    context.fillRect(left, top, right - left, bottom - top);
    context.strokeRect(left + 1, top + 1, right - left - 2, bottom - top - 2);
  }
  context.restore();
}

function draw(seconds) {
  const index = eventAt(seconds);
  const event = sim.events[index];
  const progress = event ? (seconds - event.at) / event.seconds : 1;
  const active = event && progress < 1;
  // Flash only when each stage lasts long enough on screen to be calm.
  const flashing = active && !reducedMotion.matches && event.seconds / speed / 9 >= 0.25;
  const key = active ? `${index}:${progress.toFixed(3)}` : `${index}:${$("#windows").checked}`;
  if (key === lastKey) return;
  if (index < 0) {
    paint(blank(), null);
  } else {
    const now = frame(event.frame);
    const old = before(index);
    if (!now || !old) return;
    if (!active) {
      paint(now, ghostsAfter(index));
    } else if (event.kind === "partial") {
      drawPartial(event, old, now, progress, ghostsAfter(index - 1));
    } else {
      drawFull(event, old, now, progress, flashing);
    }
  }
  lastKey = key;
  sourceContext.putImageData(image, 0, 0);
  present();
  drawWindows(event, active);
}

// ---------------------------------------------------------------- readouts

const time = (seconds, withSeconds = true) =>
  new Date(seconds * 1000).toLocaleTimeString(S.locale, {
    hour: "2-digit",
    minute: "2-digit",
    second: withSeconds ? "2-digit" : undefined,
  });
const number = (value, digits = 1) =>
  value.toLocaleString(S.locale, { minimumFractionDigits: digits, maximumFractionDigits: digits });
const label = (kind) => S[kind];

function details(event) {
  const parts = [];
  if (event.kind === "partial") {
    parts.push(`${event.regions.length} ${event.regions.length === 1 ? S.window : S.windows}`);
  }
  if (event.dropped) parts.push(`${event.dropped}× ${S.dropped}`);
  if (sim.stops.length > 1) parts.push(`${S.rotate}: ${sim.stops[event.stop]}`);
  return parts.join(" · ");
}

function readout(seconds) {
  $("#clock").textContent = time(seconds);
  const index = eventAt(seconds);
  const event = sim.events[index];
  const badge = $("#badge");
  if (event && seconds - event.at < event.seconds) {
    const elapsed = seconds - event.at;
    badge.hidden = false;
    badge.dataset.kind = event.kind;
    $("#badge-text").textContent =
      `${label(event.kind)} · ${number(elapsed)} / ${number(event.seconds)} ${S.seconds}`;
    $("#badge-bar").style.width = `${(elapsed / event.seconds) * 100}%`;
    $("#state").textContent = details(event);
  } else {
    badge.hidden = true;
    const next = sim.events[index + 1];
    const upcoming = next
      ? `${S.next}: ${time(next.at)} (${label(`${next.kind}Short`)}, in ${Math.max(0, Math.round(next.at - seconds))} ${S.seconds})`
      : S.none;
    $("#state").textContent =
      index < 0 ? `${S.before} ${time(sim.from)}` : `${S.idle} · ${upcoming}`;
  }
  const span = sim.until - sim.from;
  const offset = Math.min(1, Math.max(0, (seconds - sim.from) / span));
  $("#playhead").style.left = `${offset * 100}%`;
  $("#timeline").setAttribute("aria-valuenow", String(Math.round(seconds - sim.from)));
  $("#timeline").setAttribute("aria-valuetext", time(seconds));
  if (index !== current) {
    const rows = $("#log tbody").rows;
    if (rows[current]) rows[current].classList.remove("current");
    if (rows[index]) rows[index].classList.add("current");
    current = index;
  }
}

function buildTimeline() {
  const ticks = $("#ticks");
  ticks.replaceChildren();
  const span = sim.until - sim.from;
  for (const event of sim.events) {
    const tick = document.createElement("span");
    tick.className = `tick ${event.kind}`;
    tick.style.left = `${((event.at - sim.from) / span) * 100}%`;
    tick.style.width = `max(2px, ${(event.seconds / span) * 100}%)`;
    tick.title = `${time(event.at)} · ${label(event.kind)}`;
    ticks.append(tick);
  }
  $("#from").textContent = time(sim.from, false);
  $("#until").textContent = time(sim.until, false);
  $("#legend").replaceChildren(
    ...["full", "fast", "partial"].map((kind) => {
      const item = document.createElement("span");
      item.className = `key ${kind}`;
      item.textContent = label(`${kind}Short`);
      return item;
    }),
  );
}

function buildLog() {
  const body = $("#log tbody");
  body.replaceChildren();
  sim.events.forEach((event, index) => {
    const row = body.insertRow();
    row.tabIndex = 0;
    row.dataset.kind = event.kind;
    for (const text of [
      time(event.at),
      label(event.kind),
      `${number(event.seconds)} ${S.seconds}`,
      details(event),
    ]) {
      row.insertCell().textContent = text;
    }
    const go = () => seek(sim.events[index].at);
    row.addEventListener("click", go);
    row.addEventListener("keydown", (key) => {
      if (key.key === "Enter" || key.key === " ") {
        key.preventDefault();
        go();
      }
    });
  });
}

function buildSummary() {
  const count = (kind) => sim.events.filter((event) => event.kind === kind).length;
  const busy = sim.events.reduce((sum, event) => sum + event.seconds, 0);
  const rows = [
    [S.full, count("full")],
    [S.fast, count("fast")],
    [S.partial, sim.partial ? count("partial") : S.partialOff],
    [
      S.busy,
      `${number((busy / (sim.until - sim.from)) * 100)} % · ${number(busy / 60)} ${S.minutes}`,
    ],
    [S.dataAt, time(sim.data_at)],
  ];
  $("#summary").replaceChildren(
    ...rows.map(([name, value]) => {
      const row = document.createElement("tr");
      const head = document.createElement("th");
      const cell = document.createElement("td");
      head.textContent = name;
      cell.textContent = String(value);
      row.append(head, cell);
      return row;
    }),
  );
}

function buildModels() {
  const select = $("#model");
  select.replaceChildren(
    ...sim.panels.map((panel) => {
      const option = document.createElement("option");
      option.value = panel.name;
      option.textContent =
        panel.name === sim.configured ? `${panel.label} (${S.configured})` : panel.label;
      option.selected = panel.name === sim.panel;
      return option;
    }),
  );
}

// ---------------------------------------------------------------- controls

function setup() {
  $("#now").textContent = S.now;
  $("#rerun").textContent = S.rerun;
  $("#windows-label").textContent = S.showWindows;
  $("#speeds").setAttribute("aria-label", S.speed);
  $("#model").setAttribute("aria-label", S.panel);
  $("#summary-title").textContent = S.summary;
  $("#timeline").setAttribute("aria-label", S.time);
  for (const [id, text] of [
    ["h-time", S.time],
    ["h-kind", S.kind],
    ["h-duration", S.duration],
    ["h-details", S.details],
  ]) {
    $(`#${id}`).textContent = text;
  }
  $("#play").addEventListener("click", () => setPlaying(!playing));
  for (const button of document.querySelectorAll("#speeds button")) {
    button.addEventListener("click", () => setSpeed(Number(button.dataset.speed)));
  }
  $("#now").addEventListener("click", () => {
    setSpeed(1);
    seek(Date.now() / 1000);
    setPlaying(true);
  });
  $("#rerun").addEventListener("click", () => load(sim && sim.panel, true));
  $("#model").addEventListener("change", (change) => load(change.target.value, false));
  $("#windows").addEventListener("change", () => (lastKey = ""));
  const timeline = $("#timeline");
  const fromPointer = (pointer) => {
    const box = timeline.getBoundingClientRect();
    const offset = Math.min(1, Math.max(0, (pointer.clientX - box.left) / box.width));
    seek(sim.from + offset * (sim.until - sim.from));
  };
  timeline.addEventListener("pointerdown", (pointer) => {
    timeline.setPointerCapture(pointer.pointerId);
    fromPointer(pointer);
  });
  timeline.addEventListener("pointermove", (pointer) => {
    if (timeline.hasPointerCapture(pointer.pointerId)) fromPointer(pointer);
  });
  timeline.addEventListener("keydown", (key) => {
    const step = { ArrowLeft: -60, ArrowRight: 60, PageDown: -600, PageUp: 600 }[key.key];
    if (step) {
      key.preventDefault();
      seek(virtualNow() + step);
    }
  });
  setSpeed(1);
  setPlaying(true);
}

function tick() {
  if (sim && !document.hidden) {
    let seconds = virtualNow();
    if (seconds >= sim.until) {
      seek(sim.until);
      setPlaying(false);
      seconds = sim.until;
    }
    draw(seconds);
    readout(seconds);
  }
  requestAnimationFrame(tick);
}

new ResizeObserver(fit).observe(canvas);
window.matchMedia(`(resolution: ${devicePixelRatio}dppx)`).addEventListener("change", fit);

setup();
load(new URLSearchParams(location.search).get("panel"), false);
requestAnimationFrame(tick);
