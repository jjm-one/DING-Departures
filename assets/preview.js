// SPDX-License-Identifier: LGPL-3.0-only
const frame = document.querySelector("#frame");
// The board changes at most every few seconds (notice pages, new data);
// unchanged frames cost a 304.
const INTERVAL = 5000;
const MAX_SCALE = 3;
let previousTag = null;
let previousUrl = null;
let previousScale = 0;
let timer = null;

// Ask the server for as many pixels as the screen shows, so the browser never
// has to stretch the image (which blurs the text on high-DPI screens).
function scale() {
  const devicePixels = frame.getBoundingClientRect().width * (window.devicePixelRatio || 1);
  return Math.min(MAX_SCALE, Math.max(1, Math.ceil(devicePixels / 800 - 0.05)));
}

// Keep the current image for an unchanged response and release superseded image URLs.
async function updateFrame() {
  timer = null;
  try {
    const wanted = scale();
    if (wanted !== previousScale) previousTag = null;
    const response = await fetch(`/api/v1/frame?scale=${wanted}`, {
      cache: "no-store",
      headers: previousTag ? { "If-None-Match": previousTag } : {},
    });
    if (response.ok) {
      const url = URL.createObjectURL(await response.blob());
      frame.src = url;
      if (previousUrl) URL.revokeObjectURL(previousUrl);
      previousUrl = url;
      previousTag = response.headers.get("ETag");
      previousScale = wanted;
    }
  } catch {
    // Keep showing the last frame while the server is unreachable.
  } finally {
    schedule(INTERVAL);
  }
}

function schedule(delay) {
  if (timer === null && !document.hidden) timer = setTimeout(updateFrame, delay);
}

// Stop polling in background tabs; refresh immediately when shown again.
document.addEventListener("visibilitychange", () => {
  if (document.hidden) {
    clearTimeout(timer);
    timer = null;
  } else {
    schedule(0);
  }
});
schedule(0);
