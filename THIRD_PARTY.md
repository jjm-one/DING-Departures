# Third-party notices

DING Departures contributors hold the 2026 project copyright. The project uses [LGPL-3.0-only](LICENSE), which incorporates the [GPLv3 terms](COPYING).

## Bundled assets and hardware references

| Component                            | Attribution and source                                                                                                                              | License or notice                                           |
| ------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------- |
| Inter 4.001                          | The Inter Project Authors. The bundled variable TrueType font comes from the `inter-ui` npm package and preserves the outlines of the WOFF2 source. | [SIL Open Font License 1.1](assets/fonts/OFL.txt)           |
| Material Symbols Rounded, weight 400 | Google LLC. The [generated path data](src/icons.rs) comes from `@material-symbols/svg-400` and is rendered by the panel and web app.                | [Apache License 2.0](licenses/Material-Symbols-LICENSE.txt) |
| Waveshare e-paper                    | The SPI implementation follows the Waveshare reference commands.                                                                                    | [Waveshare notice](licenses/Waveshare-EPD.txt)              |

## Rust dependencies

Rust dependencies retain their individual licenses. [Cargo.lock](Cargo.lock) records their versions. The container build collects notices for the exact dependencies of each service into `/licenses/rust-dependencies.txt`. The public web image also includes `/licenses/app-rust-dependencies.txt` for the WebAssembly package.
