# shellcheck shell=bash
# Ce que partagent les essais de bout en bout (à lire avec « source »).

# Sortie et entrée audio par défaut : un essai ne les change jamais.
defaults() { echo "$(pactl get-default-sink) | $(pactl get-default-source)"; }

# app_sink [appli] : sortie où joue l'appli d'essai (son application.name,
# « voxtest-en » par défaut).
app_sink() {
    pactl -f json list sink-inputs 2>/dev/null | python3 -I -c '
import json, subprocess, sys
sinks = {s["index"]: s["name"] for s in json.loads(subprocess.check_output(["pactl", "-f", "json", "list", "sinks"], stderr=subprocess.DEVNULL))}
for i in json.load(sys.stdin):
    if i["properties"].get("application.name") == sys.argv[1]:
        print(sinks.get(i["sink"], i["sink"]))' "${1:-voxtest-en}"
}

# Nombre de redirections en place (métadonnées target.*), toutes applis
# comprises : à comparer à celui du départ.
targets() { pw-metadata -n default 2>/dev/null | grep -cE "target\.(object|node)" || true; }

# stop_voxbridge <journal> : demande à voxbridge (VB_PID) de finir, et l'attend.
stop_voxbridge() {
    kill -INT "$VB_PID" 2>/dev/null || true
    wait_voxbridge "$1"
}

# wait_voxbridge <journal> : attend la fin de voxbridge (VB_PID). Un échec à
# l'arrêt (fichier pas écrit, plantage) est celui de l'essai : rend 1.
wait_voxbridge() {
    local code=0
    wait "$VB_PID" || code=$?
    VB_PID=""
    ((code)) || return 0
    echo "ÉCHEC : voxbridge a fini en erreur ($code)"
    tail -n 20 "$1"
    return 1
}

# check_spoken <journal> : ce que voxbridge mesure, et qu'une traduction est
# sortie (Hibiki n'en écrit pas le texte).
check_spoken() {
    grep "latence de fin de phrase" "$1" && return
    echo "ÉCHEC : rien n'a été traduit"
    return 1
}

# finish <code> <défauts du départ> : fin du ménage. Des défauts modifiés font
# échouer un essai qui avait réussi.
finish() {
    local code=$1 before=$2 after
    after=$(defaults)
    if [[ $after == "$before" ]]; then
        echo "défauts inchangés : $after"
    else
        echo "ÉCHEC : défauts modifiés : avant [$before] après [$after]"
        ((code)) || code=1
    fi
    exit "$code"
}
