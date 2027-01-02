#!/usr/bin/env python3
"""Make EchoBook's Windows icon (.ico) from the same drawing as the macOS icon.

Renders the 1024x1024 design of packaging/macos/make_icon.py, shrinks it with a box filter to
16, 32, 48 and 256 pixels and stores each size as a PNG inside the .ico (Windows Vista and later).
Standard library only. Usage: make_ico.py out.ico
"""
import os
import struct
import sys
import zlib

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "macos"))
import make_icon  # noqa: E402

SIZES = (16, 32, 48, 256)


def png(size, rgba):
    rows = b"".join(b"\x00" + rgba[y * size * 4:(y + 1) * size * 4] for y in range(size))

    def chunk(kind, data):
        c = struct.pack(">I", len(data)) + kind + data
        return c + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)

    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(rows, 9)) + chunk(b"IEND", b""))


def shrink(full, size):
    n = make_icon.N
    k = n // size
    out = bytearray()
    for y in range(size):
        for x in range(size):
            acc = [0, 0, 0, 0]  # premultiplied by alpha so transparent corners don't bleed
            for dy in range(k):
                base = ((y * k + dy) * n + x * k) * 4
                for dx in range(k):
                    r, g, b, a = full[base + dx * 4:base + dx * 4 + 4]
                    acc[0] += r * a
                    acc[1] += g * a
                    acc[2] += b * a
                    acc[3] += a
            if acc[3] == 0:
                out += b"\x00\x00\x00\x00"
            else:
                out += bytes(round(acc[i] / acc[3]) for i in range(3))
                out.append(round(acc[3] / (k * k)))
    return bytes(out)


def main(path):
    n = make_icon.N
    full = bytearray()
    for y in range(n):
        for x in range(n):
            full += bytes(make_icon.pixel(x, y))
    images = [(s, png(s, shrink(full, s))) for s in SIZES]
    data = struct.pack("<HHH", 0, 1, len(images))
    offset = 6 + 16 * len(images)
    body = b""
    for s, img in images:
        data += struct.pack("<BBBBHHII", s % 256, s % 256, 0, 0, 1, 32, len(img), offset + len(body))
        body += img
    with open(path, "wb") as f:
        f.write(data + body)


if __name__ == "__main__":
    main(sys.argv[1])
