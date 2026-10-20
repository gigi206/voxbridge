#!/usr/bin/env bash
# Sous-titres d'une visio à plusieurs (option « plusieurs interlocuteurs ») :
# une conversation de samples/voix (voir scripts/conversation_voix.py) est
# jouée par une « application » (pw-play, application.name=voxtest-voix) dans
# un null sink inaudible ; `voxbridge subtitles --interlocuteurs` la transcrit.
# Contrôle (scripts/e2e_subtitles_voix_check.py) : voix trouvées, phrases
# attribuées à la bonne voix (correspondance un à un, durée), phrases « ? ».
# Configuration et état dans des dossiers temporaires ; tout est retiré à la fin.
#
# Usage : mise exec -- scripts/e2e_subtitles_voix.sh <dossier de sortie> [options de subtitles…]
#   ex. : CONV=samples/voix/v3_opus scripts/e2e_subtitles_voix.sh /tmp/voix --engine gemini
# CONV : conversation sans extension (défaut samples/voix/v3_opus) ; sa vérité
# est le .tsv du même nom sans « _opus ». OPTION : option des voix (défaut
# --interlocuteurs ; vide : sans, pour comparer les mots trouvés).
# VB_HOME : dossier personnel donné à voxbridge seul (modèles locaux) ;
# VB_BIN : programme essayé (défaut ./target/release/voxbridge).
set -euo pipefail

OUT=${1:?dossier de sortie}
shift
CONV=${CONV:-samples/voix/v3_opus}
OPTION=${OPTION---interlocuteurs}
TRUTH=${CONV%_opus}.tsv
mkdir -p "$OUT"
LOG=$OUT/voxbridge.log
APP=voxtest-voix

defaults() { echo "$(pactl get-default-sink) | $(pactl get-default-source)"; }
BEFORE=$(defaults)
TMP=$(mktemp -d)
MODULES=()
PLAY_PID=""
VB_PID=""
cleanup() {
    [[ -n $VB_PID ]] && kill -INT "$VB_PID" 2>/dev/null && wait "$VB_PID" 2>/dev/null || true
    [[ -n $PLAY_PID ]] && kill "$PLAY_PID" 2>/dev/null || true
    for m in "${MODULES[@]}"; do pactl unload-module "$m" 2>/dev/null || true; done
    rm -rf "$TMP"
    sleep 0.5
    local after
    after=$(defaults)
    [[ $after == "$BEFORE" ]] && echo "défauts inchangés : $after" || echo "ATTENTION : défauts modifiés : avant [$BEFORE] après [$after]"
}
trap cleanup EXIT

MODULES+=("$(pactl load-module module-null-sink sink_name=voxtest_app_out sink_properties=device.description=voxtest_app_out)")
sleep 0.5
HOME=${VB_HOME:-$HOME} XDG_CONFIG_HOME=$TMP/config XDG_STATE_HOME=$TMP/state \
    "${VB_BIN:-./target/release/voxbridge}" subtitles --app "$APP" --app-lang fr-FR $OPTION \
    --srt "$OUT/sous-titres.srt" --text "$OUT/sous-titres.txt" --tsv "$OUT/segments.tsv" \
    "$@" >"$LOG" 2>&1 &
VB_PID=$!
for _ in $(seq 600); do
    grep -q " prêt$" "$LOG" && break
    kill -0 "$VB_PID" 2>/dev/null || { cat "$LOG"; exit 1; }
    sleep 0.1
done
grep -q " prêt$" "$LOG" || { echo "voie pas prête"; cat "$LOG"; exit 1; }
sleep 1
# Lecteur non déplaçable (jamais sur la sortie par défaut).
pw-play --target voxtest_app_out \
    -P "{ application.name = \"$APP\" node.dont-reconnect = true node.dont-move = true }" \
    "$CONV.wav" &
PLAY_PID=$!
wait "$PLAY_PID" 2>/dev/null || true
PLAY_PID=""
sleep 5
kill -INT "$VB_PID"
wait "$VB_PID" 2>/dev/null || true
VB_PID=""
grep -E "non distingués|ÉCHEC" "$LOG" || true
python3 -I scripts/e2e_subtitles_voix_check.py "$OUT/segments.tsv" "$TRUTH" | tee "$OUT/controle.txt"
echo "journal : $LOG | sous-titres : $OUT/sous-titres.txt"
