#!/usr/bin/env bash
# Sous-titres (D4) d'une conversation à deux voix, sans rien jouer sur les
# haut-parleurs : une « application » (pw-play, application.name=voxtest-autre)
# joue la voix de l'interlocuteur dans un null sink inaudible, un faux micro
# (pw-loopback « voxtest_mic ») reçoit la mienne ; les deux pistes partent
# ensemble. `voxbridge subtitles` transcrit les deux voies ; contrôles par
# scripts/e2e_subtitles_check.py : voie de chaque phrase, ordre, bornes,
# erreurs de mots ; routage de l'application inchangé ; défauts audio intacts.
# Configuration et état dans des dossiers temporaires ; tout ce qui est créé
# est retiré à la fin.
#
# Usage : mise exec -- scripts/e2e_subtitles.sh <dossier de sortie> [options de subtitles…]
#   ex. : scripts/e2e_subtitles.sh /tmp/st_gemini --engine gemini
# Dialogue : DIALOGUE (dossier de spike_dialogue : autre.wav, moi.wav,
# chronologie.tsv) et TEXTE (dialogue.txt), par défaut samples/assistant.
# VB_HOME : dossier personnel donné à voxbridge seul (modèles locaux) ;
# VB_BIN : programme essayé (défaut ./target/release/voxbridge).
set -euo pipefail

OUT=${1:?dossier de sortie}
shift
DIALOGUE=${DIALOGUE:-samples/assistant/audio}
TEXTE=${TEXTE:-samples/assistant/dialogue.txt}
mkdir -p "$OUT"
LOG=$OUT/voxbridge.log
APP=voxtest-autre

defaults() { echo "$(pactl get-default-sink) | $(pactl get-default-source)"; }
# Sortie de l'application (nom du sink où elle joue).
app_sink() {
    pw-dump 2>/dev/null | python3 -I -c '
import json, sys
objs = json.load(sys.stdin)
names = {o["id"]: o.get("info", {}).get("props", {}).get("node.name") for o in objs}
links = [o for o in objs if o.get("type") == "PipeWire:Interface:Link"]
for o in objs:
    props = o.get("info", {}).get("props", {})
    if props.get("application.name") == sys.argv[1] and props.get("media.class") == "Stream/Output/Audio":
        outs = sorted({names.get(l["info"]["input-node-id"]) for l in links if l["info"]["output-node-id"] == o["id"]})
        print(", ".join(n or "?" for n in outs))' "$APP"
}
BEFORE=$(defaults)
TMP=$(mktemp -d)
MODULES=()
PIDS=()
VB_PID=""
cleanup() {
    [[ -n $VB_PID ]] && kill -INT "$VB_PID" 2>/dev/null && wait "$VB_PID" 2>/dev/null || true
    for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null || true; done
    pkill -f '^pw-loopback -n voxtest-mic' 2>/dev/null || true
    for m in "${MODULES[@]}"; do pactl unload-module "$m" 2>/dev/null || true; done
    rm -rf "$TMP"
    sleep 0.5
    local after
    after=$(defaults)
    [[ $after == "$BEFORE" ]] && echo "défauts inchangés : $after" || echo "ATTENTION : défauts modifiés : avant [$BEFORE] après [$after]"
}
trap cleanup EXIT

MODULES+=("$(pactl load-module module-null-sink sink_name=voxtest_app_out sink_properties=device.description=voxtest_app_out)")
setsid pw-loopback -n voxtest-mic \
    --capture-props='media.class=Audio/Sink node.name=voxtest_mic_in node.description=voxtest_mic_in audio.position=[MONO]' \
    --playback-props='media.class=Audio/Source node.name=voxtest_mic node.description=voxtest_mic audio.position=[MONO]' \
    >/dev/null 2>&1 &
sleep 1

HOME=${VB_HOME:-$HOME} XDG_CONFIG_HOME=$TMP/config XDG_STATE_HOME=$TMP/state \
    "${VB_BIN:-./target/release/voxbridge}" subtitles --app "$APP" --mic voxtest_mic \
    --srt "$OUT/sous-titres.srt" --text "$OUT/sous-titres.txt" --tsv "$OUT/segments.tsv" \
    "$@" >"$LOG" 2>&1 &
VB_PID=$!
# Les deux voies prêtes (moteur chargé) avant de jouer.
for _ in $(seq 600); do
    (($(grep -c " prêt$" "$LOG" || true) >= 2)) && break
    kill -0 "$VB_PID" 2>/dev/null || { cat "$LOG"; exit 1; }
    sleep 0.1
done
(($(grep -c " prêt$" "$LOG" || true) >= 2)) || { echo "voies pas prêtes"; cat "$LOG"; exit 1; }
sleep 1

# Lecteurs non déplaçables (jamais sur la sortie par défaut), partis ensemble.
START=$(date +%s.%N)
pw-play --target voxtest_app_out \
    -P "{ application.name = \"$APP\" node.dont-reconnect = true node.dont-move = true }" \
    "$DIALOGUE/autre.wav" &
PIDS+=($!)
pw-play --target voxtest_mic_in \
    -P '{ node.dont-reconnect = true node.dont-move = true }' "$DIALOGUE/moi.wav" &
PIDS+=($!)
sleep 3
echo "application pendant les sous-titres : $(app_sink)"
wait "${PIDS[@]}" 2>/dev/null || true
PIDS=()
# Derniers textes (Gemini : ≈ 2 s après la fin de parole).
sleep 5
kill -INT "$VB_PID"
wait "$VB_PID" 2>/dev/null || true
VB_PID=""
echo "début de la lecture (horloge) : $START"
python3 -I scripts/e2e_subtitles_check.py "$OUT/segments.tsv" "$DIALOGUE/chronologie.tsv" "$TEXTE" | tee "$OUT/controle.txt"
echo "journal : $LOG | sous-titres : $OUT/sous-titres.srt"
