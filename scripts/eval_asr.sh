#!/usr/bin/env bash
# Transcrit (Gemini, transcription d'entrée) une sortie anglaise d'Hibiki.
# Usage : mise exec -- scripts/eval_asr.sh samples/eval/hib/<variante>/<extrait>_24k_hibiki_Cuda_cfg3.wav
set -u
cd "$(dirname "$0")/.."
wav=$1; base=${wav%.wav}
ffmpeg -nostdin -loglevel error -i "$wav" -ac 1 -ar 16000 -sample_fmt s16 -y "${base}_16k.wav"
timeout 150 ./target/release/examples/spike_gemini --input "${base}_16k.wav" --target fr --tail-silence 5 --out-dir "${base}_asr" > "${base}.asr.log" 2>&1
python3 -I - "${base}.asr.log" <<'PY'
import re, sys
words = []
for line in open(sys.argv[1], encoding='utf-8'):
    m = re.search(r'entendu \[[a-z]+\](.*)$', line.rstrip('\n'))
    if m:
        words.append(m.group(1))
open(sys.argv[1][:-8] + '.asr.txt', 'w').write(''.join(words).strip() + '\n')
PY
echo "fait : $wav"
