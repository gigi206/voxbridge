"""Contrôle de scripts/e2e_subtitles_voix.sh : les phrases des sous-titres
(segments.tsv de `voxbridge subtitles --tsv`) sont-elles attribuées à la
bonne voix de la conversation (vérité : debut, fin, voix, type) ?

Le décalage entre l'horloge de la session et la conversation est ajusté
(recouvrement maximal avec la parole) ; chaque phrase prend la vraie voix qui
la recouvre le plus ; les noms « Interlocuteur N » sont mis en
correspondance un à un avec les vraies voix (plus grande durée commune
d'abord).

Usage : python3 -I e2e_subtitles_voix_check.py segments.tsv verite.tsv
"""

import re
import sys


def overlap(a, b, c, d):
    return max(0.0, min(b, d) - max(a, c))


def main():
    segs = []
    with open(sys.argv[1], encoding="utf-8") as f:
        next(f)
        for line in f:
            voie, debut, fin, _arrivee, texte = line.rstrip("\n").split("\t", 4)
            if texte.strip() and debut and fin:
                segs.append((float(debut), float(fin), voie, texte))
    truth = []
    with open(sys.argv[2], encoding="utf-8") as f:
        next(f)
        for line in f:
            debut, fin, voix, _type = line.rstrip("\n").split("\t")
            truth.append((float(debut), float(fin), voix))
    if not segs:
        print("ÉCHEC : aucun segment")
        return

    def covered(shift):
        return sum(overlap(a - shift, b - shift, c, d) for a, b, _, _ in segs for c, d, _ in truth)

    shift = max((k / 50 for k in range(-250, 501)), key=covered)
    rows = []
    for a, b, label, text in segs:
        cover = {}
        for c, d, v in truth:
            o = overlap(a - shift, b - shift, c, d)
            if o > 0:
                cover[v] = cover.get(v, 0.0) + o
        if not cover:
            continue
        voice = max(cover, key=cover.get)
        purity = cover[voice] / sum(cover.values())
        rows.append((b - a, label, voice, purity, text))
    numbered = sorted({r[1] for r in rows if re.fullmatch(r"Interlocuteur \d+", r[1])})
    voices = sorted({v for _, _, v in truth})
    table = {(l, v): 0.0 for l in numbered for v in voices}
    for dur, label, voice, _, _ in rows:
        if label in numbered:
            table[(label, voice)] += dur
    mapping, used = {}, set()
    for (l, v), d in sorted(table.items(), key=lambda kv: -kv[1]):
        if d > 0 and l not in mapping and v not in used:
            mapping[l] = v
            used.add(v)
    total = sum(r[0] for r in rows)
    right = [r for r in rows if mapping.get(r[1]) == r[2]]
    unknown = [r for r in rows if r[1].endswith("?")]
    plain = [r for r in rows if r[1] == "Interlocuteur"]
    mixed = [r for r in rows if r[3] < 0.8]
    words = sum(len(re.findall(r"[\w']+", r[4])) for r in rows)
    print(f"décalage session → conversation : {shift:.2f} s")
    print(f"phrases : {len(rows)} ({len(mixed)} mêlant deux voix), {words} mots")
    print(f"voix : {len(numbered)} numérotées pour {len(voices)} vraies")
    for l in numbered:
        print(f"  - {l} → {mapping.get(l, '(aucune)')}")
    print(
        f"bonne voix : {100 * sum(r[0] for r in right) / max(total, 1e-9):.1f} % de la durée, "
        f"{len(right)}/{len(rows)} phrases"
    )
    print(f"« ? » : {len(unknown)} phrases ; sans numéro : {len(plain)} phrases")
    short = [r for r in rows if r[0] < 1.0]
    if short:
        ok = sum(1 for r in short if mapping.get(r[1]) == r[2])
        print(f"phrases < 1 s : {ok}/{len(short)} justes")


main()
