FROM rust:1.99-alpine AS builder

WORKDIR /app

RUN apk add --no-cache musl-dev

COPY Cargo.toml Cargo.lock build.rs ./
COPY crates ./crates
COPY woom-ai ./woom-ai
COPY woom-caption-worker ./woom-caption-worker
COPY src ./src

RUN cargo build --release --locked -p woom-dev-oidc

FROM alpine:3.23 AS bin

COPY --from=builder /app/target/release/woom-dev-oidc /usr/bin/woom-dev-oidc

EXPOSE 4001/tcp

ENTRYPOINT ["/usr/bin/woom-dev-oidc"]
