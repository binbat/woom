#!/usr/bin/env python3
"""Bridge caption-bot PCM requests to an OpenAI-compatible Qwen ASR API.

The default base URL/model target Alibaba Cloud Model Studio's compatible
audio transcription API. Set QWEN_API_BASE_URL and QWEN_API_MODEL to point at a
different compatible remote provider or a locally served Qwen model.
"""

import io
import base64
import json
import os
import time
import urllib.error
import urllib.request
import wave
from http.server import BaseHTTPRequestHandler, HTTPServer

HOST = os.environ.get("QWEN_HOST", "127.0.0.1")
PORT = int(os.environ.get("QWEN_PORT", "6008"))
MAX_AUDIO_SECONDS = 30
BASE_URL = os.environ.get(
    "QWEN_API_BASE_URL", "https://dashscope.aliyuncs.com/compatible-mode/v1"
).rstrip("/")
MODEL = os.environ.get("QWEN_API_MODEL", "qwen3-asr-flash")
API_KEY = os.environ.get("QWEN_API_KEY", os.environ.get("DASHSCOPE_API_KEY", ""))
TIMEOUT_SECS = int(os.environ.get("QWEN_API_TIMEOUT_SECS", "90"))
ENDPOINT = f"{BASE_URL}/chat/completions"

print(
    f"Qwen API adapter configured for model {MODEL} at {BASE_URL}; "
    f"listening on http://{HOST}:{PORT}",
    flush=True,
)


def make_wav(pcm: bytes) -> bytes:
    output = io.BytesIO()
    with wave.open(output, "wb") as wav:
        wav.setnchannels(1)
        wav.setsampwidth(2)
        wav.setframerate(16000)
        wav.writeframes(pcm)
    return output.getvalue()


def transcribe(pcm: bytes) -> str:
    wav = make_wav(pcm)
    data_uri = "data:audio/wav;base64," + base64.b64encode(wav).decode("ascii")
    body = json.dumps(
        {
            "model": MODEL,
            "messages": [
                {
                    "role": "user",
                    "content": [
                        {
                            "type": "input_audio",
                            "input_audio": {"data": data_uri},
                        }
                    ],
                }
            ],
            "stream": False,
            "asr_options": {"enable_itn": False},
        }
    ).encode("utf-8")
    headers = {"Content-Type": "application/json"}
    if API_KEY:
        headers["Authorization"] = f"Bearer {API_KEY}"
    request = urllib.request.Request(
        ENDPOINT,
        data=body,
        headers=headers,
        method="POST",
    )
    try:
        with urllib.request.urlopen(request, timeout=TIMEOUT_SECS) as response:
            payload = json.loads(response.read())
    except urllib.error.HTTPError as error:
        detail = error.read(2048).decode("utf-8", errors="replace")
        raise RuntimeError(f"Qwen API returned HTTP {error.code}: {detail}") from error
    content = payload.get("choices", [{}])[0].get("message", {}).get("content")
    if isinstance(content, list):
        text = "".join(item.get("text", "") for item in content if isinstance(item, dict))
    else:
        text = content
    if not isinstance(text, str):
        raise RuntimeError("Qwen API response did not contain a text field")
    return text.strip()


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
        try:
            text = transcribe(pcm)
        except Exception as error:
            print(f"Qwen API transcription failed: {error}", flush=True)
            self.send_error(502, "Qwen API transcription failed")
            return

        payload = json.dumps({"text": text}, ensure_ascii=False).encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)
        print(
            f"transcribed {len(pcm) / 32000:.1f}s via Qwen API in "
            f"{time.monotonic() - started:.2f}s",
            flush=True,
        )

    def log_message(self, _format, *_args):
        return


if not API_KEY and "localhost" not in BASE_URL and "127.0.0.1" not in BASE_URL:
    print("warning: set QWEN_API_KEY or DASHSCOPE_API_KEY before API requests", flush=True)
HTTPServer((HOST, PORT), Handler).serve_forever()
