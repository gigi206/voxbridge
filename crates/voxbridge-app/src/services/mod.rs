//! Services en ligne déclarés par l'utilisateur : un seul client HTTP
//! ([`http`]) et la découverte de leurs modèles ([`discovery`]). Le tri de
//! l'assistant (`crate::assistant::triage`) passe par le même client.

pub mod discovery;
pub mod http;
