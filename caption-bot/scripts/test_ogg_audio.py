"""Transport/decoder regression tests; no models, credentials or network needed."""

import asyncio
import json
import unittest
from pathlib import Path

import numpy as np
from websockets.asyncio.client import connect
from websockets.asyncio.server import serve

from ogg_audio import OggOpusDecoder, decode_ogg
from sherpa_ws_server import handle

AUDIO = (Path(__file__).resolve().parents[2] / "tests/fixtures/audio/tone.ogg").read_bytes()


class AudioTests(unittest.TestCase):
    def test_fragmented_stream_matches_complete_file(self):
        expected = decode_ogg(AUDIO)
        decoder = OggOpusDecoder()
        parts = [decoder.feed(AUDIO[i:i + 17]) for i in range(0, len(AUDIO), 17)]
        parts.append(decoder.finish())
        np.testing.assert_array_equal(np.concatenate(parts), expected)
        self.assertEqual(len(expected), 9816)  # includes pre-skip, resampler tail
        self.assertGreater(float(np.sqrt(np.mean(expected ** 2))), 0.04)
        self.assertLess(float(np.sqrt(np.mean(expected ** 2))), 0.1)

    def test_bad_checksum_truncation_and_duration_are_rejected(self):
        corrupt = bytearray(AUDIO)
        corrupt[-1] ^= 1
        for data in (b"RIFF" + bytes(100), AUDIO[:-1], corrupt, AUDIO + AUDIO):
            with self.subTest(length=len(data)), self.assertRaises(ValueError):
                decode_ogg(data)
        with self.assertRaises(ValueError):
            decode_ogg(AUDIO, max_seconds=0)


class FakeStream:
    def __init__(self):
        self.samples = 0
        self.finished = False

    def accept_waveform(self, rate, samples):
        assert rate == 16000
        self.samples += len(samples)

    def input_finished(self):
        self.finished = True


class FakeRecognizer:
    def create_stream(self):
        self.stream = FakeStream()
        return self.stream

    def is_ready(self, _stream):
        return False

    def get_result(self, stream):
        return str(stream.samples)

    def is_endpoint(self, _stream):
        return False

    def reset(self, _stream):
        pass


class StreamingTests(unittest.IsolatedAsyncioTestCase):
    async def test_sherpa_adapter_decodes_ogg_and_flushes_tail_before_final(self):
        recognizer = FakeRecognizer()
        async with serve(lambda ws: handle(ws, recognizer), "127.0.0.1", 0) as server:
            port = server.sockets[0].getsockname()[1]
            async with connect(f"ws://127.0.0.1:{port}") as ws:
                await ws.send(json.dumps({"type": "start", "sampleRate": 48000,
                                          "channels": 1, "format": "ogg/opus"}))
                self.assertEqual(json.loads(await ws.recv()), {"type": "ready"})
                for offset in range(0, len(AUDIO), 101):
                    await ws.send(AUDIO[offset:offset + 101])
                await ws.send('{"type":"stop"}')
                while True:
                    message = json.loads(await asyncio.wait_for(ws.recv(), 3))
                    if message["type"] == "final":
                        self.assertEqual(message["text"], "9816")
                        self.assertTrue(recognizer.stream.finished)
                        break
                self.assertEqual(json.loads(await ws.recv()), {"type": "done"})


if __name__ == "__main__":
    unittest.main()
