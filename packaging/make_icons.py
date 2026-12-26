"""Logo de voxbridge : écrit les SVG de packaging/, tous tirés du même tracé
([`WAVE`]), puis leurs images : PNG de l'icône (16 à 512 px), icône Windows
(.ico), icônes de la barre du haut (pixmaps de la zone de notification) et logos
en PNG.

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

# L'onde de la barre de titre (`icons::LOGO`, « waveform » de Phosphor) : axe,
# haut et bas de chaque barre dans sa case de 256, bouts ronds compris. Un essai
# de `icons.rs` compare ces dessins à la police.
WAVE = [(48, 88, 168), (88, 24, 232), (128, 56, 200), (168, 88, 168), (208, 72, 184)]
WAVE_STROKE = 16
# Texte de l'interface en thème sombre et en thème clair (`theme.rs`).
LIGHT_INK = "#e9ecf2"
DARK_INK = "#161a22"

TILE = """  <defs>
    <linearGradient id="fond" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0" stop-color="#1d2027"/>
      <stop offset="1" stop-color="#0b0b0d"/>
    </linearGradient>
  </defs>
"""
FRAMED = '  <rect x="8" y="8" width="240" height="240" rx="56" fill="url(#fond)" stroke="#2c2f37" stroke-width="4"/>\n'
PLAIN = '  <rect x="4" y="4" width="248" height="248" rx="52" fill="url(#fond)"/>\n'


def wave(scale: float, stroke: float) -> str:
    """L'onde centrée, réduite de `scale` ; `stroke` : épaisseur des barres,
    dont la hauteur ne change pas."""
    lines = ""
    for x, top, bottom in WAVE:
        x, top, bottom = (128 + (v - 128) * scale for v in (x, top, bottom))
        top, bottom = top + stroke / 2, bottom - stroke / 2
        lines += f'    <line x1="{x:g}" y1="{top:g}" x2="{x:g}" y2="{bottom:g}"/>\n'
    return (
        f'  <g fill="none" stroke="{LIGHT_INK}" stroke-width="{stroke:g}" '
        f'stroke-linecap="round">\n{lines}  </g>\n'
    )


def svg(comment: str, body: str, width: int = 256) -> str:
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="256" '
        f'viewBox="0 0 {width} 256">\n'
        f"  <!-- {comment} Écrit par make_icons.py. -->\n{body}</svg>\n"
    )


def drawings() -> dict[str, str]:
    icon = TILE + FRAMED + wave(0.75, 0.75 * WAVE_STROKE)
    files = {
        "voxbridge.svg": svg("voxbridge : l'onde de la barre de titre.", icon),
        "voxbridge-petite.svg": svg(
            "Petites tailles (16 à 32 px) : barres épaisses.",
            TILE + PLAIN + wave(0.9, 22),
        ),
        "voxbridge-barre.svg": svg(
            "Barre du haut : l'onde seule, sans fond.", wave(1.1, 26)
        ),
    }
    for variant, ink in (("sombre", LIGHT_INK), ("clair", DARK_INK)):
        name = (
            '  <text x="290" y="168" font-family="Lato, Ubuntu, sans-serif" '
            'font-weight="700" font-size="120" letter-spacing="-2" '
            f'fill="{ink}">voxbridge</text>\n'
        )
        files[f"voxbridge-logo-{variant}.svg"] = svg(
            f"Logo (fond {variant}) : icône et nom, police Lato.", icon + name, 880
        )
    return files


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
    for name, content in drawings().items():
        (ROOT / name).write_text(content, encoding="utf-8")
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
    print(f"dessins écrits dans {ROOT}, images dans {OUT}")


if __name__ == "__main__":
    main()
