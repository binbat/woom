FROM node:26-alpine AS builder-node

WORKDIR /app
COPY package.json package-lock.json ./
RUN npm ci
COPY . .
RUN npm run build

FROM rust:1.99-alpine AS builder
ENV CARGO_HTTP_MULTIPLEXING=false CARGO_HTTP_TIMEOUT=120 CARGO_NET_RETRY=10
WORKDIR /app
RUN apk add --no-cache musl-dev cmake make
COPY . .
COPY --from=builder-node /app/static/dist /app/static/dist
ARG WOOM_VERSION
ARG WOOM_COMMIT_HASH
RUN cargo build --release --locked --features all-in-one \
    --bin woom --bin woom-api --bin woom-worker --bin woom-ai --bin woom-caption-worker

FROM alpine:3.23 AS bin
RUN apk add --no-cache ca-certificates
COPY --from=builder /app/target/release/woom /usr/bin/woom
COPY --from=builder /app/target/release/woom-api /usr/bin/woom-api
COPY --from=builder /app/target/release/woom-worker /usr/bin/woom-worker
COPY --from=builder /app/target/release/woom-ai /usr/bin/woom-ai
COPY --from=builder /app/target/release/woom-caption-worker /usr/bin/woom-caption-worker
EXPOSE 4000/tcp 4002/tcp 6005/tcp
ENTRYPOINT ["/usr/bin/woom"]
CMD ["--config", "/etc/woom/woom.toml"]
