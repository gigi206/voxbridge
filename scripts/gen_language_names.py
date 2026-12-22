#!/usr/bin/env python3
"""Écrit les noms des langues de parole, `voxbridge-i18n/lang/<code>.langues.toml`,
depuis les données CLDR (paquet `python3-babel`).

Les noms français, anglais et chinois sont tenus à la main et ne sont pas
réécrits. Les codes à nommer sont ceux du fichier français. Pour une nouvelle
langue d'interface, l'ajouter à `LOCALES`, puis :
    /usr/bin/python3 scripts/gen_language_names.py
"""

import pathlib
import re
import tomllib

from babel import Locale

LANG = pathlib.Path(__file__).resolve().parent.parent / "crates/voxbridge-i18n/lang"
# Fichier écrit et locale CLDR.
LOCALES = {"es": "es", "de": "de", "it": "it", "pt": "pt_BR", "ja": "ja"}
# Absent du CLDR.
MANUAL = {
    "cmn": ["chino mandarín", "Mandarin", "cinese mandarino", "chinês mandarim", "標準中国語"],
}
# Lecture des noms japonais écrits en idéogrammes, pour l'ordre alphabétique.
READINGS = {
    "中国語": "ちゅうごくご",
    "広東語": "かんとんご",
    "日本語": "にほんご",
    "英語": "えいご",
    "韓国語": "かんこくご",
    "簡体中国語": "かんたいちゅうごくご",
    "繁体中国語": "はんたいちゅうごくご",
    "標準中国語": "ひょうじゅんちゅうごくご",
}


def name(code, french, column, locale):
    """« espagnol (Espagne) » : le nom de la langue, puis ce qui la précise."""
    base, *rest = code.split("-")
    language = MANUAL[base][column] if base in MANUAL else locale.languages[base]
    if "(" not in french and base != "zh":
        return language
    if base == "zh":
        return locale.languages[f"zh_{rest[0]}"]
    last = rest[-1]
    qualifier = (
        locale.territories.get(last) or locale.scripts[rest[0]]
        if "gourmoukhi" not in french
        else locale.scripts["Guru"]
    )
    opening, closing = ("（", "）") if locale.language == "ja" else (" (", ")")
    return f"{language}{opening}{qualifier}{closing}"


def reading(name):
    """Le nom en hiragana : l'ordre des kana (gojūon)."""
    for written, read in READINGS.items():
        if name.startswith(written):
            name = read + name[len(written) :]
    return "".join(chr(ord(c) - 0x60) if "ァ" <= c <= "ヶ" else c for c in name)


def main():
    curated = tomllib.loads((LANG / "fr.langues.toml").read_text())["languages"]
    translated = tomllib.loads((LANG / "zh.langues.toml").read_text())["order"]
    for column, (code, tag) in enumerate(LOCALES.items()):
        locale = Locale.parse(tag)
        names = {c: name(c, french, column, locale) for c, french in curated.items()}
        out = [
            "# Noms des langues de parole (CLDR). Écrit par",
            "# `scripts/gen_language_names.py` : ne pas modifier.",
            "",
            "[languages]",
        ]
        out += [f'"{c}" = "{names[c]}"' for c in sorted(names)]
        if code == "ja":
            unread = sorted(
                {n for n in names.values() if re.match(r"[一-鿿]", reading(n))}
            )
            if unread:
                raise SystemExit(f"lectures à ajouter à READINGS : {unread}")
            out += ["", "# Ordre des kana (gojūon).", "[order]"]
            for listed, codes in translated.items():
                out.append(f"{listed} = [")
                out += [
                    f'    "{c}",' for c in sorted(codes, key=lambda c: reading(names[c]))
                ]
                out.append("]")
        (LANG / f"{code}.langues.toml").write_text("\n".join(out) + "\n")
        print(code, len(names), "noms")


main()
