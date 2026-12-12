"""Remove the faint generated-image watermark from the lower-right corner.

Uses the PNG helpers in convert-icons-rgba.py; no external image libraries.
"""

import importlib.util
import struct
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SOURCE = ROOT / "generated-images" / "Modern_minimal_app_icon_for_a__2026-12-06T03-44-38.png"
CROP = ROOT / "generated-images" / "watermark-crop.png"
TARGET = ROOT / "generated-images" / "icon-no-watermark.png"
TARGET_CROP = ROOT / "generated-images" / "watermark-removed-crop.png"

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


def save_rgb(path, width, height, rows):
    out = bytearray()
    for row in rows:
        out.append(0)
        out.extend(row)
    ihdr = helpers.make_chunk(
        b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    )
    path.write_bytes(
        b"\x89PNG\r\n\x1a\n"
        + ihdr
        + helpers.make_chunk(b"IDAT", zlib.compress(bytes(out), 9))
        + helpers.make_chunk(b"IEND", b"")
    )


def main():
    width, height, rows = load_rgb(SOURCE)

    # 先导出局部放大图，便于确认水印范围。
    x0, y0, x1, y1 = 880, 930, 1024, 1024
    crop = [bytes(row[x0 * 3 : x1 * 3]) for row in rows[y0:y1]]
    save_rgb(CROP, x1 - x0, y1 - y0, crop)

    # 水印很淡，使用左上方邻近像素做平滑填充；只对右下角小区域生效。
    px0, py0, px1, py1 = 895, 960, 960, 1010
    fixed = [bytearray(row) for row in rows]
    for y in range(py0, py1):
        for x in range(px0, px1):
            src = fixed[y][(x - 80) * 3 : (x - 80) * 3 + 3]
            dst = fixed[y][x * 3 : x * 3 + 3]
            edge = min(x - px0, px1 - x, y - py0, py1 - y)
            t = max(0.0, min(1.0, edge / 4.0))
            fixed[y][x * 3 : x * 3 + 3] = bytes(
                round(int(dst[c]) * (1 - t) + int(src[c]) * t) for c in range(3)
            )

    save_rgb(TARGET, width, height, [bytes(row) for row in fixed])
    fixed_crop = [bytes(row[x0 * 3 : x1 * 3]) for row in fixed[y0:y1]]
    save_rgb(TARGET_CROP, x1 - x0, y1 - y0, fixed_crop)
    print(f"crop: {CROP}")
    print(f"target: {TARGET}")
    print(f"target crop: {TARGET_CROP}")


if __name__ == "__main__":
    main()
