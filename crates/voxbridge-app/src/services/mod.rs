//! Services en ligne déclarés par l'utilisateur : un seul client HTTP
//! ([`http`]), la découverte de leurs modèles ([`discovery`]), et l'écoute et
//! la voix au format OpenAI ([`audio`]). Le tri de l'assistant
//! (`crate::assistant::triage`) passe par le même client.

pub mod audio;
pub mod discovery;
pub mod http;
