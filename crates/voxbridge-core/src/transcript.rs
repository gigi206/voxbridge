//! Transcription d'une conversation (sous-titres, assistant) : deux voies,
//! l'interlocuteur (son d'une application) et moi (micro), chacune transcrite
//! par son moteur. Tout est rapporté à l'horloge de la session (secondes depuis
//! son démarrage) ; les segments sont rangés par début de parole, les deux
//! voies entremêlées.
//!
//! Les fins d'énoncé du moteur Gemini tombent ≈ 1,5 s après la vraie fin
//! (spike S-i) : une détection locale de la parole donne des fins plus justes
//! ([`Transcript::speech`]), retenues pour borner les segments.

use crate::stt::SttEvent;

/// Voie de la conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Voice {
    /// L'interlocuteur : son de l'application choisie.
    Them,
    /// L'utilisateur : son micro.
    Me,
}

impl Voice {
    pub const ALL: [Voice; 2] = [Voice::Them, Voice::Me];

    pub fn label(self) -> &'static str {
        match self {
            Voice::Them => "Interlocuteur",
            Voice::Me => "Moi",
        }
    }

    fn index(self) -> usize {
        match self {
            Voice::Them => 0,
            Voice::Me => 1,
        }
    }
}

/// Segment (énoncé) transcrit.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub voice: Voice,
    /// Identifiant donné par le moteur de la voie.
    pub id: u64,
    /// Bornes sur l'horloge de la session, si elles sont connues.
    pub start: Option<f64>,
    pub end: Option<f64>,
    pub text: String,
    /// Un texte plus juste suivra (hybride local : Nemotron puis Cohere).
    pub provisional: bool,
    /// Arrivée du dernier texte (horloge de la session).
    pub arrived: f64,
}

impl Entry {
    /// Instant qui range le segment : son début, sinon son arrivée.
    pub fn at(&self) -> f64 {
        self.start.unwrap_or(self.arrived)
    }
}

/// Texte provisoire de la phrase en cours d'une voie.
#[derive(Debug, Clone, PartialEq)]
pub struct Partial {
    pub id: u64,
    pub text: String,
    /// Arrivée de ce texte (horloge de la session).
    pub arrived: f64,
}

/// Fins de parole locales gardées par voie (de quoi borner les segments récents).
const KEPT_ENDS: usize = 64;
/// Une fin locale est retenue si elle tombe au plus tant avant la fin du
/// moteur (Gemini : ≈ 1,5 s de retard mesuré, marge comprise).
const END_LAG_MAX: f64 = 3.0;

#[derive(Debug, Default)]
struct Lane {
    /// Début du flux de la voie sur l'horloge de la session.
    origin: f64,
    partial: Option<Partial>,
    speaking_since: Option<f64>,
    ends: Vec<f64>,
}

#[derive(Debug, Default)]
pub struct Transcript {
    entries: Vec<Entry>,
    lanes: [Lane; 2],
}

impl Transcript {
    pub fn new() -> Self {
        Self::default()
    }

    /// Début du flux de `voice` sur l'horloge de la session : les bornes
    /// données par son moteur (temps du flux) y sont décalées.
    pub fn set_origin(&mut self, voice: Voice, origin: f64) {
        self.lanes[voice.index()].origin = origin;
    }

    /// Applique un événement du moteur de `voice`, arrivé à `now`.
    pub fn apply(&mut self, voice: Voice, event: &SttEvent, now: f64) {
        let lane = &mut self.lanes[voice.index()];
        match event {
            SttEvent::Partial { id, text } => {
                lane.partial = Some(Partial {
                    id: *id,
                    text: text.clone(),
                    arrived: now,
                });
            }
            SttEvent::Final {
                id,
                text,
                start,
                end,
                provisional,
            } => {
                if lane.partial.as_ref().is_some_and(|p| p.id == *id) {
                    lane.partial = None;
                }
                let start = start.map(|s| s + lane.origin);
                let end = end.map(|e| refine_end(start, e + lane.origin, &lane.ends));
                let entry = Entry {
                    voice,
                    id: *id,
                    start,
                    end,
                    text: text.clone(),
                    provisional: *provisional,
                    arrived: now,
                };
                self.upsert(entry);
            }
            SttEvent::Notice(_) | SttEvent::Failed(_) => {}
        }
    }

