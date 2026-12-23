"""Contrôle des sous-titres d'une conversation (scripts/e2e_subtitles.sh).

Entrées : segments de `voxbridge subtitles --tsv` (horloge de la session),
chronologie du dialogue (horloge de la lecture) et son texte.
- décalage entre les deux horloges : celui qui fait le plus chevaucher les
  segments et les répliques de la même voie ;
- voie : chaque segment doit chevaucher surtout des répliques de sa voie ;
- ordre : suite des voies (répliques consécutives d'une même voie fusionnées) ;
- bornes : début et fin de chaque réplique retrouvés, écarts en secondes ;
- délai : arrivée du texte définitif après la fin de la réplique ;
- erreurs de mots par voie (chiffres et lettres non rapprochés : « 500 » compte
  comme une erreur contre « cinq cents »).

Usage : python3 -I scripts/e2e_subtitles_check.py segments.tsv chronologie.tsv dialogue.txt
"""
import re
import statistics
import sys

VOIE = {"Interlocuteur": "autre", "Moi": "moi"}


def load_segments(path):
    segs = []
    with open(path, encoding="utf-8") as f:
        next(f)
        for line in f:
            voie, debut, fin, arrivee, texte = line.rstrip("\n").split("\t", 4)
            if not texte.strip():
                continue
            segs.append({
                # « Interlocuteur 2 », ou un nom donné : une autre voix.
                "qui": VOIE.get(voie.split(" ")[0], "autre"),
                "debut": float(debut) if debut else None,
                "fin": float(fin) if fin else None,
                "arrivee": float(arrivee),
                "texte": texte,
            })
    return segs


def load_lines(chrono, dialogue):
    texts = [l.split("|", 1) for l in open(dialogue, encoding="utf-8") if l.strip()]
    lines = []
    with open(chrono, encoding="utf-8") as f:
        next(f)
        for row in f:
            n, qui, debut, fin = row.split("\t")
            lines.append({"n": int(n), "qui": qui, "debut": float(debut), "fin": float(fin),
                          "texte": texts[int(n) - 1][1].strip()})
    return lines


def overlap(a0, a1, b0, b1):
    return max(0.0, min(a1, b1) - max(a0, b0))


def words(text):
    text = text.lower().replace("’", "'")
    return re.findall(r"[\w']+", text)


def wer(ref, hyp):
    r, h = words(ref), words(hyp)
    d = list(range(len(h) + 1))
    for i in range(1, len(r) + 1):
        prev, d[0] = d[0], i
        for j in range(1, len(h) + 1):
            cur = min(d[j] + 1, d[j - 1] + 1, prev + (r[i - 1] != h[j - 1]))
            prev, d[j] = d[j], cur
    return d[len(h)] / max(1, len(r))


def main():
    segs = load_segments(sys.argv[1])
    lines = load_lines(sys.argv[2], sys.argv[3])
    timed = [s for s in segs if s["debut"] is not None and s["fin"] is not None]
    if not timed:
        print("ÉCHEC : aucun segment horodaté")
        sys.exit(1)

    def score(offset):
        return sum(overlap(s["debut"] - offset, s["fin"] - offset, l["debut"], l["fin"])
                   for s in timed for l in lines if l["qui"] == s["qui"])

    candidates = {round(s["debut"] - l["debut"], 2) for s in timed for l in lines if l["qui"] == s["qui"]}
    offset = max(candidates, key=score)
    print(f"décalage session → lecture : {offset:.2f} s")

    # Voie de chaque segment.
    wrong = []
    for s in timed:
        a, b = s["debut"] - offset, s["fin"] - offset
        same = sum(overlap(a, b, l["debut"], l["fin"]) for l in lines if l["qui"] == s["qui"])
        other = sum(overlap(a, b, l["debut"], l["fin"]) for l in lines if l["qui"] != s["qui"])
        if other > same:
            wrong.append(s)
    print(f"segments : {len(segs)} ({len(timed)} horodatés) ; voie douteuse : {len(wrong)}")
    for s in wrong:
        print(f"  - {s['qui']} {s['debut'] - offset:.2f}-{s['fin'] - offset:.2f} : {s['texte']}")

    # Ordre des voies.
    def squash(seq):
        out = []
        for x in seq:
            if not out or out[-1] != x:
                out.append(x)
        return out

    expected = squash(l["qui"] for l in lines)
    got = squash(s["qui"] for s in sorted(timed, key=lambda s: s["debut"]))
    print(f"ordre des voies : {'identique' if got == expected else 'DIFFÉRENT'} "
          f"({len(got)} tours trouvés, {len(expected)} attendus)")

    # Bornes et délai par réplique.
    d_start, d_end, lags, missing = [], [], [], []
    for l in lines:
        mine = [s for s in timed if s["qui"] == l["qui"]
                and overlap(s["debut"] - offset, s["fin"] - offset, l["debut"], l["fin"]) > 0]
        if not mine:
            missing.append(l["n"])
            continue
        d_start.append(min(s["debut"] for s in mine) - offset - l["debut"])
        d_end.append(max(s["fin"] for s in mine) - offset - l["fin"])
        lags.append(max(s["arrivee"] for s in mine) - offset - l["fin"])

    def stats(xs):
        if not xs:
            return "-"
        a = [abs(x) for x in xs]
        return f"médiane {statistics.median(xs):+.2f} s, |max| {max(a):.2f} s"

    print(f"répliques retrouvées : {len(lines) - len(missing)}/{len(lines)}"
          + (f" (manquent : {missing})" if missing else ""))
    print(f"écart du début : {stats(d_start)}")
    print(f"écart de la fin : {stats(d_end)}")
    print(f"texte définitif après la fin de la réplique : {stats(lags)}")

    for qui in ("autre", "moi"):
        ref = " ".join(l["texte"] for l in lines if l["qui"] == qui)
        hyp = " ".join(s["texte"] for s in sorted(segs, key=lambda s: s["debut"] or s["arrivee"])
                       if s["qui"] == qui)
        print(f"erreurs de mots, {qui} : {100 * wer(ref, hyp):.1f} %")


main()
