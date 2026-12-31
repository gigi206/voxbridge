//! Qui écrit chaque phrase d'une écoute que deux pages partagent, et les
//! numéros de ses phrases.

use std::collections::BTreeMap;

use voxbridge_core::stt::SttEvent;

/// Page qui écrit une phrase de l'écoute dans la séance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Writer {
    /// La Conversation (sa voie, ici ou dans une autre écoute du même son).
    Conversation,
    /// Le flux qui lit la phrase (sa voix).
    Flow,
}

/// Qui écrit chaque phrase : la Conversation si elle écoute ce son quand la
/// phrase commence (à son premier événement), sinon le flux. Une phrase garde
/// son écrivain jusqu'à sa fin ; celles encore en cours d'une page qui s'en va
/// passent à l'autre (une phrase finie, provisoire en attendant ses voix, reste
/// écrite par celle qui l'a écrite). Une phrase, un texte.
#[derive(Debug, Default)]
pub(super) struct Owners {
    /// Phrases inachevées : leur écrivain, et si elles sont finies
    /// (provisoires), leur texte tel qu'il vaudra si rien ne le confirme.
    open: BTreeMap<u64, (Writer, Option<SttEvent>)>,
}

/// Phrases inachevées suivies au plus (un partiel abandonné ne finit pas).
const OWNERS_KEPT: usize = 64;

impl Owners {
    /// Écrivain de la phrase de `event` ; `conversation` : la Conversation
    /// écoute ce son en ce moment. Rien pour un message (pour tous).
    pub(super) fn writer(&mut self, event: &SttEvent, conversation: bool) -> Option<Writer> {
        let (id, definitive) = match event {
            SttEvent::Partial { id, .. } => (*id, false),
            SttEvent::Final {
                id, provisional, ..
            } => (*id, !provisional),
            _ => return None,
        };
        let new = if conversation {
            Writer::Conversation
        } else {
            Writer::Flow
        };
        let open = self.open.entry(id).or_insert((new, None));
        if let Some(text) = event.confirmed() {
            open.1 = Some(text);
        }
        let writer = open.0;
        if definitive {
            self.open.remove(&id);
        }
        while self.open.len() > OWNERS_KEPT {
            self.open.pop_first();
        }
        Some(writer)
    }

    /// `gone` s'en va : ses phrases encore en cours passent à l'autre page.
    pub(super) fn left(&mut self, gone: Writer) {
        let other = match gone {
            Writer::Conversation => Writer::Flow,
            Writer::Flow => Writer::Conversation,
        };
        for (writer, ended) in self.open.values_mut() {
            if *writer == gone && ended.is_none() {
                *writer = other;
            }
        }
    }

    /// Phrases finies que rien n'a encore confirmées, écrites par `writer` :
    /// leur texte, définitif.
    pub(super) fn unconfirmed(&self, writer: Writer) -> impl Iterator<Item = SttEvent> {
        self.open
            .values()
            .filter(move |(by, _)| *by == writer)
            .filter_map(|(_, text)| text.clone())
    }
}

