//! La métadonnée `default` de PipeWire : la sortie choisie pour chaque flux et
//! le micro par défaut, tenus par WirePlumber.
//!
//! Ses changements ne sont pas tous annoncés : pendant qu'un programme s'y
//! branche, le serveur ne les envoie qu'à lui (`pending` de
//! `module-metadata/metadata.c`, de PipeWire 1.0 à 1.6 au moins), et rien ne dit
//! aux autres qu'ils en ont manqué un. La table se relit donc en s'y branchant de
//! nouveau, avant de servir ou quand un lien la dément ; pas à intervalle
//! régulier, puisque chaque branchement fait perdre des annonces aux autres.
//!
//! S'y brancher demande une connexion sans aucun nœud à nous (voir
//! [`crate::thread`]).

use std::cell::{Ref, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use pipewire as pw;
use pw::core::CoreRc;
use pw::metadata::{Metadata, MetadataListener};
use pw::properties::PropertiesBox;
use pw::registry::{GlobalObject, RegistryRc};
use pw::spa::utils::dict::DictRef;
use pw::spa::utils::result::AsyncSeq;
use voxbridge_core::config::VIRTUAL_MIC_NODE_NAME;

use crate::incoming::Target;

/// Durée au-delà de laquelle une relecture n'est plus attendue : quelques
/// millisecondes suffisent, sauf à un WirePlumber qui ne répond plus.
const READING_MAX: Duration = Duration::from_millis(500);

/// Cible `target.object` de chaque flux qui en a une.
pub(crate) type Targets = BTreeMap<u32, Target>;

/// Ce que la métadonnée annonce.
#[derive(Default)]
pub(crate) struct Table {
    pub targets: Targets,
    /// Micro par défaut, le nôtre compris.
    source: Option<String>,
    /// Le dernier qui n'était pas le nôtre.
    real_source: Option<String>,
}

impl Table {
    /// Table à remplir de nouveau. Notre micro peut y être celui par défaut :
    /// seule la précédente, `before`, sait alors lequel l'était avant lui.
    /// `renewed` (WirePlumber redémarré) : le micro d'avant le reste tant qu'il
    /// n'en a pas annoncé un.
    fn after(before: &Table, renewed: bool) -> Self {
        Self {
            targets: Targets::new(),
            source: before.source.clone().filter(|_| renewed),
            real_source: before.real_source.clone(),
        }
    }

    /// Propriété annoncée : `value` absente, elle est effacée ; `key` absente,
    /// toutes celles du sujet le sont.
    fn note(&mut self, subject: u32, key: Option<&str>, kind: Option<&str>, value: Option<&str>) {
        match (key, value) {
            (Some("default.audio.source"), _) => {
                self.source = value.and_then(json_name);
                if self.source.as_deref() != Some(VIRTUAL_MIC_NODE_NAME) {
                    self.real_source = self.source.clone();
                }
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

    /// Micro par défaut. Le nôtre, gardé après l'arrêt, peut l'être : ce n'est
    /// jamais lui qu'on capture, le dernier vrai micro reste.
    pub fn default_source(&self) -> Option<&str> {
        self.source.as_ref().and(self.real_source.as_deref())
    }
}

/// Un branchement sur la métadonnée. L'écouteur d'abord : il se retire en
/// écrivant dans la métadonnée.
type Bound = (MetadataListener, Metadata);

/// Branchement neuf, dont la table n'est pas encore complète.
struct Reading {
    since: Instant,
    bound: Bound,
    table: Rc<RefCell<Table>>,
    /// Le serveur y répond une fois toute la table envoyée.
    end: AsyncSeq,
    /// La métadonnée elle-même est neuve (WirePlumber redémarré).
    renewed: bool,
}

pub(crate) struct Defaults {
    core: CoreRc,
    registry: RegistryRc,
    /// Où se brancher.
    global: Option<GlobalObject<PropertiesBox>>,
    bound: Option<Bound>,
    /// Partagée avec l'écouteur de `bound` ; sans lui, celle d'avant.
    table: Rc<RefCell<Table>>,
    reading: Option<Reading>,
}

impl Defaults {
    pub fn new(core: CoreRc, registry: RegistryRc) -> Self {
        Self {
            core,
            registry,
            global: None,
            bound: None,
            table: Rc::default(),
            reading: None,
        }
    }

    /// La métadonnée apparaît dans le registre.
    pub fn appeared(&mut self, global: &GlobalObject<&DictRef>) {
        self.global = Some(global.to_owned());
        self.reading = self.bind(true);
    }

    /// Un nœud apparaît : une cible à son numéro est celle d'un nœud parti,
    /// dont l'effacement n'a pas été annoncé.
    pub fn node_appeared(&self, id: u32) {
        self.table.borrow_mut().note(id, None, None, None);
    }

    /// Un objet a quitté le registre : la métadonnée, si WirePlumber s'arrête.
    pub fn removed(&mut self, id: u32) {
        if self.global.take_if(|global| global.id == id).is_some() {
            self.bound = None;
            self.reading = None;
        }
    }

    /// Relit toute la table, s'il y en a une. [`Self::finished`] dira quand
    /// elle est là.
    pub fn read_again(&mut self) {
        if self.reading.is_none() {
            self.reading = self.bind(false);
        }
    }

    fn bind(&self, renewed: bool) -> Option<Reading> {
        let metadata: Metadata = self.registry.bind(self.global.as_ref()?).ok()?;
        let table = Rc::new(RefCell::new(Table::after(&self.table(), renewed)));
        let listener = metadata
            .add_listener_local()
            .property({
                let table = table.clone();
                move |subject, key, kind, value| {
                    table.borrow_mut().note(subject, key, kind, value);
                    0
                }
            })
            .register();
        Some(Reading {
            since: Instant::now(),
            bound: (listener, metadata),
            table,
            end: self.core.sync(0).ok()?,
            renewed,
        })
    }

    /// Une relecture est en cours : mieux vaut l'attendre que décider sur la
    /// table d'avant, qui sert si elle tarde.
    pub fn reading(&self) -> bool {
        let reading = self.reading.as_ref();
        reading.is_some_and(|r| r.since.elapsed() < READING_MAX)
    }

    /// Le serveur a répondu à `seq`. La relecture finie, la nouvelle table sert ;
    /// rend alors vrai si la métadonnée elle-même est neuve.
    pub fn finished(&mut self, seq: AsyncSeq) -> Option<bool> {
        let read = self.reading.take_if(|r| r.end == seq)?;
        self.bound = Some(read.bound);
        self.table = read.table;
        Some(read.renewed)
    }

    /// Sans WirePlumber, rien ne tient la table.
    pub fn bound(&self) -> bool {
        self.bound.is_some()
    }

    pub fn table(&self) -> Ref<'_, Table> {
        self.table.borrow()
    }

    /// Envoie le flux `stream` sur `target` (aucune : la sortie par défaut) ;
    /// noté sans attendre l'annonce, qui peut manquer.
    pub fn send(&self, stream: u32, target: Option<&Target>) {
        let reading = self.reading.as_ref().map(|r| (&r.bound, &r.table));
        let bound = self.bound.as_ref().map(|b| (b, &self.table));
        // WirePlumber redémarré, seul le branchement neuf atteint le nouveau.
        let Some(((_, metadata), _)) = reading.or(bound) else {
            return;
        };
        let key = "target.object";
        let kind = target.and_then(|t| t.kind.as_deref());
        let value = target.map(|t| t.value.as_str());
        metadata.set_property(stream, key, kind, value);
        for (_, table) in reading.into_iter().chain(bound) {
            table.borrow_mut().note(stream, Some(key), kind, value);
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

    #[test]
    fn json_name_extracts_node_name() {
        assert_eq!(
            json_name(r#"{ "name": "alsa_input.pci-0000_00_1f.3.analog-stereo" }"#).as_deref(),
            Some("alsa_input.pci-0000_00_1f.3.analog-stereo")
        );
        assert_eq!(json_name(r#"{"name":"x"}"#).as_deref(), Some("x"));
        assert_eq!(json_name("{}"), None);
    }

    fn announce(table: &mut Table, name: Option<&str>) -> Option<String> {
        let value = name.map(|n| format!(r#"{{ "name": "{n}" }}"#));
        table.note(0, Some("default.audio.source"), None, value.as_deref());
        table.default_source().map(str::to_owned)
    }

    #[test]
    fn our_mic_is_never_the_default_one() {
        let mut table = Table::default();
        let real = announce(&mut table, Some("alsa_input"));
        assert_eq!(real.as_deref(), Some("alsa_input"));
        let ours = announce(&mut table, Some(VIRTUAL_MIC_NODE_NAME));
        assert_eq!(ours.as_deref(), Some("alsa_input"));
        assert_eq!(announce(&mut table, None), None);
    }

    /// Relue pendant que le nôtre est celui par défaut, la table n'oublie pas
    /// le vrai ; sans aucun micro, elle n'en invente pas.
    #[test]
    fn a_new_table_remembers_the_real_microphone() {
        let mut table = Table::default();
        announce(&mut table, Some("alsa_input"));
        // WirePlumber redémarré : celui d'avant, tant qu'il n'en annonce pas un.
        let renewed = Table::after(&table, true);
        assert_eq!(renewed.default_source(), Some("alsa_input"));
        let mut again = Table::after(&table, false);
        assert_eq!(again.default_source(), None);
        let ours = announce(&mut again, Some(VIRTUAL_MIC_NODE_NAME));
        assert_eq!(ours.as_deref(), Some("alsa_input"));
        let other = announce(&mut again, Some("casque"));
        assert_eq!(other.as_deref(), Some("casque"));
    }

    #[test]
    fn the_target_of_a_stream_is_kept_until_it_is_cleared() {
        let mut table = Table::default();
        let target = Some("target.object");
        table.note(7, target, Some("Spa:Id"), Some("42"));
        table.note(8, target, None, Some("casque"));
        table.note(7, Some("autre"), None, None);
        assert_eq!(table.targets[&7].kind.as_deref(), Some("Spa:Id"));
        assert_eq!(table.targets[&7].value, "42");
        table.note(7, target, None, None);
        assert!(!table.targets.contains_key(&7));
        // Toutes les propriétés du sujet effacées.
        table.note(8, None, None, None);
        assert!(table.targets.is_empty());
    }
}
