#!/usr/bin/env bash
# Lance les essais ignorés par `mise run test` qui passent sur cet ordinateur :
# ils demandent un serveur PipeWire, un modèle téléchargé ou des réglages vides.
# PipeWire tourne à part, sans matériel, avec un faux micro et une fausse appli ;
# ni les réglages, ni le trousseau, ni le bureau de la session ne sont visibles.
#
# Seuls les essais nommés ici sont lancés : parmi les autres essais ignorés,
# certains téléchargent, suppriment un modèle ou appellent un service payant.
#
# Usage : mise run test-isole [partie du nom…]
# Un essai dont le modèle n'est pas téléchargé est sauté, et dit.
set -euo pipefail
cd "$(dirname "$0")/.."

# paquet essai
ESSAIS="
voxbridge-audio-pw thread::tests::second_virtual_mic_is_refused
voxbridge-audio-pw thread::tests::virtual_mic_stays_after_stop
voxbridge-audio-pw thread::tests::virtual_mic_nobody_waits_for_is_muted
voxbridge-audio-pw thread::tests::a_microphone_that_comes_and_goes_is_never_replaced
voxbridge-audio-pw thread::tests::an_app_moved_during_the_translation_stays_there
voxbridge-audio-pw thread::tests::an_app_finds_its_own_output_again_whenever_its_streams_come_and_go
voxbridge-audio-pw thread::tests::an_app_finds_its_own_output_again_next_to_another_translation
voxbridge-audio-pw thread::tests::an_app_is_followed_even_when_changes_are_not_announced
voxbridge-audio-pw thread::tests::an_app_opened_after_the_start_is_heard
voxbridge-audio-pw thread::tests::the_default_microphone_is_known_even_when_not_announced
voxbridge-audio-pw thread::tests::a_translation_outlives_wireplumber
voxbridge-audio-pw thread::tests::an_app_moved_during_the_translation_outlives_wireplumber
voxbridge-audio-pw thread::tests::a_frozen_wireplumber_does_not_hold_the_microphone
voxbridge-audio-pw thread::tests::an_app_opened_while_wireplumber_is_frozen_is_heard_after
voxbridge-audio-pw thread::tests::a_translation_restarted_at_once_gets_the_app_again
voxbridge-audio-pw thread::tests::every_stream_opens_and_closes_again_and_again
voxbridge-audio-pw thread::tests::a_frozen_server_does_not_hold_the_exit
voxbridge-app dictation::tests::a_crash_gives_the_microphone_back
voxbridge-app dictation::tests::a_sentence_ends_when_the_shortcut_says_so
voxbridge-app dictation::hands_free::tests::a_short_word_puts_the_stop_off
voxbridge-app flows::tests::a_crashed_flow_gives_the_sound_back
voxbridge-app subtitles::listening::tests::pages_that_hear_the_same_app_share_one_listening
voxbridge-app subtitles::listening::run::tests::a_failure_does_not_lose_the_voices
voxbridge-app gui::drawing::a_lost_sound_server_is_told_in_both_windows
voxbridge-app gui::drawing::every_screen_is_drawn_in_every_language
voxbridge-app llama::port::tests::a_confined_app_receives_nothing
voxbridge-app gui::chain::tests::a_removed_service_does_not_block_a_ready_relay
voxbridge-app gui::chain::tests::a_translator_with_nothing_to_do_is_not_asked_for
voxbridge-app gui::dictation::tests::the_trial_button_is_held_with_the_keyboard
voxbridge-app gui::record::tests::a_recording_armed_before_the_start_goes_on
voxbridge-app gui::translation::tests::a_setting_that_cannot_serve_yet_leaves_the_translation_running
voxbridge-app reader::tests::rate_change_reopens_the_stream
voxbridge-app reader::tests::stop_before_the_first_sound_opens_no_stream
voxbridge-sherpa asr::tests::listeners_share_one_nemotron
voxbridge-sherpa asr::tests::two_voices_share_one_cohere
voxbridge-sherpa piper::tests::speaks_sentence_by_sentence
voxbridge-sherpa stt::tests::local_subtitles_write_each_sentence_at_its_time
voxbridge-sherpa stt::tests::local_subtitles_are_cut_where_the_voice_changes
voxbridge-sherpa stt::tests::a_very_short_word_is_heard_every_time
voxbridge-sherpa stt::tests::a_word_said_alone_has_its_subtitle
voxbridge-sherpa stt::tests::nemotron_writes_a_word_said_alone
voxbridge-sherpa stt::tests::a_local_dictation_gives_its_whole_text
voxbridge-hibiki weights::tests::local_files_match_pinned_hashes
"

