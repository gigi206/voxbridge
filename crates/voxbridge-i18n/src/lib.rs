//! Langue des messages. L'appli la met en service
//! (`voxbridge_app::i18n::apply`) ; le français tant qu'elle ne l'a pas fait
//! (essais, ligne de commande). Crate à part, sans dépendance à l'exécution :
//! le cœur la ré-exporte (`voxbridge_core::i18n`), le téléchargement et les
//! moteurs s'en servent directement.
//!
//! Aucun texte n'est dans le code : `tr!("page.nom")` désigne un texte des
//! catalogues de `lang/`, un par langue. Les langues proposées sont ces
//! fichiers : en ajouter une, c'est ajouter `<code>.toml` et
//! `<code>.langues.toml`. Un texte absent d'une langue ne compile pas.

use std::sync::atomic::{AtomicU8, Ordering};

#[doc(hidden)]
pub use voxbridge_i18n_macros::{tr_all_in, tr_in};

voxbridge_i18n_macros::define_ui!();

/// Le texte de la langue en service : `tr!("common.close")`. S'il porte des
/// variables, elles se donnent comme à `format!`.
#[macro_export]
macro_rules! tr {
    ($($call:tt)*) => {
        $crate::tr_in!($crate, $($call)*)
    };
}

/// Un texte sans variable dans toutes les langues, dans l'ordre de `Ui::ALL` :
/// pour reconnaître un mot écrit dans une autre langue.
#[macro_export]
macro_rules! tr_all {
    ($key:literal) => {
        $crate::tr_all_in!($crate, $key)
    };
}

impl Ui {
    pub fn from_tag(tag: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|lang| lang.tag() == tag)
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(Ui::Fr as u8);

/// Langue en service.
pub fn ui() -> Ui {
    let code = usize::from(CURRENT.load(Ordering::Relaxed));
    Ui::ALL.get(code).copied().unwrap_or(Ui::Fr)
}

/// Met `lang` en service.
pub fn set(lang: Ui) {
    CURRENT.store(lang as u8, Ordering::Relaxed);
}

/// Nom, en français, de la langue dans laquelle les modèles doivent répondre
/// à une interface en `lang` (leurs consignes sont écrites en français).
pub fn answer_language(lang: Ui) -> &'static str {
    let code = match lang.tag() {
        "pt" => "pt-BR",
        "zh" => "zh-Hans",
        tag => tag,
    };
    translated_name(Ui::Fr, code)
        .or_else(|| spoken_name(Ui::Fr, code))
        .unwrap_or_else(|| lang.native_name())
}

/// `prompt`, qui demande une réponse « en français », dans la langue en
/// service ; en français, il part au caractère près.
pub fn in_answer_language(prompt: &str) -> String {
    prompt.replace("en français", &format!("en {}", answer_language(ui())))
}

/// Variable d'environnement qui donne la langue aux processus enfants.
pub const CHILD_ENV: &str = "VOXBRIDGE_UI_LANG";

/// Deux-points entre un libellé et son détail : « a : b » en français,
/// « a: b » en anglais, « a：b » en chinois.
pub fn colon() -> &'static str {
    tr!("i18n.colon")
}

/// Pourquoi un fichier ne s'écrit ou ne se lit pas, dans la langue en
/// service ; les causes rares gardent le texte du système.
pub fn io_reason(e: &std::io::Error) -> String {
    use std::io::ErrorKind as Kind;
    let known = match e.kind() {
        Kind::PermissionDenied => tr!("i18n.permission_denied"),
        Kind::NotFound => tr!("i18n.file_or_folder_not_found"),
        Kind::StorageFull => tr!("i18n.disk_full"),
        Kind::QuotaExceeded => tr!("i18n.disk_quota_exceeded"),
        Kind::ReadOnlyFilesystem => tr!("i18n.read_only_disk"),
        _ => return e.to_string(),
    };
    known.to_owned()
}

