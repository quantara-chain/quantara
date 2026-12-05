FROM rust:1-bookworm AS build
WORKDIR /src
# rust-toolchain.toml selects the toolchain and installs the wasm target.
COPY rust-toolchain.toml .
RUN (rustup show active-toolchain || rustup toolchain install) && rustup target add wasm32-unknown-unknown && rustc --version && rustup target list --installed
RUN cargo install wasm-bindgen-cli --version 0.2.130 --locked
COPY . .
RUN cargo build --release --bins \
 && cargo build --release -p qnta-relayer --bin qnta-relayer \
 && cargo build --release --target wasm32-unknown-unknown -p qnta-wasm \
 && wasm-bindgen --target web --out-dir /src/web/wallet/pkg \
      /src/target/wasm32-unknown-unknown/release/qnta_wasm.wasm

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates python3 \
 && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/qntad /usr/local/bin/qntad
COPY --from=build /src/target/release/qnta-wallet /usr/local/bin/qnta-wallet
COPY --from=build /src/target/release/qnta-miner /usr/local/bin/qnta-miner
COPY --from=build /src/target/release/qnta-explorer /usr/local/bin/qnta-explorer
COPY --from=build /src/target/release/qnta-faucet /usr/local/bin/qnta-faucet
COPY --from=build /src/target/release/qnta-anchor /usr/local/bin/qnta-anchor
COPY --from=build /src/target/release/qnta-fees /usr/local/bin/qnta-fees
COPY --from=build /src/target/release/qnta-relayer /usr/local/bin/qnta-relayer
COPY --from=build /src/web /opt/quantara/web
COPY --from=build /src/assets /opt/quantara/assets
COPY scripts/serve-wallet.sh /usr/local/bin/serve-wallet
COPY scripts/seed-entry.sh /usr/local/bin/seed-entry
RUN chmod +x /usr/local/bin/serve-wallet /usr/local/bin/seed-entry
EXPOSE 10000
CMD ["qntad", "--datadir", "/var/qnta", "--listen", "0.0.0.0:18444", "--rpc", "0.0.0.0:10000"]
