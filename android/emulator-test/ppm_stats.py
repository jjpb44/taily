#!/usr/bin/env python3
"""Print mean brightness (0..255) and non-black fraction for PPM P6 files."""
import sys


def load_ppm(path):
    with open(path, "rb") as f:
        data = f.read()
    parts = []
    i = 0
    while len(parts) < 4:
        while data[i:i + 1].isspace():
            i += 1
        if data[i:i + 1] == b"#":
            while data[i:i + 1] != b"\n":
                i += 1
            continue
        j = i
        while not data[j:j + 1].isspace():
            j += 1
        parts.append(data[i:j])
        i = j
    i += 1  # single whitespace after maxval
    magic, w, h, maxv = parts[0], int(parts[1]), int(parts[2]), int(parts[3])
    return magic, w, h, maxv, data[i:]


for path in sys.argv[1:]:
    magic, w, h, maxv, px = load_ppm(path)
    n = w * h
    rgb = px[:n * 3]
    total = sum(rgb)
    mean = total / (n * 3)
    # luma-ish: count pixels where max(r,g,b) > 5
    nonzero = sum(1 for i in range(0, len(rgb), 3) if max(rgb[i], rgb[i + 3 - 3 + 1], rgb[i + 2]) > 5)
    print(f"{path}: {magic.decode()} {w}x{h} bytes={len(px)} mean={mean:.2f} nonblack={nonzero}/{n} ({100.0 * nonzero / n:.1f}%)")
