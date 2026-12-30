#!/usr/bin/env bash
# Endurance du flux sortant (J4) : faux micro (pw-loopback « voxtest_mic »)
# alimenté en boucle par un extrait français pendant MINUTES minutes ;
# voxbridge traduit vers translated_mic, enregistré. Relevés : ligne d'état
# toutes les 5 s (journal), rotations Gemini (« info : rotation »), mémoire
# résidente et pw-top chaque minute. Rien n'est joué sur les haut-parleurs.
#
# Usage : mise exec -- scripts/e2e_endurance.sh gemini|hibiki [minutes] [extrait.wav]
# VB_BIN : programme essayé (défaut ./target/release/voxbridge).
set -euo pipefail

ENGINE=${1:?moteur : gemini ou hibiki}
MINUTES=${2:-60}
INPUT=${3:-samples/fr2_pause_30min.wav}
OUT_DIR=samples/out/endurance
STAMP=$(date +%Y%m%d-%H%M)
LOG=$OUT_DIR/${ENGINE}_$STAMP.log
REC=$OUT_DIR/${ENGINE}_$STAMP.wav
SYS=$OUT_DIR/${ENGINE}_$STAMP.sys.txt
mkdir -p "$OUT_DIR"

defaults() { echo "$(pactl get-default-sink) | $(pactl get-default-source)"; }
BEFORE=$(defaults)
VB_PID=""
REC_PID=""
PLAY_PID=""
stop_player() {
    [[ -n $PLAY_PID ]] && kill "$PLAY_PID" 2>/dev/null || true
    pkill -f '^pw-play --target voxtest_mic_in' 2>/dev/null || true
    PLAY_PID=""
}
cleanup() {
    stop_player
    [[ -n $REC_PID ]] && kill -INT "$REC_PID" 2>/dev/null || true
    [[ -n $VB_PID ]] && kill -INT "$VB_PID" 2>/dev/null && wait "$VB_PID" 2>/dev/null || true
    pkill -f '^pw-loopback -n voxtest-mic' 2>/dev/null || true
    sleep 0.5
    local after
    after=$(defaults)
    [[ $after == "$BEFORE" ]] && echo "défauts inchangés : $after" || echo "ATTENTION : défauts modifiés : avant [$BEFORE] après [$after]"
}
trap cleanup EXIT

setsid pw-loopback -n voxtest-mic \
    --capture-props='media.class=Audio/Sink node.name=voxtest_mic_in node.description=voxtest_mic_in audio.position=[MONO]' \
    --playback-props='media.class=Audio/Source node.name=voxtest_mic node.description=voxtest_mic audio.position=[MONO]' \
    >/dev/null 2>&1 &
sleep 1

DURATION=$((MINUTES * 60))
"${VB_BIN:-./target/release/voxbridge}" outgoing --engine "$ENGINE" --mic voxtest_mic --duration $((DURATION + 30)) >"$LOG" 2>&1 &
VB_PID=$!
for _ in $(seq 120); do
    grep -q "état : Ready" "$LOG" && break
    kill -0 "$VB_PID" 2>/dev/null || { cat "$LOG"; exit 1; }
    sleep 0.5
done
grep -q "état : Ready" "$LOG" || { echo "voxbridge pas prêt"; cat "$LOG"; exit 1; }

# translated_mic parti (panne, fin) : muet, jamais rebranché sur le vrai micro.
pw-record --target translated_mic --rate 24000 --channels 1 --format s16 \
    -P '{ node.dont-fallback = true node.linger = true }' "$REC" &
REC_PID=$!
# Origine de l'enregistrement, à comparer à « origine du journal » (epoch Unix).
REC_START=$(date +%s.%N)
# Lecteur non déplaçable (ne doit jamais partir sur la sortie par défaut), en boucle.
(
    while true; do
        pw-play --target voxtest_mic_in \
            -P '{ node.dont-reconnect = true node.dont-move = true }' "$INPUT" || exit 0
    done
) &
PLAY_PID=$!

CODE=0
END=$((SECONDS + DURATION))
while ((SECONDS < END)); do
    kill -0 "$VB_PID" 2>/dev/null || break
    {
        echo "=== $(date +%T) RSS $(ps -o rss= -p "$VB_PID") ko"
        [[ $ENGINE == hibiki ]] && nvidia-smi --query-gpu=memory.used --format=csv,noheader
        pw-top -b -n 2 2>/dev/null | grep -E "voxbridge|translated_mic|voxtest" | tail -6
    } >>"$SYS" 2>&1
    sleep 60
done
# Fini tout seul : par sa durée (code 0), ou en panne.
if ! kill -0 "$VB_PID" 2>/dev/null; then
    wait "$VB_PID" || { echo "voxbridge s'est arrêté avant la fin"; CODE=1; }
    VB_PID=""
fi
stop_player
sleep 8
kill -INT "$REC_PID" 2>/dev/null || true
wait "$REC_PID" 2>/dev/null || true
REC_PID=""

echo "--- rotations et incidents"
grep -E "info :|incident|ERREUR|état : (Reconnecting|Stopped)" "$LOG" || true
echo "--- dernier état"
grep -E "entrée [-0-9]+ dB /" "$LOG" | tail -1 || true
echo "--- mémoire (première et dernière mesure)"
grep RSS "$SYS" | sed -n '1p;$p' || true
echo "enregistrement démarré à $REC_START s (epoch Unix)"
grep -m1 "origine du journal" "$LOG" || true
echo "journal : $LOG | enregistrement : $REC | système : $SYS"
exit "$CODE"
