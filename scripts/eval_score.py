"""Scores BLEU (corpus) et chrF des sorties Hibiki transcrites, contre la
traduction de Gemini prise comme référence. Bibliothèque standard seulement.

Usage : python3 -I scripts/eval_score.py samples/eval
"""
import math
import re
import sys
from collections import Counter
from pathlib import Path

CLIPS = [f"belle{i}" for i in range(1, 5)] + [f"canadiens{i}" for i in range(1, 5)]


def tokens(text):
    text = text.lower().replace("’", "'")
    return re.findall(r"[a-z0-9]+(?:'[a-z]+)?|[^\sa-z0-9]", text)


def ngrams(seq, n):
    return Counter(tuple(seq[i:i + n]) for i in range(len(seq) - n + 1))


def corpus_bleu(hyps, refs):
    match, total = [0] * 4, [0] * 4
    hyp_len = ref_len = 0
    for h, r in zip(hyps, refs):
        h, r = tokens(h), tokens(r)
        hyp_len += len(h)
        ref_len += len(r)
        for n in range(1, 5):
            hn, rn = ngrams(h, n), ngrams(r, n)
            match[n - 1] += sum(min(c, rn[g]) for g, c in hn.items())
            total[n - 1] += max(len(h) - n + 1, 0)
    if hyp_len == 0:
        return 0.0
    # Lissage « exp » de sacrebleu pour les ordres sans correspondance.
    logs, k = [], 1
    for m, t in zip(match, total):
        if t == 0:
            return 0.0
        if m == 0:
            k *= 2
            logs.append(math.log(1 / (k * t)))
        else:
            logs.append(math.log(m / t))
    bp = 1.0 if hyp_len > ref_len else math.exp(1 - ref_len / hyp_len)
    return 100 * bp * math.exp(sum(logs) / 4)


def chrf(hyps, refs, n_max=6, beta=2):
    prec, rec = [], []
    for n in range(1, n_max + 1):
        m = th = tr = 0
        for h, r in zip(hyps, refs):
            h = re.sub(r"\s+", "", h.lower())
            r = re.sub(r"\s+", "", r.lower())
            hn, rn = ngrams(h, n), ngrams(r, n)
            m += sum(min(c, rn[g]) for g, c in hn.items())
            th += sum(hn.values())
            tr += sum(rn.values())
        prec.append(m / th if th else 0)
        rec.append(m / tr if tr else 0)
    p, r = sum(prec) / n_max, sum(rec) / n_max
    return 0.0 if p + r == 0 else 100 * (1 + beta**2) * p * r / (beta**2 * p + r)


def main(root):
    root = Path(root)
    refs = {c: (root / "ref" / f"{c}.en.txt").read_text().strip() for c in CLIPS}
    print(f"{'variante':16} {'BLEU':>6} {'chrF':>6} | {'Belle':>11} | {'Canadiens':>11} | mots")
    for variant in sorted(p.name for p in (root / "hib").iterdir() if p.is_dir()):
        hyps = {}
        for c in CLIPS:
            f = root / "hib" / variant / f"{c}_24k_hibiki_Cuda_cfg3.asr.txt"
            hyps[c] = f.read_text().strip() if f.exists() else ""
        missing = [c for c in CLIPS if not hyps[c]]

        def score(clips):
            h = [hyps[c] for c in clips]
            r = [refs[c] for c in clips]
            return corpus_bleu(h, r), chrf(h, r)

        b, c = score(CLIPS)
        bb, bc = score(CLIPS[:4])
        cb, cc = score(CLIPS[4:])
        words = sum(len(hyps[x].split()) for x in CLIPS)
        note = f"  (manquants : {', '.join(missing)})" if missing else ""
        print(f"{variant:16} {b:6.1f} {c:6.1f} | {bb:5.1f} {bc:5.1f} | {cb:5.1f} {cc:5.1f} | {words}{note}")
    ref_words = sum(len(refs[c].split()) for c in CLIPS)
    print(f"référence Gemini : {ref_words} mots")


if __name__ == "__main__":
    main(sys.argv[1])