/// Pourquoi une connexion échoue, dans la langue en service ; les causes
/// rares gardent le texte du système.
pub fn net_reason(e: &std::io::Error) -> String {
    use std::io::ErrorKind as Kind;
    let known = match e.kind() {
        Kind::ConnectionRefused => tr!("i18n.connection_refused"),
        Kind::ConnectionReset
        | Kind::ConnectionAborted
        | Kind::BrokenPipe
        | Kind::UnexpectedEof => tr!("i18n.connection_lost"),
        Kind::NetworkUnreachable | Kind::NetworkDown | Kind::HostUnreachable => {
            tr!("i18n.network_unreachable")
        }
        Kind::TimedOut => tr!("i18n.no_answer"),
        // Un nom que le système ne résout pas n'a pas de sorte à lui : son
        // message, fixe dans la bibliothèque standard, le dit.
        _ if e.to_string().starts_with("failed to lookup address") => {
            tr!("i18n.host_not_found")
        }
        _ => return tr!("i18n.network_error"),
    };
    known.to_owned()
}

/// Nombre écrit avec le séparateur décimal de la langue en service.
pub fn number(value: f64, decimals: usize) -> String {
    number_in(ui(), value, decimals)
}

pub fn number_in(lang: Ui, value: f64, decimals: usize) -> String {
    format!("{value:.decimals$}").replace('.', lang.decimal())
}

/// Durée en secondes (« 2,5 s », « 2.5 s », « 2.5 秒 »).
pub fn seconds(value: f64, decimals: usize) -> String {
    let n = number(value, decimals);
    tr!("i18n.seconds")
}

#[cfg(test)]
mod tests {
    #[test]
    fn each_language_is_named_in_french_for_the_models() {
        assert_eq!(
            super::Ui::ALL.map(super::answer_language),
            [
                "français",
                "anglais",
                "espagnol",
                "allemand",
                "italien",
                "portugais du Brésil",
                "chinois simplifié",
                "japonais",
            ]
        );
    }

    use super::*;

    /// Les vraies erreurs du système, pas des erreurs fabriquées : le nom
    /// en `.invalid` n'existe jamais (RFC 2606), et le port d'un écouteur
    /// refermé n'est plus servi.
    #[test]
    fn a_failed_connection_is_told_in_plain_words() {
        use std::net::{TcpListener, TcpStream, ToSocketAddrs};
        let unknown = "voxbridge.invalid:80"
            .to_socket_addrs()
            .map(|_| ())
            .unwrap_err();
        assert_eq!(net_reason(&unknown), tr!("i18n.host_not_found"));
        let closed = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let refused = TcpStream::connect(closed).unwrap_err();
        assert_eq!(net_reason(&refused), tr!("i18n.connection_refused"));
        let other = std::io::Error::other("panne rare");
        assert!(net_reason(&other).contains("panne rare"));
    }

    #[test]
    fn numbers_follow_the_language() {
        assert_eq!(number_in(Ui::Fr, 2.5, 1), "2,5");
        assert_eq!(number_in(Ui::En, 2.5, 1), "2.5");
        assert_eq!(number_in(Ui::Zh, 0.125, 2), "0.12");
    }

    #[test]
    fn tags_go_both_ways() {
        for (at, lang) in Ui::ALL.into_iter().enumerate() {
            assert_eq!(Ui::from_tag(lang.tag()), Some(lang));
            // Le rang sert à retrouver la langue en service.
            assert_eq!(lang as usize, at);
        }
        assert_eq!(Ui::from_tag("ko"), None);
        assert_eq!(ui(), Ui::Fr);
    }

    #[test]
    fn common_write_errors_are_said_in_the_interface_language() {
        use std::io::{Error, ErrorKind};
        // Le français, langue de départ : aucun essai de ce paquet ne la change.
        for (kind, said) in [
            (ErrorKind::PermissionDenied, "accès refusé"),
            (ErrorKind::StorageFull, "disque plein"),
            (ErrorKind::ReadOnlyFilesystem, "disque en lecture seule"),
        ] {
            assert_eq!(io_reason(&Error::from(kind)), said);
        }
        // Cause rare : celle du système, telle quelle.
        let other = Error::other("panne");
        assert_eq!(io_reason(&other), "panne");
    }
}
