//! Textes communs des erreurs et des avis de Gemini, dans la langue de
//! l'interface (le français pour la ligne de commande et les essais).

use std::fmt::Display;
use std::time::Duration;

use voxbridge_core::i18n::{colon, number, seconds, tr};

/// « refus HTTP 403 : … ».
pub(crate) fn http_refusal(status: u16, message: &str) -> String {
    tr!(
        format!("refus HTTP {status} : {message}"),
        format!("HTTP refusal {status}: {message}"),
        format!("HTTP 拒绝 {status}：{message}"),
    )
}

pub(crate) fn network(e: &dyn Display) -> String {
    tr!(
        format!("réseau : {e}"),
        format!("network: {e}"),
        format!("网络：{e}"),
    )
}

pub(crate) fn unexpected(e: &dyn Display) -> String {
    tr!(
        format!("réponse inattendue : {e}"),
        format!("unexpected answer: {e}"),
        format!("意外的响应：{e}"),
    )
}

/// Événement du flux illisible.
pub(crate) fn event(e: &dyn Display) -> String {
    tr!(
        format!("événement : {e}"),
        format!("event: {e}"),
        format!("事件：{e}"),
    )
}

/// « pas de réponse en 2 s » (décimales seulement si la durée en a).
pub(crate) fn no_answer_in(limit: Duration) -> String {
    let after = after(limit);
    tr!(
        format!("pas de réponse en {after}"),
        format!("no answer within {after}"),
        format!("{after}内没有响应"),
    )
}

/// Pas de réponse à une étape de l'ouverture (connexion, setup).
pub(crate) fn no_answer_when(connecting: bool, limit: Duration) -> String {
    let after = after(limit);
    match connecting {
        true => tr!(
            format!("pas de réponse à la connexion en {after}"),
            format!("no answer when connecting within {after}"),
            format!("连接时 {after}内没有响应"),
        ),
        false => tr!(
            format!("pas de réponse au setup en {after}"),
            format!("no answer to the setup within {after}"),
            format!("设置时 {after}内没有响应"),
        ),
    }
}

fn after(limit: Duration) -> String {
    let secs = limit.as_secs_f64();
    seconds(secs, usize::from(secs.fract() != 0.0))
}

pub(crate) fn sending_setup(e: &dyn Display) -> String {
    tr!(
        format!("envoi du setup : {e}"),
        format!("sending the setup: {e}"),
        format!("发送设置：{e}"),
    )
}

/// « connexion fermée » (phrase entière).
pub(crate) fn connection_closed() -> String {
    tr!("connexion fermée", "connection closed", "连接已关闭").to_owned()
}

/// Ce qui est arrivé à la connexion, à mettre après « connexion » (voir
/// [`connection_lost`]) : « fermée ».
pub(crate) fn closed() -> String {
    tr!("fermée", "closed", "已关闭").to_owned()
}

/// « fermée par Google (1008 …) ».
pub(crate) fn closed_by_google(detail: Option<String>) -> String {
    match detail {
        None => tr!("fermée par Google", "closed by Google", "被 Google 关闭").to_owned(),
        Some(d) => tr!(
            format!("fermée par Google ({d})"),
            format!("closed by Google ({d})"),
            format!("被 Google 关闭（{d}）"),
        ),
    }
}

/// « perdue pendant l'envoi ».
pub(crate) fn lost_while_sending() -> String {
    tr!(
        "perdue pendant l'envoi",
        "lost while sending",
        "在发送时断开",
    )
    .to_owned()
}

/// « Gemini : … ».
pub(crate) fn gemini(e: &dyn Display) -> String {
    format!("Gemini{}{e}", colon())
}

/// « Gemini : connexion fermée par Google ».
pub(crate) fn connection_lost(reason: &str) -> String {
    tr!(
        format!("Gemini : connexion {reason}"),
        format!("Gemini: connection {reason}"),
        format!("Gemini：连接{reason}"),
    )
}

/// « Gemini : connexion fermée par Google ; reconnexion ».
pub(crate) fn connection_lost_reconnecting(reason: &str) -> String {
    tr!(
        format!("Gemini : connexion {reason} ; reconnexion"),
        format!("Gemini: connection {reason}; reconnecting"),
        format!("Gemini：连接{reason}；正在重新连接"),
    )
}

/// « Gemini : … ; nouvel essai dans 4 s ».
pub(crate) fn retry_in(e: &dyn Display, wait: Duration) -> String {
    let after = after(wait);
    tr!(
        format!("Gemini : {e} ; nouvel essai dans {after}"),
        format!("Gemini: {e}; retrying in {after}"),
        format!("Gemini：{e}；{after}后重试"),
    )
}

/// Secondes de parole perdues, arrondies (« 5 s »).
pub(crate) fn speech_lost(secs: f64) -> String {
    let n = number(secs, 0);
    tr!(
        format!("Gemini : {n} s de parole perdus (coupure trop longue)"),
        format!("Gemini: {n} s of speech lost (outage too long)"),
        format!("Gemini：丢失 {n} 秒语音（中断过久）"),
    )
}

/// Aucune réponse depuis le début du tour ; puis reconnexion (`wait` : `None`)
/// ou nouvel essai plus tard.
pub(crate) fn stalled_turn(stall: Duration, wait: Option<Duration>) -> String {
    let stall = after(stall);
    match wait.map(after) {
        None => tr!(
            format!("Gemini : aucune réponse {stall} après le début du tour ; reconnexion"),
            format!("Gemini: no answer {stall} after the turn began; reconnecting"),
            format!("Gemini：本轮开始 {stall}后仍无响应；正在重新连接"),
        ),
        Some(w) => tr!(
            format!(
                "Gemini : aucune réponse {stall} après le début du tour ; nouvel essai dans {w}"
            ),
            format!("Gemini: no answer {stall} after the turn began; retrying in {w}"),
            format!("Gemini：本轮开始 {stall}后仍无响应；{w}后重试"),
        ),
    }
}

/// L'entrée revient après un silence comblé.
pub(crate) fn input_back() -> String {
    tr!("entrée rétablie", "input back", "输入已恢复").to_owned()
}
