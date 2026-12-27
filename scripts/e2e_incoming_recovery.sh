#!/usr/bin/env bash
# Redirection M1 : (1) arrêt normal pendant que l'appli joue → elle revient sur
# sa sortie ; (2) kill -9 → au lancement suivant, voxbridge efface la
# redirection périmée. L'appli de test joue un son à −60 dBFS (quasi
# inaudible) : après un kill -9, PipeWire peut l'envoyer sur la sortie par défaut.
#
# Usage : mise exec -- scripts/e2e_incoming_recovery.sh
# VB_BIN : programme essayé (défaut ./target/release/voxbridge).
set -euo pipefail

OUT_DIR=samples/out/e2e_in
mkdir -p "$OUT_DIR"
QUIET=$OUT_DIR/quiet_60s.wav
python3 - "$QUIET" <<'EOF'
import math, struct, sys, wave
w = wave.open(sys.argv[1], "wb"); w.setnchannels(2); w.setsampwidth(2); w.setframerate(48000)
v = [int(0.001 * 32767 * math.sin(2 * math.pi * 440 * i / 48000)) for i in range(48000 * 60)]
w.writeframes(b"".join(struct.pack("<hh", x, x) for x in v)); w.close()
EOF

app_sink() {
    pactl -f json list sink-inputs 2>/dev/null | python3 -c '
import json, subprocess, sys
sinks = {s["index"]: s["name"] for s in json.loads(subprocess.check_output(["pactl", "-f", "json", "list", "sinks"], stderr=subprocess.DEVNULL))}
for i in json.load(sys.stdin):
    if i["properties"].get("application.name") == "voxtest-en":
        print(sinks.get(i["sink"], i["sink"]))'
}
stale_targets() { pw-metadata -n default 2>/dev/null | grep -cE "target\.(object|node)" || true; }
state_file() { ls "$XDG_STATE_HOME/voxbridge/redirect.state" 2>/dev/null || echo "absent"; }
wait_ready() {
    for _ in $(seq 60); do grep -q "état : Ready" "$1" && return 0; sleep 0.5; done
    echo "voxbridge pas prêt"; cat "$1"; return 1
}

BEFORE="$(pactl get-default-sink) | $(pactl get-default-source)"
# L'état (redirections à réparer) à part : la fenêtre ouverte garde le sien.
TMP=$(mktemp -d)
export XDG_STATE_HOME=$TMP/state
MODULES=()
APP_PID=""
VB=""
cleanup() {
    [[ -n $VB ]] && kill -INT "$VB" 2>/dev/null || true
    sleep 1
    [[ -n $APP_PID ]] && kill "$APP_PID" 2>/dev/null || true
    for m in "${MODULES[@]}"; do pactl unload-module "$m" 2>/dev/null || true; done
    sleep 0.5
    echo "fin : métadonnées target.* = $(stale_targets), fichier d'état = $(state_file)"
    rm -rf "$TMP"
    local after="$(pactl get-default-sink) | $(pactl get-default-source)"
    [[ $after == "$BEFORE" ]] && echo "défauts inchangés : $after" || echo "ATTENTION : défauts modifiés [$BEFORE] → [$after]"
}
trap cleanup EXIT

MODULES+=("$(pactl load-module module-null-sink sink_name=voxtest_app_out sink_properties=device.description=voxtest_app_out)")
MODULES+=("$(pactl load-module module-null-sink sink_name=voxtest_listen sink_properties=device.description=voxtest_listen)")
sleep 0.5
paplay --device=voxtest_app_out --client-name=voxtest-en --property=application.name=voxtest-en "$QUIET" &
APP_PID=$!
sleep 1
echo "appli au départ : $(app_sink)"

echo "=== 1. arrêt normal pendant que l'appli joue"
LOG1=$OUT_DIR/recovery_1.log
"${VB_BIN:-./target/release/voxbridge}" incoming --app voxtest-en --mode ducked --output voxtest_listen >"$LOG1" 2>&1 &
VB=$!
wait_ready "$LOG1"
sleep 3
echo "pendant : $(app_sink) | fichier d'état : $(state_file)"
kill -INT "$VB"; wait "$VB" || true
VB=""
sleep 1
echo "après arrêt normal : $(app_sink) | métadonnées target.* : $(stale_targets) | fichier d'état : $(state_file)"

echo "=== 2. kill -9 puis relance"
LOG2=$OUT_DIR/recovery_2.log
"${VB_BIN:-./target/release/voxbridge}" incoming --app voxtest-en --mode ducked --output voxtest_listen >"$LOG2" 2>&1 &
VB=$!
wait_ready "$LOG2"
sleep 3
echo "pendant : $(app_sink)"
kill -9 "$VB"; wait "$VB" 2>/dev/null || true
VB=""
sleep 1
echo "après kill -9 : $(app_sink) | métadonnées target.* : $(stale_targets) | fichier d'état : $(state_file)"
LOG3=$OUT_DIR/recovery_3.log
"${VB_BIN:-./target/release/voxbridge}" incoming --app voxtest-en --mode unchanged --output voxtest_listen --duration 6 >"$LOG3" 2>&1 || true
grep -E "redirection" "$LOG3" || echo "(aucun message de nettoyage)"
echo "après relance : $(app_sink) | métadonnées target.* : $(stale_targets) | fichier d'état : $(state_file)"
