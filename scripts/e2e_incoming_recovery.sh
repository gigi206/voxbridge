#!/usr/bin/env bash
# Redirection M1 : (1) arrêt normal pendant que l'appli joue → elle revient sur
# sa sortie ; (2) kill -9 → au lancement suivant, voxbridge efface la
# redirection périmée. L'appli de test joue un son à −60 dBFS (quasi
# inaudible) : après un kill -9, PipeWire peut l'envoyer sur la sortie par défaut.
#
# Usage : mise exec -- scripts/e2e_incoming_recovery.sh
# VB_BIN : programme essayé (défaut ./target/release/voxbridge).
set -euo pipefail
source "$(dirname "$0")/e2e_commun.sh"

OUT_DIR=samples/out/e2e_in
mkdir -p "$OUT_DIR"
QUIET=$OUT_DIR/quiet_60s.wav
python3 - "$QUIET" <<'EOF'
import math, struct, sys, wave
w = wave.open(sys.argv[1], "wb"); w.setnchannels(2); w.setsampwidth(2); w.setframerate(48000)
v = [int(0.001 * 32767 * math.sin(2 * math.pi * 440 * i / 48000)) for i in range(48000 * 60)]
w.writeframes(b"".join(struct.pack("<hh", x, x) for x in v)); w.close()
EOF

state_file() { ls "$XDG_STATE_HOME/voxbridge/redirect.state" 2>/dev/null || echo "absent"; }
wait_ready() {
    for _ in $(seq 60); do grep -q "état : Ready" "$1" && return 0; sleep 0.5; done
    echo "voxbridge pas prêt"; cat "$1"; return 1
}

BEFORE=$(defaults)
# L'état (redirections à réparer) à part : la fenêtre ouverte garde le sien.
TMP=$(mktemp -d)
export XDG_STATE_HOME=$TMP/state
MODULES=()
APP_PID=""
VB_PID=""
cleanup() {
    local code=$?
    [[ -n $VB_PID ]] && kill -INT "$VB_PID" 2>/dev/null || true
    sleep 1
    [[ -n $APP_PID ]] && kill "$APP_PID" 2>/dev/null || true
    for m in "${MODULES[@]}"; do pactl unload-module "$m" 2>/dev/null || true; done
    sleep 0.5
    echo "fin : métadonnées target.* = $(targets), fichier d'état = $(state_file)"
    rm -rf "$TMP"
    finish "$code" "$BEFORE"
}
trap cleanup EXIT

MODULES+=("$(pactl load-module module-null-sink sink_name=voxtest_app_out sink_properties=device.description=voxtest_app_out)")
MODULES+=("$(pactl load-module module-null-sink sink_name=voxtest_listen sink_properties=device.description=voxtest_listen)")
sleep 0.5
paplay --device=voxtest_app_out --client-name=voxtest-en --property=application.name=voxtest-en "$QUIET" &
APP_PID=$!
sleep 1
TARGETS=$(targets)
CODE=0
# L'appli a retrouvé sa sortie ; il ne reste ni redirection, ni fichier d'état.
check_back() { # quand
    local now
    now="$(app_sink) | métadonnées target.* : $(targets) | fichier d'état : $(state_file)"
    echo "$1 : $now"
    [[ $now == "voxtest_app_out | métadonnées target.* : $TARGETS | fichier d'état : absent" ]] && return
    echo "ÉCHEC : attendu voxtest_app_out, $TARGETS métadonnées, pas de fichier d'état"
    CODE=1
}
# voxbridge a pris l'appli, et noté comment la rendre.
check_taken() {
    local sink state
    sink=$(app_sink) state=$(state_file)
    echo "pendant : $sink | fichier d'état : $state"
    [[ -n $sink && $sink != voxtest_app_out && $state != absent ]] && return
    echo "ÉCHEC : l'appli n'est pas redirigée"
    CODE=1
}
echo "appli au départ : $(app_sink)"

echo "=== 1. arrêt normal pendant que l'appli joue"
LOG1=$OUT_DIR/recovery_1.log
"${VB_BIN:-./target/release/voxbridge}" incoming --app voxtest-en --mode ducked --output voxtest_listen >"$LOG1" 2>&1 &
VB_PID=$!
wait_ready "$LOG1"
sleep 3
check_taken
stop_voxbridge "$LOG1" || CODE=1
sleep 1
check_back "après arrêt normal"

echo "=== 2. kill -9 puis relance"
LOG2=$OUT_DIR/recovery_2.log
"${VB_BIN:-./target/release/voxbridge}" incoming --app voxtest-en --mode ducked --output voxtest_listen >"$LOG2" 2>&1 &
VB_PID=$!
wait_ready "$LOG2"
sleep 3
check_taken
kill -9 "$VB_PID"; wait "$VB_PID" 2>/dev/null || true
VB_PID=""
sleep 1
echo "après kill -9 : $(app_sink) | métadonnées target.* : $(targets) | fichier d'état : $(state_file)"
LOG3=$OUT_DIR/recovery_3.log
"${VB_BIN:-./target/release/voxbridge}" incoming --app voxtest-en --mode unchanged --output voxtest_listen --duration 6 >"$LOG3" 2>&1 || {
    echo "ÉCHEC : voxbridge a fini en erreur"
    tail -n 20 "$LOG3"
    CODE=1
}
grep -E "redirection" "$LOG3" || echo "(aucun message de nettoyage)"
check_back "après relance"
exit "$CODE"
