FROM rust:1.99-alpine AS builder

WORKDIR /app/caption-bot

RUN apk add --no-cache musl-dev cmake make

COPY caption-bot/Cargo.toml caption-bot/Cargo.lock ./
COPY caption-bot/src ./src
COPY crates/woom-audio /app/crates/woom-audio

RUN cargo build --release --locked

FROM alpine:3.23

RUN apk add --no-cache ca-certificates

COPY --from=builder /app/caption-bot/target/release/woom-caption /usr/bin/woom-caption

ENTRYPOINT ["/usr/bin/woom-caption"]
