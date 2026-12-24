#!/usr/bin/env python3
"""Licences des bibliothèques Rust liées au programme, pour l'AppImage.

Lit `cargo metadata` (fonctions et plateforme du programme avec CUDA), réunit
les textes de licence que les paquets fournissent (code C et polices embarqués
compris) et écrit chacun une fois. Échoue sur une licence vide, non acceptée,
ou sans texte.

Usage : licences_tierces.py <metadata.json> <textes génériques> <sortie>
"""

import json
import pathlib
import re
import sys

# Licences relevées dans les paquets et acceptées le 2026-12-24 : une autre
# arrête la construction, le temps de la lire.
ACCEPTED = {
    "0BSD",
    "Apache-2.0",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "BSL-1.0",
    "CDLA-Permissive-2.0",
    "ISC",
    "LGPL-3.0",
    "MIT",
    "MPL-2.0",
    "OFL-1.1",
    "Ubuntu-font-1.0",
    "Unicode-3.0",
    "Unlicense",
    "Zlib",
    "bzip2-1.0.6",
}
# Pour un paquet sans texte à sa racine, le premier que sa licence permet.
GENERIC = ["Apache-2.0", "MIT"]
LICENCE_FILE = re.compile(
    r"^(licen[cs]e|copying|notice|copyright|unlicense)|licen[cs]e\.(txt|md)$",
    re.IGNORECASE,
)
SKIPPED = {"tests", "test", "benches", "examples", "target"}
ROOT = "voxbridge-app"


def fail(why):
    sys.exit(f"licences_tierces : {why}")


def accepted(expression):
    """L'expression SPDX permet-elle un choix parmi les licences acceptées ?"""
    tokens = re.findall(r"\(|\)|/|[^\s()/]+", expression)

    def either():
        value = both()
        while tokens and tokens[0] in ("OR", "/"):
            tokens.pop(0)
            value = both() or value
        return value

    def both():
        value = one()
        while tokens and tokens[0] == "AND":
            tokens.pop(0)
            value = one() and value
        return value

    def one():
        if not tokens:
            fail(f"licence illisible : {expression!r}")
        token = tokens.pop(0)
        if token == "(":
            value = either()
            if not tokens or tokens.pop(0) != ")":
                fail(f"licence illisible : {expression!r}")
            return value
        if tokens and tokens[0] == "WITH":
            # Une exception n'ajoute que des droits.
            del tokens[:2]
        return token in ACCEPTED

    value = either()
    if tokens:
        fail(f"licence illisible : {expression!r}")
    return value


def linked(metadata):
    """Paquets tiers dont le code entre dans le programme (hors macros)."""
    packages = {p["id"]: p for p in metadata["packages"]}
    nodes = {n["id"]: n for n in metadata["resolve"]["nodes"]}
    roots = [i for i, p in packages.items() if p["name"] == ROOT]
    if not roots:
        fail(f"{ROOT} absent de cargo metadata")
    seen, todo = set(), roots
    while todo:
        ident = todo.pop()
        kinds = {k for t in packages[ident]["targets"] for k in t["kind"]}
        if ident in seen or "proc-macro" in kinds:
            continue
        seen.add(ident)
        todo += [
            d["pkg"]
            for d in nodes[ident]["deps"]
            if any(k["kind"] is None for k in d["dep_kinds"])
        ]
    ours = set(metadata["workspace_members"])
    return sorted(
        (packages[i] for i in seen - ours), key=lambda p: (p["name"], p["version"])
    )


def texts(package):
    """(à la racine, texte) des fichiers de licence du paquet."""
    base = pathlib.Path(package["manifest_path"]).parent
    for path in sorted(base.rglob("*")):
        parts = path.relative_to(base).parts
        font = parts[0] == "fonts" and path.suffix == ".txt"
        if not (font or LICENCE_FILE.search(path.name)):
            continue
        if SKIPPED.intersection(parts[:-1]) or not path.is_file():
            continue
        lines = path.read_text(encoding="utf-8", errors="replace").splitlines()
        text = "\n".join(line.rstrip() for line in lines).strip("\n")
        if text:
            yield len(parts) == 1, text


def main():
    if len(sys.argv) != 4:
        sys.exit(__doc__)
    metadata_file, generic_dir, output = map(pathlib.Path, sys.argv[1:])
    packages = linked(json.loads(metadata_file.read_text()))
    listed, carried = [], {}
    for package in packages:
        label = f"{package['name']} {package['version']}"
        licence = package.get("license")
        if not licence:
            fail(f"{label} : aucune licence déclarée")
        if not accepted(licence):
            fail(f"{label} : licence non acceptée : {licence}")
        source = package.get("repository") or (
            f"https://crates.io/crates/{package['name']}/{package['version']}"
        )
        entry = f"- {label} — {licence} — {source}"
        found = list(texts(package))
        if not any(at_root for at_root, _ in found):
            generic = next((g for g in GENERIC if g in licence), None)
            # La licence MIT demande un titulaire : le texte générique n'en a pas.
            if generic is None or (generic == "MIT" and not package.get("authors")):
                fail(f"{label} : aucun texte pour {licence}")
            found.append(
                (True, (generic_dir / f"{generic}.txt").read_text().strip("\n"))
            )
            if package.get("authors"):
                entry += f" — © {', '.join(package['authors'])}"
        listed.append(entry)
        for _, text in found:
            names = carried.setdefault(text, [])
            if label not in names:
                names.append(label)
    rule = "=" * 72
    out = [
        "Bibliothèques Rust liées à voxbridge",
        "====================================",
        "",
        f"{len(packages)} paquets : nom, version, licence et source.",
        "",
        *listed,
        "",
        "Textes des licences, chacun suivi des paquets qui le portent.",
    ]
    for text, names in sorted(carried.items(), key=lambda item: (item[1], item[0])):
        out += ["", rule, f"Paquets : {', '.join(names)}", rule, "", text]
    output.write_text("\n".join(out) + "\n")
    print(f"licences : {len(packages)} paquets, {len(carried)} textes distincts")


if __name__ == "__main__":
    main()
