#!/usr/bin/env bash
# Construit dist/voxbridge-x86_64.AppImage : deux binaires (avec et sans CUDA),
# les bibliothèques d'exécution CUDA (redistribuables d'après la licence
# NVIDIA, « Attachment A ») et le lanceur packaging/AppRun, qui choisit.
# Restent à la charge de la machine : pilote NVIDIA (libcuda), PipeWire,
# OpenGL/Wayland, glibc au moins aussi récente que celle de la compilation,
# et une police chinoise (Noto Sans CJK) pour l'interface en chinois.
#
# La bibliothèque statique de sherpa-onnx doit déjà se trouver dans
# $SHERPA_ONNX_ARCHIVE_DIR (mise.toml), avec l'empreinte attendue ; elle n'est
# téléchargée que si VOXBRIDGE_APPIMAGE_FETCH est défini.
#
# Usage : mise run appimage
# CARGO_TARGET_DIR (chemin absolu) : compiler ailleurs que dans target/ ;
# VOXBRIDGE_APPIMAGE_OUT : nom de l'AppImage produite ;
# VOXBRIDGE_VERSION : version affichée, sinon celle de Cargo.toml et le commit.
# Un tag « v<version> » poussé sur GitHub la construit et la publie
# (.github/workflows/appimage.yml).
set -euo pipefail
cd "$(dirname "$0")/.."

# type2-runtime (github.com/AppImage/type2-runtime), publication « continuous »
# du 2026-09-28 (commit 8f39b89), gardé dans le dépôt : cette étiquette change de
# contenu, et la dernière version datée (20251108) extrait dans des dossiers
# lisibles par tous. En changer : revoir sa section dans
# packaging/LICENCES-TIERS.txt.
RUNTIME=packaging/runtime-x86_64
TARGET=${CARGO_TARGET_DIR:-target}
WORK=$TARGET/appimage
APPDIR=$WORK/AppDir
OUT=${VOXBRIDGE_APPIMAGE_OUT:-dist/voxbridge-x86_64.AppImage}

version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml)
export VOXBRIDGE_VERSION=${VOXBRIDGE_VERSION:-"$version ($(git describe --always --dirty --exclude '*'))"}
echo "version : $VOXBRIDGE_VERSION"

# Sans elle, la compilation de sherpa-onnx-sys la téléchargerait sur GitHub.
SHERPA_ARCHIVE=${SHERPA_ONNX_ARCHIVE_DIR:?à lancer par mise run appimage}/sherpa-onnx-v1.13.8-linux-x64-static-lib.tar.bz2
SHERPA_URL=https://github.com/k2-fsa/sherpa-onnx/releases/download/v1.13.8/sherpa-onnx-v1.13.8-linux-x64-static-lib.tar.bz2
SHERPA_SHA256=e1fdc5b67530e15741ef897fa5ffff297056f3bf0c6d829a27af9225a4c4b5a6
if [[ ! -s $SHERPA_ARCHIVE && -n ${VOXBRIDGE_APPIMAGE_FETCH:-} ]]; then
    curl -fsSL --retry 3 --create-dirs -o "$SHERPA_ARCHIVE" "$SHERPA_URL"
fi
if [[ ! -s $SHERPA_ARCHIVE ]]; then
    echo "bibliothèque sherpa-onnx absente : $SHERPA_ARCHIVE" >&2
    echo "la télécharger : curl -fL --create-dirs -o '$SHERPA_ARCHIVE' $SHERPA_URL" >&2
    exit 1
fi
echo "$SHERPA_SHA256  $SHERPA_ARCHIVE" | sha256sum --check --quiet - ||
    { echo "empreinte de sherpa-onnx inattendue : $SHERPA_ARCHIVE" >&2; exit 1; }

rm -rf "$APPDIR"
mkdir -p "$APPDIR/usr/bin" "$APPDIR/usr/lib" "$APPDIR/usr/share/doc/voxbridge"

# 1. Sans CUDA : tout sauf Hibiki, refusé au démarrage.
cargo build --release -p voxbridge-app
cp "$TARGET/release/voxbridge" "$APPDIR/usr/bin/voxbridge-sans-cuda"
# grep -q lit une copie entière (< <(…)) : dans un tube, il pourrait couper
# readelf, et pipefail rendrait le contrôle faux.
if grep -q 'NEEDED.*\[libcu' < <(readelf -d "$APPDIR/usr/bin/voxbridge-sans-cuda"); then
    echo "la version sans CUDA dépend de CUDA" >&2
    exit 1
fi
shown=$("$APPDIR/usr/bin/voxbridge-sans-cuda" --version)
[[ $shown == "voxbridge $VOXBRIDGE_VERSION" ]] ||
    { echo "version affichée inattendue : $shown" >&2; exit 1; }

