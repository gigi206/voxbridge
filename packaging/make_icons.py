"""Images de voxbridge rendues à partir des SVG de packaging/ : PNG de l'icône
(16 à 512 px), icône Windows (.ico), icônes de la barre du haut (pixmaps de la
zone de notification) et logos en PNG.

Rendu par GdkPixbuf et librsvg (présents sur un bureau GNOME : python3-gi,
gir1.2-gdkpixbuf-2.0, chargeur SVG de gdk-pixbuf) ; police Lato pour les logos.
Usage : python3 -I packaging/make_icons.py   (depuis la racine du dépôt)
"""

import struct
import sys
from pathlib import Path

import gi

gi.require_version("GdkPixbuf", "2.0")
from gi.repository import GdkPixbuf  # noqa: E402

ROOT = Path(__file__).resolve().parent
OUT = ROOT / "icones"
# Tailles de l'icône ; jusqu'à 32 px, la variante aux traits épais.
SIZES = [16, 24, 32, 48, 64, 128, 256, 512]
SMALL_MAX = 32
ICO_SIZES = [16, 24, 32, 48, 64, 128, 256]
TRAY_SIZES = [16, 22, 24, 32, 48]


def render(svg: Path, width: int, height: int) -> GdkPixbuf.Pixbuf:
    return GdkPixbuf.Pixbuf.new_from_file_at_scale(str(svg), width, height, True)


def png_bytes(pixbuf: GdkPixbuf.Pixbuf) -> bytes:
    ok, data = pixbuf.save_to_bufferv("png", [], [])
    if not ok:
        sys.exit("échec de l'encodage PNG")
    return data


def icon_svg(size: int) -> Path:
    name = "voxbridge-petite.svg" if size <= SMALL_MAX else "voxbridge.svg"
    return ROOT / name


def write_ico(path: Path, images: list[tuple[int, bytes]]) -> None:
    """Fichier .ico à images PNG (Windows Vista et suivants, et les visionneuses)."""
    header = struct.pack("<HHH", 0, 1, len(images))
    offset = len(header) + 16 * len(images)
    entries, payload = b"", b""
    for size, data in images:
        side = 0 if size >= 256 else size  # 0 signifie 256 dans le format
        entries += struct.pack("<BBBBHHII", side, side, 0, 0, 1, 32, len(data), offset)
        payload += data
        offset += len(data)
    path.write_bytes(header + entries + payload)


def main() -> None:
    OUT.mkdir(exist_ok=True)
    ico = []
    for size in SIZES:
        data = png_bytes(render(icon_svg(size), size, size))
        (OUT / f"voxbridge-{size}.png").write_bytes(data)
        if size in ICO_SIZES:
            ico.append((size, data))
    write_ico(OUT / "voxbridge.ico", ico)
    for size in TRAY_SIZES:
        data = png_bytes(render(ROOT / "voxbridge-barre.svg", size, size))
        (OUT / f"barre-{size}.png").write_bytes(data)
    for variant in ("sombre", "clair"):
        data = png_bytes(render(ROOT / f"voxbridge-logo-{variant}.svg", 880, 256))
        (OUT / f"voxbridge-logo-{variant}.png").write_bytes(data)
    print(f"images écrites dans {OUT}")


if __name__ == "__main__":
    main()
