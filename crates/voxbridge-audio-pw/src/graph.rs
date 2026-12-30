//! Le graphe audio tel que le registre et les métadonnées de PipeWire
//! l'annoncent.

use std::collections::BTreeMap;

use voxbridge_core::config::{OWN_APP_NAME, VIRTUAL_MIC_NODE_NAME};
use voxbridge_core::i18n::tr;

use crate::incoming::{REDIRECT_SINK, Target};
use crate::thread::AudioError;

/// Nœud du graphe tel que vu dans le registre (sous-ensemble des propriétés).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NodeInfo {
    pub id: u32,
    pub class: String,
    pub name: String,
    pub description: String,
    pub app: String,
    pub serial: String,
}

impl NodeInfo {
    /// Flux audio d'une application tierce (voxbridge exclu).
    pub fn is_foreign_app_stream(&self) -> bool {
        self.class == "Stream/Output/Audio" && self.app != OWN_APP_NAME
    }

    /// Micro que l'on peut écouter (le micro virtuel de voxbridge exclu).
    pub fn is_real_mic(&self) -> bool {
        self.class.starts_with("Audio/Source")
            && self.name != VIRTUAL_MIC_NODE_NAME
            && self.app != OWN_APP_NAME
    }
}

#[derive(Debug, Clone)]
pub(crate) struct PortInfo {
    pub node: u32,
    pub output: bool,
    pub monitor: bool,
    pub channel: String,
}

#[derive(Default)]
pub(crate) struct Graph {
    pub nodes: BTreeMap<u32, NodeInfo>,
    pub ports: BTreeMap<u32, PortInfo>,
    /// Micro par défaut, jamais le nôtre.
    pub default_source: Option<String>,
    /// Valeurs `target.object` des métadonnées `default`, par sujet.
    pub targets: BTreeMap<u32, Target>,
    /// Liens : nœud d'entrée de chaque lien.
    pub links: BTreeMap<u32, u32>,
}

impl Graph {
    /// Un objet a disparu.
    pub fn remove(&mut self, id: u32) {
        self.nodes.remove(&id);
        self.ports.remove(&id);
        self.links.remove(&id);
    }

    /// Propriété des métadonnées `default` : `value` absente, elle est
    /// effacée ; `key` absente, toutes celles du sujet le sont.
    pub fn note_property(
        &mut self,
        subject: u32,
        key: Option<&str>,
        kind: Option<&str>,
        value: Option<&str>,
    ) {
        match (key, value) {
            (Some("default.audio.source"), _) => {
                self.note_default_source(value.and_then(json_name));
            }
            (Some("target.object"), Some(value)) => {
                let target = Target {
                    kind: kind.map(str::to_owned),
                    value: value.to_owned(),
                };
                self.targets.insert(subject, target);
            }
            (Some("target.object") | None, _) => {
                self.targets.remove(&subject);
            }
            _ => {}
        }
    }

    /// Le micro par défaut annoncé. Le nôtre, gardé après l'arrêt, peut
    /// l'être : ce n'est jamais lui qu'on capture, le dernier vrai micro
    /// reste.
    fn note_default_source(&mut self, name: Option<String>) {
        if name.as_deref() != Some(VIRTUAL_MIC_NODE_NAME) {
            self.default_source = name;
        }
    }

    fn named(&self, name: &str) -> Option<&NodeInfo> {
        self.nodes.values().find(|n| n.name == name)
    }

    /// Vrai si le graphe contient notre micro virtuel.
    pub fn has_virtual_mic(&self) -> bool {
        self.named(VIRTUAL_MIC_NODE_NAME).is_some()
    }

    /// Un lien entre-t-il encore dans la sortie virtuelle ?
    pub fn redirect_sink_in_use(&self) -> bool {
        self.nodes
            .values()
            .filter(|n| n.name == REDIRECT_SINK)
            .any(|n| self.links.values().any(|&input| input == n.id))
    }

    /// Nœud du micro `name` à capturer : il existe, c'est une source, et ce
    /// n'est pas notre micro virtuel.
    pub fn mic_target(&self, target: &str) -> Result<u32, AudioError> {
        if target == VIRTUAL_MIC_NODE_NAME {
            return Err(AudioError::Refused(tr!(
                "audio-pw_thread.is_voxbridges_virtual_microphone_capturing_it"
            )));
        }
        match self.named(target) {
            Some(n) if n.class.starts_with("Audio/Source") => Ok(n.id),
            Some(n) => {
                let class = &n.class;
                Err(AudioError::Refused(tr!(
                    "audio-pw_thread.isnt_an_audio_source"
                )))
            }
            None => Err(AudioError::Refused(tr!(
                "audio-pw_thread.microphone_not_found"
            ))),
        }
    }
}

