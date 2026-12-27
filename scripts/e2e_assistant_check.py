"""Notation de l'assistant en direct (scripts/e2e_assistant.sh).

Entrées : segments de `voxbridge assistant --tsv` et journal `--journal`
(horloge de la session), chronologie du dialogue (horloge de la lecture), son
texte et la grille attendu.json (fixée avant les essais).
- décalage entre les deux horloges : comme scripts/e2e_subtitles_check.py ;
- appuis : chacun rattaché à la dernière réplique de l'interlocuteur finie
  avant lui ; réponse montrée (prête, en cours, attendue ou demandée), attente
  entre l'appui et ses premiers mots, justesse selon la grille (un mot de
  chaque groupe de « faits », minuscules, sans accents) ; une mise à jour
  (texte devenu définitif) remplace la réponse du dernier appui et est notée
  à sa place ;
- fiches du mode auto : éléments touchés, délai après la fin de la réplique,
  fiches hors grille (à relire).

Usage : python3 -I scripts/e2e_assistant_check.py segments.tsv assistant.jsonl chronologie.tsv dialogue.txt attendu.json
"""
import json
import statistics
import sys
import unicodedata

VOIE = {"Interlocuteur": "autre", "Moi": "moi"}


def normalize(text):
    text = text.lower().replace("’", "'").replace(" ", " ").replace(" ", " ")
    text = text.replace("œ", "oe")
    return "".join(c for c in unicodedata.normalize("NFD", text) if not unicodedata.combining(c))


def matches(text, facts):
    t = normalize(text)
    return all(any(w in t for w in group) for group in facts)


def load_segments(path):
    segs = []
    with open(path, encoding="utf-8") as f:
        next(f)
        for line in f:
            voie, debut, fin, arrivee, texte = line.rstrip("\n").split("\t", 4)
            if texte.strip() and debut and fin:
                qui = VOIE.get(voie.split(" ")[0], "autre")
                segs.append((qui, float(debut), float(fin)))
    return segs


def load_lines(path):
    lines = []
    with open(path, encoding="utf-8") as f:
        next(f)
        for row in f:
            n, qui, debut, fin = row.split("\t")
            lines.append({"n": int(n), "qui": qui, "debut": float(debut), "fin": float(fin)})
    return lines


def overlap(a0, a1, b0, b1):
    return max(0.0, min(a1, b1) - max(a0, b0))


def clock_offset(segs, lines):
    def score(offset):
        return sum(overlap(s[1] - offset, s[2] - offset, l["debut"], l["fin"])
                   for s in segs for l in lines if l["qui"] == s[0])

    candidates = {round(s[1] - l["debut"], 2) for s in segs for l in lines if l["qui"] == s[0]}
    return max(candidates, key=score)


