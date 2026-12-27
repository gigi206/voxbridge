#!/usr/bin/env bash
# Test de bout en bout du flux entrant (J2), sans rien jouer sur les
# haut-parleurs : une appli de test (paplay, application.name=voxtest-en) joue
# un extrait dans un null sink inaudible ; voxbridge la capture et joue la
# traduction (et l'original selon le mode) dans un autre null sink, enregistré.
# Contrôles : routage de l'appli pendant/après, métadonnées, défauts audio.
#
# Usage : mise exec -- scripts/e2e_incoming.sh ducked|unchanged|muted [extrait.wav] [options de voxbridge incoming…]
#   (ex. : … muted samples/en.wav --engine local --source en --asr cohere)
# VB_BIN : programme essayé (défaut ./target/release/voxbridge).
# VB_OUT : dossier des résultats (défaut samples/out/e2e_in).
# VB_TAIL : secondes enregistrées après la fin de l'extrait (défaut 8).
set -euo pipefail

MODE=${1:?mode : ducked, unchanged ou muted}
INPUT=${2:-samples/en.wav}
shift $(($# < 2 ? $# : 2))
OUT_DIR=${VB_OUT:-samples/out/e2e_in}
LOG=$OUT_DIR/voxbridge_$MODE.log
REC=$OUT_DIR/listen_$MODE.wav
TOP=$OUT_DIR/pwtop_$MODE.txt
mkdir -p "$OUT_DIR"

defaults() { echo "$(pactl get-default-sink) | $(pactl get-default-source)"; }
app_sink() {
    pactl -f json list sink-inputs 2>/dev/null | python3 -c '
import json, subprocess, sys
sinks = {s["index"]: s["name"] for s in json.loads(subprocess.check_output(["pactl", "-f", "json", "list", "sinks"], stderr=subprocess.DEVNULL))}
for i in json.load(sys.stdin):
    if i["properties"].get("application.name") == "voxtest-en":
        print(sinks.get(i["sink"], i["sink"]))'
}
BEFORE=$(defaults)
# L'état (redirections à réparer) à part : la fenêtre ouverte garde le sien.
TMP=$(mktemp -d)
export XDG_STATE_HOME=$TMP/state
MODULES=()
VB_PID=""
REC_PID=""
APP_PID=""
cleanup() {
    [[ -n $REC_PID ]] && kill -INT "$REC_PID" 2>/dev/null || true
    [[ -n $VB_PID ]] && kill -INT "$VB_PID" 2>/dev/null && wait "$VB_PID" 2>/dev/null || true
    sleep 0.5
    echo "appli après arrêt de voxbridge : $(app_sink)"
    [[ -n $APP_PID ]] && kill "$APP_PID" 2>/dev/null || true
    for m in "${MODULES[@]}"; do pactl unload-module "$m" 2>/dev/null || true; done
    rm -rf "$TMP"
    sleep 0.5
    local stale
    stale=$(pw-metadata -n default 2>/dev/null | grep -cE "target\.(object|node)" || true)
    echo "métadonnées target.* restantes : $stale"
    local after
    after=$(defaults)
    [[ $after == "$BEFORE" ]] && echo "défauts inchangés : $after" || echo "ATTENTION : défauts modifiés : avant [$BEFORE] après [$after]"
}
trap cleanup EXIT

MODULES+=("$(pactl load-module module-null-sink sink_name=voxtest_app_out sink_properties=device.description=voxtest_app_out)")
MODULES+=("$(pactl load-module module-null-sink sink_name=voxtest_listen sink_properties=device.description=voxtest_listen)")
sleep 0.5

"${VB_BIN:-./target/release/voxbridge}" incoming --app voxtest-en --mode "$MODE" --output voxtest_listen --duration 300 "$@" >"$LOG" 2>&1 &
VB_PID=$!
# Le moteur local charge ses modèles avant d'être prêt.
for _ in $(seq 180); do
    grep -q "état : Ready" "$LOG" && break
    kill -0 "$VB_PID" 2>/dev/null || { cat "$LOG"; exit 1; }
    sleep 0.5
done
grep -q "état : Ready" "$LOG" || { echo "voxbridge pas prêt"; cat "$LOG"; exit 1; }
sleep 1

parecord --device=voxtest_listen.monitor --file-format=wav --rate=48000 --channels=2 "$REC" &
REC_PID=$!
# L'appli démarre après voxbridge : ses flux doivent être pris à leur apparition.
paplay --device=voxtest_app_out --client-name=voxtest-en --property=application.name=voxtest-en "$INPUT" &
APP_PID=$!
sleep 4
echo "appli pendant : $(app_sink)"
pw-top -b -n 2 >"$TOP" 2>/dev/null || true
wait "$APP_PID" || true
APP_PID=""
sleep "${VB_TAIL:-8}"
kill -INT "$REC_PID"
wait "$REC_PID" 2>/dev/null || true
REC_PID=""
echo "enregistrement : $REC | journal : $LOG | pw-top : $TOP"