/// Identifiants et bornes d'un moteur ramenés à ceux de l'écoute.
pub(super) fn shift(event: SttEvent, id_base: u64, offset: f64) -> SttEvent {
    match event {
        SttEvent::Partial { id, text } => SttEvent::Partial {
            id: id + id_base,
            text,
        },
        SttEvent::Final {
            id,
            text,
            start,
            end,
            provisional,
        } => SttEvent::Final {
            id: id + id_base,
            text,
            start: start.map(|s| s + offset),
            end: end.map(|e| e + offset),
            provisional,
        },
        SttEvent::Original { id, text } => SttEvent::Original {
            id: id + id_base,
            text,
        },
        SttEvent::OriginalPartial { id, text } => SttEvent::OriginalPartial {
            id: id.map(|id| id + id_base),
            text,
        },
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::BTreeSet;

    #[test]
    fn relay_segments_follow_the_previous_engine() {
        let event = SttEvent::Final {
            id: 0,
            text: "relais".into(),
            start: Some(1.0),
            end: Some(2.0),
            provisional: true,
        };
        assert_eq!(
            shift(event, 7, 30.0),
            SttEvent::Final {
                id: 7,
                text: "relais".into(),
                start: Some(31.0),
                end: Some(32.0),
                provisional: true,
            }
        );
        assert_eq!(
            shift(
                SttEvent::Partial {
                    id: 1,
                    text: "x".into()
                },
                7,
                30.0
            ),
            SttEvent::Partial {
                id: 8,
                text: "x".into()
            }
        );
    }

    fn partial(id: u64) -> SttEvent {
        SttEvent::Partial {
            id,
            text: "…".into(),
        }
    }

    fn fin(id: u64, provisional: bool) -> SttEvent {
        SttEvent::Final {
            id,
            text: ".".into(),
            start: Some(0.0),
            end: Some(1.0),
            provisional,
        }
    }

    #[test]
    fn a_phrase_keeps_its_writer_until_it_ends() {
        let mut owners = Owners::default();
        // Commencée sans la Conversation : le flux l'écrit jusqu'au bout,
        // même si elle arrive entre-temps.
        assert_eq!(owners.writer(&partial(0), false), Some(Writer::Flow));
        assert_eq!(owners.writer(&partial(0), true), Some(Writer::Flow));
        assert_eq!(owners.writer(&fin(0, true), true), Some(Writer::Flow));
        assert_eq!(owners.writer(&fin(0, false), true), Some(Writer::Flow));
        // La suivante commence avec elle : la Conversation l'écrit.
        assert_eq!(owners.writer(&partial(1), true), Some(Writer::Conversation));
        assert_eq!(
            owners.writer(&fin(1, false), true),
            Some(Writer::Conversation)
        );
        // Une phrase finie est oubliée ; un message est pour tous.
        assert!(owners.open.is_empty());
        assert_eq!(owners.writer(&SttEvent::Notice("x".into()), true), None);
    }

    #[test]
    fn the_unfinished_phrases_of_a_page_that_leaves_go_to_the_other() {
        let mut owners = Owners::default();
        assert_eq!(owners.writer(&partial(4), true), Some(Writer::Conversation));
        owners.left(Writer::Conversation);
        assert_eq!(owners.writer(&fin(4, false), false), Some(Writer::Flow));
        assert_eq!(owners.writer(&partial(5), false), Some(Writer::Flow));
        owners.left(Writer::Flow);
        assert_eq!(
            owners.writer(&fin(5, false), true),
            Some(Writer::Conversation)
        );
        // Finie provisoire : son texte est écrit, elle reste à sa page.
        assert_eq!(owners.writer(&fin(6, true), false), Some(Writer::Flow));
        owners.left(Writer::Flow);
        assert_eq!(owners.writer(&fin(6, false), true), Some(Writer::Flow));
    }

    /// Les quatre ordres de départ et d'arrêt des deux pages, sur des
    /// phrases qui finissent provisoires puis définitives (avec un morceau
    /// coupé par voix, nouveau numéro) : chaque phrase est écrite dans une
    /// seule piste, par une page présente quand elle l'écrit.
    #[test]
    fn each_phrase_is_written_once_whatever_the_order_of_the_pages() {
        // Présence (Conversation, flux) à chaque pas : la phrase n commence
        // au pas n, finit provisoire au pas n + 1, définitive au pas n + 2.
        let (c, f, both) = ((true, false), (false, true), (true, true));
        let orders = [
            (
                "Conversation, flux, Conversation arrêtée",
                [c, both, f, f, f, f],
            ),
            ("Conversation, flux, flux arrêté", [c, both, c, c, c, c]),
            ("flux, Conversation, flux arrêté", [f, f, both, c, c, c]),
            (
                "flux, Conversation, Conversation arrêtée",
                [f, f, both, f, f, f],
            ),
        ];
        for (name, steps) in orders {
            let mut owners = Owners::default();
            // Pistes : phrases écrites (texte provisoire ou définitif).
            let mut tracks: [BTreeSet<u64>; 2] = Default::default();
            let mut write = |owners: &mut Owners, event: SttEvent, (conversation, flow)| {
                let writer = owners.writer(&event, conversation);
                let (track, present) = match writer {
                    Some(Writer::Conversation) => (0, conversation),
                    Some(Writer::Flow) => (1, flow),
                    None => return,
                };
                if present && let SttEvent::Final { id, .. } = event {
                    tracks[track].insert(id);
                }
            };
            let mut provisional = BTreeSet::new();
            let mut done = BTreeSet::new();
            let mut before = steps[0];
            let last = steps.len() as u64;
            let end = steps[steps.len() - 1];
            for (step, &now) in steps.iter().chain([&end, &end]).enumerate() {
                let step = step as u64;
                if before.0 && !now.0 {
                    // La voie qui part écrit d'abord ce qui attendait les voix.
                    for id in std::mem::take(&mut provisional) {
                        write(&mut owners, fin(id, false), before);
                        done.insert(id);
                    }
                    owners.left(Writer::Conversation);
                }
                if before.1 && !now.1 {
                    owners.left(Writer::Flow);
                }
                before = now;
                if step < last {
                    write(&mut owners, partial(step), now);
                }
                if (1..=last).contains(&step) {
                    write(&mut owners, fin(step - 1, true), now);
                    provisional.insert(step - 1);
                }
                if step >= 2 && !done.contains(&(step - 2)) {
                    provisional.remove(&(step - 2));
                    write(&mut owners, fin(step - 2, false), now);
                    write(&mut owners, fin(100 + step - 2, false), now);
                }
            }
            let ids = (0..last).chain(100..100 + last);
            for id in ids.filter(|id| *id < 100 || !done.contains(&(id - 100))) {
                let n = tracks.iter().filter(|t| t.contains(&id)).count();
                assert_eq!(n, 1, "{name} : phrase {id} dans {n} pistes {tracks:?}");
            }
        }
    }
}
