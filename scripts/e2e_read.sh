#!/usr/bin/env bash
# Test de bout en bout de la lecture à voix haute, sans rien jouer sur les
# haut-parleurs : voxbridge lit un texte (Gemini TTS) dans un null sink
# inaudible, enregistré. Contrôles : fin de lecture, durée de voix, flux
# retiré, défauts audio inchangés. Une requête TTS (quota gratuit : 3/min).
#
# Usage : mise exec -- scripts/e2e_read.sh ["texte"] [options de voxbridge read]
# VB_BIN : programme essayé (défaut ./target/release/voxbridge).
set -euo pipefail

TEXT=${1:-"Bonjour ! Voici un essai de lecture à voix haute. Le train de 8 h 45 arrivera à Lyon avec vingt minutes de retard. Bon voyage, et à bientôt !"}
shift || true
OUT_DIR=samples/out/e2e_read
LOG=$OUT_DIR/voxbridge_read.log
REC=$OUT_DIR/read.wav
mkdir -p "$OUT_DIR"

defaults() { echo "$(pactl get-default-sink) | $(pactl get-default-source)"; }
BEFORE=$(defaults)
MODULE=""
REC_PID=""
cleanup() {
    [[ -n $REC_PID ]] && kill -INT "$REC_PID" 2>/dev/null || true
    [[ -n $MODULE ]] && pactl unload-module "$MODULE" 2>/dev/null || true
    local after
    after=$(defaults)
    if [[ $after != "$BEFORE" ]]; then
        echo "ATTENTION : défauts modifiés : avant [$BEFORE] après [$after]"
    else
        echo "défauts inchangés : $after"
    fi
}
trap cleanup EXIT

MODULE=$(pactl load-module module-null-sink sink_name=voxtest_read sink_properties=device.description=voxtest_read)
sleep 0.5
# pw-record : parecord perd la fin de ses tampons quand on l'interrompt.
pw-record --target voxtest_read -P '{ stream.capture.sink = true }' \
    --rate 24000 --channels 1 --format s16 "$REC" &
REC_PID=$!
sleep 0.5
START=$(date +%s.%N)
"${VB_BIN:-./target/release/voxbridge}" read --engine gemini --output voxtest_read "$@" "$TEXT" 2>&1 |
    tee "$LOG"
END=$(date +%s.%N)
sleep 0.5
RESTE=0
# Sans tube : sous pipefail, pw-cli coupé par grep ferait passer le flux resté.
if grep -q voxbridge_speech < <(pw-cli ls Node 2>/dev/null); then
    echo "ERREUR : le flux voxbridge_speech est resté"
    RESTE=1
fi
kill -INT "$REC_PID"
wait "$REC_PID" 2>/dev/null || true
REC_PID=""
python3 -I - "$REC" "$START" "$END" <<'EOF'
import math, struct, sys, wave
path, start, end = sys.argv[1], float(sys.argv[2]), float(sys.argv[3])
w = wave.open(path)
n, sr = w.getnframes(), w.getframerate()
d = struct.unpack("<%dh" % n, w.readframes(n))
win = sr // 10
loud = [i for i in range(0, n - win, win) if math.sqrt(sum(x * x for x in d[i:i + win]) / win) > 300]
if not loud:
    sys.exit(f"ÉCHEC : aucun son dans {path}")
voice, first = len(loud) / 10, loud[0] / sr
print(f"enregistré {n / sr:.1f} s ; voix ≈ {voice:.1f} s ; premier son à {first:.2f} s de l'enregistrement ; "
      f"commande {end - start:.1f} s")
EOF
echo "enregistrement : $REC | journal : $LOG"
exit "$RESTE"
