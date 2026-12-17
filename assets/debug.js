// SPDX-License-Identifier: LGPL-3.0-only
// Counts the diagnostics page's countdowns down each second.
const pad = (value) => String(value).padStart(2, "0");
function tick() {
  const now = Date.now();
  for (const element of document.querySelectorAll("time.countdown")) {
    const seconds = Math.round((Date.parse(element.dateTime) - now) / 1000);
    element.textContent =
      seconds <= 0 ? element.dataset.now : `in ${Math.floor(seconds / 60)}:${pad(seconds % 60)}`;
  }
}
tick();
setInterval(tick, 1000);
