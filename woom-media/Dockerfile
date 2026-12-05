FROM rust:1.99-alpine AS builder

WORKDIR /app/woom-media

RUN apk add --no-cache musl-dev cmake make

COPY woom-media/Cargo.toml woom-media/Cargo.lock ./
COPY woom-media/src ./src
COPY crates/woom-audio /app/crates/woom-audio

RUN cargo build --release --locked

FROM alpine:3.23

RUN apk add --no-cache ca-certificates

COPY --from=builder /app/woom-media/target/release/woom-media /usr/bin/woom-media

ENTRYPOINT ["/usr/bin/woom-media"]
