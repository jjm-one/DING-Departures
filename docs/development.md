# Development

The repository is a Cargo workspace. The root package contains the shared library and four service binaries. The `app/` package contains the browser client.

## Source layout

| Area                                                               | Responsibility                                                                                                        |
| ------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------- |
| `src/bin/collector.rs`, `src/feed/`, `src/timetable.rs`            | Poll DING (with failover to EFA-BW), import the GTFS timetable, and write the shared departure dataset.                                         |
| `src/bin/web/`                                                     | Serve the local board, PNG previews, diagnostics, and panel simulation.                                               |
| `src/bin/spi.rs`, `src/panel/`, `src/refresh/`                     | Plan panel updates and drive the Waveshare hardware. The planner can run without hardware for the browser simulation. |
| `src/render/`, `src/typeset.rs`                                    | Draw the board and report layout geometry for browser animation and panel refresh planning.                           |
| `src/bin/public_web.rs`                                            | Serve the installable app and relay DING requests.                                                                    |
| `src/config.rs`, `src/model.rs`, `src/storage.rs`, `src/health.rs` | Parse station settings, define the dataset, write it atomically, and evaluate service health.                         |
| `app/src/`, `app/static/`                                          | Browser routing, settings, polling, rendering, animations, and offline assets.                                        |

Each service is a separate Cargo feature named after its binary. Run `cargo doc --all-features --no-deps --open` to read the Rust API documentation.

## Build the public app

Use the Rust toolchain pinned in `rust-toolchain.toml`, the WebAssembly target, and a `wasm-bindgen-cli` version matching `Cargo.lock`.

```sh
rustup target add wasm32-unknown-unknown
version=$(sed -n '/^name = "wasm-bindgen"$/{n;s/^version = "\(.*\)"$/\1/p;}' Cargo.lock)
cargo install --locked wasm-bindgen-cli --version "$version"
sh scripts/build-app.sh dist/app
PUBLIC_WEB_ROOT=dist/app cargo run --locked --no-default-features --features public-web --bin public-web
```

The build uses Binaryen when `wasm-opt` is available at version 116 or later. Set `WASM_OPT=0` to skip this step.

## Repository scripts

Run the scripts from the repository root.

| Script                                                        | Purpose                                                                                                         |
| ------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------- |
| `scripts/build-app.sh [directory]`                            | Build WebAssembly and bindings, copy static assets, and write the versioned service worker.                     |
| `scripts/collect-licenses.sh SERVICE OUTPUT [PACKAGE TARGET]` | Collect Cargo dependency notices for a service or the browser package. Requires `jq`.                           |
| `scripts/update-icons.sh [version]`                           | Generate `src/icons.rs` from Material Symbols Rounded and copy the upstream license. Requires npm and Python 3. |
| `scripts/app-icons.mjs`                                       | Rasterize the source SVG into installation icons. Run with Node.js and `@resvg/resvg-js` installed.             |

Each script documents its inputs, dependencies, and output files in its header.

## Run checks

Native builds need a C toolchain for the Rustls AWS-LC provider. CMake supports platforms that use the provider's CMake build.

```sh
cargo fmt --all --check
cargo clippy --locked --all-features --all-targets -- -D warnings
cargo test --locked --all-features
cargo clippy --locked -p ding-departures-app --target wasm32-unknown-unknown -- -D warnings
cargo test --locked -p ding-departures-app
```

Tests use mock SPI and GPIO and a local stand-in for DING. To inspect the renderer's type and pictograms, run `DESIGN_SHEET=sheet.pgm cargo test --lib design_sheet`.

## Build and publish containers

CI validates the Compose profiles and builds each service on native Linux AMD64 and ARM64 runners. Each build exports a Docker image for smoke testing and an OCI archive for publishing. CI checks the archive's image configuration digest against the Docker image that runs the tests.

Successful pushes to `main` publish the tested OCI manifests to GHCR using the repository's `GITHUB_TOKEN`. An OCI index combines the two architectures and records the source revision. Promotion to `latest` runs in a queue and checks commit ancestry before replacing a tag.

If a GHCR package already exists, grant this repository write access under the package's **Manage Actions access** settings. For tag selection and deployment, see the [operations guide](operations.md#container-images).
