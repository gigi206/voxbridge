//! Le graphe audio tel que le registre de PipeWire l'annonce.

use std::collections::{BTreeMap, BTreeSet};

use voxbridge_core::config::{OWN_APP_NAME, VIRTUAL_MIC_NODE_NAME};
use voxbridge_core::i18n::tr;

use crate::defaults::Targets;
use crate::incoming::REDIRECT_SINK;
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

/// Nœuds que relie un lien.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LinkInfo {
    pub from: u32,
    pub to: u32,
}

#[derive(Default)]
pub(crate) struct Graph {
    pub nodes: BTreeMap<u32, NodeInfo>,
    pub ports: BTreeMap<u32, PortInfo>,
    pub links: BTreeMap<u32, LinkInfo>,
}

impl Graph {
    /// Un objet a disparu.
    pub fn remove(&mut self, id: u32) {
        self.nodes.remove(&id);
        self.ports.remove(&id);
        self.links.remove(&id);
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
            .any(|n| self.links.values().any(|l| l.to == n.id))
    }

    /// Liens qui démentent `targets` : un flux envoyé sur notre sortie, de
    /// numéro de série `ours`, en joue une autre, ou l'inverse.
    pub fn links_against(&self, targets: &Targets, ours: &str) -> BTreeSet<u32> {
        let against = |link: &LinkInfo| {
            let (Some(from), Some(to)) = (self.nodes.get(&link.from), self.nodes.get(&link.to))
            else {
                return false;
            };
            let sent_here = targets.get(&from.id).is_some_and(|t| t.is_ours(ours));
            from.is_foreign_app_stream()
                && to.class == "Audio/Sink"
                && sent_here != (to.serial == ours)
        };
        let links = self.links.iter().filter(|(_, link)| against(link));
        links.map(|(&id, _)| id).collect()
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::incoming::Target;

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
    fn the_virtual_output_is_used_while_a_link_enters_it() {
        let mut graph = graph(&[(5, "Audio/Sink", REDIRECT_SINK), (6, "Audio/Sink", "autre")]);
        graph.links.insert(90, LinkInfo { from: 1, to: 6 });
        assert!(!graph.redirect_sink_in_use());
        graph.links.insert(91, LinkInfo { from: 1, to: 5 });
        assert!(graph.redirect_sink_in_use());
        graph.remove(91);
        assert!(!graph.redirect_sink_in_use());
    }

    /// Un flux d'appli branché ailleurs que ne le dit sa cible, dans les deux
    /// sens ; ni nos flux, ni ce qui écoute l'appli sans être une sortie.
    #[test]
    fn a_link_can_belie_the_targets() {
        let stream = "Stream/Output/Audio";
        let mut graph = graph(&[
            (1, stream, "video"),
            (2, stream, "musique"),
            (3, stream, "voxbridge_translation"),
            (5, "Audio/Sink", REDIRECT_SINK),
            (6, "Audio/Sink", "casque"),
            (7, "Stream/Input/Audio", "voxbridge_subtitle_capture"),
        ]);
        graph.nodes.get_mut(&3).unwrap().app = OWN_APP_NAME.into();
        graph.nodes.get_mut(&5).unwrap().serial = "90".into();
        let target = Target::node;
        let mut against = |links: &[(u32, u32)], targets: &[(u32, &str)]| {
            let links = links.iter().zip(20..);
            graph.links = links
                .map(|(&(from, to), id)| (id, LinkInfo { from, to }))
                .collect();
            let targets = targets.iter().map(|&(id, t)| (id, target(t))).collect();
            graph.links_against(&targets, "90")
        };
        let (none, first) = (BTreeSet::new(), BTreeSet::from([20]));
        assert_eq!(against(&[(1, 5), (1, 7), (2, 6)], &[(1, "90")]), none);
        assert_eq!(against(&[(1, 5)], &[(1, REDIRECT_SINK)]), none);
        assert_eq!(against(&[(1, 6), (2, 6)], &[(1, "90")]), first);
        assert_eq!(against(&[(2, 5)], &[]), first);
        assert_eq!(against(&[(2, 5)], &[(2, "81")]), first);
        assert_eq!(against(&[(3, 6), (2, 9)], &[(3, "90"), (2, "90")]), none);
    }
}
