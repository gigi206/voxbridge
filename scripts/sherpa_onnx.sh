#!/usr/bin/env bash
# Les bibliothèques statiques de sherpa-onnx sont-elles dans
# $SHERPA_ONNX_ARCHIVE_DIR (mise.toml), avec l'empreinte attendue ? Sans elles,
# rien ne se compile. Absentes, elles ne sont téléchargées qu'avec
# « --telecharger ». La 1.13.8 ne donne qu'espeak-ng, retiré de la 2.0, à la voix
# siwis.
#
# Usage : mise exec -- scripts/sherpa_onnx.sh [--telecharger]
set -euo pipefail

DIR=${SHERPA_ONNX_ARCHIVE_DIR:?à lancer par mise}

while read -r VERSION SHA256; do
    NAME=sherpa-onnx-$VERSION-linux-x64-static-lib.tar.bz2
    ARCHIVE=$DIR/$NAME
    URL=https://github.com/k2-fsa/sherpa-onnx/releases/download/$VERSION/$NAME

    if [[ ! -s $ARCHIVE && ${1:-} == --telecharger ]]; then
        # Sous un nom provisoire : coupé, il ne passe pas pour l'archive.
        curl -fsSL --retry 3 --create-dirs -o "$ARCHIVE.part" "$URL" </dev/null
        mv "$ARCHIVE.part" "$ARCHIVE"
    fi
    if [[ ! -s $ARCHIVE ]]; then
        echo "bibliothèque sherpa-onnx absente : $ARCHIVE" >&2
        echo "la télécharger : mise exec -- scripts/sherpa_onnx.sh --telecharger" >&2
        exit 1
    fi
    echo "$SHA256  $ARCHIVE" | sha256sum --check --quiet - ||
        {
            echo "empreinte de sherpa-onnx inattendue : $ARCHIVE" >&2
            echo "le supprimer, puis : mise exec -- scripts/sherpa_onnx.sh --telecharger" >&2
            exit 1
        }
done <<'ARCHIVES'
v2.0.4 26b2dcc7d07885bf3d0662c656bd6f8bdd24f83dad024fead68b1571aba052ed
v1.13.8 e1fdc5b67530e15741ef897fa5ffff297056f3bf0c6d829a27af9225a4c4b5a6
ARCHIVES
