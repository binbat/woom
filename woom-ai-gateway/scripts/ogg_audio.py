"""Incremental Ogg/Opus -> 16 kHz mono float32 for local model adapters.

Only this adapter layer decodes/resamples audio. PyAV ships FFmpeg libraries
in its wheel; neither WOOM nor the caption worker needs a decoder executable.
"""

import struct

import av
import numpy as np


def _crc_table():
    table = []
    for value in range(256):
        value <<= 24
        for _ in range(8):
            value = ((value << 1) ^ (0x04C11DB7 if value & 0x80000000 else 0)) & 0xFFFFFFFF
        table.append(value)
    return table


_CRC_TABLE = _crc_table()


def _crc(page):
    crc = 0
    for i, value in enumerate(page):
        if 22 <= i < 26:
            value = 0
        crc = ((crc << 8) & 0xFFFFFFFF) ^ _CRC_TABLE[((crc >> 24) ^ value) & 255]
    return crc


class OggOpusDecoder:
    def __init__(self):
        self.buffer = bytearray()
        self.packet = bytearray()
        self.serial = None
        self.sequence = 0
        self.headers = 0
        self.codec = None
        self.resampler = av.AudioResampler(format="fltp", layout="mono", rate=16000)
        self.skip = 0
        self.ended = False
        self.finished = False

    def _samples(self, frames):
        output = []
        for frame in frames:
            for mono in self.resampler.resample(frame):
                samples = mono.to_ndarray()[0]
                skipped = min(self.skip, len(samples))
                self.skip -= skipped
                if len(samples) > skipped:
                    output.append(samples[skipped:].copy())
        return output

    def _decode_packet(self, packet):
        if self.headers == 0:
            if (len(packet) != 19 or packet[:9] != b"OpusHead\x01"
                    or packet[9] not in (1, 2) or packet[18] != 0):
                raise ValueError("expected mono/stereo Ogg/Opus mapping family 0")
            self.skip = (struct.unpack_from("<H", packet, 10)[0] + 2) // 3
            self.codec = av.CodecContext.create("opus", "r")
            # Apply pre-skip ourselves after resampling. No demuxer exists here
            # to attach FFmpeg's skip-samples side data.
            header = bytearray(packet)
            header[10:12] = b"\0\0"
            self.codec.extradata = bytes(header)
            self.codec.open()
            self.headers = 1
            return []
        if self.headers == 1:
            if not packet.startswith(b"OpusTags"):
                raise ValueError("missing OpusTags")
            self.headers = 2
            return []
        if not packet:
            raise ValueError("empty Opus packet")
        return self._samples(self.codec.decode(av.Packet(packet)))

    def feed(self, data):
        if self.finished or len(data) > 8 * 1024 * 1024:
            raise ValueError("invalid Ogg stream input")
        self.buffer.extend(data)
        output = []
        while len(self.buffer) >= 27:
            if self.ended or self.buffer[:5] != b"OggS\x00":
                raise ValueError("invalid Ogg page or chained stream")
            count = self.buffer[26]
            if len(self.buffer) < 27 + count:
                break
            lacing = self.buffer[27:27 + count]
            size = 27 + count + sum(lacing)
            if len(self.buffer) < size:
                break
            page = self.buffer[:size]
            del self.buffer[:size]
            if _crc(page) != struct.unpack_from("<I", page, 22)[0]:
                raise ValueError("Ogg checksum mismatch")
            flags = page[5]
            serial, sequence = struct.unpack_from("<II", page, 14)
            if self.serial is None:
                if flags & 3 != 2:
                    raise ValueError("missing Ogg beginning of stream")
                self.serial = serial
            elif flags & 2:
                raise ValueError("unexpected Ogg beginning of stream")
            if serial != self.serial or sequence != self.sequence:
                raise ValueError("discontinuous Ogg stream")
            if bool(flags & 1) != bool(self.packet):
                raise ValueError("invalid continued Ogg packet")
            self.sequence += 1
            position = 27 + count
            for length in lacing:
                self.packet.extend(page[position:position + length])
                position += length
                if len(self.packet) > 65536:
                    raise ValueError("Opus packet is too large")
                if length < 255:
                    output.extend(self._decode_packet(bytes(self.packet)))
                    self.packet.clear()
            self.ended = bool(flags & 4)
        return np.concatenate(output) if output else np.empty(0, dtype=np.float32)

    def finish(self):
        if self.finished:
            raise ValueError("Ogg stream already finished")
        if not self.ended or self.buffer or self.packet or self.headers != 2:
            raise ValueError("unfinished Ogg/Opus stream")
        self.finished = True
        output = self._samples(self.codec.decode(None))
        for frame in self.resampler.resample(None):
            samples = frame.to_ndarray()[0]
            skipped = min(self.skip, len(samples))
            self.skip -= skipped
            if len(samples) > skipped:
                output.append(samples[skipped:].copy())
        return np.concatenate(output) if output else np.empty(0, dtype=np.float32)


def decode_ogg(data, max_seconds=30):
    decoder = OggOpusDecoder()
    parts = []
    samples = 0
    for offset in range(0, len(data), 65536):
        part = decoder.feed(data[offset:offset + 65536])
        samples += len(part)
        if samples > max_seconds * 16000:
            raise ValueError("audio exceeds duration limit")
        parts.append(part)
    tail = decoder.finish()
    if samples + len(tail) > max_seconds * 16000:
        raise ValueError("audio exceeds duration limit")
    parts.append(tail)
    output = np.concatenate(parts)
    if not len(output):
        raise ValueError("audio contains no samples")
    return output
