#!/usr/bin/env bash
# Test de bout en bout du flux sortant (J1), sans interlocuteur ni vrai micro :
# un faux micro (pw-loopback « voxtest_mic ») reçoit un extrait audio, voxbridge
# le traduit vers translated_mic, qu'on enregistre. Rien n'est joué sur les
# haut-parleurs ; tout ce qui est créé est retiré à la fin.
#
# Usage : [VB_DURATION=s] [VB_ARGS="--weights q6k"] scripts/e2e_outgoing.sh hibiki|gemini [extrait.wav]
# (VB_DURATION : arrêt de sécurité de voxbridge, 90 s par défaut ; VB_ARGS : options
# supplémentaires de `voxbridge outgoing`)
# VB_BIN : programme essayé (défaut ./target/release/voxbridge).
set -euo pipefail

ENGINE=${1:?moteur : hibiki ou gemini}
INPUT=${2:-samples/fr2.wav}
OUT_DIR=samples/out/e2e
LOG=$OUT_DIR/voxbridge_$ENGINE.log
REC=$OUT_DIR/translated_$ENGINE.wav
mkdir -p "$OUT_DIR"

defaults() { echo "$(pactl get-default-sink) | $(pactl get-default-source)"; }
BEFORE=$(defaults)
VB_PID=""
REC_PID=""
cleanup() {
    [[ -n $REC_PID ]] && kill -INT "$REC_PID" 2>/dev/null || true
    [[ -n $VB_PID ]] && kill -INT "$VB_PID" 2>/dev/null && wait "$VB_PID" 2>/dev/null || true
    pkill -f '^pw-loopback -n voxtest-mic' 2>/dev/null || true
    sleep 0.5
    local after
    after=$(defaults)
    if [[ $after != "$BEFORE" ]]; then
        echo "ATTENTION : défauts modifiés : avant [$BEFORE] après [$after]"
    else
        echo "défauts inchangés : $after"
    fi
}
trap cleanup EXIT

setsid pw-loopback -n voxtest-mic \
    --capture-props='media.class=Audio/Sink node.name=voxtest_mic_in node.description=voxtest_mic_in audio.position=[MONO]' \
    --playback-props='media.class=Audio/Source node.name=voxtest_mic node.description=voxtest_mic audio.position=[MONO]' \
    >/dev/null 2>&1 &
sleep 1

# shellcheck disable=SC2086 # VB_ARGS : plusieurs options, découpage voulu.
"${VB_BIN:-./target/release/voxbridge}" outgoing --engine "$ENGINE" --mic voxtest_mic --duration "${VB_DURATION:-90}" ${VB_ARGS:-} >"$LOG" 2>&1 &
VB_PID=$!
for _ in $(seq 120); do
    grep -q "état : Ready" "$LOG" && break
    kill -0 "$VB_PID" 2>/dev/null || { cat "$LOG"; exit 1; }
    sleep 0.5
done
grep -q "état : Ready" "$LOG" || { echo "voxbridge pas prêt"; cat "$LOG"; exit 1; }

pw-record --target translated_mic --rate 24000 --channels 1 --format s16 "$REC" &
REC_PID=$!
sleep 1
# Lecteur non déplaçable : si le faux micro disparaît (interruption du script),
# il ne doit pas partir sur la sortie par défaut (paplay y serait déplacé).
pw-play --target voxtest_mic_in \
    -P '{ node.dont-reconnect = true node.dont-move = true }' "$INPUT"
sleep 8
kill -INT "$REC_PID"
wait "$REC_PID" 2>/dev/null || true
REC_PID=""
echo "enregistrement : $REC"
echo "journal : $LOG"