CHOISIS=()
while read -r paquet essai; do
    [[ -n $paquet ]] || continue
    garde=$([[ $# -eq 0 ]] && echo oui || true)
    for partie in "$@"; do [[ $essai == *"$partie"* ]] && garde=oui; done
    [[ -n $garde ]] && CHOISIS+=("$paquet $essai")
done <<<"$ESSAIS"
[[ ${#CHOISIS[@]} -gt 0 ]] || { echo "aucun essai de ce nom" >&2; exit 1; }

for outil in pipewire wireplumber pipewire-pulse pw-cli pw-link pw-play pactl python3 bwrap; do
    command -v "$outil" >/dev/null || { echo "$outil introuvable" >&2; exit 1; }
done

# Programme d'essai de chaque paquet, compilé avant d'isoler.
declare -A PROGRAMMES
for paquet in $(printf '%s\n' "${CHOISIS[@]}" | cut -d' ' -f1 | sort -u); do
    cible=--lib
    [[ $paquet == voxbridge-app ]] && cible=--bins
    PROGRAMMES[$paquet]=$(cargo test --no-run "$cible" -p "$paquet" --message-format=json | python3 -c '
import json, sys
for line in sys.stdin:
    m = json.loads(line)
    if m["reason"] == "compiler-artifact" and m["profile"]["test"] and m["executable"]:
        print(m["executable"])')
done

TRAVAIL=$(mktemp -d)
LANCES=()
EN_COURS=
menage() {
    for pid in $EN_COURS "${LANCES[@]}"; do
        kill -CONT "$pid" 2>/dev/null || true
        kill "$pid" 2>/dev/null || true
    done
    wait 2>/dev/null || true
    rm -rf "${TRAVAIL:?}"
}
trap menage EXIT
# Sans attendre la fin de l'essai en cours, ni accuser PipeWire, arrêté aussi.
trap 'echo interrompu >&2; exit 130' INT TERM HUP
mkdir -p "$TRAVAIL"/{run,config,etat,tmp,maison/.cache}
chmod 700 "$TRAVAIL/run"
# Les modèles, et rien d'autre du dossier personnel.
mkdir "$TRAVAIL/maison/.cache/voxbridge"
[[ -d $HOME/.cache/voxbridge/models ]] &&
    ln -s "$HOME/.cache/voxbridge/models" "$TRAVAIL/maison/.cache/voxbridge/models"
A_PART=(env -i PATH="$PATH" LANG=fr_FR.UTF-8 HOME="$TRAVAIL/maison" TMPDIR="$TRAVAIL/tmp"
    XDG_RUNTIME_DIR="$TRAVAIL/run" XDG_CONFIG_HOME="$TRAVAIL/config" XDG_STATE_HOME="$TRAVAIL/etat"
    DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent DBUS_SYSTEM_BUS_ADDRESS=unix:path=/nonexistent)

lance() { # journal commande…
    local journal=$TRAVAIL/$1.log
    shift
    "${A_PART[@]}" "$@" >"$journal" 2>&1 &
    LANCES+=($!)
}
attend() { # quoi commande…
    local quoi=$1
    shift
    for _ in $(seq 50); do
        "${A_PART[@]}" "$@" >/dev/null 2>&1 && return
        sleep 0.2
    done
    echo "$quoi ne répond pas" >&2
    tail -n 5 "$TRAVAIL"/*.log >&2
    exit 1
}
lance pipewire pipewire
SERVEUR=${LANCES[0]}
attend PipeWire pw-cli info 0
# « policy » : relie les flux, sans ouvrir aucune carte son. Relancé quand il
# s'arrête, comme par systemd : un essai le redémarre.
lance wireplumber bash -c '
    trap "kill -CONT \$fils; kill \$fils; wait \$fils; exit" TERM
    while :; do
        wireplumber -p policy & fils=$!
        echo $fils >"$1"
        wait $fils
        sleep 0.1
    done' - "$TRAVAIL/wireplumber.pid"
lance pulse pipewire-pulse
attend pipewire-pulse pactl info
noeuds=$("${A_PART[@]}" pw-cli ls Node)
if grep -qE 'alsa|bluez|v4l2' <<<"$noeuds"; then
    echo "du matériel est visible : arrêt" >&2
    exit 1
fi
noeud() { # nom classe positions
    "${A_PART[@]}" pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=$1
        media.class=$2 object.linger=true audio.position=[$3] priority.session=2000 }" >/dev/null
}
noeud faux_micro Audio/Source/Virtual MONO
noeud fausse_sortie Audio/Sink "FL FR"
python3 - "$TRAVAIL/silence.wav" <<'FIN'
import sys, wave
with wave.open(sys.argv[1], "wb") as w:
    w.setparams((1, 2, 8000, 0, "NONE", ""))
    w.writeframes(bytes(2 * 8000 * 1800))
FIN
lance appli pw-play -P '{ application.name=essai-appli node.name=flux-essai }' "$TRAVAIL/silence.wav"
flux() { grep -q flux-essai <<<"$("${A_PART[@]}" pw-cli ls Node)"; }
for _ in $(seq 50); do flux && break; sleep 0.2; done
flux || { echo "la fausse appli ne joue pas" >&2; exit 1; }

reussis=0 sautes=0 echecs=0
for choix in "${CHOISIS[@]}"; do
    read -r paquet essai <<<"$choix"
    sortie=$TRAVAIL/essai.txt
    # Des réglages vides à chaque fois : l'essai d'avant a pu écrire les siens.
    seul=$(mktemp -d "$TRAVAIL/essai.XXXXXX")
    "${A_PART[@]}" XDG_CONFIG_HOME="$seul/config" XDG_STATE_HOME="$seul/etat" \
        VOXBRIDGE_PW_PID="$SERVEUR" VOXBRIDGE_WP_PID_FILE="$TRAVAIL/wireplumber.pid" timeout 300 "${PROGRAMMES[$paquet]}" \
        --ignored --exact "$essai" >"$sortie" 2>&1 </dev/null &
    EN_COURS=$!
    wait "$EN_COURS" || true
    EN_COURS=
    # Figé par un essai, si cet essai a échoué ; mort, son verdict d'abord.
    mort=
    kill -CONT "$SERVEUR" 2>/dev/null || mort=oui
    # Un essai renommé ne lancerait rien, sans échouer : « 1 passed » exigé.
    if grep -q '^test result: ok. 1 passed' "$sortie"; then
        echo "réussi  $essai"
        reussis=$((reussis + 1))
    # Le message de panique seul : l'essai des écrans cite des textes d'interface.
    elif grep -qE '^(modèle absent|voix absente|poids absents)$' "$sortie"; then
        echo "sauté   $essai : modèle non téléchargé"
        sautes=$((sautes + 1))
    else
        echo "ÉCHEC   $essai"
        sed 's/^/        /' "$sortie"
        echecs=$((echecs + 1))
    fi
    if [[ -n $mort ]]; then
        echo "PipeWire s'est arrêté pendant $essai : les suivants ne sont pas lancés" >&2
        tail -n 20 "$TRAVAIL/pipewire.log" >&2
        exit 1
    fi
done
echo "$reussis réussis, $sautes sautés, $echecs échecs"
[[ $echecs -eq 0 ]]
