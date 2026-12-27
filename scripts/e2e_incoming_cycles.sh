#!/usr/bin/env bash
# Démarrages/arrêts répétés du flux entrant (critère J3) dans le même processus :
# une appli de test (paplay, application.name=voxtest-en) joue du SILENCE dans
# un null sink inaudible — si elle était renvoyée vers la sortie par défaut
# pendant un arrêt, rien ne serait entendu. Après chaque arrêt : nœuds, liens,
# redirections (target.*), fichier d'état et sortie de l'appli.
#
# Usage : mise exec -- scripts/e2e_incoming_cycles.sh ducked|unchanged|muted [cycles]
# VB_BIN : programme essayé (défaut ./target/release/voxbridge).
set -euo pipefail

MODE=${1:?mode : ducked, unchanged ou muted}
CYCLES=${2:-20}
OUT_DIR=samples/out/e2e_in
LOG=$OUT_DIR/cycles_$MODE.log
SILENCE=samples/silence_240s.wav
mkdir -p "$OUT_DIR"
[[ -s $SILENCE ]] || python3 -I -c "
import wave
w = wave.open('$SILENCE', 'wb'); w.setnchannels(1); w.setsampwidth(2); w.setframerate(24000)
w.writeframes(bytes(2 * 24000 * 240)); w.close()"

defaults() { echo "$(pactl get-default-sink) | $(pactl get-default-source)"; }
APP_SINK='pactl -f json list sink-inputs 2>/dev/null | python3 -I -c "
import json, subprocess, sys
sinks = {s[\"index\"]: s[\"name\"] for s in json.loads(subprocess.check_output([\"pactl\", \"-f\", \"json\", \"list\", \"sinks\"], stderr=subprocess.DEVNULL))}
print(\" \".join(sinks.get(i[\"sink\"], str(i[\"sink\"])) for i in json.load(sys.stdin) if i[\"properties\"].get(\"application.name\") == \"voxtest-en\") or \"appli absente\")"'
BEFORE=$(defaults)
# L'état (redirections à réparer) à part : la fenêtre ouverte garde le sien.
TMP=$(mktemp -d)
export XDG_STATE_HOME=$TMP/state
MODULES=()
APP_PID=""
VB_PID=""
cleanup() {
    [[ -n $VB_PID ]] && kill -INT "$VB_PID" 2>/dev/null && wait "$VB_PID" 2>/dev/null || true
    # L'appli d'abord, avant de retirer son null sink (sinon PipeWire la déplace).
    [[ -n $APP_PID ]] && kill "$APP_PID" 2>/dev/null || true
    sleep 0.3
    for m in "${MODULES[@]}"; do pactl unload-module "$m" 2>/dev/null || true; done
    rm -rf "$TMP"
    sleep 0.5
    echo "métadonnées target.* restantes : $(pw-metadata -n default 2>/dev/null | grep -cE "target\.(object|node)" || true)"
    local after
    after=$(defaults)
    [[ $after == "$BEFORE" ]] && echo "défauts inchangés : $after" || echo "ATTENTION : défauts modifiés : avant [$BEFORE] après [$after]"
}
trap cleanup EXIT

MODULES+=("$(pactl load-module module-null-sink sink_name=voxtest_app_out sink_properties=device.description=voxtest_app_out)")
MODULES+=("$(pactl load-module module-null-sink sink_name=voxtest_listen sink_properties=device.description=voxtest_listen)")
sleep 0.5
paplay --device=voxtest_app_out --client-name=voxtest-en --property=application.name=voxtest-en "$SILENCE" &
APP_PID=$!
sleep 1
echo "appli avant : $(sh -c "$APP_SINK")"

VOXBRIDGE_CYCLE_CHECK="$APP_SINK" "${VB_BIN:-./target/release/voxbridge}" incoming --app voxtest-en --mode "$MODE" \
    --output voxtest_listen --cycles "$CYCLES" --duration 3 >"$LOG" 2>&1 &
VB_PID=$!
CODE=0
wait "$VB_PID" || CODE=$?
VB_PID=""
grep -E "avant|cycle|rror" "$LOG" || true
echo "appli après : $(sh -c "$APP_SINK")"
echo "journal : $LOG"
exit "$CODE"
