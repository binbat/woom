FROM rust:1.99-bookworm AS builder
ENV CARGO_HTTP_MULTIPLEXING=false CARGO_HTTP_TIMEOUT=120 CARGO_NET_RETRY=10
WORKDIR /app/woom-ai-gateway
RUN apt-get update && apt-get install -y --no-install-recommends cmake \
    && rm -rf /var/lib/apt/lists/*
COPY woom-ai-gateway/Cargo.toml woom-ai-gateway/Cargo.lock ./
COPY woom-ai-gateway/src ./src
COPY crates/woom-audio /app/crates/woom-audio
COPY crates/woom-usage /app/crates/woom-usage
RUN cargo build --release --locked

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

# Native sherpa/ONNX Runtime libraries are linked statically. glibc and the
# platform C++/OpenMP runtimes remain system dependencies; no Python or FFmpeg.
FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates libstdc++6 libgomp1 \
    && rm -rf /var/lib/apt/lists/*
COPY --from=builder /app/woom-ai-gateway/target/release/woom-ai-gateway /usr/local/bin/woom-ai-gateway
ENV WOOM_AI_HOST=0.0.0.0 WOOM_AI_PORT=6005
EXPOSE 6005
ENTRYPOINT ["woom-ai-gateway"]
CMD ["serve"]

FROM runtime AS stt
COPY --from=streaming-model /model /opt/model
ENV SHERPA_MODEL_DIR=/opt/model STT_WS_HOST=0.0.0.0 STT_WS_PORT=6006
EXPOSE 6006
CMD ["streaming"]

FROM runtime AS paraformer
COPY --from=correction-model /model /opt/model
ENV PARAFORMER_MODEL_DIR=/opt/model PARAFORMER_HOST=0.0.0.0 \
    PARAFORMER_PORT=6007 PARAFORMER_NUM_THREADS=1
EXPOSE 6007
CMD ["corrector"]
