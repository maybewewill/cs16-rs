# syntax=docker/dockerfile:1.7

ARG RUST_IMAGE=rust:1.100-slim-bookworm
ARG DEBIAN_IMAGE=debian:bookworm-slim

FROM ${RUST_IMAGE} AS builder

RUN apt-get update \
    && apt-get install -y --no-install-recommends cmake make g++ pkg-config libasound2-dev \
    && rm -rf /var/lib/apt/lists/* \
    && rustup target add wasm32-unknown-unknown

WORKDIR /src

# Copy workspace manifests, cargo config, crates, web UI, mods, configs, docs, and SDKs for locked builds.
COPY Cargo.toml Cargo.lock ./
COPY .cargo ./.cargo
COPY crates ./crates
COPY xtask ./xtask
COPY web ./web
COPY mods ./mods
COPY configs ./configs
COPY docs ./docs
COPY sdk ./sdk

RUN WBG_VER="$(awk '/^name = "wasm-bindgen"$/{getline; gsub(/"/, "", $3); print $3; exit}' Cargo.lock)" \
    && cargo install --locked wasm-bindgen-cli --version "${WBG_VER}" \
    && cargo build --locked --release -p cs-server --bin cs-server \
    && strip /src/target/release/cs-server \
    && cargo run --locked --release -p xtask -- build-web --release --out /src/dist/web

FROM ${DEBIAN_IMAGE} AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --create-home --home-dir /home/cs16 --shell /usr/sbin/nologin cs16 \
    && mkdir -p /app/web /app/mods /app/configs /gamedir \
    && chown -R cs16:cs16 /app

COPY --from=builder /src/target/release/cs-server /usr/local/bin/cs-server
COPY --from=builder --chown=cs16:cs16 /src/dist/web /app/web
COPY --from=builder --chown=cs16:cs16 /src/mods /app/mods
COPY --from=builder --chown=cs16:cs16 /src/configs /app/configs

ENV CS16_GAMEDIR=/gamedir \
    RUST_LOG=info

WORKDIR /app
USER cs16

EXPOSE 27015/udp
EXPOSE 27016/tcp

ENTRYPOINT ["/usr/local/bin/cs-server"]
CMD [ \
    "--proto48", \
    "--gamedir", "/gamedir", \
    "--port", "27015", \
    "--web-port", "27016", \
    "--web-dir", "/app/web", \
    "--map", "de_dust2" \
]
