#!/usr/bin/env bash
# Test J4 : micro débranché puis rebranché pendant le flux sortant. Le faux
# micro (pw-loopback « voxtest_mic ») est arrêté au milieu d'un extrait, puis
# relancé ; l'extrait est rejoué. La traduction doit reprendre sans relancer
# voxbridge. Rien n'est joué sur les haut-parleurs.
#
# Usage : scripts/e2e_mic_hotplug.sh [hibiki|gemini] [extrait.wav]
# VB_BIN : programme essayé (défaut ./target/release/voxbridge).
set -euo pipefail
source "$(dirname "$0")/e2e_commun.sh"

ENGINE=${1:-hibiki}
INPUT=${2:-samples/fr2.wav}
OUT_DIR=samples/out/e2e
LOG=$OUT_DIR/hotplug_$ENGINE.log
REC=$OUT_DIR/hotplug_$ENGINE.wav
mkdir -p "$OUT_DIR"

BEFORE=$(defaults)
VB_PID=""
REC_PID=""
PLAY_PID=""
loopback() {
    setsid pw-loopback -n voxtest-mic \
        --capture-props='media.class=Audio/Sink node.name=voxtest_mic_in node.description=voxtest_mic_in audio.position=[MONO]' \
        --playback-props='media.class=Audio/Source node.name=voxtest_mic node.description=voxtest_mic audio.position=[MONO]' \
        >/dev/null 2>&1 &
    sleep 1
}
unplug() { pkill -f '^pw-loopback -n voxtest-mic' 2>/dev/null || true; }
# Lecteur non déplaçable : quand le faux micro disparaît, il ne doit pas partir
# sur la sortie par défaut (paplay y serait déplacé et s'entendrait).
play() {
    pw-play --target voxtest_mic_in \
        -P '{ node.name = voxtest_play node.dont-reconnect = true node.dont-move = true }' "$1"
}
cleanup() {
    local code=$?
    [[ -n $REC_PID ]] && kill -INT "$REC_PID" 2>/dev/null || true
    [[ -n $PLAY_PID ]] && kill "$PLAY_PID" 2>/dev/null || true
    [[ -n $VB_PID ]] && kill -INT "$VB_PID" 2>/dev/null && wait "$VB_PID" 2>/dev/null || true
    unplug
    sleep 0.5
    finish "$code" "$BEFORE"
}
trap cleanup EXIT

loopback
"${VB_BIN:-./target/release/voxbridge}" outgoing --engine "$ENGINE" --mic voxtest_mic --duration 90 >"$LOG" 2>&1 &
VB_PID=$!
for _ in $(seq 120); do
    grep -q "état : Ready" "$LOG" && break
    kill -0 "$VB_PID" 2>/dev/null || { cat "$LOG"; exit 1; }
    sleep 0.5
done
grep -q "état : Ready" "$LOG" || { echo "voxbridge pas prêt"; cat "$LOG"; exit 1; }

pw-record --target translated_mic --rate 24000 --channels 1 --format s16 "$REC" &
REC_PID=$!
START=$(date +%s.%N)
sleep 1
# Phase 1 : 10 s de parole, puis micro débranché en pleine phrase.
play "$INPUT" &
PLAY_PID=$!
sleep 10
unplug
sleep 0.5
kill "$PLAY_PID" 2>/dev/null || true
PLAY_PID=""
UNPLUG=$(echo "$(date +%s.%N) - $START" | bc)
sleep 8
# Phase 2 : micro rebranché, extrait rejoué en entier.
loopback
REPLUG=$(echo "$(date +%s.%N) - $START" | bc)
play "$INPUT"
sleep 8
kill -INT "$REC_PID"
wait "$REC_PID" 2>/dev/null || true
REC_PID=""
echo "débranché à ${UNPLUG} s, rebranché à ${REPLUG} s (temps de l'enregistrement)"
grep -E "info :|incident|ERREUR" "$LOG" || true
grep "capté" "$LOG" | tail -1 || true
# Parole traduite par tranche de 2 s (blocs de 100 ms au-dessus de −45 dBFS).
python3 -I - "$REC" "$REPLUG" <<'EOF'
import sys, wave, array, math
w = wave.open(sys.argv[1]); rate = w.getframerate()
pcm = array.array("h", w.readframes(w.getnframes()))
block = rate // 10
voiced = []
for i in range(0, len(pcm) - block + 1, block):
    b = pcm[i:i + block]
    rms = math.sqrt(sum(s * s for s in b) / len(b)) / 32768
    voiced.append(rms > 10 ** (-45 / 20))
print("parole par tranche de 2 s :", " ".join(f"{i*2}:{sum(voiced[i*20:(i+1)*20])/10:.1f}" for i in range((len(voiced) + 19) // 20)))
# Ce qui se disait au débranchement est fini depuis longtemps.
if sum(voiced[int(float(sys.argv[2]) * 10):]) < 10:
    sys.exit("ÉCHEC : la traduction n'a pas repris une fois le micro rebranché")
EOF
echo "enregistrement : $REC"
