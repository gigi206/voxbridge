#!/usr/bin/env bash
# Auditeur tardif (J4) : l'extrait est traduit alors que personne n'écoute
# translated_mic (aucune appli de visio branchée), puis un enregistrement
# démarre après la fin. Attendu : pas de parole périmée dans l'enregistrement
# (2 s de voix au plus : la tolérance de cet essai). Rien n'est joué sur les
# haut-parleurs ; tout ce qui est créé est retiré à la fin.
#
# Usage : mise exec -- scripts/e2e_late_listener.sh gemini|hibiki [extrait.wav]
# VB_BIN : programme essayé (défaut ./target/release/voxbridge).
set -euo pipefail
source "$(dirname "$0")/e2e_commun.sh"

ENGINE=${1:?moteur : gemini ou hibiki}
INPUT=${2:-samples/fr2_pause.wav}
OUT_DIR=samples/out/e2e
LOG=$OUT_DIR/late_listener_$ENGINE.log
REC=$OUT_DIR/late_listener_$ENGINE.wav
mkdir -p "$OUT_DIR"

BEFORE=$(defaults)
VB_PID=""
REC_PID=""
cleanup() {
    local code=$?
    [[ -n $REC_PID ]] && kill -INT "$REC_PID" 2>/dev/null || true
    [[ -n $VB_PID ]] && kill -INT "$VB_PID" 2>/dev/null && wait "$VB_PID" 2>/dev/null || true
    pkill -f '^pw-loopback -n voxtest-mic' 2>/dev/null || true
    sleep 0.5
    finish "$code" "$BEFORE"
}
trap cleanup EXIT

setsid pw-loopback -n voxtest-mic \
    --capture-props='media.class=Audio/Sink node.name=voxtest_mic_in node.description=voxtest_mic_in audio.position=[MONO]' \
    --playback-props='media.class=Audio/Source node.name=voxtest_mic node.description=voxtest_mic audio.position=[MONO]' \
    >/dev/null 2>&1 &
sleep 1

"${VB_BIN:-./target/release/voxbridge}" outgoing --engine "$ENGINE" --mic voxtest_mic --duration 150 >"$LOG" 2>&1 &
VB_PID=$!
for _ in $(seq 120); do
    grep -q "état : Ready" "$LOG" && break
    kill -0 "$VB_PID" 2>/dev/null || { cat "$LOG"; exit 1; }
    sleep 0.5
done
grep -q "état : Ready" "$LOG" || { echo "voxbridge pas prêt"; cat "$LOG"; exit 1; }

# Lecteur non déplaçable (ne doit jamais partir sur la sortie par défaut).
pw-play --target voxtest_mic_in \
    -P '{ node.dont-reconnect = true node.dont-move = true }' "$INPUT"
sleep 6
pw-record --target translated_mic --rate 24000 --channels 1 --format s16 "$REC" &
REC_PID=$!
sleep 20
kill -INT "$REC_PID"
wait "$REC_PID" 2>/dev/null || true
REC_PID=""
kill -INT "$VB_PID" && wait "$VB_PID" 2>/dev/null || true
VB_PID=""

grep -E "info :|latence de fin" "$LOG" || true
grep -q '\] \[traduit' "$LOG" || { echo "ÉCHEC : rien n'a été traduit"; exit 1; }
echo "journal : $LOG | enregistrement : $REC"
python3 -I - "$REC" <<'EOF'
import array, math, sys, wave
w = wave.open(sys.argv[1])
sr = w.getframerate()
a = array.array('h', w.readframes(w.getnframes()))
blk = sr // 10
voiced = 0
for i in range(0, len(a) - blk, blk):
    rms = math.sqrt(sum(x * x for x in a[i:i + blk]) / blk) / 32768
    voiced += rms > 10 ** (-45 / 20)
print(f"enregistrement {len(a) / sr:.1f} s après la fin de l'extrait : "
      f"voix (> -45 dBFS) {voiced / 10:.1f} s")
if voiced > 20:
    sys.exit("ÉCHEC : parole périmée (plus de 2 s de voix)")
EOF
