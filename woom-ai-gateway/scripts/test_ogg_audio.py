"""Transport/decoder regression tests; no models, credentials or network needed."""

import unittest
from pathlib import Path

import numpy as np

from ogg_audio import OggOpusDecoder, decode_ogg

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


if __name__ == "__main__":
    unittest.main()