    /// Détection locale de la parole de `voice` : début (`true`) ou fin à `at`.
    pub fn speech(&mut self, voice: Voice, started: bool, at: f64) {
        let lane = &mut self.lanes[voice.index()];
        if started {
            lane.speaking_since.get_or_insert(at);
        } else if lane.speaking_since.take().is_some() {
            lane.ends.push(at);
            if lane.ends.len() > KEPT_ENDS {
                lane.ends.remove(0);
            }
        }
    }

    /// `voice` parle en ce moment (détection locale) : depuis quand.
    pub fn speaking(&self, voice: Voice) -> Option<f64> {
        self.lanes[voice.index()].speaking_since
    }

    /// Dernière fin de parole de `voice` (détection locale).
    pub fn last_speech_end(&self, voice: Voice) -> Option<f64> {
        self.lanes[voice.index()].ends.last().copied()
    }

    pub fn partial(&self, voice: Voice) -> Option<&Partial> {
        self.lanes[voice.index()].partial.as_ref()
    }

    /// Segments rangés par début de parole.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.lanes.iter().all(|l| l.partial.is_none())
    }

    /// Remplace le segment de même voie et même id, ou l'insère à son rang.
    fn upsert(&mut self, entry: Entry) {
        if let Some(i) = self
            .entries
            .iter()
            .position(|e| e.voice == entry.voice && e.id == entry.id)
        {
            self.entries.remove(i);
        }
        let at = entry.at();
        let i = self.entries.partition_point(|e| e.at() <= at);
        self.entries.insert(i, entry);
    }

    /// Sous-titres au format SubRip.
    pub fn to_srt(&self) -> String {
        let mut out = String::new();
        for (n, e) in self
            .entries
            .iter()
            .filter(|e| !e.text.is_empty())
            .enumerate()
        {
            let start = e.start.unwrap_or((e.arrived - 2.0).max(0.0));
            let end = e.end.unwrap_or(e.arrived).max(start + 0.5);
            out.push_str(&format!(
                "{}\n{} --> {}\n{} : {}\n\n",
                n + 1,
                srt_time(start),
                srt_time(end),
                e.voice.label(),
                e.text
            ));
        }
        out
    }

    /// Texte brut : une ligne par segment, heure de la session en tête.
    pub fn to_text(&self) -> String {
        self.entries
            .iter()
            .filter(|e| !e.text.is_empty())
            .map(|e| format!("[{}] {} : {}\n", clock(e.at()), e.voice.label(), e.text))
            .collect()
    }
}

/// Fin d'un segment : la dernière fin de parole locale comprise entre son
/// début et la fin donnée par le moteur (au plus [`END_LAG_MAX`] avant),
/// sinon celle du moteur.
fn refine_end(start: Option<f64>, engine_end: f64, ends: &[f64]) -> f64 {
    ends.iter()
        .copied()
        .filter(|&l| l <= engine_end + 0.05 && l >= engine_end - END_LAG_MAX)
        .filter(|&l| start.is_none_or(|s| l > s))
        .fold(None, |best: Option<f64>, l| {
            Some(best.map_or(l, |b| b.max(l)))
        })
        .unwrap_or(engine_end)
}

