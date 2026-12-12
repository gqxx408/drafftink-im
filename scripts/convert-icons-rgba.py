"""把 Tauri 图标目录里的 8-bit RGB PNG 原地转换为 RGBA PNG。

Tauri 的 generate_context! 要求图标为 RGBA；CI 上 RGB PNG 会报
"icon ... is not RGBA"。本脚本不依赖 Pillow，直接按 PNG 规范重编码。
"""

import glob
import struct
import zlib


def iter_chunks(data):
    pos = 8
    while pos < len(data):
        length = struct.unpack(">I", data[pos : pos + 4])[0]
        typ = data[pos + 4 : pos + 8]
        payload = data[pos + 8 : pos + 8 + length]
        pos += 12 + length
        yield typ, payload


def make_chunk(typ, payload):
    return (
        struct.pack(">I", len(payload))
        + typ
        + payload
        + struct.pack(">I", zlib.crc32(typ + payload) & 0xFFFFFFFF)
    )


def paeth(a, b, c):
    p = a + b - c
    pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
    if pa <= pb and pa <= pc:
        return a
    return b if pb <= pc else c


def unfilter(raw, width, height, bpp):
    stride = width * bpp
    rows = []
    prev = bytearray(stride)
    i = 0
    for _ in range(height):
        filter_type = raw[i]
        i += 1
        line = bytearray(raw[i : i + stride])
        i += stride
        if filter_type == 1:
            for x in range(bpp, stride):
                line[x] = (line[x] + line[x - bpp]) & 0xFF
        elif filter_type == 2:
            for x in range(stride):
                line[x] = (line[x] + prev[x]) & 0xFF
        elif filter_type == 3:
            for x in range(stride):
                left = line[x - bpp] if x >= bpp else 0
                line[x] = (line[x] + ((left + prev[x]) >> 1)) & 0xFF
        elif filter_type == 4:
            for x in range(stride):
                left = line[x - bpp] if x >= bpp else 0
                up_left = prev[x - bpp] if x >= bpp else 0
                line[x] = (line[x] + paeth(left, prev[x], up_left)) & 0xFF
        elif filter_type != 0:
            raise ValueError("unsupported PNG filter")
        rows.append(bytes(line))
        prev = line
    return rows


def convert(path):
    data = open(path, "rb").read()
    ihdr = next(payload for typ, payload in iter_chunks(data) if typ == b"IHDR")
    width, height, depth, color = struct.unpack(">IIBB", ihdr[:10])
    if color != 2 or depth != 8:
        print(f"skip {path}: depth={depth} color={color}")
        return

    idat = b"".join(payload for typ, payload in iter_chunks(data) if typ == b"IDAT")
    rows = unfilter(zlib.decompress(idat), width, height, 3)
    out = bytearray()
    for row in rows:
        out.append(0)
        for x in range(0, len(row), 3):
            out.extend(row[x : x + 3])
            out.append(255)

    ancillary = b"".join(
        make_chunk(typ, payload)
        for typ, payload in iter_chunks(data)
        if typ not in (b"IHDR", b"IDAT", b"IEND")
    )
    new_ihdr = make_chunk(
        b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    )
    png = (
        b"\x89PNG\r\n\x1a\n"
        + new_ihdr
        + ancillary
        + make_chunk(b"IDAT", zlib.compress(bytes(out), 9))
        + make_chunk(b"IEND", b"")
    )
    open(path, "wb").write(png)
    print(f"converted {path} to RGBA")


if __name__ == "__main__":
    for icon in glob.glob("apps/desktop-tauri/icons/*.png"):
        convert(icon)
