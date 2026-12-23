//! Texte d'origine des sous-titres traduits par Gemini (essai S-l du
//! 2026-12-18). Gemini envoie ce qu'il entend en même temps que sa
//! traduction, par fragments d'≈ 1 s, ≈ 0,3 s avant la traduction du même
//! passage ; mais les phrases ne tombent pas aux mêmes endroits des deux
//! côtés. Les phrases d'origine sont donc alignées sur les phrases traduites
//! par programmation dynamique (à la manière de Gale-Church : groupes 1:1,
//! 1:2, 2:1, 1:3, 3:1, coût = écart de longueur + retard) : aucune paire fausse sur
//! trois essais (130 s de dialogue, 160 s de parole continue, anglais puis
//! français).
//!
//! L'alignement est refait à chaque nouvelle phrase sur les dernières, pas
//! encore validées : un original peut changer de phrase quelques secondes.

use std::collections::HashMap;

use voxbridge_core::stt::SttEvent;

/// Groupes gardés ouverts (réalignés) ; les plus anciens sont validés.
const OPEN_GROUPS: usize = 4;
/// Parole d'origine muette depuis ce délai : sa phrase en cours est finie.
const QUIET: f64 = 1.5;
/// Après la dernière phrase traduite, une phrase d'origine arrivée au plus
/// tant avant elle peut encore attendre la traduction suivante…
const LEAD: f64 = 0.5;
/// … pendant ce délai ; ensuite elle revient à la dernière phrase traduite.
const SETTLE: f64 = 2.0;
/// Phrase d'origine sans traduction, muette depuis ce délai : Gemini ne la
/// traduira plus, elle revient à la phrase traduite d'avant. Rejeu S-o :
/// traduction arrivée jusqu'à 7,4 s après la fin entendue (phrases courtes
/// traduites avec la suivante).
const ORPHAN: f64 = 10.0;
/// Au plus tant de caractères après la dernière traduction : un reste de
/// phrase, qui la rejoint. Au-delà, une parole que Gemini ne traduit pas (déjà
/// dans la langue d'arrivée), qui s'écrit à part.
const REMAINDER: usize = 60;
/// Coûts : écart de longueur, regroupement, phrase sans vis-à-vis.
const LENGTH_WEIGHT: f64 = 4.0;
const GROUP_COST: f64 = 0.8;
const SKIP_COST: f64 = 4.0;
/// Retard toléré de la fin traduite sur la fin d'origine (0,2 à 3,4 s mesurés).
const EARLY: f64 = -0.5;
const LATE: f64 = 4.0;
/// Groupes essayés : (phrases d'origine, phrases traduites). Pas de 2:2 :
/// il coûtait à peine plus que deux 1:1 entre phrases courtes, et rattachait
/// les deux originaux à la première traduction.
const MOVES: [(usize, usize); 7] = [(1, 1), (1, 2), (2, 1), (1, 3), (3, 1), (1, 0), (0, 1)];

#[derive(Debug, Clone)]
struct Sentence {
    text: String,
    /// Arrivée de son dernier fragment (temps du flux).
    at: f64,
}

#[derive(Debug, Clone)]
struct Translated {
    id: u64,
    sentence: Sentence,
}

/// Rapprochement des phrases d'origine et des phrases traduites d'une voie.
#[derive(Debug, Default)]
pub struct Originals {
    /// Phrases d'origine finies, pas encore validées.
    sources: Vec<Sentence>,
    /// Phrase d'origine en cours.
    tail: Option<Sentence>,
    translations: Vec<Translated>,
    /// Dernier original envoyé, par phrase traduite non validée.
    sent: HashMap<u64, String>,
    partial_sent: String,
    /// Caractères des deux côtés, validés compris (rapport des longueurs).
    source_chars: usize,
    translated_chars: usize,
}

/// Fin de phrase suivie d'une espace (ou en fin de texte).
fn sentence_ends(text: &str) -> Vec<usize> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut out = Vec::new();
    for (k, &(i, c)) in chars.iter().enumerate() {
        if matches!(c, '.' | '?' | '!' | '…' | '。' | '？' | '！') {
            let next = chars.get(k + 1).map(|&(_, n)| n);
            if next.is_none_or(char::is_whitespace) {
                out.push(i + c.len_utf8());
            }
        }
    }
    out
}

