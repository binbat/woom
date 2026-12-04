#!/usr/bin/env python3
"""CPU-only HTTP adapter for the lightweight offline Paraformer recognizer.

Requests use the caption bot correction protocol: a little-endian u32 context
length, UTF-8 context, then 16 kHz mono signed 16-bit PCM. Paraformer does not
support contextual decoding, so the context is accepted for protocol parity
but not passed to the model.
"""

import json
import os
import time
from http.server import BaseHTTPRequestHandler, HTTPServer

import numpy as np
import sherpa_onnx

MODEL_DIR = os.environ.get(
    "PARAFORMER_MODEL_DIR", "/opt/sherpa-onnx-paraformer-zh-small-2024-03-09"
)
MODEL_PATH = os.environ.get(
    "PARAFORMER_MODEL_PATH", os.path.join(MODEL_DIR, "model.int8.onnx")
)
TOKENS_PATH = os.environ.get(
    "PARAFORMER_TOKENS_PATH", os.path.join(MODEL_DIR, "tokens.txt")
)
HOST = os.environ.get("PARAFORMER_HOST", "127.0.0.1")
PORT = int(os.environ.get("PARAFORMER_PORT", "6007"))
NUM_THREADS = int(os.environ.get("PARAFORMER_NUM_THREADS", "1"))
MAX_AUDIO_SECONDS = 30

print(f"loading int8 Paraformer from {MODEL_PATH}", flush=True)
recognizer = sherpa_onnx.OfflineRecognizer.from_paraformer(
    paraformer=MODEL_PATH,
    tokens=TOKENS_PATH,
    num_threads=NUM_THREADS,
    sample_rate=16000,
    feature_dim=80,
    decoding_method="greedy_search",
)
print(f"Paraformer ready; correction endpoint listening on http://{HOST}:{PORT}", flush=True)


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_POST(self):
        if self.path != "/transcribe":
            self.send_error(404)
            return
        try:
            length = int(self.headers.get("Content-Length", "0"))
        except ValueError:
            self.send_error(400, "invalid content length")
            return
        max_bytes = MAX_AUDIO_SECONDS * 16000 * 2 + 4100
        if length < 6 or length > max_bytes:
            self.send_error(413, "audio must be between 1 sample and 30 seconds")
            return
        body = self.rfile.read(length)
        if len(body) != length:
            self.send_error(400, "incomplete request body")
            return

        context_len = int.from_bytes(body[:4], "little")
        pcm_start = 4 + context_len
        if context_len > 4096 or pcm_start >= len(body):
            self.send_error(400, "invalid context header or empty audio")
            return
        try:
            body[4:pcm_start].decode("utf-8")
        except UnicodeDecodeError:
            self.send_error(400, "context must be UTF-8")
            return
        pcm = body[pcm_start:]
        if len(pcm) % 2:
            self.send_error(400, "expected complete s16le PCM samples")
            return

        started = time.monotonic()
        samples = np.frombuffer(pcm, dtype="<i2").astype(np.float32) / 32768.0
        try:
            stream = recognizer.create_stream()
            stream.accept_waveform(16000, samples)
            recognizer.decode_stream(stream)
            text = stream.result.text.strip()
        except Exception as error:
            print(f"Paraformer inference failed: {error}", flush=True)
            self.send_error(500, "Paraformer inference failed")
            return

        payload = json.dumps({"text": text}, ensure_ascii=False).encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)
        print(
            f"recognized {len(pcm) / 32000:.1f}s in {time.monotonic() - started:.3f}s",
            flush=True,
        )

    def log_message(self, _format, *_args):
        return


HTTPServer((HOST, PORT), Handler).serve_forever()
