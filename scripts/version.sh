#!/usr/bin/env bash
# Écrit la version à afficher : celle de Cargo.toml, suivie du commit.
# Avec un tag (version.sh v1.2.3) : la version seule, ou un échec si le tag
# n'est pas « v<version> ».
set -euo pipefail
cd "$(dirname "$0")/.."

version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml)
if [[ -n ${1:-} ]]; then
    [[ $1 == "v$version" ]] ||
        { echo "le tag $1 ne correspond pas à la version $version de Cargo.toml" >&2; exit 1; }
elif commit=$(git describe --always --dirty --exclude '*' 2>/dev/null); then
    version+=" ($commit)"
fi
echo "$version"