fn chars(sentences: &[Sentence]) -> usize {
    sentences.iter().map(|s| s.text.chars().count()).sum()
}

fn joined(sentences: &[Sentence]) -> String {
    sentences
        .iter()
        .map(|s| s.text.trim())
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Groupe aligné : indices de fin (exclus) des deux côtés.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Group {
    sources: (usize, usize),
    translations: (usize, usize),
}

impl Originals {
    /// Fragment entendu (texte d'origine) arrivé à `now`.
    pub fn heard(&mut self, fragment: &str, now: f64) {
        if fragment.trim().is_empty() {
            return;
        }
        if self.tail.as_ref().is_some_and(|t| now - t.at > QUIET) {
            self.close_tail();
        }
        let tail = self.tail.get_or_insert_with(|| Sentence {
            text: String::new(),
            at: now,
        });
        super::translated::append(&mut tail.text, fragment);
        tail.at = now;
        let text = std::mem::take(&mut tail.text);
        let mut from = 0;
        for end in sentence_ends(&text) {
            let sentence = text[from..end].trim();
            if !sentence.is_empty() {
                self.push_source(sentence.to_owned(), now);
            }
            from = end;
        }
        let rest = text[from..].trim();
        match &mut self.tail {
            Some(tail) if !rest.is_empty() => tail.text = rest.to_owned(),
            _ => self.tail = None,
        }
    }

    /// Phrase traduite finie (`id` du sous-titre), son dernier fragment
    /// arrivé à `at`.
    pub fn translated(&mut self, id: u64, text: &str, at: f64) {
        self.translated_chars += text.chars().count();
        self.translations.push(Translated {
            id,
            sentence: Sentence {
                text: text.to_owned(),
                at,
            },
        });
    }

    fn push_source(&mut self, text: String, at: f64) {
        self.source_chars += text.chars().count();
        self.sources.push(Sentence { text, at });
    }

    fn close_tail(&mut self) {
        if let Some(tail) = self.tail.take()
            && !tail.text.trim().is_empty()
        {
            self.push_source(tail.text, tail.at);
        }
    }

    /// Longueur traduite / longueur d'origine.
    fn ratio(&self) -> f64 {
        if self.source_chars < 40 || self.translated_chars < 40 {
            return 1.0;
        }
        self.translated_chars as f64 / self.source_chars as f64
    }

    fn cost(&self, sources: &[Sentence], translations: &[Translated], ratio: f64) -> f64 {
        if sources.is_empty() || translations.is_empty() {
            return SKIP_COST;
        }
        let expected = chars(sources) as f64 * ratio;
        let got: usize = translations
            .iter()
            .map(|t| t.sentence.text.chars().count())
            .sum();
        let mut cost = ((got as f64 + 5.0) / (expected + 5.0)).ln().abs() * LENGTH_WEIGHT;
        let lag = translations[translations.len() - 1].sentence.at - sources[sources.len() - 1].at;
        if lag < EARLY {
            cost += (EARLY - lag) * 3.0;
        }
        if lag > LATE {
            cost += lag - LATE;
        }
        if sources.len() + translations.len() > 2 {
            cost += GROUP_COST;
        }
        cost
    }

    /// Alignement des phrases ouvertes ; `finished` : plus rien ne viendra.
    fn groups(&self, sources: &[Sentence], now: f64, finished: bool) -> Vec<Group> {
        let (n, m) = (sources.len(), self.translations.len());
        let ratio = self.ratio();
        let mut best = vec![vec![f64::INFINITY; m + 1]; n + 1];
        let mut from = vec![vec![(0usize, 0usize); m + 1]; n + 1];
        best[0][0] = 0.0;
        for i in 0..=n {
            for j in 0..=m {
                if best[i][j].is_infinite() {
                    continue;
                }
                for (a, b) in MOVES {
                    if i + a > n || j + b > m {
                        continue;
                    }
                    let c = best[i][j]
                        + self.cost(&sources[i..i + a], &self.translations[j..j + b], ratio);
                    if c < best[i + a][j + b] {
                        best[i + a][j + b] = c;
                        from[i + a][j + b] = (i, j);
                    }
                }
            }
        }
        // Phrases d'origine en attente de leur traduction : les plus
        // récentes, tant que la dernière traduction est fraîche.
        let end = match self.translations.last() {
            Some(last) if !finished && now - last.sentence.at < SETTLE => {
                let waiting =
                    |i: usize| sources[i..].iter().all(|s| s.at > last.sentence.at - LEAD);
                (0..=n)
                    .filter(|&i| i == n || waiting(i))
                    .min_by(|&a, &b| best[a][m].total_cmp(&best[b][m]))
                    .unwrap_or(n)
            }
            _ => n,
        };
        let mut groups = Vec::new();
        let (mut i, mut j) = (end, m);
        while (i, j) != (0, 0) {
            let (pi, pj) = from[i][j];
            groups.push(Group {
                sources: (pi, i),
                translations: (pj, j),
            });
            (i, j) = (pi, pj);
        }
        groups.reverse();
        groups
    }

    /// Retire la parole que Gemini ne traduira plus : ce qui est arrivé après
    /// la dernière phrase traduite, muet depuis [`ORPHAN`] (tout, à l'arrêt :
    /// `finished`), trop long pour en être le reste ou sans aucune traduction
    /// à quoi se joindre. Rend (texte, début et fin approchés).
    pub fn untranslated(&mut self, now: f64, finished: bool) -> Option<(String, f64, f64)> {
        if finished {
            self.close_tail();
        }
        let after = self.translations.last().map(|t| t.sentence.at + LEAD);
        let from = self
            .sources
            .iter()
            .position(|s| after.is_none_or(|a| s.at > a))?;
        let later = &self.sources[from..];
        if after.is_some() && chars(later) <= REMAINDER {
            return None;
        }
        let stale = later
            .iter()
            .take_while(|s| finished || now - s.at >= ORPHAN)
            .count();
        let stale: Vec<Sentence> = self.sources.drain(from..from + stale).collect();
        let (first, last) = (stale.first()?, stale.last()?);
        // Sans traduction, elles ne disent rien du rapport des longueurs.
        self.source_chars -= chars(&stale);
        Some((joined(&stale), first.at, last.at))
    }

    /// Textes d'origine changés depuis le dernier passage, et la parole
    /// d'origine pas encore rattachée ; `finished` : arrêt de la voie.
    pub fn align(&mut self, now: f64, finished: bool) -> Vec<SttEvent> {
        if finished || self.tail.as_ref().is_some_and(|t| now - t.at > QUIET) {
            self.close_tail();
        }
        let mut sources = self.sources.clone();
        sources.extend(self.tail.clone());
        let mut out = Vec::new();
        let mut groups = if self.translations.is_empty() {
            Vec::new()
        } else {
            self.groups(&sources, now, finished)
        };
        // Dernières phrases d'origine sans traduction : en attente de la leur,
        // sur la phrase en cours, jusqu'à `ORPHAN` ou l'arrêt. Rattachées au
        // groupe d'avant, elles s'y affichaient 3 à 7 s (médiane, rejeu S-o
        // des enregistrements S-l), jusqu'à 15 s, avant de rejoindre leur
        // phrase ; en attente, 1 à 1,3 s, les paires finales restant les mêmes.
        if !finished {
            while groups.len() > 1
                && groups.last().is_some_and(|g| {
                    g.translations.0 == g.translations.1
                        && now - sources[g.sources.1 - 1].at < ORPHAN
                })
            {
                groups.pop();
            }
        }
        // Autres phrases d'origine sans traduction : avec le groupe d'avant (ou
        // d'après, en tête).
        let mut k = 0;
        while k < groups.len() {
            let g = groups[k];
            if g.translations.0 == g.translations.1 && groups.len() > 1 {
                let other = if k > 0 { k - 1 } else { 1 };
                let o = &mut groups[other];
                o.sources = (o.sources.0.min(g.sources.0), o.sources.1.max(g.sources.1));
                groups.remove(k);
                continue;
            }
            k += 1;
        }
        let used = groups.last().map_or(0, |g| g.sources.1);
        for g in &groups {
            let text = joined(&sources[g.sources.0..g.sources.1]);
            for (n, t) in self.translations[g.translations.0..g.translations.1]
                .iter()
                .enumerate()
            {
                // Sans original (perdu par Gemini) : la traduction elle-même,
                // écrite une fois, plutôt que rien.
                let original = match n {
                    _ if text.is_empty() => t.sentence.text.clone(),
                    0 => text.clone(),
                    _ => String::new(),
                };
                if self.sent.get(&t.id) != Some(&original) {
                    self.sent.insert(t.id, original.clone());
                    out.push(SttEvent::Original {
                        id: t.id,
                        text: original,
                    });
                }
            }
        }
        let waiting = joined(&sources[used..]);
        if waiting != self.partial_sent {
            self.partial_sent = waiting.clone();
            out.push(SttEvent::OriginalPartial {
                id: None,
                text: waiting,
            });
        }
        // Les plus anciens groupes sont validés.
        if groups.len() > OPEN_GROUPS {
            let done = groups[groups.len() - OPEN_GROUPS - 1];
            for t in self.translations.drain(..done.translations.1) {
                self.sent.remove(&t.id);
            }
            let kept = done.sources.1.min(self.sources.len());
            self.sources.drain(..kept);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fragments relevés à l'essai S-l (dialogue, fr → en) : (heure, original
    /// ?, texte).
    const DIALOGUE: &[(f64, bool, &str)] = &[
        (2.30, true, "Salut, merci de"),
        (2.64, false, "Hi, thanks"),
        (3.30, true, " prendre le temps."),
        (3.64, false, " for taking the time."),
        (4.28, true, " Je voulais faire le"),
        (4.64, false, " I wanted"),
        (5.40, true, " point sur le déplacement"),
        (5.64, false, " to check in about"),
        (6.30, true, " à Lyon la semaine"),
        (6.64, false, " the trip to Lyon"),
        (7.26, true, " prochaine et"),
        (7.64, false, " next week"),
        (8.30, true, " sur le projet du"),
        (8.64, false, " and the"),
        (9.32, true, " client."),
        (9.66, false, " client's project."),
        (63.26, true, " et ils veulent"),
        (63.40, false, " and they"),
        (64.34, true, " aussi passer en"),
        (64.64, false, " also want to switch"),
        (65.28, true, " architecture"),
        (65.64, false, " to"),
        (66.28, true, " serverless. Tu"),
        (66.64, false, " serverless"),
        (67.28, true, " sais ce que ça veut"),
        (67.64, false, " architecture."),
        (68.30, true, " dire exactement ?"),
        (68.64, false, " Do"),
        (69.64, false, " you know exactly"),
        (70.64, false, " what that means?"),
        (80.26, true, " Pour"),
        (80.64, false, " For"),
        (81.28, true, " l'hébergement, leur"),
        (81.64, false, " accommodation,"),
        (82.26, true, " prestataire garantit"),
        (82.66, false, " their provider"),
        (83.64, false, " guarantees"),
        (85.28, true, " 99,99 % de"),
        (85.66, false, " 99.99%"),
        (86.28, true, " disponibilité."),
        (87.28, true, " Ça"),
        (87.64, false, " availability."),
        (88.24, true, " représente combien de temps de"),
        (88.66, false, " How"),
        (89.26, true, " panne par an au"),
        (89.64, false, " much downtime"),
        (90.32, true, " maximum ?"),
        (90.64, false, " does that represent"),
        (91.64, false, " per year at most?"),
    ];

    /// Rejoue les fragments avec le découpage des sous-titres traduits, tick
    /// toutes les 50 ms ; rend (traduction, original) par phrase.
    fn replay(fragments: &[(f64, bool, &str)]) -> Vec<(String, String)> {
        let mut phrases = super::super::translated::Phrases::default();
        let mut originals = Originals::default();
        let mut texts: HashMap<u64, String> = HashMap::new();
        let mut shown: HashMap<u64, String> = HashMap::new();
        let take = |events: Vec<SttEvent>,
                    originals: &mut Originals,
                    at: f64,
                    texts: &mut HashMap<u64, String>| {
            for e in events {
                if let SttEvent::Final { id, text, .. } = e {
                    originals.translated(id, &text, at);
                    texts.insert(id, text);
                }
            }
        };
        let end = fragments.last().unwrap().0 + 5.0;
        let mut next = 0;
        let mut now = 0.0;
        while now < end {
            while next < fragments.len() && fragments[next].0 <= now {
                let (at, source, text) = fragments[next];
                if source {
                    originals.heard(text, at);
                } else {
                    let closed = phrases.last_at();
                    let events = phrases.text(text, at);
                    take(events, &mut originals, closed, &mut texts);
                }
                next += 1;
            }
            let closed = phrases.last_at();
            take(
                phrases.tick(now).into_iter().collect(),
                &mut originals,
                closed,
                &mut texts,
            );
            for e in originals.align(now, false) {
                if let SttEvent::Original { id, text } = e {
                    shown.insert(id, text);
                }
            }
            now += 0.05;
        }
        let closed = phrases.last_at();
        take(
            phrases.finish().into_iter().collect(),
            &mut originals,
            closed,
            &mut texts,
        );
        for e in originals.align(now, true) {
            if let SttEvent::Original { id, text } = e {
                shown.insert(id, text);
            }
        }
        let mut ids: Vec<u64> = texts.keys().copied().collect();
        ids.sort_unstable();
        ids.into_iter()
            .map(|id| {
                (
                    texts[&id].clone(),
                    shown.get(&id).cloned().unwrap_or_default(),
                )
            })
            .collect()
    }

    #[test]
    fn each_translated_sentence_gets_its_original() {
        let pairs = replay(DIALOGUE);
        let expected = [
            (
                "Hi, thanks for taking the time.",
                "Salut, merci de prendre le temps.",
            ),
            (
                "I wanted to check in about the trip to Lyon next week and the client's project.",
                "Je voulais faire le point sur le déplacement à Lyon la semaine prochaine et \
                 sur le projet du client.",
            ),
            (
                "and they also want to switch to serverless architecture.",
                "et ils veulent aussi passer en architecture serverless.",
            ),
            (
                "Do you know exactly what that means?",
                "Tu sais ce que ça veut dire exactement ?",
            ),
        ];
        for (k, (tr, original)) in expected.iter().enumerate() {
            assert_eq!(
                pairs[k],
                (tr.to_string(), original.to_string()),
                "phrase {k}"
            );
        }
        // Une pause de la traduction au milieu d'une phrase : deux phrases
        // traduites, l'original entier sur la première.
        let rest: Vec<(&str, &str)> = pairs[4..]
            .iter()
            .map(|(t, o)| (t.as_str(), o.as_str()))
            .collect();
        let all_tr: Vec<&str> = rest.iter().map(|(t, _)| *t).collect();
        let all_orig: Vec<&str> = rest
            .iter()
            .map(|(_, o)| *o)
            .filter(|o| !o.is_empty())
            .collect();
        assert_eq!(
            all_tr.join(" "),
            "For accommodation, their provider guarantees 99.99% availability. How much \
             downtime does that represent per year at most?"
        );
        assert_eq!(
            all_orig.join(" "),
            "Pour l'hébergement, leur prestataire garantit 99,99 % de disponibilité. Ça \
             représente combien de temps de panne par an au maximum ?"
        );
        let last = rest.last().unwrap();
        assert_eq!(
            *last,
            (
                "How much downtime does that represent per year at most?",
                "Ça représente combien de temps de panne par an au maximum ?"
            )
        );
    }

    #[test]
    fn speech_not_yet_translated_is_shown_in_progress() {
        let mut o = Originals::default();
        o.heard("Salut, merci de", 1.0);
        assert_eq!(
            o.align(1.0, false),
            [SttEvent::OriginalPartial {
                id: None,
                text: "Salut, merci de".into()
            }]
        );
        o.heard(" prendre le temps. Je", 2.0);
        o.translated(0, "Hi, thanks for taking the time.", 2.3);
        assert_eq!(
            o.align(2.3, false),
            [
                SttEvent::Original {
                    id: 0,
                    text: "Salut, merci de prendre le temps.".into()
                },
                SttEvent::OriginalPartial {
                    id: None,
                    text: "Je".into()
                }
            ]
        );
        // Rien de neuf : rien à envoyer.
        assert!(o.align(2.35, false).is_empty());
    }

    #[test]
    fn speech_after_the_last_translation_waits_for_its_own() {
        let mut o = Originals::default();
        o.heard("Salut, merci.", 1.0);
        o.translated(0, "Hi, thanks.", 1.3);
        o.heard(" Je voulais faire le point.", 2.0);
        // Bien après la dernière traduction : la phrase suivante attend
        // toujours la sienne, sans s'ajouter à la précédente.
        assert_eq!(
            o.align(6.0, false),
            [
                SttEvent::Original {
                    id: 0,
                    text: "Salut, merci.".into()
                },
                SttEvent::OriginalPartial {
                    id: None,
                    text: "Je voulais faire le point.".into()
                }
            ]
        );
        // Sans traduction longtemps après : Gemini l'a sautée, elle rejoint
        // la précédente.
        assert_eq!(
            o.align(12.5, false),
            [
                SttEvent::Original {
                    id: 0,
                    text: "Salut, merci. Je voulais faire le point.".into()
                },
                SttEvent::OriginalPartial {
                    id: None,
                    text: String::new()
                }
            ]
        );
    }

    #[test]
    fn speech_waiting_for_its_translation_joins_the_last_one_at_the_stop() {
        let mut o = Originals::default();
        o.heard("Salut, merci.", 1.0);
        o.translated(0, "Hi, thanks.", 1.3);
        o.heard(" Je voulais faire le point.", 2.0);
        o.align(3.0, false);
        // À l'arrêt, plus rien ne viendra : elle rejoint la précédente.
        assert_eq!(
            o.align(3.5, true),
            [
                SttEvent::Original {
                    id: 0,
                    text: "Salut, merci. Je voulais faire le point.".into()
                },
                SttEvent::OriginalPartial {
                    id: None,
                    text: String::new()
                }
            ]
        );
    }

    /// Réunion bilingue, sans écho : ce qui se dit dans la langue d'arrivée
    /// n'est jamais traduit. Cela ne s'ajoute à aucune phrase et ne s'entasse
    /// pas en mémoire.
    #[test]
    fn speech_never_translated_is_written_apart() {
        let long = "Bon, je vous explique maintenant comment nous allons organiser la semaine.";
        let mut o = Originals::default();
        o.heard(long, 1.0);
        assert_eq!(o.untranslated(5.0, false), None, "sa traduction peut venir");
        assert_eq!(
            o.untranslated(11.5, false),
            Some((long.into(), 1.0, 1.0)),
            "rien à quoi la joindre"
        );
        assert!(o.sources.is_empty());

        o.heard("Salut, merci.", 20.0);
        o.translated(0, "Hi, thanks.", 20.3);
        o.heard(" Oui, d'accord.", 21.0);
        assert_eq!(
            o.untranslated(40.0, false),
            None,
            "un reste : il la rejoint"
        );
        o.heard(long, 41.0);
        assert_eq!(
            o.untranslated(55.0, false),
            Some((format!("Oui, d'accord. {long}"), 21.0, 41.0))
        );
        assert_eq!(o.sources.len(), 1, "la phrase traduite garde la sienne");
    }

    #[test]
    fn a_translation_without_original_stays_written() {
        let mut o = Originals::default();
        o.translated(0, "Hello everyone, nice to see you all.", 3.0);
        let out = o.align(10.0, true);
        assert_eq!(
            out,
            [SttEvent::Original {
                id: 0,
                text: "Hello everyone, nice to see you all.".into()
            }]
        );
    }

    #[test]
    fn a_sentence_split_in_two_on_the_original_side_is_joined() {
        let mut o = Originals::default();
        o.heard("Pour l'hébergement, leur prestataire garantit", 1.0);
        // Pause de l'original : phrase coupée.
        o.heard(" 99,99 % de disponibilité.", 4.0);
        o.translated(
            0,
            "For accommodation, their provider guarantees 99.99% availability.",
            4.4,
        );
        let out = o.align(10.0, true);
        assert_eq!(
            out[0],
            SttEvent::Original {
                id: 0,
                text: "Pour l'hébergement, leur prestataire garantit 99,99 % de disponibilité."
                    .into()
            }
        );
    }
}
