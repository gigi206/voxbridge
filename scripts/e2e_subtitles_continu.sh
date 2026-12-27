#!/usr/bin/env bash
# Sous-titres d'une parole continue (D4) : extraits LibriVox collés sans aucun
# silence, commencés en pleine phrase, joués par une « application »
# (pw-play, application.name=voxtest-continu) dans un null sink inaudible.
# Le cas qui faisait décrocher la détection de Gemini (2026-10-19 : rien, ou
# ≈ 10 s perdues). Contrôles : erreurs de mots contre les références, trous
# de plus de 2 s sans texte, délai du texte après la fin de chaque segment.
# Configuration et état dans des dossiers temporaires ; tout est retiré à la fin.
#
# Usage : mise exec -- scripts/e2e_subtitles_continu.sh <dossier de sortie> [options de subtitles…]
#   ex. : scripts/e2e_subtitles_continu.sh /tmp/continu --engine gemini
# CLIPS : extraits de samples/eval (défaut : belle1 à belle4) ; COUPE : début
# retiré au premier extrait (s, défaut 1,5).
# VB_HOME : dossier personnel donné à voxbridge seul (modèles locaux) ;
# VB_BIN : programme essayé (défaut ./target/release/voxbridge).
set -euo pipefail

OUT=${1:?dossier de sortie}
shift
CLIPS=${CLIPS:-"belle1 belle2 belle3 belle4"}
COUPE=${COUPE:-1.5}
mkdir -p "$OUT"
LOG=$OUT/voxbridge.log
APP=voxtest-continu

defaults() { echo "$(pactl get-default-sink) | $(pactl get-default-source)"; }
BEFORE=$(defaults)
TMP=$(mktemp -d)
MODULES=()
PLAY_PID=""
VB_PID=""
cleanup() {
    [[ -n $VB_PID ]] && kill -INT "$VB_PID" 2>/dev/null && wait "$VB_PID" 2>/dev/null || true
    [[ -n $PLAY_PID ]] && kill "$PLAY_PID" 2>/dev/null || true
    for m in "${MODULES[@]}"; do pactl unload-module "$m" 2>/dev/null || true; done
    rm -rf "$TMP"
    sleep 0.5
    local after
    after=$(defaults)
    [[ $after == "$BEFORE" ]] && echo "défauts inchangés : $after" || echo "ATTENTION : défauts modifiés : avant [$BEFORE] après [$after]"
}
trap cleanup EXIT

# Piste continue et texte de référence.
python3 -I - "$TMP/continu.wav" "$OUT/reference.txt" "$COUPE" $CLIPS <<'EOF'
import sys, wave
out, ref, cut, clips = sys.argv[1], sys.argv[2], float(sys.argv[3]), sys.argv[4:]
frames, texts = b"", []
for i, clip in enumerate(clips):
    w = wave.open(f"samples/eval/{clip}_16k.wav")
    data = w.readframes(w.getnframes())
    if i == 0:
        data = data[int(cut * 16000) * 2:]
    frames += data
    texts.append(" ".join(open(f"samples/eval/ref/{clip}.fr.txt", encoding="utf-8").read().split()))
o = wave.open(out, "wb")
o.setnchannels(1); o.setsampwidth(2); o.setframerate(16000); o.writeframes(frames); o.close()
open(ref, "w", encoding="utf-8").write(" ".join(texts) + "\n")
print(f"piste continue : {len(frames) / 32000:.1f} s ({len(clips)} extraits, {cut} s retirées au début)")
EOF

MODULES+=("$(pactl load-module module-null-sink sink_name=voxtest_app_out sink_properties=device.description=voxtest_app_out)")
sleep 0.5
HOME=${VB_HOME:-$HOME} XDG_CONFIG_HOME=$TMP/config XDG_STATE_HOME=$TMP/state \
    "${VB_BIN:-./target/release/voxbridge}" subtitles --app "$APP" --app-lang fr-FR \
    --srt "$OUT/sous-titres.srt" --text "$OUT/sous-titres.txt" --tsv "$OUT/segments.tsv" \
    "$@" >"$LOG" 2>&1 &
VB_PID=$!
for _ in $(seq 600); do
    grep -q " prêt$" "$LOG" && break
    kill -0 "$VB_PID" 2>/dev/null || { cat "$LOG"; exit 1; }
    sleep 0.1
done
grep -q " prêt$" "$LOG" || { echo "voie pas prête"; cat "$LOG"; exit 1; }
sleep 1
# Lecteur non déplaçable (jamais sur la sortie par défaut).
pw-play --target voxtest_app_out \
    -P "{ application.name = \"$APP\" node.dont-reconnect = true node.dont-move = true }" \
    "$TMP/continu.wav" &
PLAY_PID=$!
wait "$PLAY_PID" 2>/dev/null || true
PLAY_PID=""
sleep 5
kill -INT "$VB_PID"
wait "$VB_PID" 2>/dev/null || true
VB_PID=""

python3 -I - "$OUT/segments.tsv" "$OUT/reference.txt" <<'EOF' | tee "$OUT/controle.txt"
import re, statistics, sys
segs = []
with open(sys.argv[1], encoding="utf-8") as f:
    next(f)
    for line in f:
        voie, debut, fin, arrivee, texte = line.rstrip("\n").split("\t", 4)
        if texte.strip() and debut and fin:
            segs.append((float(debut), float(fin), float(arrivee), texte))
segs.sort()
ref = open(sys.argv[2], encoding="utf-8").read()
def words(t):
    return re.findall(r"[\w']+", t.lower().replace("’", "'"))
r, h = words(ref), words(" ".join(s[3] for s in segs))
d = list(range(len(h) + 1))
for i in range(1, len(r) + 1):
    prev, d[0] = d[0], i
    for j in range(1, len(h) + 1):
        cur = min(d[j] + 1, d[j - 1] + 1, prev + (r[i - 1] != h[j - 1]))
        prev, d[j] = d[j], cur
print(f"segments : {len(segs)} ; mots : {len(h)} trouvés pour {len(r)} attendus")
print(f"erreurs de mots : {100 * d[len(h)] / max(1, len(r)):.1f} %")
if segs:
    holes = [(a[1], b[0]) for a, b in zip(segs, segs[1:]) if b[0] - a[1] > 2.0]
    print(f"trous de plus de 2 s entre segments : {len(holes)}"
          + "".join(f"\n  - {x:.1f} → {y:.1f} s" for x, y in holes))
    lens = [b - a for a, b, _, _ in segs]
    print(f"durée des segments : médiane {statistics.median(lens):.1f} s, max {max(lens):.1f} s")
    lags = [arr - fin for _, fin, arr, _ in segs]
    print(f"texte après la fin du segment : médiane {statistics.median(lags):.2f} s, max {max(lags):.2f} s")
else:
    sys.exit("ÉCHEC : aucun segment")
EOF
echo "journal : $LOG | sous-titres : $OUT/sous-titres.txt"
