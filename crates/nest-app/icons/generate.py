"""Draw Nestwork icons: three nodes joined in a triangle (a small mesh).
tray-template.png: black on transparent (macOS template image), 44x44 (22pt @2x).
icon.png: 1024x1024 app icon, white mesh on a teal rounded square.
icon.ico: the same app icon at 16-256 px (PNG entries), for the Windows exe and windows.
tray-windows.png: the app icon at 32x32 for the Windows notification area (no template
images there; the teal square reads on light and dark taskbars)."""
import math, struct, sys, zlib

def png(path, w, h, rgba):
    raw = b"".join(b"\x00" + bytes(rgba[y*w*4:(y+1)*w*4]) for y in range(h))
    def chunk(t, d):
        return struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d))
    with open(path, "wb") as f:
        f.write(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0))
                + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b""))

def seg_dist(px, py, ax, ay, bx, by):
    dx, dy = bx-ax, by-ay
    t = max(0, min(1, ((px-ax)*dx + (py-ay)*dy) / (dx*dx + dy*dy)))
    return math.hypot(px-ax-t*dx, py-ay-t*dy)

def mesh_cov(x, y, s):
    """Coverage of the mesh glyph at unit coords (0..1). s = scale hint unused."""
    nodes = [(0.5, 0.2), (0.2, 0.75), (0.8, 0.75)]
    r_node, r_line = 0.13, 0.045
    for (nx, ny) in nodes:
        if math.hypot(x-nx, y-ny) <= r_node:
            return 1
    for i in range(3):
        a, b = nodes[i], nodes[(i+1) % 3]
        if seg_dist(x, y, *a, *b) <= r_line:
            return 1
    return 0

def render(size, pad, ss=4):
    cov = []
    for py in range(size):
        for px in range(size):
            c = 0
            for sy in range(ss):
                for sx in range(ss):
                    x = (px + (sx+0.5)/ss) / size
                    y = (py + (sy+0.5)/ss) / size
                    x = (x - pad) / (1 - 2*pad); y = (y - pad) / (1 - 2*pad)
                    c += mesh_cov(x, y, size) if 0 <= x <= 1 and 0 <= y <= 1 else 0
            cov.append(c / (ss*ss))
    return cov

out = sys.argv[1]
n = 44
cov = render(n, 0.04)
png(f"{out}/tray-template.png", n, n, [v for c in cov for v in (0, 0, 0, round(255*c))])

def app_icon(n, ss):
    """The app icon at n x n: white mesh on a teal rounded square (RGBA list)."""
    cov = render(n, 0.22, ss=ss)
    px = []
    R = 0.225 * n; m = 0.06 * n  # macOS-style squircle-ish rounded square with margin
    for i, c in enumerate(cov):
        x, y = i % n + 0.5, i // n + 0.5
        qx = max(m + R - x, 0, x - (n - m - R)); qy = max(m + R - y, 0, y - (n - m - R))
        inside = (m <= x <= n-m and m <= y <= n-m) and math.hypot(qx, qy) <= R
        if not inside:
            px += (0, 0, 0, 0); continue
        t = y / n
        bg = (round(20 + 10*t), round(130 - 40*t), round(140 - 30*t))
        px += tuple(round(b*(1-c) + 255*c) for b in bg) + (255,)
    return px

def png_bytes(w, h, rgba):
    raw = b"".join(b"\x00" + bytes(rgba[y*w*4:(y+1)*w*4]) for y in range(h))
    def chunk(t, d):
        return struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d))
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b""))

def ico(path, sizes):
    """An .ico whose entries are PNG images (Windows Vista and later)."""
    images = [(n, png_bytes(n, n, app_icon(n, 8 if n <= 64 else 2))) for n in sizes]
    head = struct.pack("<HHH", 0, 1, len(images))
    offset = 6 + 16 * len(images)
    entries, data = b"", b""
    for n, img in images:
        entries += struct.pack("<BBBBHHII", n % 256, n % 256, 0, 0, 1, 32, len(img), offset)
        offset += len(img); data += img
    with open(path, "wb") as f:
        f.write(head + entries + data)

n = 1024
png(f"{out}/icon.png", n, n, app_icon(n, 2))
ico(f"{out}/icon.ico", [16, 24, 32, 48, 64, 256])
png(f"{out}/tray-windows.png", 32, 32, app_icon(32, 8))