# 2. Avec CUDA, en dernier : $TARGET/release/voxbridge reste la version CUDA.
# RUNPATH $ORIGIN/../lib : les bibliothèques CUDA de l'AppImage pour ce seul
# binaire (un LD_LIBRARY_PATH serait hérité par pw-cli, ss…).
# shellcheck disable=SC2016 # $ORIGIN : littéral, interprété par le chargeur.
cargo rustc --release -p voxbridge-app --features cuda --bin voxbridge -- \
    -C 'link-arg=-Wl,-rpath,$ORIGIN/../lib'
cp "$TARGET/release/voxbridge" "$APPDIR/usr/bin/voxbridge"
# shellcheck disable=SC2016
grep -q 'RUNPATH.*\[\$ORIGIN/\.\./lib\]' < <(readelf -d "$APPDIR/usr/bin/voxbridge") ||
    { echo "RUNPATH absent du binaire CUDA" >&2; exit 1; }
# L'appli refuse une carte plus ancienne que CUDA_COMPUTE_CAP (local_server.rs) :
# tout le code pour la carte (Hibiki, ggml) doit viser cette génération-là.
cap=sm_${CUDA_COMPUTE_CAP:?à lancer par mise run appimage}
archs=$({
    grep -ao '\.target sm_[0-9a-z]*' "$APPDIR/usr/bin/voxbridge"
    cuobjdump -lptx -lelf "$APPDIR/usr/bin/voxbridge"
} | grep -o 'sm_[0-9a-z]*' | sort -u || true)
[[ $archs == "$cap" ]] ||
    { echo "code pour la carte visant ${archs:-rien de lisible}, au lieu de $cap" >&2; exit 1; }

# ggml (transcribe.cpp) réglé sur cette machine planterait sur un autre
# processeur : voir .cargo/config.toml.
ggml=$(find "$TARGET/release" -path '*transcribe-cpp-sys*' -name CMakeCache.txt)
[[ -n $ggml ]] || { echo "réglages de ggml introuvables" >&2; exit 1; }
if xargs -d '\n' grep -l '^GGML_NATIVE:BOOL=ON' <<<"$ggml"; then
    echo "ggml compilé pour ce seul processeur" >&2
    exit 1
fi

# 3. Bibliothèques CUDA d'exécution, d'après ldd (dépendances indirectes
# comprises) ; libcuda.so.1 appartient au pilote de la machine.
ldd "$APPDIR/usr/bin/voxbridge" |
    awk '$1 ~ /^libcu/ && $1 != "libcuda.so.1" { print $1, $3 }' >"$WORK/cuda-libs.txt"
while read -r name path; do
    [[ -f $path ]] || { echo "bibliothèque introuvable : $name" >&2; exit 1; }
    cp -L "$path" "$APPDIR/usr/lib/$name"
done <"$WORK/cuda-libs.txt"
echo "bibliothèques CUDA embarquées : $(cut -d' ' -f1 "$WORK/cuda-libs.txt" | tr '\n' ' ')"

# 4. Lanceur, raccourci, icônes, licences (NVIDIA, composants de sherpa-onnx).
install -m 755 packaging/AppRun "$APPDIR/AppRun"
cp packaging/voxbridge.desktop packaging/voxbridge.svg "$APPDIR/"
cp packaging/icones/voxbridge-256.png "$APPDIR/.DirIcon"
DOC=$APPDIR/usr/share/doc/voxbridge
cp /usr/share/doc/nvidia-cuda-toolkit/copyright "$DOC/LICENCE-CUDA.txt"
cp packaging/LICENCES-TIERS.txt packaging/licences/*.txt "$DOC/"
# Bibliothèques Rust : les textes que leurs paquets fournissent, pour les
# fonctions du programme CUDA (celui sans CUDA en lie une partie). La
# bibliothèque standard fournit son avis.
cargo metadata --format-version 1 --locked --filter-platform x86_64-unknown-linux-gnu \
    --features voxbridge-app/cuda >"$WORK/metadata.json"
python3 -I scripts/licences_tierces.py "$WORK/metadata.json" packaging/licences \
    "$DOC/LICENCES-RUST.txt"
cp "$(rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html" "$DOC/COPYRIGHT-RUST.html"

# 5. Image squashfs (zstd) accolée au runtime.
# Blocs de 512 Ko : image plus petite d'un dixième qu'avec les 128 Ko par
# défaut, pour un démarrage à peine plus lent. 1 Mo la réduit encore un peu,
# mais retarde davantage l'ouverture de la fenêtre.
mksquashfs "$APPDIR" "$WORK/voxbridge.squashfs" -noappend -all-root \
    -comp zstd -Xcompression-level 19 -b 512K -quiet
mkdir -p "$(dirname "$OUT")"
cat "$RUNTIME" "$WORK/voxbridge.squashfs" >"$OUT.tmp"
chmod 755 "$OUT.tmp"
mv -f "$OUT.tmp" "$OUT"
rm -f "$WORK/voxbridge.squashfs"
echo "AppImage : $OUT ($(du -h "$OUT" | cut -f1))"