def main():
    segs = load_segments(sys.argv[1])
    events = [json.loads(l) for l in open(sys.argv[2], encoding="utf-8") if l.strip()]
    lines = load_lines(sys.argv[3])
    expected = json.load(open(sys.argv[5], encoding="utf-8"))
    by_line = {e["ligne"]: e for e in expected["elements"]}
    if not segs:
        print("ÉCHEC : aucun segment horodaté")
        sys.exit(1)
    offset = clock_offset(segs, lines)
    print(f"décalage session → lecture : {offset:.2f} s")

    first_words = {e["id"]: e["t"] for e in events if e["evt"] == "premiers_mots"}
    answers = {e["id"]: e["texte"] for e in events if e["evt"] == "reponse"}
    failures = {e["id"]: e["message"] for e in events if e["evt"] == "echec_reponse"}
    asked = [e for e in events if e["evt"] == "demande"]
    print(f"demandes « à dire » : {len(asked)} ({sum(not e['voulue'] for e in asked)} d'avance, "
          f"{sum(e['voulue'] and not e.get('maj') for e in asked)} sur appui, "
          f"{sum(bool(e.get('maj')) for e in asked)} mises à jour)")

    them = [l for l in lines if l["qui"] == "autre"]
    rows = []
    for i, e in enumerate(events):
        if e["evt"] != "appui":
            continue
        t = e["t"] - offset
        done = [l for l in them if l["fin"] <= t + 0.05]
        if not done:
            continue
        line = done[-1]
        # Appui pendant une réplique de l'interlocuteur (fin de parole entre
        # deux phrases) : la question n'est pas encore posée, appui non noté.
        during = next((l for l in them if l["debut"] < t < l["fin"]), None)
        # Réponse montrée : « montre » au même instant, ou demande voulue qui suit
        # (immédiate, ou après une attente).
        shown, how = None, "?"
        for f in events[i + 1:]:
            if f["evt"] == "montre":
                shown, how = f["id"], "prête" if f["id"] in answers and first_words.get(f["id"], 1e9) <= e["t"] else "en cours"
                break
            if f["evt"] in ("attente", "attente_texte"):
                how = "attendue"
            if f["evt"] == "pas_de_texte":
                how = "sans texte"
                break
            if f["evt"] == "demande" and f["voulue"]:
                shown = f["id"]
                how = how if how == "attendue" else "demandée"
                break
            if f["evt"] == "appui":
                break
        first = first_words.get(shown)
        wait = None if first is None else max(0.0, first - e["t"])
        text = answers.get(shown, "")
        element = by_line.get(line["n"])
        right = bool(element is not None and element["nature"] in ("question", "verification")
                     and text and matches(text, element["faits"]))
        rows.append({"i": i, "t": e["t"], "n": line["n"], "apres": t - line["fin"], "id": shown,
                     "how": how, "wait": wait,
                     "right": right, "during": during and during["n"],
                     "graded": during is None and element is not None
                     and element["nature"] in ("question", "verification"),
                     "text": text or failures.get(shown, "(rien)")})

    # Mise à jour : remplace la réponse à l'écran, celle du dernier appui.
    for j, e in enumerate(events):
        if e["evt"] != "demande" or not e.get("maj"):
            continue
        row = next((r for r in reversed(rows) if r["i"] < j), None)
        if row is None:
            continue
        first = first_words.get(e["id"])
        row["maj"] = (e["id"], None if first is None else first - row["t"])
        row["text"] = answers.get(e["id"], failures.get(e["id"], "(rien)"))
        element = by_line.get(row["n"])
        row["right"] = bool(element is not None and element["nature"] in ("question", "verification")
                            and matches(row["text"], element["faits"]))

    print("\nréplique  appui après la fin  réponse      attente  juste  texte   (pdt N : appui pendant la réplique N, non noté ;"
          " [maj #N à X s] : remplacée par une mise à jour, X s après l'appui)")
    for r in rows:
        wait = "   -  " if r["wait"] is None else f"{r['wait']:5.2f} s"
        mark = ("✓" if r["right"] else "✗") if r["graded"] else " "
        ident = "-" if r["id"] is None else f"#{r['id']}"
        where = f"{r['n']:>8}" if r["during"] is None else f"(pdt {r['during']:>2})"
        maj = ""
        if r.get("maj"):
            mid, mwait = r["maj"]
            maj = f"[maj #{mid}" + ("" if mwait is None else f" à {mwait:.2f} s") + "] "
        print(f"{where}  {r['apres']:+17.2f} s  {ident:>4} {r['how']:8} {wait}  {mark:^5}  {maj}{r['text']}")
    graded = [r for r in rows if r["graded"]]
    waits = [r["wait"] for r in rows if r["during"] is None and r["wait"] is not None]
    if graded:
        print(f"\nrépliques notées : {sum(r['right'] for r in graded)}/{len(graded)} justes")
    if waits:
        print(f"attente après l'appui : médiane {statistics.median(waits):.2f} s, pire {max(waits):.2f} s, "
              f"immédiate (≤ 0,1 s) {sum(w <= 0.1 for w in waits)}/{len(waits)}")

    cards = [e for e in events if e["evt"] == "fiche"]
    if cards:
        print("\nfiches du mode auto :")
        used = set()
        touched = 0
        for el in expected["elements"]:
            line = next(l for l in lines if l["n"] == el["ligne"])
            hit = next((c for c in cards if matches(c["texte"], el["faits"])), None)
            if hit:
                used.add(id(hit))
                touched += 1
                print(f"  ✓ {el['id']} {el['resume']:45} {hit['t'] - offset - line['fin']:+5.1f} s  {hit['texte']}")
            else:
                print(f"  ✗ {el['id']} {el['resume']}")
        print(f"  touchés : {touched}/{len(expected['elements'])}")
        extra = [c for c in cards if id(c) not in used]
        if extra:
            print("  fiches hors grille (à relire) :")
            for c in extra:
                print(f"    - réplique {c['replique']} ({c['voie']}) : [{c['type']}] {c['texte']}")
    else:
        print("\nfiches du mode auto : aucune")
    failed_cards = [e for e in events if e["evt"] == "echec_fiches"]
    if failed_cards or failures:
        print(f"\néchecs : {len(failed_cards)} demandes de fiches, {len(failures)} réponses")


if __name__ == "__main__":
    main()
