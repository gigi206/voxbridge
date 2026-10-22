#!/usr/bin/env bash
# Assistant en direct (D5) sur une conversation à deux voix, sans rien jouer
# sur les haut-parleurs (même montage que scripts/e2e_subtitles.sh) : une
# « application » (pw-play, application.name=voxtest-autre) joue
# l'interlocuteur dans un null sink inaudible, un faux micro (pw-loopback
# « voxtest_mic ») reçoit ma voix. `voxbridge assistant` transcrit les deux
# voies et simule un appui après chaque fin de parole de l'interlocuteur
# (`--appui-apres`, défaut 2 s ; la réponse d'avance part 1 s après) ; notation par
# scripts/e2e_assistant_check.py : réponse montrée à chaque appui, attente,
# justesse (attendu.json), fiches du mode auto. Configuration et état dans des
# dossiers temporaires ; tout ce qui est créé est retiré à la fin.
#
# Usage : mise exec -- scripts/e2e_assistant.sh <dossier de sortie> [options d'assistant…]
#   ex. : scripts/e2e_assistant.sh /tmp/as --appui-apres 0.5 --auto
# Dialogue : DIALOGUE (autre.wav, moi.wav, chronologie.tsv), TEXTE
# (dialogue.txt) et ATTENDU (grille), par défaut dans samples/assistant.
# VB_HOME : dossier personnel donné à voxbridge seul (modèles locaux) ;
# VB_BIN : programme essayé (défaut ./target/release/voxbridge) ; VB_CONFIG :
# configuration copiée dans le dossier temporaire (services des Options, pour
# --assistant-service ; les clés restent dans le trousseau).
set -euo pipefail

OUT=${1:?dossier de sortie}
shift
DIALOGUE=${DIALOGUE:-samples/assistant/audio}
TEXTE=${TEXTE:-samples/assistant/dialogue.txt}
ATTENDU=${ATTENDU:-samples/assistant/attendu.json}
mkdir -p "$OUT"
LOG=$OUT/voxbridge.log
APP=voxtest-autre

defaults() { echo "$(pactl get-default-sink) | $(pactl get-default-source)"; }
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
if [[ -n ${VB_CONFIG:-} ]]; then
    mkdir -p "$TMP/config/voxbridge"
    cp "$VB_CONFIG" "$TMP/config/voxbridge/config.toml"
fi

MODULES+=("$(pactl load-module module-null-sink sink_name=voxtest_app_out sink_properties=device.description=voxtest_app_out)")
setsid pw-loopback -n voxtest-mic \
    --capture-props='media.class=Audio/Sink node.name=voxtest_mic_in node.description=voxtest_mic_in audio.position=[MONO]' \
    --playback-props='media.class=Audio/Source node.name=voxtest_mic node.description=voxtest_mic audio.position=[MONO]' \
    >/dev/null 2>&1 &
sleep 1

# Appui simulé par défaut : 2 s après la fin de parole locale.
ARGS=("$@")
[[ " ${ARGS[*]} " == *" --appui-apres "* ]] || ARGS+=(--appui-apres 2)
HOME=${VB_HOME:-$HOME} XDG_CONFIG_HOME=$TMP/config XDG_STATE_HOME=$TMP/state \
    "${VB_BIN:-./target/release/voxbridge}" assistant --app "$APP" --mic voxtest_mic \
    --tsv "$OUT/segments.tsv" --journal "$OUT/assistant.jsonl" \
    "${ARGS[@]}" </dev/null >"$LOG" 2>&1 &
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
pw-play --target voxtest_app_out \
    -P "{ application.name = \"$APP\" node.dont-reconnect = true node.dont-move = true }" \
    "$DIALOGUE/autre.wav" &
PIDS+=($!)
pw-play --target voxtest_mic_in \
    -P '{ node.dont-reconnect = true node.dont-move = true }' "$DIALOGUE/moi.wav" &
PIDS+=($!)
wait "${PIDS[@]}" 2>/dev/null || true
PIDS=()
# Derniers textes (≈ 2 s) et dernières réponses.
sleep 8
kill -INT "$VB_PID"
wait "$VB_PID" 2>/dev/null || true
VB_PID=""
python3 -I scripts/e2e_assistant_check.py "$OUT/segments.tsv" "$OUT/assistant.jsonl" \
    "$DIALOGUE/chronologie.tsv" "$TEXTE" "$ATTENDU" | tee "$OUT/controle.txt"
echo "journal : $LOG | événements : $OUT/assistant.jsonl"
