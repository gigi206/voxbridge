#!/usr/bin/env bash
# Extraits d'évaluation d'Hibiki (spike S-d) : 8 × ~20 s de français, coupés sur
# des pauses dans deux chapitres LibriVox du domaine public lus par deux voix
# différentes. Écrit samples/eval/<extrait>_16k.wav (références Gemini) et
# _24k.wav (entrée d'Hibiki).
#
# Usage : scripts/eval_clips.sh
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p samples/eval/src
cd samples/eval

download() {
    # Sous un nom provisoire : une page d'erreur ou un fichier coupé ne passe
    # pas pour l'extrait.
    [[ -s src/$1.mp3 ]] && return
    curl -fsSL --max-time 300 -o "src/$1.mp3.part" "$2"
    mv "src/$1.mp3.part" "src/$1.mp3"
}
download belle_01 https://archive.org/download/labelleetlabete_ezwa_1004_librivox/labelleetlabete_01_villeneuve_64kb.mp3
download canadiens_01 https://archive.org/download/les_anciens_canadiens_2203_librivox/ancienscanadiens_01_gaspe_64kb.mp3

# Pauses : sous −35 dB pendant au moins 0,35 s.
for f in belle_01 canadiens_01; do
    ffmpeg -nostdin -hide_banner -i "src/$f.mp3" -af silencedetect=noise=-35dB:d=0.35 -f null - 2>&1 |
        grep -E "silence_(start|end)" | awk '{print $4, $5}' >"src/$f.silences"
done

# Chaque extrait commence à la fin de la première pause après la position
# visée et s'arrête au début de la première pause après 18 s (24 s au plus).
python3 -I - <<'EOF'
import subprocess
plan = {'belle_01': [75, 260, 480, 720], 'canadiens_01': [100, 340, 600, 900]}
for name, offsets in plan.items():
    ends, starts = [], []
    for line in open(f'src/{name}.silences'):
        k, v = line.split()
        (ends if k.startswith('silence_end') else starts).append(float(v))
    for i, off in enumerate(offsets, 1):
        a = min((e for e in ends if e >= off), default=off)
        b = min((s for s in starts if s >= a + 18), default=a + 20)
        b = min(b, a + 24)
        tag = f'{name.split("_")[0]}{i}'
        for rate in (16000, 24000):
            subprocess.run(['ffmpeg', '-nostdin', '-loglevel', 'error', '-ss', f'{a:.2f}', '-to', f'{b:.2f}',
                            '-i', f'src/{name}.mp3', '-ac', '1', '-ar', str(rate), '-sample_fmt', 's16', '-y',
                            f'{tag}_{rate // 1000}k.wav'], check=True)
        print(f'{tag}: {a:.1f} → {b:.1f} s ({b - a:.1f} s)')
EOF