/// Extrait `name` d'une valeur de métadonnée `{ "name": "…" }`.
fn json_name(value: &str) -> Option<String> {
    let rest = &value[value.find("\"name\"")? + 6..];
    let rest = &rest[rest.find('"')? + 1..];
    Some(rest[..rest.find('"')?].to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(nodes: &[(u32, &str, &str)]) -> Graph {
        let nodes = nodes.iter().map(|&(id, class, name)| {
            let node = NodeInfo {
                id,
                class: class.into(),
                name: name.into(),
                ..Default::default()
            };
            (id, node)
        });
        Graph {
            nodes: nodes.collect(),
            ..Default::default()
        }
    }

    #[test]
    fn json_name_extracts_node_name() {
        assert_eq!(
            json_name(r#"{ "name": "alsa_input.pci-0000_00_1f.3.analog-stereo" }"#).as_deref(),
            Some("alsa_input.pci-0000_00_1f.3.analog-stereo")
        );
        assert_eq!(json_name(r#"{"name":"x"}"#).as_deref(), Some("x"));
        assert_eq!(json_name("{}"), None);
    }

    #[test]
    fn own_streams_are_not_foreign_apps() {
        let stream = |app: &str| NodeInfo {
            class: "Stream/Output/Audio".into(),
            app: app.into(),
            ..Default::default()
        };
        assert!(stream("Firefox").is_foreign_app_stream());
        assert!(!stream(OWN_APP_NAME).is_foreign_app_stream());
    }

    #[test]
    fn our_virtual_microphone_is_not_offered() {
        let node = |class: &str, name: &str| NodeInfo {
            class: class.into(),
            name: name.into(),
            ..Default::default()
        };
        assert!(node("Audio/Source", "alsa_input").is_real_mic());
        assert!(node("Audio/Source/Virtual", "effet").is_real_mic());
        assert!(!node("Audio/Sink", "alsa_output").is_real_mic());
        assert!(!node("Audio/Source", VIRTUAL_MIC_NODE_NAME).is_real_mic());
    }

    #[test]
    fn only_a_real_microphone_is_captured() {
        let graph = graph(&[
            (1, "Audio/Source", "alsa_input"),
            (2, "Audio/Sink", "alsa_output"),
            (3, "Audio/Source", VIRTUAL_MIC_NODE_NAME),
        ]);
        assert_eq!(graph.mic_target("alsa_input").unwrap(), 1);
        assert!(graph.mic_target("alsa_output").is_err());
        assert!(graph.mic_target(VIRTUAL_MIC_NODE_NAME).is_err());
        assert!(graph.mic_target("absent").is_err());
        assert!(graph.has_virtual_mic());
    }

    #[test]
    fn our_mic_is_never_the_default_one() {
        let mut graph = Graph::default();
        let mut announce = |name: Option<&str>| {
            let value = name.map(|n| format!(r#"{{ "name": "{n}" }}"#));
            graph.note_property(0, Some("default.audio.source"), None, value.as_deref());
            graph.default_source.clone()
        };
        assert_eq!(announce(Some("alsa_input")).as_deref(), Some("alsa_input"));
        let ours = announce(Some(VIRTUAL_MIC_NODE_NAME));
        assert_eq!(ours.as_deref(), Some("alsa_input"));
        assert_eq!(announce(None), None);
    }

    #[test]
    fn the_target_of_a_stream_is_kept_until_it_is_cleared() {
        let mut graph = Graph::default();
        let target = Some("target.object");
        graph.note_property(7, target, Some("Spa:Id"), Some("42"));
        graph.note_property(8, target, None, Some("casque"));
        graph.note_property(7, Some("autre"), None, None);
        assert_eq!(graph.targets[&7].kind.as_deref(), Some("Spa:Id"));
        assert_eq!(graph.targets[&7].value, "42");
        graph.note_property(7, target, None, None);
        assert!(!graph.targets.contains_key(&7));
        // Toutes les propriétés du sujet effacées.
        graph.note_property(8, None, None, None);
        assert!(graph.targets.is_empty());
    }

    #[test]
    fn the_virtual_output_is_used_while_a_link_enters_it() {
        let mut graph = graph(&[(5, "Audio/Sink", REDIRECT_SINK), (6, "Audio/Sink", "autre")]);
        graph.links.insert(90, 6);
        assert!(!graph.redirect_sink_in_use());
        graph.links.insert(91, 5);
        assert!(graph.redirect_sink_in_use());
        graph.remove(91);
        assert!(!graph.redirect_sink_in_use());
    }
}
