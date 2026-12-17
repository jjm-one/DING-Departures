# SPDX-License-Identifier: LGPL-3.0-only
FROM rust:1.100.1-alpine AS build
RUN apk add --no-cache build-base cmake linux-headers ca-certificates jq
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY app/ app/
RUN cargo fetch --locked
COPY LICENSE COPYING ./
COPY src/ src/
COPY assets/ assets/
COPY scripts/collect-licenses.sh scripts/collect-licenses.sh
ARG SERVICE
RUN cargo build --locked --release --no-default-features --features "${SERVICE}" --bin "${SERVICE}" \
    && mkdir -p /out /data/board /data/public /panel /requests \
    && touch /data/board/.volume /data/public/.volume /requests/.volume \
    && chown -R 65532:65532 /data /requests \
    && cp "target/release/${SERVICE}" /out/service \
    && sh scripts/collect-licenses.sh "${SERVICE}" /out/rust-dependencies.txt

# The public web app: WebAssembly with its bindings and static files.
FROM rust:1.100.1-alpine AS app
RUN apk add --no-cache build-base binaryen jq \
    && rustup target add wasm32-unknown-unknown
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY app/ app/
COPY src/ src/
COPY assets/ assets/
COPY scripts/build-app.sh scripts/collect-licenses.sh scripts/
# wasm-bindgen-cli must match the wasm-bindgen crate in Cargo.lock.
RUN version=$(sed -n '/^name = "wasm-bindgen"$/{n;s/^version = "\(.*\)"$/\1/p;}' Cargo.lock) \
    && cargo install --locked wasm-bindgen-cli --version "$version"
COPY LICENSE COPYING ./
RUN sh scripts/build-app.sh /out/app \
    && sh scripts/collect-licenses.sh app /out/app-dependencies.txt ding-departures-app wasm32-unknown-unknown

FROM scratch AS runtime
LABEL org.opencontainers.image.licenses="LGPL-3.0-only"
COPY LICENSE COPYING THIRD_PARTY.md /licenses/
COPY --from=build /out/rust-dependencies.txt /licenses/rust-dependencies.txt

FROM runtime AS collector
COPY --from=build /out/service /service
COPY --from=build /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY --from=build --chown=65532:65532 /data/ /data/
USER 65532:65532
# Healthy while the collector keeps writing its dataset.
HEALTHCHECK --interval=60s --timeout=10s --start-period=3m --retries=3 CMD ["/service", "--health"]
ENTRYPOINT ["/service"]

FROM runtime AS web
COPY --from=build /out/service /service
# Requests for the panel service; a named volume takes this owner.
COPY --from=build --chown=65532:65532 /requests/ /requests/
COPY assets/fonts/OFL.txt /licenses/Inter-OFL.txt
COPY licenses/Material-Symbols-LICENSE.txt /licenses/
ENV WEB_LISTEN=0.0.0.0:8080
EXPOSE 8080
USER 65532:65532
# Healthy while the server answers its own /health endpoint.
HEALTHCHECK --interval=30s --timeout=10s --start-period=10s --retries=3 CMD ["/service", "--health"]
ENTRYPOINT ["/service"]

FROM runtime AS spi
COPY --from=build /out/service /service
COPY assets/fonts/OFL.txt licenses/Waveshare-EPD.txt licenses/Material-Symbols-LICENSE.txt /licenses/
COPY --from=build /panel/ /panel/
COPY --from=build --chown=65532:65532 /requests/ /requests/
# Healthy while the panel service's heartbeat in /panel/status.json is fresh.
HEALTHCHECK --interval=60s --timeout=10s --start-period=5m --retries=3 CMD ["/service", "--health"]
ENTRYPOINT ["/service"]

FROM runtime AS public-web
COPY --from=build /out/service /service
COPY --from=build /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY --from=app /out/app /app
COPY --from=app /out/app-dependencies.txt /licenses/app-rust-dependencies.txt
COPY assets/fonts/OFL.txt /licenses/Inter-OFL.txt
COPY licenses/Material-Symbols-LICENSE.txt /licenses/
# Usage logs and client counts; a named volume takes this owner.
COPY --from=build --chown=65532:65532 /data/public/ /data/
ENV PUBLIC_WEB_LISTEN=0.0.0.0:8090 PUBLIC_WEB_ROOT=/app PUBLIC_WEB_DATA=/data
EXPOSE 8090
USER 65532:65532
# Healthy while the server answers its own /health endpoint.
HEALTHCHECK --interval=30s --timeout=10s --start-period=10s --retries=3 CMD ["/service", "--health"]
ENTRYPOINT ["/service"]
