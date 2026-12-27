#!/usr/bin/env bash
# Test J4 du flux entrant : l'appli capturée s'arrête, puis revient (nouveau
# flux, nouvel identifiant). Elle doit être reprise sans relancer voxbridge,
# sans laisser de redirection ni de lien périmés. Rien n'est joué sur les
# haut-parleurs (null sinks de test, comme scripts/e2e_incoming.sh).
#
# Usage : mise exec -- scripts/e2e_incoming_return.sh ducked|unchanged|muted [extrait.wav]
# VB_BIN : programme essayé (défaut ./target/release/voxbridge).
set -euo pipefail

MODE=${1:?mode : ducked, unchanged ou muted}
INPUT=${2:-samples/en.wav}
OUT_DIR=samples/out/e2e_in
LOG=$OUT_DIR/return_$MODE.log
REC=$OUT_DIR/return_$MODE.wav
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
targets() { pw-metadata -n default 2>/dev/null | grep -cE "target\.(object|node)" || true; }
# Objets du graphe appartenant à voxbridge : nœuds et liens.
own_objects() {
    pw-dump 2>/dev/null | python3 -I -c '
import json, sys
d = json.load(sys.stdin)
own = {o["id"] for o in d if o.get("type") == "PipeWire:Interface:Node"
       and ((o.get("info") or {}).get("props") or {}).get("application.name") == "voxbridge"}
links = [o for o in d if o.get("type") == "PipeWire:Interface:Link"
         and (o["info"]["input-node-id"] in own or o["info"]["output-node-id"] in own)]
print(f"{len(own)} nœuds, {len(links)} liens")'
}
play_app() {
    paplay --device=voxtest_app_out --client-name=voxtest-en \
        --property=application.name=voxtest-en "$INPUT"
}
BEFORE=$(defaults)
# L'état (redirections à réparer) à part : la fenêtre ouverte garde le sien.
TMP=$(mktemp -d)
export XDG_STATE_HOME=$TMP/state
MODULES=()
VB_PID=""
REC_PID=""
APP=""
cleanup() {
    # L'appli d'abord : sans son null sink, elle partirait sur la sortie par défaut.
    [[ -n $APP ]] && kill "$APP" 2>/dev/null || true
    [[ -n $REC_PID ]] && kill -INT "$REC_PID" 2>/dev/null || true
    [[ -n $VB_PID ]] && kill -INT "$VB_PID" 2>/dev/null && wait "$VB_PID" 2>/dev/null || true
    for m in "${MODULES[@]}"; do pactl unload-module "$m" 2>/dev/null || true; done
    rm -rf "$TMP"
    sleep 0.5
    echo "après : métadonnées target.* $(targets)"
    local after
    after=$(defaults)
    [[ $after == "$BEFORE" ]] && echo "défauts inchangés : $after" || echo "ATTENTION : défauts modifiés : avant [$BEFORE] après [$after]"
}
trap cleanup EXIT

MODULES+=("$(pactl load-module module-null-sink sink_name=voxtest_app_out sink_properties=device.description=voxtest_app_out)")
MODULES+=("$(pactl load-module module-null-sink sink_name=voxtest_listen sink_properties=device.description=voxtest_listen)")
sleep 0.5
echo "avant : métadonnées target.* $(targets)"

"${VB_BIN:-./target/release/voxbridge}" incoming --app voxtest-en --mode "$MODE" --output voxtest_listen --duration 120 >"$LOG" 2>&1 &
VB_PID=$!
for _ in $(seq 60); do
    grep -q "état : Ready" "$LOG" && break
    kill -0 "$VB_PID" 2>/dev/null || { cat "$LOG"; exit 1; }
    sleep 0.5
done
grep -q "état : Ready" "$LOG" || { echo "voxbridge pas prêt"; cat "$LOG"; exit 1; }
sleep 1
parecord --device=voxtest_listen.monitor --file-format=wav --rate=48000 --channels=2 "$REC" &
REC_PID=$!

for round in 1 2; do
    START_LINE=$(wc -l <"$LOG")
    play_app &
    APP=$!
    sleep 4
    echo "passage $round, appli pendant : $(app_sink) | voxbridge : $(own_objects) | target.* $(targets)"
    wait "$APP" || true
    APP=""
    # La fin de la traduction se joue encore quelques secondes.
    sleep 10
    echo "passage $round, appli partie : voxbridge : $(own_objects) | target.* $(targets)"
    echo "passage $round : $(tail -n +"$START_LINE" "$LOG" | grep -c '\] \[traduit' || true) fragments traduits"
    { tail -n +"$START_LINE" "$LOG" | grep "flux appli" || true; } | tail -1 | sed 's/.*| flux/flux/' | cut -c1-110
done
kill -INT "$REC_PID"
wait "$REC_PID" 2>/dev/null || true
REC_PID=""
grep -E "info :|incident|ERREUR" "$LOG" || true
echo "enregistrement : $REC | journal : $LOG"
