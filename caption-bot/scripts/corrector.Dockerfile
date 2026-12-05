FROM python:3.13-slim

ARG MODEL_URL=https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-paraformer-zh-small-2024-03-09.tar.bz2
ARG MODEL_DIR=sherpa-onnx-paraformer-zh-small-2024-03-09

WORKDIR /app
COPY requirements.txt .
RUN pip install --no-cache-dir -r requirements.txt

RUN apt-get update \
    && apt-get install -y --no-install-recommends curl bzip2 \
    && curl -fsSL "$MODEL_URL" -o /tmp/model.tar.bz2 \
    && tar -xjf /tmp/model.tar.bz2 -C /opt \
    && rm /tmp/model.tar.bz2 \
    && find "/opt/${MODEL_DIR}" -name '*.onnx' ! -name '*.int8.onnx' -delete \
    && rm -rf "/opt/${MODEL_DIR}/test_wavs" \
    && apt-get purge -y curl bzip2 \
    && apt-get autoremove -y \
    && rm -rf /var/lib/apt/lists/*

COPY paraformer_corrector_server.py ogg_audio.py ./
ENV PARAFORMER_MODEL_DIR=/opt/${MODEL_DIR} \
    PARAFORMER_HOST=0.0.0.0 \
    PARAFORMER_PORT=6007 \
    PARAFORMER_NUM_THREADS=1
EXPOSE 6007
CMD ["python", "paraformer_corrector_server.py"]