fn srt_time(t: f64) -> String {
    let ms = (t.max(0.0) * 1000.0).round() as u64;
    format!(
        "{:02}:{:02}:{:02},{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

fn clock(t: f64) -> String {
    let s = t.max(0.0) as u64;
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fin(id: u64, text: &str, start: f64, end: f64) -> SttEvent {
        SttEvent::Final {
            id,
            text: text.into(),
            start: Some(start),
            end: Some(end),
            provisional: false,
        }
    }

    #[test]
    fn voices_are_interleaved_by_start_and_partials_replaced() {
        let mut t = Transcript::new();
        t.apply(
            Voice::Them,
            &SttEvent::Partial {
                id: 0,
                text: "Salut".into(),
            },
            1.0,
        );
        assert_eq!(t.partial(Voice::Them).unwrap().text, "Salut");
        assert!(!t.is_empty());
        t.apply(Voice::Them, &fin(0, "Salut, ça va ?", 0.5, 2.0), 3.5);
        assert!(t.partial(Voice::Them).is_none());
        // Réponse de Moi, arrivée avant une phrase de l'interlocuteur commencée plus tôt.
        t.apply(Voice::Me, &fin(0, "Oui.", 4.0, 4.6), 5.2);
        t.apply(Voice::Them, &fin(1, "Et toi ?", 2.5, 3.6), 6.0);
        let order: Vec<&str> = t.entries().iter().map(|e| e.text.as_str()).collect();
        assert_eq!(order, ["Salut, ça va ?", "Et toi ?", "Oui."]);
        // Même id sur deux voies : deux segments distincts.
        assert_eq!(t.entries().iter().filter(|e| e.id == 0).count(), 2);
    }

    #[test]
    fn provisional_text_is_replaced_in_place() {
        let mut t = Transcript::new();
        let mut first = fin(3, "la tour est fait", 10.0, 12.0);
        if let SttEvent::Final { provisional, .. } = &mut first {
            *provisional = true;
        }
        t.apply(Voice::Them, &first, 12.5);
        t.apply(Voice::Them, &fin(3, "la tour Eiffel", 10.0, 12.0), 13.4);
        assert_eq!(t.entries().len(), 1);
        assert_eq!(t.entries()[0].text, "la tour Eiffel");
        assert!(!t.entries()[0].provisional);
    }

    #[test]
    fn stream_times_are_shifted_to_the_session_clock() {
        let mut t = Transcript::new();
        t.set_origin(Voice::Me, 0.25);
        t.apply(Voice::Me, &fin(0, "Bonjour", 1.0, 2.0), 3.0);
        assert_eq!(t.entries()[0].start, Some(1.25));
        assert_eq!(t.entries()[0].end, Some(2.25));
    }

    #[test]
    fn local_speech_end_corrects_a_late_engine_end() {
        let mut t = Transcript::new();
        t.speech(Voice::Them, true, 0.4);
        assert_eq!(t.speaking(Voice::Them), Some(0.4));
        t.speech(Voice::Them, false, 8.5);
        assert_eq!(t.speaking(Voice::Them), None);
        assert_eq!(t.last_speech_end(Voice::Them), Some(8.5));
        // Gemini : fin déclarée 1,5 s après la vraie fin.
        t.apply(Voice::Them, &fin(0, "phrase", 0.5, 10.0), 10.5);
        assert_eq!(t.entries()[0].end, Some(8.5));
        // Fin locale trop ancienne (avant le début) : celle du moteur est gardée.
        t.apply(Voice::Them, &fin(1, "autre", 20.0, 22.0), 22.4);
        assert_eq!(t.entries()[1].end, Some(22.0));
        // Fin de parole sans début connu : ignorée.
        t.speech(Voice::Me, false, 3.0);
        assert_eq!(t.last_speech_end(Voice::Me), None);
    }

    #[test]
    fn exports_srt_and_text() {
        let mut t = Transcript::new();
        t.apply(Voice::Them, &fin(0, "Salut.", 0.5, 1.25), 2.0);
        t.apply(Voice::Me, &fin(0, "", 1.5, 1.6), 2.0);
        t.apply(
            Voice::Me,
            &SttEvent::Final {
                id: 1,
                text: "Oui.".into(),
                start: None,
                end: None,
                provisional: false,
            },
            3_725.5,
        );
        assert_eq!(
            t.to_srt(),
            "1\n00:00:00,500 --> 00:00:01,250\nInterlocuteur : Salut.\n\n\
             2\n01:02:03,500 --> 01:02:05,500\nMoi : Oui.\n\n"
        );
        assert_eq!(
            t.to_text(),
            "[00:00:00] Interlocuteur : Salut.\n[01:02:05] Moi : Oui.\n"
        );
    }
}
