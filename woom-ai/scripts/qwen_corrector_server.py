#!/usr/bin/env python3
"""Local HTTP adapter for second-pass Qwen3-ASR caption correction.

The request body contains a u32 context length, UTF-8 context and Ogg/Opus audio. The server deliberately
runs MLX inference on its main thread: MLX streams are thread-local, and moving
inference into an arbitrary executor thread breaks the GPU context. This
service is separate from Zipformer's streaming WebSocket server, so inference
cannot block live audio decoding.
"""

import json
import os
import time
from http.server import BaseHTTPRequestHandler, HTTPServer

from ogg_audio import decode_ogg
import mlx.core as mx
from mlx_audio.stt import load_model

MODEL_PATH = os.environ.get("QWEN_MODEL_PATH", "/tmp/woom-qwen-1.7b")
HOST = os.environ.get("QWEN_HOST", "127.0.0.1")
PORT = int(os.environ.get("QWEN_PORT", "6008"))
LANGUAGE = os.environ.get("QWEN_LANGUAGE", "Chinese")
MAX_AUDIO_SECONDS = 30

print(f"loading Qwen3-ASR from {MODEL_PATH}", flush=True)
model = load_model(MODEL_PATH)
print(f"Qwen ready; correction endpoint listening on http://{HOST}:{PORT}", flush=True)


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
        if length < 4 or length > 8 * 1024 * 1024 + 4100:
            self.send_error(413, "Ogg/Opus request exceeds size limit")
            return
        body = self.rfile.read(length)
        if len(body) != length:
            self.send_error(400, "incomplete request body")
            return
        context_len = int.from_bytes(body[:4], "little")
        audio_start = 4 + context_len
        if context_len > 4096 or audio_start > len(body):
            self.send_error(400, "invalid context header")
            return
        try:
            context = body[4:audio_start].decode("utf-8").strip()
        except UnicodeDecodeError:
            self.send_error(400, "context must be UTF-8")
            return
        audio = body[audio_start:]
        started = time.monotonic()
        try:
            samples = decode_ogg(audio, MAX_AUDIO_SECONDS)
        except Exception:
            self.send_error(400, "expected valid Ogg/Opus audio under 30 seconds")
            return
        try:
            original_build_prompt = model._build_prompt

            def build_prompt(num_audio_tokens, language="English"):
                supported = model.config.support_languages or []
                supported_lower = {name.lower(): name for name in supported}
                lang_name = supported_lower.get(language.lower(), language)
                context_text = (
                    "Use this recent transcript only as context for names and terminology. "
                    "Transcribe only the current audio; do not repeat the context.\n"
                    + context
                    if context
                    else ""
                )
                prompt = (
                    f"<|im_start|>system\n{context_text}<|im_end|>\n"
                    f"<|im_start|>user\n<|audio_start|>{'<|audio_pad|>' * num_audio_tokens}"
                    "<|audio_end|><|im_end|>\n"
                    f"<|im_start|>assistant\nlanguage {lang_name}<asr_text>"
                )
                return mx.array(model._tokenizer.encode(prompt, return_tensors="np"))

            model._build_prompt = build_prompt
            result = model.generate(
                samples,
                language=LANGUAGE,
                max_tokens=512,
                verbose=False,
            )
            text = getattr(result, "text", str(result)).strip()
        except Exception as error:
            print(f"Qwen inference failed: {error}", flush=True)
            self.send_error(500, "Qwen inference failed")
            return
        finally:
            if "original_build_prompt" in locals():
                model._build_prompt = original_build_prompt

        payload = json.dumps({
            "text": text,
            "model": os.environ.get("QWEN_MODEL_ID", os.path.basename(MODEL_PATH.rstrip("/"))),
            "duration_ms": len(samples) * 1000 // 16000,
        }, ensure_ascii=False).encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)
        print(f"recognized {len(samples) / 16000:.1f}s in {time.monotonic() - started:.2f}s", flush=True)

    def log_message(self, _format, *_args):
        return


HTTPServer((HOST, PORT), Handler).serve_forever()
