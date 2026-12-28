#!/usr/bin/env bash
# La bibliothèque statique de sherpa-onnx est-elle dans $SHERPA_ONNX_ARCHIVE_DIR
# (mise.toml), avec l'empreinte attendue ? Sans elle, rien ne se compile. Absente,
# elle n'est téléchargée qu'avec « --telecharger ».
#
# Usage : mise exec -- scripts/sherpa_onnx.sh [--telecharger]
set -euo pipefail

VERSION=v1.13.8
SHA256=e1fdc5b67530e15741ef897fa5ffff297056f3bf0c6d829a27af9225a4c4b5a6
NAME=sherpa-onnx-$VERSION-linux-x64-static-lib.tar.bz2
ARCHIVE=${SHERPA_ONNX_ARCHIVE_DIR:?à lancer par mise}/$NAME
URL=https://github.com/k2-fsa/sherpa-onnx/releases/download/$VERSION/$NAME

if [[ ! -s $ARCHIVE && ${1:-} == --telecharger ]]; then
    curl -fsSL --retry 3 --create-dirs -o "$ARCHIVE" "$URL"
fi
if [[ ! -s $ARCHIVE ]]; then
    echo "bibliothèque sherpa-onnx absente : $ARCHIVE" >&2
    echo "la télécharger : curl -fL --create-dirs -o '$ARCHIVE' $URL" >&2
    exit 1
fi
echo "$SHA256  $ARCHIVE" | sha256sum --check --quiet - ||
    { echo "empreinte de sherpa-onnx inattendue : $ARCHIVE" >&2; exit 1; }
