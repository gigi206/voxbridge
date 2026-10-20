"""Conversation à plusieurs voix (spike S-j, scripts/e2e_subtitles_voix.sh) :
les lectures de chaque voix sont découpées en phrases (pauses ≥ 0,3 s), puis
des répliques alternent entre voix tirées au hasard (jamais deux fois de suite
la même), séparées par des pauses courtes ; 25 % de répliques courtes
(0,5-1,2 s), niveau −22 dBFS ± 3 dB.

Voix (samples/voix/lecteurs, 16 kHz mono) : LibriVox « Poésie. Tome 1 »
(archive.org poesie_tome1_2102_librivox ; Stéphanie 095 097 009 096, Margot
105 098 099 101, Rémi 094 085 086 087, Kazbek 033 034 035, Dominique Ducamus
107 109 110 111, Christiane Jehanne 003 001 005), et 5 min (après la 1re) de
samples/eval/src/belle_01.mp3 et canadiens_01.mp3.

Usage : python3 -I conversation_voix.py SORTIE GRAINE REPLIQUES PAUSE_MIN PAUSE_MAX voix1.wav voix2.wav …
Écrit SORTIE.wav (16 kHz mono) et SORTIE.tsv (debut, fin, voix, type).
Fichiers de l'essai : v3 (graine 1, 70, 0,35-0,9 : stephanie margot remi),
v6 (2, 100, 0,35-0,9 : les 6 lecteurs de Poésie), v8 (3, 120, 0,35-0,9 :
les 8), v3serre (4, 70, 0,1-0,35 : comme v3) ; *_opus : passés par libopus
24 kbit/s (voip) puis décodés.
"""

import array
import math
import random
import sys
import wave

RATE = 16000
FRAME = RATE // 50  # 20 ms
SILENCE_FRAMES = 15  # 0,3 s
MIN_PHRASE = 0.4


def load(path):
    w = wave.open(path)
    assert w.getframerate() == RATE and w.getnchannels() == 1 and w.getsampwidth() == 2
    a = array.array("h", w.readframes(w.getnframes()))
    return [s / 32768.0 for s in a]


def phrases(samples):
    """Plages (début, fin) de parole, coupées aux pauses d'au moins 0,3 s."""
    n = len(samples) // FRAME
    rms = []
    for i in range(n):
        f = samples[i * FRAME:(i + 1) * FRAME]
        rms.append(math.sqrt(sum(x * x for x in f) / FRAME) + 1e-9)
    loud = sorted(rms)[int(0.95 * n)]
    thr = loud * 10 ** (-30 / 20)
    speech = [r > thr for r in rms]
    out, start, quiet = [], None, 0
    for i, s in enumerate(speech + [False] * SILENCE_FRAMES):
        if s:
            if start is None:
                start = i
            quiet = 0
        elif start is not None:
            quiet += 1
            if quiet >= SILENCE_FRAMES:
                end = i - quiet + 1
                if (end - start) * FRAME / RATE >= MIN_PHRASE:
                    a = max(0, start * FRAME - FRAME * 2)
                    b = min(len(samples), end * FRAME + FRAME * 2)
                    out.append((a, b))
                start, quiet = None, 0
    return out


def rms_of(x):
    return math.sqrt(sum(v * v for v in x) / max(1, len(x))) + 1e-9


def main():
    out, seed, turns, gap_min, gap_max = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), float(sys.argv[4]), float(sys.argv[5])
    paths = sys.argv[6:]
    rng = random.Random(seed)
    voices = []
    for p in paths:
        name = p.rsplit("/", 1)[-1].removesuffix(".wav")
        s = load(p)
        ph = phrases(s)
        voices.append({"name": name, "samples": s, "phrases": ph, "next": rng.randrange(len(ph))})
        print(f"{name} : {len(ph)} phrases", file=sys.stderr)
    mix, truth, prev = [], [], None
    for _ in range(turns):
        v = rng.choice([v for v in voices if v is not prev])
        prev = v
        kind = rng.choices(["courte", "moyenne", "longue"], [0.25, 0.5, 0.25])[0]
        take = 1 if kind != "longue" else rng.randint(2, 3)
        chunk = []
        for k in range(take):
            a, b = v["phrases"][v["next"] % len(v["phrases"])]
            v["next"] += 1
            if k:
                chunk.extend([0.0] * int(0.15 * RATE))
            chunk.extend(v["samples"][a:b])
        if kind == "courte":
            chunk = chunk[: int(rng.uniform(0.5, 1.2) * RATE)]
        elif kind == "moyenne":
            chunk = chunk[: int(6 * RATE)]
        gain = 10 ** ((-22 + rng.uniform(-3, 3)) / 20) / rms_of(chunk)
        chunk = [max(-1.0, min(1.0, x * gain)) for x in chunk]
        mix.extend([0.0] * int(rng.uniform(gap_min, gap_max) * RATE))
        start = len(mix)
        mix.extend(chunk)
        truth.append((start / RATE, len(mix) / RATE, v["name"], kind))
    mix.extend([0.0] * RATE)
    w = wave.open(out + ".wav", "wb")
    w.setnchannels(1)
    w.setsampwidth(2)
    w.setframerate(RATE)
    w.writeframes(array.array("h", (int(x * 32767) for x in mix)).tobytes())
    w.close()
    with open(out + ".tsv", "w", encoding="utf-8") as f:
        f.write("debut\tfin\tvoix\ttype\n")
        for a, b, n, k in truth:
            f.write(f"{a:.3f}\t{b:.3f}\t{n}\t{k}\n")
    print(f"{out}.wav : {len(mix) / RATE:.0f} s, {turns} répliques", file=sys.stderr)


main()
