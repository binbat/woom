FROM rust:1.99-alpine AS builder
ENV CARGO_HTTP_MULTIPLEXING=false CARGO_HTTP_TIMEOUT=120 CARGO_NET_RETRY=10

WORKDIR /app/woom-caption-worker

RUN apk add --no-cache musl-dev cmake make

COPY woom-caption-worker/Cargo.toml woom-caption-worker/Cargo.lock ./
COPY woom-caption-worker/src ./src
COPY crates/woom-audio /app/crates/woom-audio

RUN cargo build --release --locked

FROM alpine:3.23

RUN apk add --no-cache ca-certificates

COPY --from=builder /app/woom-caption-worker/target/release/woom-caption-worker /usr/bin/woom-caption-worker

ENTRYPOINT ["/usr/bin/woom-caption-worker"]
