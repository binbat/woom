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
RUN cargo build --release --locked --bin woom-caption-worker --features captions

FROM alpine:3.23
RUN apk add --no-cache ca-certificates
COPY --from=builder /app/target/release/woom-caption-worker /usr/bin/woom-caption-worker
ENTRYPOINT ["/usr/bin/woom-caption-worker"]
CMD ["--config", "/etc/woom/woom.toml"]
