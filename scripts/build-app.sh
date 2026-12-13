#!/bin/sh
# SPDX-License-Identifier: LGPL-3.0-only
# Build the installable app served by public-web.
# Usage: sh scripts/build-app.sh [OUTPUT_DIR]
# Run from the repository root. OUTPUT_DIR defaults to dist/app and is replaced.
# Requires the wasm32-unknown-unknown target and the wasm-bindgen-cli version in Cargo.lock.
# Optional dependencies: Binaryen with wasm-opt 116 or later.
# Environment: CARGO_TARGET_DIR locates Cargo output, CARGO_FLAGS adds build arguments,
# and WASM_OPT=0 skips WebAssembly optimization.

set -eu
out=${1:-dist/app}
target=${CARGO_TARGET_DIR:-target}
cargo build --locked --profile wasm -p ding-departures-app --target wasm32-unknown-unknown ${CARGO_FLAGS:-}
rm -rf "$out"
mkdir -p "$out/fonts" "$out/icons"
wasm-bindgen --target web --no-typescript --out-dir "$out" --out-name app \
    "$target/wasm32-unknown-unknown/wasm/ding_departures_app.wasm"
# Use the optimizer only when it supports the reference tables emitted by wasm-bindgen.
opt_version=$(wasm-opt --version 2>/dev/null | sed -n 's/^wasm-opt version \([0-9]*\).*/\1/p')
if [ "${WASM_OPT:-1}" = 1 ] && [ "${opt_version:-0}" -ge 116 ]; then
    wasm-opt -Os --strip-debug \
        --enable-bulk-memory --enable-nontrapping-float-to-int --enable-sign-ext \
        --enable-mutable-globals --enable-reference-types --enable-multivalue \
        "$out/app_bg.wasm" -o "$out/app_bg.wasm"
else
    echo "wasm-opt 116 or newer not found; the app stays larger" >&2
fi
cp app/static/index.html app/static/boot.js app/static/app.css app/static/manifest.webmanifest "$out/"
cp app/static/icons/* "$out/icons/"
cp assets/jjm-one-logo.svg "$out/"
cat LICENSE COPYING > "$out/license.txt"
cp assets/fonts/InterVariable.ttf "$out/fonts/inter-variable.ttf"
# Include every delivered file and the worker template in the cache version.
version=$(
    {
        (cd "$out" && find . -type f | LC_ALL=C sort | while IFS= read -r file; do
            sha256sum "$file"
        done)
        sha256sum app/static/sw.js
    } | sha256sum | cut -c1-16
)
sed "s/__VERSION__/$version/" app/static/sw.js > "$out/sw.js"
echo "Built the app into $out (version $version)"
