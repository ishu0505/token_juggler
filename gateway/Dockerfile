# Multi-stage build for tokenjuggler-gateway.
# Build from the repository root so `include_str!("../../src/tokenjuggler/limiter/lua/*.lua")` resolves:
#   docker build -f gateway/Dockerfile -t tokenjuggler-gateway:local .

FROM rust:1.89-slim AS builder
WORKDIR /build
RUN apt-get update && apt-get install -y --no-install-recommends pkg-config libssl-dev ca-certificates && rm -rf /var/lib/apt/lists/*

COPY src/tokenjuggler/limiter/lua ./src/tokenjuggler/limiter/lua
COPY gateway/Cargo.toml gateway/Cargo.lock ./gateway/
COPY gateway/src ./gateway/src

WORKDIR /build/gateway
RUN cargo build --release --locked

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=builder /build/gateway/target/release/tokenjuggler-gateway /usr/local/bin/tokenjuggler-gateway

ENV TOKENJUGGLER_LISTEN_ADDR=0.0.0.0:8080
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/tokenjuggler-gateway"]
