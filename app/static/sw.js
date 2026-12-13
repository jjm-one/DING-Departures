// SPDX-License-Identifier: LGPL-3.0-only
// Keeps the app available offline. Departures (/api/) always come from the
// network; the app shows the last ones it has when that fails.
const VERSION = "__VERSION__";
const CACHE = `ding-app-${VERSION}`;
const FILES = [
  "/",
  "/app.css",
  "/boot.js",
  "/app.js",
  "/app_bg.wasm",
  "/manifest.webmanifest",
  "/jjm-one-logo.svg",
  "/license.txt",
  "/fonts/inter-variable.ttf",
  "/icons/icon.svg",
  "/icons/icon-192.png",
  "/icons/icon-512.png",
  "/icons/icon-maskable-512.png",
  "/icons/apple-touch-icon.png",
];

// Finish precaching the entire shell before this worker can control a page.
self.addEventListener("install", (event) => {
  event.waitUntil(
    caches
      .open(CACHE)
      .then((cache) => cache.addAll(FILES.map((path) => new Request(path, { cache: "reload" }))))
      .then(() => self.skipWaiting()),
  );
});

// Reclaim only caches owned by this app.
self.addEventListener("activate", (event) => {
  event.waitUntil(
    caches
      .keys()
      .then((keys) =>
        Promise.all(
          keys
            .filter((key) => key.startsWith("ding-app-") && key !== CACHE)
            .map((key) => caches.delete(key)),
        ),
      )
      .then(() => self.clients.claim()),
  );
});

self.addEventListener("fetch", (event) => {
  const url = new URL(event.request.url);
  if (
    event.request.method !== "GET" ||
    url.origin !== self.location.origin ||
    url.pathname.startsWith("/api/") ||
    url.pathname === "/health"
  ) {
    return;
  }
  const key = url.pathname === "/index.html" ? "/" : url.pathname;
  event.respondWith(
    caches
      .open(CACHE)
      .then((cache) => cache.match(key))
      .then((hit) => hit || fetch(event.request)),
  );
});
