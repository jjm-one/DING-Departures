// SPDX-License-Identifier: LGPL-3.0-only
// Render the installable app icons from app/static/icons/icon.svg.
// Usage: node scripts/app-icons.mjs
// Requires Node.js and @resvg/resvg-js. Output PNGs replace their files in app/static/icons/.
// The maskable and Apple touch icons extend the background to the edge of the tile.
import { readFileSync, writeFileSync } from "node:fs";
import { Resvg } from "@resvg/resvg-js";

const icons = new URL("../app/static/icons/", import.meta.url);
const original = readFileSync(new URL("icon.svg", icons), "utf8");
const maskable = original.replace('rx="112" ', "");

for (const [name, size, source] of [
  ["icon-192.png", 192, original],
  ["icon-512.png", 512, original],
  ["icon-maskable-512.png", 512, maskable],
  ["apple-touch-icon.png", 180, maskable],
]) {
  const renderer = new Resvg(source, { fitTo: { mode: "width", value: size } });
  writeFileSync(new URL(name, icons), renderer.render().asPng());
}
