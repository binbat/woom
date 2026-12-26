FROM node:26-alpine AS builder-node

WORKDIR /app

COPY package.json package-lock.json ./

RUN npm ci

COPY . .

RUN npm run build

FROM rust:1.99-alpine AS builder
ENV CARGO_HTTP_MULTIPLEXING=false CARGO_HTTP_TIMEOUT=120 CARGO_NET_RETRY=10

WORKDIR /app

RUN apk add --no-cache musl-dev

COPY Cargo.toml Cargo.lock ./

COPY . .

COPY --from=builder-node /app/static/dist /app/static/dist

ARG WOOM_VERSION
ARG WOOM_COMMIT_HASH

RUN cargo build --release --locked

FROM alpine:3.23 AS bin

COPY --from=builder /app/target/release/woom-api /usr/bin/woom-api
COPY --from=builder /app/target/release/woom-worker /usr/bin/woom-worker

EXPOSE 4000/tcp 4002/tcp

ENTRYPOINT ["/usr/bin/woom-api"]
