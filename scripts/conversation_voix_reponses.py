"""Conversation plus proche d'une vraie visio (suite de S-j) : comme
scripts/conversation_voix.py (répliques tirées au hasard, niveau −22 dBFS ± 3),
plus :
- « reponse » : réplique brève (0,3-0,9 s) de l'auditeur (la voix
  précédente), juste après la fin de la réplique (écart −0,4 à +0,2 s :
  négatif = elle chevauche la fin) ;
- « interjection » : réplique brève (0,3-0,8 s) d'une autre voix au milieu
  d'une réplique longue (entièrement simultanée) ;
- « -chev » : la réplique suivante commence 0,5 à 2 s avant la fin de la
  précédente (deux voix à la fois).
Les sons simultanés sont additionnés. Vérité : plages qui peuvent se
chevaucher.

Usage : python3 -I conversation_voix_reponses.py SORTIE GRAINE REPLIQUES voix1.wav voix2.wav …
Écrit SORTIE.wav (16 kHz mono) et SORTIE.tsv (debut, fin, voix, type).
Fichiers de l'essai (crates/voxbridge-sherpa/examples/spike_overlaps.rs) :
r3 (graine 11, 70 : stephanie margot remi), r6 (graine 12, 100 : stephanie
margot christiane_jehanne remi kazbek dominique_ducamus), voix de
samples/voix/lecteurs ; *_opus : passés par libopus 24 kbit/s (voip) puis
décodés, comme scripts/conversation_voix.py.
"""

import array
import math
import random
import sys
import wave

RATE = 16000
FRAME = RATE // 50
SILENCE_FRAMES = 15
MIN_PHRASE = 0.4
P_REPONSE = 0.35
P_INTERJECTION = 0.4  # parmi les répliques longues
P_CHEV = 0.2


def load(path):
    w = wave.open(path)
    assert w.getframerate() == RATE and w.getnchannels() == 1 and w.getsampwidth() == 2
    a = array.array("h", w.readframes(w.getnframes()))
    return [s / 32768.0 for s in a]


def phrases(samples):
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


def level(chunk, rng):
    gain = 10 ** ((-22 + rng.uniform(-3, 3)) / 20) / rms_of(chunk)
    return [max(-1.0, min(1.0, x * gain)) for x in chunk]


def take(v, seconds_max=None, count=1):
    chunk = []
    for k in range(count):
        a, b = v["phrases"][v["next"] % len(v["phrases"])]
        v["next"] += 1
        if k:
            chunk.extend([0.0] * int(0.15 * RATE))
        chunk.extend(v["samples"][a:b])
    if seconds_max is not None:
        chunk = chunk[: int(seconds_max * RATE)]
    return chunk


def main():
    out, seed, turns = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
    rng = random.Random(seed)
    voices = []
    for p in sys.argv[4:]:
        name = p.rsplit("/", 1)[-1].removesuffix(".wav")
        s = load(p)
        ph = phrases(s)
        voices.append({"name": name, "samples": s, "phrases": ph, "next": rng.randrange(len(ph))})
    events = []  # (début en échantillons, son, voix, type)
    cursor = int(0.5 * RATE)
    prev = None
    # Dernière réplique principale (début, longueur), et réponse brève insérée après.
    last_main, responded = None, False
    # Fin de la dernière plage de chaque voix : une voix ne se chevauche jamais elle-même.
    busy = {v["name"]: 0 for v in voices}
    gap = int(0.1 * RATE)

    def add(at, chunk, name, kind):
        at = max(at, busy[name] + gap)
        events.append((at, chunk, name, kind))
        busy[name] = at + len(chunk)
        return at

    for _ in range(turns):
        v = rng.choice([v for v in voices if v is not prev])
        kind = rng.choices(["courte", "moyenne", "longue"], [0.25, 0.5, 0.25])[0]
        if kind == "courte":
            chunk = take(v, rng.uniform(0.5, 1.2))
        elif kind == "moyenne":
            chunk = take(v, 6.0)
        else:
            chunk = take(v, None, rng.randint(2, 3))
        chunk = level(chunk, rng)
        start = cursor
        # Pas de chevauchement après une réponse brève (elle serait chevauchée).
        if last_main and not responded and rng.random() < P_CHEV:
            last_start, last = last_main
            back = int(min(rng.uniform(0.5, 2.0) * RATE, last // 2))
            start = max(last_start + last - back, last_start + 1)
            if max(start, busy[v["name"]] + gap) < last_start + last:
                kind += "-chev"
        start = add(start, chunk, v["name"], kind)
        last_main, responded = (start, len(chunk)), False
        end = start + len(chunk)
        if kind.startswith("longue") and rng.random() < P_INTERJECTION:
            bit_len = rng.uniform(0.3, 0.8)
            at = start + int(rng.uniform(0.3, 0.7) * (len(chunk) - bit_len * RATE))
            free = [o for o in voices if o is not v and busy[o["name"]] + gap <= at]
            if free:
                other = rng.choice(free)
                add(at, level(take(other, bit_len), rng), other["name"], "interjection")
        if prev is not None and rng.random() < P_REPONSE:
            bit = level(take(prev, rng.uniform(0.3, 0.9)), rng)
            at = add(end + int(rng.uniform(-0.4, 0.2) * RATE), bit, prev["name"], "reponse")
            end = max(end, at + len(bit))
            responded = True
        prev = v
        cursor = end + int(rng.uniform(0.35, 0.9) * RATE)
    total = max(s + len(c) for s, c, _, _ in events) + RATE
    mix = [0.0] * total
    for s, c, _, _ in events:
        for i, x in enumerate(c):
            mix[s + i] += x
    peak = max(abs(x) for x in mix)
    if peak > 0.99:
        mix = [x * 0.99 / peak for x in mix]
    w = wave.open(out + ".wav", "wb")
    w.setnchannels(1)
    w.setsampwidth(2)
    w.setframerate(RATE)
    w.writeframes(array.array("h", (int(x * 32767) for x in mix)).tobytes())
    w.close()
    events.sort(key=lambda e: e[0])
    with open(out + ".tsv", "w", encoding="utf-8") as f:
        f.write("debut\tfin\tvoix\ttype\n")
        for s, c, n, k in events:
            f.write(f"{s / RATE:.3f}\t{(s + len(c)) / RATE:.3f}\t{n}\t{k}\n")
    kinds = {}
    for _, _, _, k in events:
        kinds[k] = kinds.get(k, 0) + 1
    print(f"{out}.wav : {total / RATE:.0f} s, {len(events)} plages {kinds}", file=sys.stderr)


main()
