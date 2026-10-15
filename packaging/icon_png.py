"""Icône PNG 256×256 (.DirIcon de l'AppImage), même dessin que voxbridge.svg.

Aucun outil de rendu SVG n'est installé : rendu direct, suréchantillonné 4×4,
en Python pur. Usage : python3 -I packaging/icon_png.py sortie.png
"""

import struct
import sys
import zlib

SIZE, SS = 256, 4
BG, BORDER = (0x0B, 0x0B, 0x0D), (0x3A, 0x3A, 0x42)
WHITE, CYAN = (0xE8, 0xE8, 0xEC), (0x19, 0xAA, 0xD8)
# Carré arrondi (bord extérieur du trait de 4 px : 8 → 248), rayon 54.
OUTER, RADIUS, STROKE = (8.0, 248.0), 54.0, 4.0
# Barres : (x, y haut, y bas, couleur), demi-épaisseur 10 (bouts ronds).
BARS = [
    (64, 106, 150, WHITE),
    (96, 78, 178, WHITE),
    (128, 54, 202, CYAN),
    (160, 86, 170, CYAN),
    (192, 110, 146, CYAN),
]


def rounded_rect_distance(x, y):
    """Distance signée au carré arrondi OUTER (négative à l'intérieur)."""
    lo, hi = OUTER
    c = (lo + hi) / 2
    half = (hi - lo) / 2 - RADIUS
    dx, dy = abs(x - c) - half, abs(y - c) - half
    outside = (max(dx, 0.0) ** 2 + max(dy, 0.0) ** 2) ** 0.5
    return outside + min(max(dx, dy), 0.0) - RADIUS


def sample(x, y):
    """Couleur et opacité d'un point."""
    d = rounded_rect_distance(x, y)
    if d > 0:
        return (0, 0, 0), 0.0
    for bx, top, bottom, color in BARS:
        cy = min(max(y, top), bottom)
        if (x - bx) ** 2 + (y - cy) ** 2 <= 100.0:
            return color, 1.0
    return (BORDER if d > -STROKE else BG), 1.0


def main(path):
    rows = []
    for py in range(SIZE):
        row = bytearray([0])  # filtre PNG : aucun
        for px in range(SIZE):
            r = g = b = a = 0.0
            for sy in range(SS):
                for sx in range(SS):
                    color, alpha = sample(px + (sx + 0.5) / SS, py + (sy + 0.5) / SS)
                    r += color[0] * alpha
                    g += color[1] * alpha
                    b += color[2] * alpha
                    a += alpha
            n = SS * SS
            if a:
                row += bytes((round(r / a), round(g / a), round(b / a), round(255 * a / n)))
            else:
                row += bytes(4)
        rows.append(bytes(row))

    def chunk(kind, data):
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))

    png = b"\x89PNG\r\n\x1a\n"
    png += chunk(b"IHDR", struct.pack(">IIBBBBB", SIZE, SIZE, 8, 6, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(b"".join(rows), 9))
    png += chunk(b"IEND", b"")
    with open(path, "wb") as f:
        f.write(png)


if __name__ == "__main__":
    main(sys.argv[1])
