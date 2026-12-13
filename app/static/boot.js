// SPDX-License-Identifier: LGPL-3.0-only
// Loads the app (WebAssembly); everything else happens there.
import init from "/app.js";

init({ module_or_path: "/app_bg.wasm" }).catch((error) => {
  const message = document.getElementById("loading");
  if (message) {
    message.textContent = "Die App konnte nicht starten. · The app could not start.";
  }
  console.error(error);
});
