#!/usr/bin/env bash
# Dictée (D3) sans raccourci ni frappe : faux micro (pw-loopback « voxtest_mic »),
# un appui par extrait : appui, lecture de l'extrait dans le faux micro,
# relâchement 0,3 s après la fin ; texte et délais relevés par
# `voxbridge dictate`. Rien n'est joué sur les haut-parleurs ; tout ce qui est
# créé est retiré à la fin. Configuration et état dans des dossiers temporaires.
#
# Usage : mise exec -- scripts/e2e_dictation.sh <résultats.txt> [options de dictate…]
#   ex. : scripts/e2e_dictation.sh /tmp/gemini.txt --engine gemini
# Résultats au format de `voxbridge transcribe` (taux d'erreurs comparables).
# VB_HOME : dossier personnel donné à voxbridge seul (modèles locaux d'essai
# dans $VB_HOME/.cache/voxbridge/models/sherpa).
# VB_BIN : programme essayé (défaut ./target/release/voxbridge).
set -euo pipefail

OUT=${1:?fichier de résultats}
shift
CLIPS=${CLIPS:-"belle1 belle2 belle3 belle4 canadiens1 canadiens2 canadiens3 canadiens4"}
LOG=${OUT%.txt}.log

defaults() { echo "$(pactl get-default-sink) | $(pactl get-default-source)"; }
BEFORE=$(defaults)
TMP=$(mktemp -d)
VB_PID=""
cleanup() {
    exec 3>&- 2>/dev/null || true
    [[ -n $VB_PID ]] && kill -INT "$VB_PID" 2>/dev/null && wait "$VB_PID" 2>/dev/null || true
    pkill -f '^pw-loopback -n voxtest-mic' 2>/dev/null || true
    rm -rf "$TMP"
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

mkfifo "$TMP/ctl"
HOME=${VB_HOME:-$HOME} XDG_CONFIG_HOME=$TMP/config XDG_STATE_HOME=$TMP/state \
    "${VB_BIN:-./target/release/voxbridge}" dictate --mic voxtest_mic "$@" <"$TMP/ctl" >"$LOG" 2>&1 &
VB_PID=$!
exec 3>"$TMP/ctl"

# Attend que `motif` apparaisse `n` fois dans le journal (délai en dixièmes de s).
wait_for() {
    local pattern=$1 n=$2 tenths=$3
    for _ in $(seq "$tenths"); do
        (($(grep -c -- "$pattern" "$LOG" || true) >= n)) && return 0
        kill -0 "$VB_PID" 2>/dev/null || { cat "$LOG"; exit 1; }
        sleep 0.1
    done
    echo "attente vaine : « $pattern » ×$n"
    cat "$LOG"
    exit 1
}

wait_for "prêt :\|échec :" 1 600
grep -q "prêt :" "$LOG" || { cat "$LOG"; exit 1; }
i=0
for clip in $CLIPS; do
    i=$((i + 1))
    echo >&3
    wait_for "écoute" "$i" 100
    # Lecteur non déplaçable (ne doit jamais partir sur la sortie par défaut).
    pw-play --target voxtest_mic_in \
        -P '{ node.dont-reconnect = true node.dont-move = true }' "samples/eval/${clip}_16k.wav"
    sleep 0.3
    echo >&3
    wait_for "] texte (\|] échec :" "$i" 600
    sleep 1
done
echo q >&3
wait "$VB_PID" 2>/dev/null || true
VB_PID=""

# Journal → format de `voxbridge transcribe` (un extrait = un appui).
python3 -I - "$LOG" "$OUT" $CLIPS <<'EOF'
import re, sys
log, out, clips = sys.argv[1], sys.argv[2], sys.argv[3:]
lines = open(log, encoding="utf-8").read().splitlines()
results = []
for k, line in enumerate(lines):
    m = re.search(r"\] texte \((.*), ([\d.]+) s de son, ([\d.]+) s après le relâchement, micro ([^,)]+)(.*)\) :$", line)
    if m:
        results.append((m.group(3), m.group(2), lines[k + 1].strip(), m.group(1), m.group(4), m.group(5)))
    elif "] échec :" in line:
        results.append(("-", "-", "[" + line.split("] ", 1)[1] + "]", "-", "-", ""))
with open(out, "w", encoding="utf-8") as f:
    for clip, (lag, speech, text, engine, mic, extra) in zip(clips, results):
        f.write(f"{clip}_16k.wav : final {lag} s après le relâchement ({speech} s de parole)\n   {text}\n")
        print(f"{clip:11} {engine:18} {lag:>5} s  micro {mic:>7}{extra}")
EOF
echo "journal : $LOG | résultats : $OUT"
