#!/usr/bin/env python3
"""Draw EchoBook's icon (an original design) as a 1024x1024 PNG, with the standard library only.

An open book in white on a Material purple rounded square, with two sound arcs rising from it
(book + audio). Usage: make_icon.py out.png
"""
import math
import struct
import sys
import zlib

N = 1024
TOP = (0x7E, 0x57, 0xC2)      # gradient, top
BOTTOM = (0x4A, 0x2C, 0x8C)   # gradient, bottom
WHITE = (255, 255, 255)


def rounded_rect_alpha(x, y, margin=40, radius=200):
    # signed distance to a rounded square, turned into 1px anti-aliased coverage
    cx = min(max(x, margin + radius), N - margin - radius)
    cy = min(max(y, margin + radius), N - margin - radius)
    d = math.hypot(x - cx, y - cy) - radius
    return max(0.0, min(1.0, 0.5 - d))


def book_alpha(x, y):
    # two pages: quadrilaterals meeting at the spine (x=512), lower edge slightly curved
    if not (300 <= y <= 760 and 230 <= x <= 794):
        return 0.0
    dx = abs(x - 512)
    if dx < 8:                          # spine gap
        return 0.0
    top = 330 + dx * 0.10               # pages rise toward the outer edges
    bottom = 720 - (dx / 282) ** 2 * 40 + dx * 0.06
    if dx > 282:
        return 0.0
    cov_top = max(0.0, min(1.0, y - top + 0.5))
    cov_bot = max(0.0, min(1.0, bottom - y + 0.5))
    cov_side = max(0.0, min(1.0, 282 - dx + 0.5))
    return min(cov_top, cov_bot, cov_side)


def arcs_alpha(x, y):
    # two concentric sound arcs above the spine
    r = math.hypot(x - 512, y - 330)
    ang = math.degrees(math.atan2(330 - y, x - 512))
    if not (50 <= ang <= 130):
        return 0.0
    a = 0.0
    for radius in (90, 160):
        a = max(a, max(0.0, min(1.0, 14 - abs(r - radius) + 0.5)))
    return a


def pixel(x, y):
    t = y / (N - 1)
    bg = tuple(round(TOP[i] * (1 - t) + BOTTOM[i] * t) for i in range(3))
    fg = max(book_alpha(x + 0.5, y + 0.5), arcs_alpha(x + 0.5, y + 0.5))
    rgb = tuple(round(bg[i] * (1 - fg) + WHITE[i] * fg) for i in range(3))
    return rgb + (round(255 * rounded_rect_alpha(x + 0.5, y + 0.5)),)


def write_png(path):
    rows = bytearray()
    for y in range(N):
        rows.append(0)
        for x in range(N):
            rows.extend(pixel(x, y))

    def chunk(kind, data):
        c = struct.pack(">I", len(data)) + kind + data
        return c + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)

    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", N, N, 8, 6, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(bytes(rows), 9)) + chunk(b"IEND", b"")
    with open(path, "wb") as f:
        f.write(png)


if __name__ == "__main__":
    write_png(sys.argv[1])
