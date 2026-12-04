#!/usr/bin/env python3
"""WOOM STT protocol gateway: Qwen Fun-ASR-Realtime with sherpa fallback."""

import asyncio
import json
import os
import uuid
from urllib.parse import urlsplit

import websockets
from websockets.asyncio.client import connect
from websockets.asyncio.server import serve

HOST = os.environ.get("STT_WS_HOST", "0.0.0.0")
PORT = int(os.environ.get("STT_WS_PORT", "6009"))
API_KEY = os.environ.get("QWEN_API_KEY", os.environ.get("DASHSCOPE_API_KEY", ""))
MODEL = os.environ.get("QWEN_REALTIME_MODEL", "fun-asr-realtime")
FORMAT = os.environ.get("QWEN_REALTIME_FORMAT", "pcm")
FALLBACK_URL = os.environ.get("SHERPA_FALLBACK_WS_URL", "ws://stt:6006")
DEFAULT_WS_URL = "wss://dashscope.aliyuncs.com/api-ws/v1/inference"
BASE_URL = os.environ.get("DASHSCOPE_BASE_URL", "")
WS_URL = os.environ.get("QWEN_REALTIME_WS_URL", "")
if not WS_URL and BASE_URL:
    parsed = urlsplit(BASE_URL)
    if parsed.netloc:
        WS_URL = f"wss://{parsed.netloc}/api-ws/v1/inference"
WS_URL = WS_URL or DEFAULT_WS_URL


def encode(message):
    return json.dumps(message, ensure_ascii=False)


async def open_qwen():
    if not API_KEY:
        raise RuntimeError("QWEN_API_KEY is not configured")
    ws = await connect(
        WS_URL,
        additional_headers={"Authorization": f"bearer {API_KEY}"},
        open_timeout=10,
        close_timeout=2,
        max_size=4 * 1024 * 1024,
    )
    task_id = uuid.uuid4().hex
    await ws.send(
        encode(
            {
                "header": {
                    "action": "run-task",
                    "task_id": task_id,
                    "streaming": "duplex",
                },
                "payload": {
                    "task_group": "audio",
                    "task": "asr",
                    "function": "recognition",
                    "model": MODEL,
                    "parameters": {"sample_rate": 16000, "format": FORMAT},
                    "input": {},
                },
            }
        )
    )
    while True:
        event = json.loads(await asyncio.wait_for(ws.recv(), timeout=15))
        name = event.get("header", {}).get("event")
        if name == "task-started":
            return ws, task_id
        if name == "task-failed":
            raise RuntimeError("Qwen realtime task failed to start")


async def open_sherpa(start):
    ws = await connect(FALLBACK_URL, open_timeout=5, close_timeout=2)
    await ws.send(start)
    ready = json.loads(await asyncio.wait_for(ws.recv(), timeout=10))
    if ready.get("type") != "ready":
        raise RuntimeError("sherpa fallback did not become ready")
    return ws


async def handle(client):
    provider = None
    upstream = None
    try:
        start = await asyncio.wait_for(client.recv(), timeout=10)
        if not isinstance(start, str):
            await client.send(encode({"type": "error", "message": "start message required"}))
            return
        options = json.loads(start)
        if options.get("type") != "start" or options.get("sampleRate") != 16000:
            await client.send(encode({"type": "error", "message": "need 16 kHz mono PCM"}))
            return

        try:
            upstream, task_id = await open_qwen()
            provider = "qwen"
        except Exception as error:
            print(f"Qwen realtime unavailable; using sherpa fallback ({type(error).__name__})", flush=True)
            upstream = await open_sherpa(start)
            provider = "sherpa"
        await client.send(encode({"type": "ready"}))
        current_text = ""

        async def from_client():
            async for message in client:
                if provider == "sherpa":
                    await upstream.send(message)
                    if isinstance(message, str) and json.loads(message).get("type") == "stop":
                        return
                elif isinstance(message, (bytes, bytearray)):
                    await upstream.send(message)
                else:
                    payload = json.loads(message)
                    if payload.get("type") == "stop":
                        await upstream.send(
                            encode({
                                "header": {
                                    "action": "finish-task",
                                    "task_id": task_id,
                                    "streaming": "duplex",
                                },
                                "payload": {"input": {}},
                            })
                        )
                        return

        async def to_client():
            nonlocal current_text
            async for message in upstream:
                if provider == "sherpa":
                    await client.send(message)
                    if isinstance(message, str) and json.loads(message).get("type") == "final":
                        current_text = ""
                    continue
                event = json.loads(message)
                name = event.get("header", {}).get("event")
                if name == "task-failed":
                    raise RuntimeError("Qwen realtime task failed")
                if name == "task-finished":
                    return
                if name != "result-generated":
                    continue
                sentence = event.get("payload", {}).get("output", {}).get("sentence", {})
                if sentence.get("heartbeat"):
                    continue
                text = sentence.get("text", "").strip()
                if not text:
                    continue
                current_text = text
                msg_type = "final" if sentence.get("sentence_end") else "partial"
                await client.send(encode({"type": msg_type, "text": text}))
                if msg_type == "final":
                    current_text = ""

        send_task = asyncio.create_task(from_client())
        receive_task = asyncio.create_task(to_client())
        done, pending = await asyncio.wait(
            (send_task, receive_task), return_when=asyncio.FIRST_COMPLETED
        )
        if send_task in done and not receive_task.done():
            try:
                await asyncio.wait_for(receive_task, timeout=20)
            except asyncio.TimeoutError:
                receive_task.cancel()
            pending.discard(receive_task)
        for task in pending:
            task.cancel()
        await asyncio.gather(*pending, return_exceptions=True)
        for task in done:
            error = task.exception()
            if error:
                raise error
        if current_text and provider == "qwen":
            await client.send(encode({"type": "final", "text": current_text}))
    except Exception as error:
        print(f"caption provider session failed ({type(error).__name__})", flush=True)
        try:
            await client.send(encode({"type": "error", "message": "ASR provider unavailable"}))
        except Exception:
            pass
    finally:
        if upstream is not None:
            await upstream.close()


async def main():
    print(f"Qwen realtime gateway listening on {HOST}:{PORT}; fallback={FALLBACK_URL}", flush=True)
    async with serve(handle, HOST, PORT, max_size=4 * 1024 * 1024):
        await asyncio.Future()


if __name__ == "__main__":
    asyncio.run(main())
