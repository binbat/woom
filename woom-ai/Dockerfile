FROM node:26-alpine AS builder-node
WORKDIR /app
COPY package.json package-lock.json ./
RUN npm ci
COPY . .
RUN npm run build

FROM rust:1.99-bookworm AS builder
ENV CARGO_HTTP_MULTIPLEXING=false CARGO_HTTP_TIMEOUT=120 CARGO_NET_RETRY=10
WORKDIR /app
RUN apt-get update && apt-get install -y --no-install-recommends cmake \
    && rm -rf /var/lib/apt/lists/*
COPY . .
COPY --from=builder-node /app/static/dist /app/static/dist
RUN cargo build --release --locked --bin woom-ai --features local-speech

FROM debian:bookworm-slim AS models
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl bzip2 \
    && rm -rf /var/lib/apt/lists/*

FROM models AS streaming-model
ARG MODEL_URL=https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-streaming-zipformer-bilingual-zh-en-2023-02-20.tar.bz2
ARG MODEL_DIR=sherpa-onnx-streaming-zipformer-bilingual-zh-en-2023-02-20
RUN curl -fsSL "$MODEL_URL" -o /tmp/model.tar.bz2 \
    && tar -xjf /tmp/model.tar.bz2 -C /opt \
    && mv "/opt/${MODEL_DIR}" /model \
    && find /model -name '*.onnx' ! -name '*.int8.onnx' -delete \
    && rm -rf /model/test_wavs /tmp/model.tar.bz2

FROM models AS correction-model
ARG MODEL_URL=https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-paraformer-zh-2024-03-09.tar.bz2
ARG MODEL_DIR=sherpa-onnx-paraformer-zh-2024-03-09
RUN curl -fsSL "$MODEL_URL" -o /tmp/model.tar.bz2 \
    && tar -xjf /tmp/model.tar.bz2 -C /opt \
    && mv "/opt/${MODEL_DIR}" /model \
    && find /model -name '*.onnx' ! -name '*.int8.onnx' -delete \
    && rm -rf /model/test_wavs /tmp/model.tar.bz2

FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates libstdc++6 libgomp1 \
    && rm -rf /var/lib/apt/lists/*
COPY --from=builder /app/target/release/woom-ai /usr/local/bin/woom-ai
ENV WOOM__AI__LISTEN=0.0.0.0:6005
EXPOSE 6005
ENTRYPOINT ["woom-ai"]
CMD ["--config", "/etc/woom/woom.toml", "serve"]

FROM runtime AS stt
COPY --from=streaming-model /model /opt/model
ENV WOOM__AI__STREAMING__MODEL_DIR=/opt/model \
    WOOM__AI__STREAMING__LISTEN=0.0.0.0:6006
EXPOSE 6006
CMD ["--config", "/etc/woom/woom.toml", "streaming"]

FROM runtime AS paraformer
COPY --from=correction-model /model /opt/model
ENV WOOM__AI__CORRECTION__MODEL_DIR=/opt/model \
    WOOM__AI__CORRECTION__LISTEN=0.0.0.0:6007 \
    WOOM__AI__CORRECTION__NUM_THREADS=1
EXPOSE 6007
CMD ["--config", "/etc/woom/woom.toml", "corrector"]
