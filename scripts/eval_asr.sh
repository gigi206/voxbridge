#!/usr/bin/env bash
# Transcrit (Gemini, transcription d'entrée) une sortie anglaise d'Hibiki.
# Usage : mise exec -- scripts/eval_asr.sh samples/eval/hib/<variante>/<extrait>_24k_hibiki_Cuda_cfg3.wav
# Clé : GEMINI_API_KEY, sinon celle du trousseau de voxbridge (jamais affichée).
set -euo pipefail
cd "$(dirname "$0")/.." || exit 1
wav=$1; base=${wav%.wav}
if [[ -z ${GEMINI_API_KEY:-} ]]; then
    GEMINI_API_KEY=$(secret-tool lookup service voxbridge username gemini-api-key) || GEMINI_API_KEY=""
fi
[[ -n $GEMINI_API_KEY ]] || { echo "pas de clé Gemini : GEMINI_API_KEY ou trousseau" >&2; exit 1; }
export GEMINI_API_KEY
ffmpeg -nostdin -loglevel error -i "$wav" -ac 1 -ar 16000 -sample_fmt s16 -y "${base}_16k.wav"
timeout 150 ./target/release/examples/spike_gemini --input "${base}_16k.wav" --target fr --tail-silence 5 --out-dir "${base}_asr" > "${base}.asr.log" 2>&1 ||
    { echo "échec : $wav (voir ${base}.asr.log)" >&2; exit 1; }
python3 -I - "${base}.asr.log" <<'PY'
import re, sys
words = []
for line in open(sys.argv[1], encoding='utf-8'):
    m = re.search(r'entendu \[[a-z]+\](.*)$', line.rstrip('\n'))
    if m:
        words.append(m.group(1))
text = ''.join(words).strip()
if not text:
    sys.exit('rien transcrit : ' + sys.argv[1])
open(sys.argv[1][:-8] + '.asr.txt', 'w').write(text + '\n')
PY
echo "fait : $wav"
