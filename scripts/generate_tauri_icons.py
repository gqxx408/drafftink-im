"""Generate the full Tauri icon set from a source PNG.

The source may contain a small generated-image watermark in the lower-right
corner. We first remove it with a local patch, then downsample and emit RGBA
PNGs plus a PNG-compressed ICO. No Pillow required.
"""

import importlib.util
import struct
import sys
import zlib
from collections import deque
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SOURCE = Path(r"C:\My-project\My-Project\My-project\PNG.png")
ICON_DIR = ROOT / "apps" / "desktop-tauri" / "icons"
CROP = ROOT / "generated-images" / "provided-icon-watermark-crop.png"
CLEAN = ROOT / "generated-images" / "provided-icon-clean.png"
CLEAN_CROP = ROOT / "generated-images" / "provided-icon-clean-crop.png"

spec = importlib.util.spec_from_file_location(
    "png_helpers", ROOT / "scripts" / "convert-icons-rgba.py"
)
helpers = importlib.util.module_from_spec(spec)
spec.loader.exec_module(helpers)


def load_rgb(path):
    data = path.read_bytes()
    ihdr = next(p for t, p in helpers.iter_chunks(data) if t == b"IHDR")
    width, height, depth, color = struct.unpack(">IIBB", ihdr[:10])
    if depth != 8 or color != 2:
        raise ValueError(f"expected 8-bit RGB PNG, got depth={depth} color={color}")
    idat = b"".join(p for t, p in helpers.iter_chunks(data) if t == b"IDAT")
    rows = helpers.unfilter(zlib.decompress(idat), width, height, 3)
    return width, height, rows


def encode_png(path, width, height, rows, channels=3):
    raw = bytearray()
    for row in rows:
        raw.append(0)
        raw.extend(row)
    ihdr = helpers.make_chunk(
        b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6 if channels == 4 else 2, 0, 0, 0)
    )
    path.write_bytes(
        b"\x89PNG\r\n\x1a\n"
        + ihdr
        + helpers.make_chunk(b"IDAT", zlib.compress(bytes(raw), 9))
        + helpers.make_chunk(b"IEND", b"")
    )


def crop(rows, x0, y0, x1, y1):
    return [bytes(row[x0 * 3 : x1 * 3]) for row in rows[y0:y1]]


def patch_watermark(rows, width):
    # The badge background is horizontally symmetric, so mirror the clean
    # lower-left corner over the watermarked lower-right corner.
    x0, y0, x1, y1 = 1330, 1370, 1536, 1536
    fixed = [bytearray(row) for row in rows]
    for y in range(y0, y1):
        for x in range(x0, x1):
            src_x = width - 1 - x
            src = fixed[y][src_x * 3 : src_x * 3 + 3]
            dst = fixed[y][x * 3 : x * 3 + 3]
            edge = min(x - x0, x1 - x, y - y0, y1 - y)
            t = max(0.0, min(1.0, edge / 20.0))
            fixed[y][x * 3 : x * 3 + 3] = bytes(
                round(int(dst[c]) * (1 - t) + int(src[c]) * t) for c in range(3)
            )
    return [bytes(row) for row in fixed]


def resize(rows, width, height, target, channels=3):
    result = []
    for ty in range(target):
        y0 = ty * height // target
        y1 = max(y0 + 1, (ty + 1) * height // target)
        row = bytearray()
        for tx in range(target):
            x0 = tx * width // target
            x1 = max(x0 + 1, (tx + 1) * width // target)
            acc = [0] * channels
            count = 0
            for y in range(y0, y1):
                source_row = rows[y]
                for x in range(x0, x1):
                    for c in range(channels):
                        acc[c] += source_row[x * channels + c]
                    count += 1
            row.extend(value // count for value in acc)
        result.append(bytes(row))
    return result


def white_corner_alpha(rows, width, height):
    """Make the pure-white rounded corners transparent via edge flood fill."""
    alpha = bytearray(b"\xff" * (width * height))
    queue = deque()

    def near_white(x, y):
        row = rows[y]
        return all(row[x * 3 + c] >= 250 for c in range(3))

    for x in range(width):
        for y in (0, height - 1):
            if near_white(x, y):
                queue.append((x, y))
    for y in range(height):
        for x in (0, width - 1):
            if near_white(x, y):
                queue.append((x, y))

    while queue:
        x, y = queue.popleft()
        idx = y * width + x
        if alpha[idx] == 0:
            continue
        alpha[idx] = 0
        for nx, ny in ((x + 1, y), (x - 1, y), (x, y + 1), (x, y - 1)):
            if 0 <= nx < width and 0 <= ny < height and alpha[ny * width + nx] == 255:
                if near_white(nx, ny):
                    queue.append((nx, ny))

    return alpha


def to_rgba(rows, alpha, width):
    result = []
    for y, row in enumerate(rows):
        out = bytearray()
        for x in range(width):
            out.extend(row[x * 3 : x * 3 + 3])
            out.append(alpha[y * width + x])
        result.append(bytes(out))
    return result


def combine_rgba(rgb_rows, alpha_rows, width):
    result = []
    for rgb_row, alpha_row in zip(rgb_rows, alpha_rows):
        out = bytearray()
        for x in range(width):
            out.extend(rgb_row[x * 3 : x * 3 + 3])
            out.append(alpha_row[x])
        result.append(bytes(out))
    return result


def make_ico(entries):
    header = struct.pack("<HHH", 0, 1, len(entries))
    offset = 6 + 16 * len(entries)
    directory = bytearray()
    blobs = bytearray()
    for size, png in entries:
        directory.extend(
            struct.pack(
                "<BBBBHHII",
                size if size < 256 else 0,
                size if size < 256 else 0,
                0,
                0,
                1,
                32,
                len(png),
                offset,
            )
        )
        blobs.extend(png)
        offset += len(png)
    return bytes(header + directory + blobs)


def main():
    width, height, rows = load_rgb(SOURCE)
    encode_png(CROP, 300, 300, crop(rows, width - 300, height - 300, width, height))

    if "--crop-only" in sys.argv:
        print(f"crop: {CROP}")
        return

    rows = patch_watermark(rows, width)
    alpha = white_corner_alpha(rows, width, height)
    encode_png(CLEAN, width, height, to_rgba(rows, alpha, width), channels=4)

    alpha_rows = [
        bytes(alpha[y * width : (y + 1) * width]) for y in range(height)
    ]

    sizes = [(32, "32x32.png"), (128, "128x128.png"), (256, "128x128@2x.png")]
    ico_entries = []
    for size, name in sizes:
        rgb_rows = resize(rows, width, height, size, channels=3)
        small_alpha = resize(alpha_rows, width, height, size, channels=1)
        target_rows = combine_rgba(rgb_rows, small_alpha, size)
        path = ICON_DIR / name
        encode_png(path, size, size, target_rows, channels=4)
        png_bytes = path.read_bytes()
        ico_entries.append((size, png_bytes))
        print(f"wrote {path}")

    ico_path = ICON_DIR / "icon.ico"
    ico_path.write_bytes(make_ico(ico_entries))
    print(f"wrote {ico_path}")


if __name__ == "__main__":
    main()
