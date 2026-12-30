//! Mode sollicité : la réponse « à dire », calculée d'avance après chaque fin de
//! parole de l'interlocuteur ([`Anticipation`]).

use super::replies::{Reply, ask_prompt, replies};
use super::turns::*;
use super::{RETRY_FIRST, RETRY_MAX};
use crate::transcript::{Track, Transcript, Voice};

/// Calcul d'avance : délai après la fin de parole de l'interlocuteur. La
/// détection locale date cette fin à l'instant où la parole s'arrête (la
/// pause qui la confirme retarde seulement le moment où elle est connue).
/// E1 (deux essais, 16 réponses par instant) : à 0,3 s, 9 justes (texte
/// incomplet, réponses parfois hors sujet) ; à 1 s, 16 ; à 2 s, 14 (texte
/// définitif mal reconnu). Premiers mots en ≈ 0,5 s : réponse prête ≈ 1,5 s
/// après la fin. Une piste sans détection locale (un flux traduit) attend
/// autant après l'arrivée de sa dernière phrase : la suivante, si la parole
/// continue, a commencé avant.
pub const ANTICIPATION_DELAY: f64 = 1.0;

/// Appui « attendre » : au plus tant, puis demande avec le texte du moment
/// (une fin de parole peut ne jamais recevoir de texte). Provisoire.
pub const WAIT_MAX: f64 = 3.0;

/// Sous-titres traduits : un appui dont la réplique n'a encore aucun texte
/// l'attend au plus tant (texte ≈ 3,1 s après la fin de parole en médiane,
/// 4,3 s au plus, essais du 2026-10-21 ; avant, appui perdu au bout de
/// [`WAIT_MAX`]). Provisoire.
pub const TEXT_WAIT_MAX: f64 = 10.0;

/// Appui avant que la réponse d'avance soit calculée (l'interlocuteur parle
/// encore, ou le délai n'est pas écoulé).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EarlyPress {
    /// Demande immédiate, avec le texte du moment (E1 : 9 justes sur 16).
    AskNow,
    /// Attendre la réponse d'avance, au plus [`WAIT_MAX`] (E1 : ≈ 1 s de
    /// plus, 16 justes sur 16), ou [`TEXT_WAIT_MAX`] en sous-titres traduits
    /// tant que la réplique n'a aucun texte. Choix de l'utilisateur après E1.
    #[default]
    Wait,
}

/// Demande « à dire » à envoyer.
#[derive(Debug, Clone, PartialEq)]
pub struct AskRequest {
    /// Croissant ; la réponse de la dernière demande est celle que montre
    /// l'appui suivant ([`Action::Show`]).
    pub id: u64,
    pub prompt: String,
    /// Réplique à laquelle répondre, telle qu'envoyée (la dernière de
    /// l'interlocuteur, sinon la dernière) : citée dans l'historique.
    pub about: Option<Reply>,
    /// Voulue par l'utilisateur : à l'écran dès qu'elle arrive. Une demande
    /// non voulue (calcul d'avance) est gardée pour l'appui suivant et ne
    /// remplace jamais ce qui est à l'écran.
    pub wanted: bool,
    /// Mise à jour de la réponse à l'écran (voulue aussi) : même prise de
    /// parole, son texte est devenu définitif (sous-titres traduits).
    pub update: bool,
}

/// Ce que l'appli doit faire.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Mettre à l'écran la réponse de cette demande (reçue ou en cours).
    Show(u64),
    /// Envoyer cette demande.
    Ask(AskRequest),
    /// Rien encore : la réponse viendra d'un prochain [`Anticipation::poll`].
    Wait,
    /// La dernière prise de parole de l'interlocuteur n'est pas encore
    /// transcrite : rien de juste à montrer (une réponse à une réplique
    /// précédente passerait pour celle-ci).
    NoText,
    /// Toujours rien au bout de [`WAIT_MAX`] : la dernière prise de parole n'a
    /// pas encore de texte (sous-titres traduits) ; la réponse suivra son
    /// arrivée, au plus tard [`TEXT_WAIT_MAX`] après l'appui.
    TextPending,
}

/// Mode sollicité : réponse calculée d'avance à chaque fin de parole de
/// l'interlocuteur. Une reprise de parole avant le délai annule le calcul ;
/// une reprise après rend la réponse périmée, sauf si rien de nouveau n'a été
/// transcrit (toux, bruit). Une demande en échec est refaite, avec une
/// attente croissante entre deux calculs d'avance.
#[derive(Debug)]
pub struct Anticipation {
    /// Attente après la fin d'une réplique ([`ANTICIPATION_DELAY`]).
    delay: f64,
    early: EarlyPress,
    /// Fin de réplique couverte par la dernière demande, et sa piste.
    done_for: Option<(Track, f64)>,
    /// Fin de réplique dont ce qui est à l'écran sera mis à jour : réponse
    /// tirée d'un texte provisoire (sous-titres traduits), ou échec.
    provisional_for: Option<(Track, f64)>,
    /// Dernière demande sans échec connu, et son texte.
    latest: Option<(u64, String)>,
    next_id: u64,
    /// Appui « attendre » en cours, depuis.
    waiting_since: Option<f64>,
    /// [`Action::TextPending`] déjà donnée pour cet appui.
    text_pending: bool,
    failures: u32,
    retry_at: f64,
    /// Fin de réplique de la dernière demande, refusée par le modèle.
    declined_for: Option<(Track, f64)>,
}

impl Anticipation {
    pub fn new(early: EarlyPress) -> Self {
        Self::with_delay(ANTICIPATION_DELAY, early)
    }

    fn with_delay(delay: f64, early: EarlyPress) -> Self {
        Self {
            delay,
            early,
            done_for: None,
            provisional_for: None,
            latest: None,
            next_id: 0,
            waiting_since: None,
            text_pending: false,
            failures: 0,
            retry_at: f64::NEG_INFINITY,
            declined_for: None,
        }
    }

    /// À appeler régulièrement : calcul d'avance ou fin d'une attente.
    pub fn poll(&mut self, t: &Transcript, now: f64) -> Option<Action> {
        let them = Them::of(t, self.delay);
        let quiet = !them.speaking;
        // Traduction sans texte encore (sous-titres, appli) : l'appui attend
        // le texte, et le dit au bout de WAIT_MAX.
        let translated =
            them.current.readiness == Readiness::Settled || !detects_speech(t, them.current.track);
        let text_wait = translated && !current_text(t);
        if let Some(since) = self.waiting_since
            && text_wait
            && now - since >= WAIT_MAX
            && !self.text_pending
        {
            self.text_pending = true;
            return Some(Action::TextPending);
        }
        if let Some(since) = self.waiting_since
            && now - since >= if text_wait { TEXT_WAIT_MAX } else { WAIT_MAX }
        {
            self.waiting_since = None;
            let action = self.ask(t, true);
            if quiet && action != Action::NoText {
                self.cover(t, &them);
            }
            return Some(action);
        }
        // Calcul d'avance suspendu après un échec, sauf pour qui l'attend.
        if !quiet || (now < self.retry_at && self.waiting_since.is_none()) {
            return None;
        }
        let end = them.end()?;
        if self.done_for == Some(end) || !them.current.ready(t, now) {
            return None;
        }
        self.done_for = Some(end);
        let update = self.provisional_for.take() == Some(end);
        let wanted = self.waiting_since.take().is_some();
        match self.ask(t, wanted || update) {
            // Rien de nouveau, personne n'attend : la réponse reste celle-là.
            Action::Show(_) if !wanted => None,
            Action::Ask(mut req) => {
                req.update = update && !wanted;
                Some(Action::Ask(req))
            }
            action => Some(action),
        }
    }

    /// La réponse à l'écran couvre la dernière réplique de l'interlocuteur.
    /// Sous-titres traduits : seulement si son texte est définitif ; sinon,
    /// le texte définitif la mettra à jour (essai du 2026-10-21 : appui
    /// pendant la réplique, demande sur le texte provisoire au bout de
    /// [`WAIT_MAX`], définitif arrivé 2,3 s après sans nouvelle demande).
    fn cover(&mut self, t: &Transcript, them: &Them) {
        let turn = &them.current;
        if turn.readiness == Readiness::Settled && !track_settled(t, turn.track) {
            self.provisional_for = them.end();
        } else {
            self.done_for = them.end();
        }
    }

    /// Appui de l'utilisateur à `now`.
    pub fn press(&mut self, t: &Transcript, now: f64) -> Action {
        let them = Them::of(t, self.delay);
        let quiet = !them.speaking;
        let end = them.end();
        // Un appui de plus ne repousse pas la fin de l'attente du premier.
        let waiting_since = self.waiting_since.take();
        if quiet
            && end.is_some()
            && self.done_for == end
            && let Some((id, _)) = &self.latest
        {
            return Action::Show(*id);
        }
        // Rien de nouveau depuis la dernière réponse : elle reste valable.
        let prompt = ask_prompt(&replies(t));
        if current_text(t)
            && (quiet || self.early == EarlyPress::AskNow)
            && let Some((id, p)) = &self.latest
            && *p == prompt
        {
            let id = *id;
            if quiet {
                self.cover(t, &them);
            }
            return Action::Show(id);
        }
        let coming = !quiet || (end.is_some() && self.done_for != end);
        // Calcul d'avance suspendu après un échec : rien à attendre.
        let paused = quiet && now < self.retry_at && them.current.ready(t, now);
        if self.early == EarlyPress::Wait && coming && !paused {
            self.waiting_since = waiting_since.or(Some(now));
            self.text_pending = false;
            return Action::Wait;
        }
        let action = self.ask(t, true);
        if quiet && action != Action::NoText {
            self.cover(t, &them);
        }
        action
    }

    /// Réponse de la demande `id` reçue.
    pub fn answered(&mut self, id: u64) {
        if self.latest.as_ref().is_some_and(|(l, _)| *l == id) {
            self.failures = 0;
            self.retry_at = f64::NEG_INFINITY;
            self.declined_for = None;
        }
    }

    /// Demande `id` en échec à `now` : un appui ne la montrera pas, et le
    /// calcul d'avance la refait après 5 s, puis 10, 20, 40 et 60 s au plus.
    /// `wanted` : son échec est à l'écran ; la réponse le remplacera.
    pub fn failed(&mut self, id: u64, now: f64, wanted: bool) {
        if self.latest.as_ref().is_some_and(|(l, _)| *l == id) {
            self.latest = None;
            let covered = self.done_for.take();
            if wanted && self.provisional_for.is_none() {
                self.provisional_for = covered;
            }
            self.failures += 1;
            let wait = RETRY_FIRST * 2f64.powi(self.failures as i32 - 1);
            self.retry_at = now + wait.min(RETRY_MAX);
        }
    }

    /// Demande `id` refusée par le modèle, pour ce qu'elle dit : comme un
    /// échec la première fois ; à la seconde, le calcul d'avance attend la
    /// réplique suivante. Un appui redemande toujours.
    pub fn declined(&mut self, id: u64, now: f64, wanted: bool) {
        if self.latest.as_ref().is_some_and(|(l, _)| *l == id) {
            let covered = self.done_for;
            self.failed(id, now, wanted);
            if covered.is_some() && self.declined_for == covered {
                self.done_for = covered;
            }
            self.declined_for = covered;
        }
    }

    /// Nouvelle demande, sauf si son texte est celui de la dernière, ou si la
    /// dernière prise de parole n'est pas encore transcrite.
    fn ask(&mut self, t: &Transcript, wanted: bool) -> Action {
        if !current_text(t) {
            return Action::NoText;
        }
        let all = replies(t);
        let prompt = ask_prompt(&all);
        if let Some((id, p)) = &self.latest
            && *p == prompt
        {
            return Action::Show(*id);
        }
        let id = self.next_id;
        self.next_id += 1;
        self.latest = Some((id, prompt.clone()));
        let about = all
            .iter()
            .rposition(|r| r.voice == Voice::Them)
            .or(all.len().checked_sub(1))
            .map(|i| all[i].clone());
        Action::Ask(AskRequest {
            id,
            prompt,
            about,
            wanted,
            update: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::Auto;
    use super::super::tests::{fin, partial};
    use super::*;
    use crate::stt::SttEvent;

    impl Anticipation {
        /// Demande dont la réponse montrerait l'appui suivant.
        fn latest(&self) -> Option<u64> {
            self.latest.as_ref().map(|(id, _)| *id)
        }
    }

    fn them_speaks(t: &mut Transcript, id: u64, text: &str, start: f64, end: f64) {
        t.speech(Voice::Them, true, start);
        t.apply(Voice::Them, &partial(id, text), start + 1.0);
        t.speech(Voice::Them, false, end);
    }

    /// Séance dont la voie de l'interlocuteur est traduite.
    fn translated() -> Transcript {
        let mut t = Transcript::default();
        t.open(Voice::Them, true);
        t
    }

    /// Traduction d'une appli : l'interlocuteur, sans détection de la parole.
    const FLOW: Track = Track::Flow(Voice::Them);

    fn flow_seance() -> Transcript {
        let mut t = Transcript::default();
        t.open(FLOW, true);
        t
    }

    /// Entendu en cours (vide : la phrase entendue est finie).
    fn heard(id: u64, text: &str) -> SttEvent {
        SttEvent::OriginalPartial {
            id: Some(id),
            text: text.into(),
        }
    }

    #[test]
    fn a_flow_reply_ends_with_its_last_translation() {
        // Chaîne locale : l'entendu d'une phrase s'efface à sa fin, sa
        // traduction arrive ensuite.
        let mut t = flow_seance();
        let mut a = Anticipation::with_delay(0.7, EarlyPress::AskNow);
        t.apply(FLOW, &heard(0, "What is the difference"), 1.0);
        assert!(a.poll(&t, 1.5).is_none(), "il parle");
        t.apply(FLOW, &heard(0, ""), 2.2);
        assert!(a.poll(&t, 3.0).is_none(), "traduction attendue");
        t.apply(FLOW, &fin(0, "Quelle est la différence", 0.0, 2.0), 3.1);
        // La suivante est entendue avant la fin du délai : la réplique continue.
        t.apply(FLOW, &heard(1, "between TCP and UDP?"), 3.5);
        assert!(a.poll(&t, 3.9).is_none());
        // Entendue jusqu'au bout, pas encore traduite : rien ne part, même
        // bien après la phrase d'avant.
        t.apply(FLOW, &heard(1, ""), 4.6);
        assert!(a.poll(&t, 4.9).is_none());
        t.apply(FLOW, &fin(1, "entre TCP et UDP ?", 2.2, 4.0), 5.0);
        assert!(a.poll(&t, 5.6).is_none());
        let req = asked(a.poll(&t, 5.75));
        assert!(!req.wanted);
        assert!(req.prompt.contains("TCP et UDP ?\n\nMoi demande"));
        assert!(a.poll(&t, 9.0).is_none(), "une demande par réplique");
        assert_eq!(a.press(&t, 9.5), Action::Show(req.id));
    }

    /// Appui sur une réplique entendue, pas encore traduite : la réponse à la
    /// précédente ne passe pas pour la sienne.
    #[test]
    fn a_press_before_the_translation_does_not_show_the_previous_answer() {
        let spoken = |early| {
            let mut t = flow_seance();
            let mut a = Anticipation::with_delay(0.7, early);
            t.apply(FLOW, &heard(0, "Hello everyone"), 0.5);
            t.apply(FLOW, &heard(0, ""), 1.5);
            t.apply(FLOW, &fin(0, "Bonjour à tous.", 0.0, 1.5), 2.0);
            let first = asked(a.poll(&t, 2.8));
            a.answered(first.id);
            assert_eq!(a.press(&t, 3.0), Action::Show(first.id));
            t.apply(FLOW, &heard(1, "And the"), 4.0);
            (t, a, first)
        };
        let (mut t, mut a, _) = spoken(EarlyPress::AskNow);
        assert_eq!(a.press(&t, 4.2), Action::NoText);
        // Un début de traduction suffit.
        t.apply(FLOW, &partial(1, "Et le"), 4.6);
        assert!(matches!(a.press(&t, 4.7), Action::Ask(req) if req.prompt.contains("Et le")));
        // En attente : dite au bout de 3 s, puis la réponse à cette réplique.
        let (mut t, mut a, first) = spoken(EarlyPress::Wait);
        assert_eq!(a.press(&t, 4.2), Action::Wait);
        assert!(a.poll(&t, 6.0).is_none());
        assert_eq!(a.poll(&t, 7.3), Some(Action::TextPending));
        t.apply(FLOW, &heard(1, ""), 7.5);
        t.apply(FLOW, &fin(1, "Et le calendrier ?", 3.8, 7.5), 8.0);
        let req = asked(a.poll(&t, 8.8));
        assert!(req.wanted && req.id > first.id && req.prompt.contains("calendrier"));
    }

    /// Une demande vient d'échouer : la pause des calculs d'avance ne retient
    /// pas un appui.
    #[test]
    fn a_press_does_not_wait_for_the_pause_after_a_failure() {
        let failed = || {
            let mut t = Transcript::default();
            let mut a = Anticipation::with_delay(1.0, EarlyPress::Wait);
            them_speaks(&mut t, 0, "Première question ?", 0.0, 2.0);
            t.apply(Voice::Them, &fin(0, "Première question ?", 0.0, 2.0), 2.3);
            let first = asked(a.poll(&t, 3.1));
            a.failed(first.id, 4.0, false);
            them_speaks(&mut t, 1, "Et la seconde ?", 4.5, 6.0);
            t.apply(Voice::Them, &fin(1, "Et la seconde ?", 4.5, 6.0), 6.2);
            (t, a)
        };
        let (t, mut a) = failed();
        assert_eq!(a.press(&t, 6.3), Action::Wait);
        assert!(asked(a.poll(&t, 7.05)).wanted);
        // Personne n'attend : rien avant la fin de la pause (4,0 + 5 s).
        let (t, mut a) = failed();
        assert!(a.poll(&t, 7.05).is_none());
        assert!(!asked(a.poll(&t, 9.1)).wanted);
    }

    #[test]
    fn a_flow_reply_waits_for_its_rewritten_text() {
        let mut t = flow_seance();
        let mut a = Anticipation::with_delay(0.7, EarlyPress::AskNow);
        t.apply(FLOW, &heard(0, "Is it ready"), 1.0);
        t.apply(FLOW, &heard(0, ""), 1.8);
        let rough = SttEvent::Final {
            id: 0,
            text: "Est-ce prêt".into(),
            start: Some(0.0),
            end: Some(1.5),
            provisional: true,
        };
        t.apply(FLOW, &rough, 2.0);
        assert!(a.poll(&t, 3.5).is_none(), "texte réécrit attendu");
        t.apply(FLOW, &fin(0, "Est-ce que c'est prêt ?", 0.0, 1.5), 4.0);
        assert!(a.poll(&t, 4.6).is_none());
        assert!(asked(a.poll(&t, 4.7)).prompt.contains("c'est prêt ?"));
    }

    #[test]
    fn one_request_when_the_conversation_hands_the_sound_to_the_flow() {
        // Écoute partagée : la Conversation (Silero) écrit, puis s'arrête ;
        // le flux écrit la suite.
        let mut t = flow_seance();
        let mut a = Anticipation::with_delay(0.7, EarlyPress::AskNow);
        them_speaks(&mut t, 0, "Bonjour à tous", 0.0, 2.0);
        t.apply(Voice::Them, &fin(0, "Bonjour à tous", 0.0, 2.0), 2.3);
        let first = asked(a.poll(&t, 2.8));
        // Arrêt : rien de nouveau, rien ne part.
        t.close(Voice::Them);
        for now in [3.0, 4.0, 5.0] {
            assert!(a.poll(&t, now).is_none());
        }
        t.apply(FLOW, &heard(1, "Today we will"), 6.0);
        assert!(a.poll(&t, 6.5).is_none());
        t.apply(FLOW, &heard(1, ""), 7.0);
        t.apply(FLOW, &fin(1, "Aujourd'hui nous allons", 5.5, 7.0), 7.4);
        assert!(a.poll(&t, 8.0).is_none());
        let next = asked(a.poll(&t, 8.2));
        assert!(next.id > first.id && next.prompt.contains("allons"));
        assert!(a.poll(&t, 12.0).is_none());
    }

    #[test]
    fn the_interlocutor_speaks_while_one_of_his_tracks_does() {
        // Deux sons : une appli traduite, et la Conversation sur un autre.
        let mut t = flow_seance();
        let mut a = Anticipation::with_delay(0.7, EarlyPress::AskNow);
        t.apply(FLOW, &fin(0, "Premier son.", 0.0, 1.0), 2.0);
        t.speech(Voice::Them, true, 2.2);
        assert!(a.poll(&t, 3.0).is_none(), "l'autre son parle");
        t.apply(Voice::Them, &partial(0, "Second son"), 3.2);
        t.speech(Voice::Them, false, 3.5);
        t.apply(Voice::Them, &fin(0, "Second son.", 2.2, 3.5), 3.8);
        assert!(a.poll(&t, 4.1).is_none());
        let req = asked(a.poll(&t, 4.3));
        assert!(req.prompt.contains("Premier son.") && req.prompt.contains("Second son."));
    }

    #[test]
    fn a_flow_reply_is_finished_once_translated() {
        let mut t = flow_seance();
        let mut auto = Auto::new();
        t.apply(FLOW, &fin(0, "Le budget est voté.", 0.0, 2.0), 3.0);
        t.apply(FLOW, &heard(1, "And the"), 3.4);
        assert!(auto.next(&t, 3.5).is_none(), "la réplique continue");
        t.apply(FLOW, &heard(1, ""), 4.0);
        assert!(auto.next(&t, 4.1).is_none(), "traduction attendue");
        t.apply(FLOW, &fin(1, "Et le calendrier ?", 3.0, 4.0), 4.5);
        assert!(auto.next(&t, 4.6).is_some());
    }

    #[test]
    fn a_heard_sentence_left_empty_does_not_hold_the_reply() {
        // Chaîne locale réelle : une toux entendue juste après la réplique,
        // que la reconnaissance rend vide ; sa phrase traduite vide la clôt.
        let mut t = flow_seance();
        let mut a = Anticipation::with_delay(0.7, EarlyPress::AskNow);
        let mut chain = crate::local_translation::Streaming::new();
        let mut feed = |t: &mut Transcript, event: SttEvent, now: f64| {
            let mut out: Vec<SttEvent> = chain.push(event).into_iter().collect();
            while let Some(job) = chain.next_job() {
                let fr = if job.text.is_empty() {
                    String::new()
                } else {
                    format!("FR {}", job.text)
                };
                out.extend(chain.done(&job, fr));
            }
            for e in &out {
                t.apply(FLOW, e, now);
            }
        };
        feed(&mut t, partial(0, "Hello everyone"), 0.5);
        feed(&mut t, fin(0, "Hello everyone.", 0.0, 2.0), 2.0);
        feed(&mut t, partial(1, "hm"), 2.4);
        assert!(a.poll(&t, 2.75).is_none(), "il parle");
        feed(&mut t, fin(1, "", 2.3, 2.6), 2.8);
        assert!(a.poll(&t, 3.4).is_none());
        let req = asked(a.poll(&t, 3.6));
        assert!(req.prompt.contains("Hello everyone."));
        for now in [5.0, 30.0] {
            assert!(a.poll(&t, now).is_none(), "une demande par réplique");
        }
    }

    #[test]
    fn one_request_when_the_flow_hands_the_sound_to_the_conversation() {
        // Écoute partagée : l'assistant lancé sur la traduction, puis la
        // Conversation démarre en pleine phrase ; la phrase garde son
        // écrivain (le flux), les suivantes sont à la Conversation.
        let mut t = flow_seance();
        let mut a = Anticipation::with_delay(0.7, EarlyPress::AskNow);
        t.apply(FLOW, &fin(0, "Bonjour à tous.", 0.0, 2.0), 2.3);
        let first = asked(a.poll(&t, 3.1));
        t.apply(FLOW, &heard(1, "Today we"), 4.0);
        t.speech(Voice::Them, true, 4.5);
        assert!(a.poll(&t, 4.6).is_none());
        t.apply(FLOW, &heard(1, ""), 4.8);
        t.apply(FLOW, &fin(1, "Aujourd'hui nous", 3.5, 4.8), 5.2);
        t.apply(Voice::Them, &partial(0, "will talk"), 5.5);
        t.speech(Voice::Them, false, 6.0);
        assert!(a.poll(&t, 6.2).is_none(), "la Conversation vient de finir");
        t.apply(
            Voice::Them,
            &fin(0, "will talk about the budget.", 4.5, 6.0),
            6.4,
        );
        assert!(a.poll(&t, 6.6).is_none());
        let next = asked(a.poll(&t, 6.8));
        assert!(next.id > first.id);
        assert!(next.prompt.contains("Aujourd'hui nous") && next.prompt.contains("budget."));
        assert!(a.poll(&t, 12.0).is_none());
    }

    fn asked(action: Option<Action>) -> AskRequest {
        match action {
            Some(Action::Ask(req)) => req,
            other => panic!("demande attendue : {other:?}"),
        }
    }

    #[test]
    fn a_request_quotes_the_reply_it_answers() {
        let mut t = Transcript::default();
        let mut a = Anticipation::with_delay(0.7, EarlyPress::AskNow);
        them_speaks(&mut t, 0, "Tu sais ce que ça veut dire ?", 0.0, 2.0);
        // Moi a parlé ensuite : la demande répond quand même à l'interlocuteur.
        t.speech(Voice::Me, true, 2.5);
        t.apply(Voice::Me, &partial(0, "Euh"), 3.0);
        t.speech(Voice::Me, false, 3.2);
        let about = asked(Some(a.press(&t, 4.0))).about.expect("réplique citée");
        assert_eq!(
            (about.voice, about.text.as_str()),
            (Voice::Them, "Tu sais ce que ça veut dire ?")
        );
    }

    #[test]
    fn anticipation_waits_for_the_delay_and_is_cancelled_by_new_speech() {
        let mut t = Transcript::default();
        let mut a = Anticipation::with_delay(0.7, EarlyPress::AskNow);
        them_speaks(&mut t, 0, "Quelle est la différence entre TCP", 0.0, 3.0);
        assert!(a.poll(&t, 3.6).is_none());
        // Reprise avant le délai : rien ne part.
        t.speech(Voice::Them, true, 3.65);
        assert!(a.poll(&t, 3.7).is_none());
        t.apply(
            Voice::Them,
            &fin(0, "Quelle est la différence entre TCP", 0.0, 3.0),
            4.5,
        );
        t.apply(Voice::Them, &partial(1, "et UDP ?"), 4.6);
        t.speech(Voice::Them, false, 5.0);
        assert!(a.poll(&t, 5.65).is_none());
        let req = asked(a.poll(&t, 5.75));
        assert!(!req.wanted);
        assert!(req.prompt.contains("TCP et UDP ?\n\nMoi demande"));
        // Une seule demande par fin de parole.
        assert!(a.poll(&t, 6.0).is_none());
        assert_eq!(a.press(&t, 6.5), Action::Show(req.id));
        // Reprise après coup, avec du texte nouveau : la réponse est périmée.
        t.apply(Voice::Them, &fin(1, "et UDP ?", 3.65, 5.0), 6.6);
        them_speaks(&mut t, 2, "Et en pratique", 7.0, 8.0);
        t.speech(Voice::Them, true, 8.4);
        let Action::Ask(now) = a.press(&t, 8.5) else {
            panic!("demande attendue")
        };
        assert!(now.wanted && now.id > req.id);
        assert_eq!(a.latest(), Some(now.id));
    }

    /// Appli écoutée, sans détection de la parole : la phrase suivante
    /// commence avant que la précédente arrive ; la réplique n'est pas finie.
    #[test]
    fn anticipation_waits_for_the_sentence_under_way() {
        let mut t = Transcript::default();
        let mut a = Anticipation::with_delay(0.7, EarlyPress::AskNow);
        t.apply(FLOW, &partial(1, "ça fait"), 2.5);
        t.apply(FLOW, &fin(0, "On garantit 99,99 %,", 0.0, 2.0), 3.0);
        assert!(a.poll(&t, 4.0).is_none(), "il parle encore");
        t.apply(FLOW, &fin(1, "ça fait combien ?", 2.0, 4.0), 5.0);
        assert!(asked(a.poll(&t, 5.8)).prompt.contains("combien ?"));
    }

    #[test]
    fn anticipation_needs_some_text() {
        let mut t = Transcript::default();
        let mut a = Anticipation::with_delay(0.7, EarlyPress::AskNow);
        t.speech(Voice::Them, true, 0.0);
        t.speech(Voice::Them, false, 2.0);
        assert!(a.poll(&t, 3.0).is_none(), "pas encore de texte");
        t.apply(Voice::Them, &fin(0, "Ça te va ?", 0.0, 2.0), 3.4);
        asked(a.poll(&t, 3.5));
    }

    #[test]
    fn settled_readiness_waits_for_the_final_text() {
        let mut t = translated();
        let mut a = Anticipation::new(EarlyPress::AskNow);
        t.speech(Voice::Them, true, 0.0);
        t.speech(Voice::Them, false, 3.0);
        // Traduction : le texte suit la parole de plusieurs secondes.
        t.apply(Voice::Them, &partial(0, "Good question."), 4.0);
        assert!(a.poll(&t, 5.0).is_none());
        // 1ʳᵉ phrase finie après la fin de parole, la 2ᵉ pas encore commencée.
        t.apply(Voice::Them, &fin(0, "Good question.", 0.0, 1.2), 5.5);
        assert!(a.poll(&t, 5.6).is_none());
        t.apply(
            Voice::Them,
            &fin(1, "What is the difference?", 1.4, 3.0),
            6.2,
        );
        assert!(asked(a.poll(&t, 6.3)).prompt.contains("difference?"));
    }

    /// Essai du 2026-10-21 (traduit) : appui pendant la 2ᵉ phrase, demande
    /// sur le texte provisoire au bout de [`WAIT_MAX`], définitif plus tard.
    fn answer_on_provisional_text() -> (Transcript, Anticipation, AskRequest) {
        let mut t = translated();
        let mut a = Anticipation::new(EarlyPress::Wait);
        t.speech(Voice::Them, true, 0.0);
        t.speech(Voice::Them, false, 2.0);
        t.speech(Voice::Them, true, 2.3);
        assert_eq!(a.press(&t, 4.0), Action::Wait);
        t.apply(
            Voice::Them,
            &fin(0, "The client wants us to respect the budget.", 0.0, 2.0),
            5.0,
        );
        t.speech(Voice::Them, false, 5.0);
        t.apply(Voice::Them, &partial(1, "By the way, the budget came"), 6.0);
        let shown = asked(a.poll(&t, 7.0));
        assert!(shown.wanted && !shown.update);
        assert!(shown.prompt.contains("the budget came\n\nMoi demande"));
        assert!(a.poll(&t, 7.5).is_none(), "définitif attendu");
        // Nouvel appui : la même réponse, toujours sur le texte provisoire.
        assert_eq!(a.press(&t, 7.8), Action::Show(shown.id));
        (t, a, shown)
    }

    #[test]
    fn an_answer_on_provisional_translated_text_is_updated() {
        let (mut t, mut a, shown) = answer_on_provisional_text();
        t.apply(
            Voice::Them,
            &fin(
                1,
                "By the way, the budget came into effect in 2020, right?",
                2.3,
                5.0,
            ),
            8.3,
        );
        let update = asked(a.poll(&t, 8.4));
        assert!(update.wanted && update.update && update.id > shown.id);
        assert!(update.prompt.contains("2020, right?\n\nMoi demande"));
        assert!(a.poll(&t, 9.0).is_none(), "une seule mise à jour");
        assert_eq!(a.press(&t, 9.5), Action::Show(update.id));
    }

    #[test]
    fn an_unchanged_final_text_keeps_the_answer() {
        let (mut t, mut a, shown) = answer_on_provisional_text();
        t.apply(
            Voice::Them,
            &fin(1, "By the way, the budget came", 2.3, 5.0),
            8.3,
        );
        assert!(a.poll(&t, 8.4).is_none());
        assert_eq!(a.press(&t, 9.5), Action::Show(shown.id));
        // Le calcul suivant (nouvelle réplique) n'est pas une mise à jour.
        them_speaks(&mut t, 2, "Right?", 10.0, 11.0);
        t.apply(Voice::Them, &fin(2, "Right?", 10.0, 11.0), 13.0);
        let next = asked(a.poll(&t, 13.1));
        assert!(!next.wanted && !next.update);
    }

    #[test]
    fn an_early_press_asks_now_or_waits() {
        let mut t = Transcript::default();
        them_speaks(&mut t, 0, "Le RGPD est entré en application en", 0.0, 3.0);
        // Appui à +0,3 s, avant le délai.
        let mut now = Anticipation::with_delay(0.7, EarlyPress::AskNow);
        let Action::Ask(req) = now.press(&t, 3.3) else {
            panic!("demande attendue")
        };
        assert!(req.wanted);
        // La fin de parole est couverte : pas de 2ᵉ demande d'avance.
        assert!(now.poll(&t, 3.75).is_none());
        assert_eq!(now.press(&t, 4.0), Action::Show(req.id));

        let mut wait = Anticipation::with_delay(0.7, EarlyPress::Wait);
        assert_eq!(wait.press(&t, 3.3), Action::Wait);
        assert!(wait.poll(&t, 3.65).is_none());
        assert!(asked(wait.poll(&t, 3.75)).wanted);
        // Rien à attendre (l'interlocuteur n'a pas parlé) : demande immédiate.
        let mut idle = Anticipation::new(EarlyPress::Wait);
        assert!(matches!(idle.press(&translated(), 1.0), Action::Ask(_)));
    }

    #[test]
    fn waiting_is_bounded() {
        let mut t = Transcript::default();
        let mut a = Anticipation::with_delay(0.7, EarlyPress::Wait);
        t.speech(Voice::Them, true, 0.0);
        t.apply(Voice::Them, &partial(0, "Et donc, pour le budget"), 1.0);
        // Il parle toujours : l'appui attend, au plus 3 s.
        assert_eq!(a.press(&t, 10.0), Action::Wait);
        assert!(a.poll(&t, 12.9).is_none());
        let req = asked(a.poll(&t, 13.0));
        assert!(req.wanted && req.prompt.contains("pour le budget"));
        assert!(a.poll(&t, 20.0).is_none());
    }

    /// Appuyer encore n'éloigne pas la réponse.
    #[test]
    fn pressing_again_does_not_wait_longer() {
        let mut t = Transcript::default();
        let mut a = Anticipation::with_delay(0.7, EarlyPress::Wait);
        t.speech(Voice::Them, true, 0.0);
        t.apply(Voice::Them, &partial(0, "Et donc, pour le budget"), 1.0);
        assert_eq!(a.press(&t, 10.0), Action::Wait);
        assert_eq!(a.press(&t, 12.0), Action::Wait);
        assert!(asked(a.poll(&t, 13.0)).wanted);
    }

    /// Appui pendant une toux, puis encore : la réponse montrée une fois ne
    /// l'est pas de nouveau, ce qui la cacherait.
    #[test]
    fn a_shown_answer_ends_the_wait() {
        let mut t = Transcript::default();
        let mut a = Anticipation::new(EarlyPress::Wait);
        them_speaks(&mut t, 0, "Tu viens demain ?", 0.0, 3.0);
        t.apply(Voice::Them, &fin(0, "Tu viens demain ?", 0.0, 3.0), 3.5);
        let req = asked(a.poll(&t, 4.0));
        t.speech(Voice::Them, true, 6.0);
        assert_eq!(a.press(&t, 6.1), Action::Wait);
        t.speech(Voice::Them, false, 6.3);
        t.apply(Voice::Them, &fin(1, "", 6.0, 6.3), 6.5);
        assert_eq!(a.press(&t, 6.8), Action::Show(req.id));
        assert_eq!(a.poll(&t, 9.2), None);
    }

    /// Un échec suspend le calcul d'avance : l'appui demande aussitôt.
    #[test]
    fn a_press_after_a_failure_asks_at_once() {
        let mut t = Transcript::default();
        let mut a = Anticipation::new(EarlyPress::Wait);
        them_speaks(&mut t, 0, "Tu viens demain ?", 0.0, 3.0);
        let first = asked(a.poll(&t, 4.0));
        a.failed(first.id, 4.5, false);
        assert!(asked(Some(a.press(&t, 5.0))).wanted);
        // L'interlocuteur reparle : sa phrase est attendue.
        t.speech(Voice::Them, true, 5.5);
        assert_eq!(a.press(&t, 6.0), Action::Wait);
    }

    /// Refusée deux fois, la même réponse n'est plus calculée d'avance ; un
    /// appui et la réplique suivante la redemandent.
    #[test]
    fn a_declined_answer_waits_for_the_next_reply() {
        let mut t = Transcript::default();
        let mut a = Anticipation::new(EarlyPress::Wait);
        them_speaks(&mut t, 0, "Tu viens demain ?", 0.0, 3.0);
        for now in [4.0, 10.0] {
            let req = asked(a.poll(&t, now));
            a.declined(req.id, now, false);
        }
        for now in [30.0, 100.0, 1000.0] {
            assert_eq!(a.poll(&t, now), None);
        }
        let req = asked(Some(a.press(&t, 1001.0)));
        a.declined(req.id, 1002.0, true);
        assert_eq!(a.poll(&t, 2000.0), None);
        t.apply(Voice::Them, &fin(0, "Tu viens demain ?", 0.0, 3.0), 2000.5);
        them_speaks(&mut t, 1, "Et Paul ?", 2001.0, 2002.0);
        asked(a.poll(&t, 2100.0));
    }

    /// Le service répond de nouveau : la réplique suivante est préparée.
    #[test]
    fn an_answer_ends_the_pause_after_failures() {
        let mut t = Transcript::default();
        let mut a = Anticipation::new(EarlyPress::AskNow);
        them_speaks(&mut t, 0, "Tu viens demain ?", 0.0, 3.0);
        for now in [4.0, 10.0, 25.0, 50.0] {
            let req = asked(a.poll(&t, now));
            a.failed(req.id, now, false);
        }
        let req = asked(Some(a.press(&t, 55.0)));
        a.answered(req.id);
        t.apply(Voice::Them, &fin(0, "Tu viens demain ?", 0.0, 3.0), 55.5);
        them_speaks(&mut t, 1, "Et Paul ?", 56.0, 57.0);
        asked(a.poll(&t, 58.0));
    }

    /// Une demande voulue a échoué : la reprise remplace l'erreur à l'écran.
    #[test]
    fn a_retry_replaces_the_error_on_screen() {
        let mut t = Transcript::default();
        let mut a = Anticipation::new(EarlyPress::Wait);
        them_speaks(&mut t, 0, "Tu viens demain ?", 0.0, 3.0);
        assert_eq!(a.press(&t, 60.0), Action::Wait);
        let req = asked(a.poll(&t, 60.0));
        assert!(req.wanted);
        a.failed(req.id, 61.0, true);
        assert!(a.poll(&t, 65.9).is_none());
        let retry = asked(a.poll(&t, 66.0));
        assert!(retry.wanted && retry.update);
        // Une nouvelle réplique entre-temps : demande ordinaire.
        a.failed(retry.id, 67.0, true);
        t.apply(Voice::Them, &fin(0, "Tu viens demain ?", 0.0, 3.0), 67.5);
        them_speaks(&mut t, 1, "Et Paul ?", 68.0, 69.0);
        let next = asked(a.poll(&t, 80.0));
        assert!(!next.wanted && !next.update);
    }

    #[test]
    fn a_translated_press_waits_for_the_text() {
        // Essai du 2026-10-21 : appui 2 s après la fin, texte traduit arrivé
        // plus de 3 s après l'appui ; avant, « pas encore transcrite » et appui
        // perdu.
        let mut t = translated();
        let mut a = Anticipation::new(EarlyPress::Wait);
        t.speech(Voice::Them, true, 0.0);
        t.speech(Voice::Them, false, 2.0);
        assert_eq!(a.press(&t, 4.0), Action::Wait);
        assert!(a.poll(&t, 6.9).is_none());
        // Pas de texte au bout de 3 s : l'appui attend, et le dit une fois.
        assert_eq!(a.poll(&t, 7.0), Some(Action::TextPending));
        assert!(a.poll(&t, 7.1).is_none());
        t.apply(
            Voice::Them,
            &fin(0, "Do you know what that means?", 0.0, 2.0),
            7.5,
        );
        let req = asked(a.poll(&t, 7.6));
        assert!(req.wanted && !req.update);
        // Aucun texte du tout : fin de l'attente au bout de TEXT_WAIT_MAX.
        t.speech(Voice::Them, true, 10.0);
        t.speech(Voice::Them, false, 11.0);
        assert_eq!(a.press(&t, 12.0), Action::Wait);
        assert_eq!(a.poll(&t, 15.0), Some(Action::TextPending));
        assert!(a.poll(&t, 21.9).is_none());
        assert_eq!(a.poll(&t, 22.0), Some(Action::NoText));
    }

    #[test]
    fn a_noise_without_text_keeps_the_answer() {
        for early in [EarlyPress::AskNow, EarlyPress::Wait] {
            let mut t = Transcript::default();
            let mut a = Anticipation::with_delay(0.7, early);
            them_speaks(&mut t, 0, "Tu crois que c'est bon ?", 0.0, 3.0);
            let req = asked(a.poll(&t, 4.0));
            t.apply(
                Voice::Them,
                &fin(0, "Tu crois que c'est bon ?", 0.0, 3.0),
                4.8,
            );
            // Toux : une fin de parole, transcrite sans texte.
            t.speech(Voice::Them, true, 5.0);
            t.speech(Voice::Them, false, 5.4);
            t.apply(Voice::Them, &fin(1, "", 5.0, 5.4), 6.5);
            assert!(a.poll(&t, 7.0).is_none());
            assert_eq!(a.press(&t, 7.5), Action::Show(req.id), "{early:?}");
        }
    }

    /// Un mot trop court pour la détection de la parole, que le moteur écrit :
    /// la réponse à la réplique d'avant ne passe pas pour la sienne.
    #[test]
    fn a_word_too_short_to_be_detected_is_a_new_reply() {
        let mut t = Transcript::default();
        let mut a = Anticipation::with_delay(1.0, EarlyPress::AskNow);
        them_speaks(&mut t, 0, "On se voit lundi ?", 0.0, 2.0);
        t.apply(Voice::Them, &fin(0, "On se voit lundi ?", 0.0, 2.0), 2.5);
        let first = asked(a.poll(&t, 3.1));
        a.answered(first.id);
        // Une toux, écrite par personne, ne change rien.
        t.apply(Voice::Them, &fin(1, "", 4.0, 4.2), 4.8);
        assert_eq!(a.press(&t, 5.0), Action::Show(first.id));
        t.apply(Voice::Them, &fin(2, "Non.", 6.0, 6.2), 6.8);
        let pressed = a.press(&t, 7.0);
        assert!(
            matches!(&pressed, Action::Ask(req) if req.prompt.contains("Non.")),
            "{pressed:?}"
        );
        // Calculée d'avance sans appui, une seule fois.
        let mut a = Anticipation::with_delay(1.0, EarlyPress::AskNow);
        (a.done_for, a.latest) = (Some((Track::Conversation(Voice::Them), 2.0)), None);
        assert!(a.poll(&t, 7.1).is_none(), "délai après sa fin");
        let req = asked(a.poll(&t, 7.3));
        assert!(req.prompt.contains("Non."));
        assert!(a.poll(&t, 9.0).is_none());
    }

    /// Cohere réécrit ce mot, coupé entre deux voix : le même texte ne se
    /// redemande pas, et la réponse reste celle-là.
    #[test]
    fn a_rewritten_short_word_is_not_asked_again() {
        let mut t = Transcript::default();
        let mut a = Anticipation::with_delay(1.0, EarlyPress::AskNow);
        them_speaks(&mut t, 0, "On se voit lundi ?", 0.0, 2.0);
        t.apply(Voice::Them, &fin(0, "On se voit lundi ?", 0.0, 2.0), 2.5);
        let provisional = SttEvent::Final {
            id: 1,
            text: "Non.".into(),
            start: Some(6.0),
            end: Some(6.6),
            provisional: true,
        };
        t.apply(Voice::Them, &provisional, 6.9);
        let first = asked(a.poll(&t, 7.7));
        t.apply(Voice::Them, &fin(1, "Non !", 6.0, 6.2), 8.0);
        t.apply(Voice::Them, &fin(2, "", 6.2, 6.6), 8.0);
        assert!(a.poll(&t, 9.0).is_none());
        assert_eq!(a.press(&t, 9.5), Action::Show(first.id));
    }

    #[test]
    fn a_lagging_transcription_never_answers_an_older_reply() {
        for early in [EarlyPress::AskNow, EarlyPress::Wait] {
            let mut t = Transcript::default();
            let mut a = Anticipation::with_delay(0.7, early);
            them_speaks(&mut t, 0, "Quelle heure est-il ?", 0.0, 2.0);
            t.apply(Voice::Them, &fin(0, "Quelle heure est-il ?", 0.0, 2.0), 3.0);
            asked(a.poll(&t, 3.1));
            // Réplique suivante : la transcription reste muette (Gemini bloqué).
            t.speech(Voice::Them, true, 5.0);
            t.speech(Voice::Them, false, 8.0);
            assert!(a.poll(&t, 9.0).is_none());
            match early {
                EarlyPress::AskNow => assert_eq!(a.press(&t, 9.5), Action::NoText),
                EarlyPress::Wait => {
                    assert_eq!(a.press(&t, 9.5), Action::Wait);
                    assert_eq!(a.poll(&t, 12.5), Some(Action::NoText));
                }
            }
            // Encore une prise de parole : le texte provisoire qui arrive est
            // celui d'une plus ancienne, il ne compte pas.
            t.speech(Voice::Them, true, 13.0);
            t.speech(Voice::Them, false, 15.0);
            t.apply(Voice::Them, &partial(1, "Et le budget"), 15.5);
            assert!(a.poll(&t, 16.5).is_none());
            // Les textes arrivent : réponse d'avance pour la dernière réplique.
            t.apply(Voice::Them, &fin(1, "Et le budget ?", 5.0, 8.0), 17.0);
            t.apply(
                Voice::Them,
                &fin(2, "On en parle demain ?", 13.0, 15.0),
                17.5,
            );
            let req = asked(a.poll(&t, 17.6));
            assert!(
                req.prompt.contains("On en parle demain ?\n\nMoi demande"),
                "{early:?}"
            );
        }
    }

    #[test]
    fn a_failed_anticipation_is_never_shown_and_is_retried() {
        let mut t = Transcript::default();
        let mut a = Anticipation::with_delay(0.7, EarlyPress::AskNow);
        them_speaks(&mut t, 0, "Combien de temps de panne par an ?", 0.0, 3.0);
        let first = asked(a.poll(&t, 3.75));
        a.failed(first.id, 4.0, false);
        assert_eq!(a.latest(), None);
        // Nouvel essai d'avance après 5 s, pas avant.
        assert!(a.poll(&t, 8.95).is_none());
        let second = asked(a.poll(&t, 9.05));
        assert!(second.id > first.id);
        a.failed(second.id, 9.5, false);
        // Appui : jamais la réponse ratée, une nouvelle demande.
        let Action::Ask(third) = a.press(&t, 10.0) else {
            panic!("demande attendue")
        };
        assert!(third.wanted);
        // Un échec d'une demande dépassée ne change rien.
        a.failed(first.id, 10.5, false);
        assert_eq!(a.latest(), Some(third.id));
        a.answered(third.id);
        assert_eq!(a.press(&t, 11.0), Action::Show(third.id));
    }

    #[test]
    fn an_anticipation_never_replaces_what_is_on_screen() {
        let mut t = Transcript::default();
        let mut a = Anticipation::with_delay(0.7, EarlyPress::AskNow);
        t.speech(Voice::Them, true, 0.0);
        t.apply(Voice::Them, &partial(0, "Le RGPD est entré"), 1.0);
        // Appui pendant qu'il parle : demande voulue, à l'écran.
        let Action::Ask(shown) = a.press(&t, 2.0) else {
            panic!("demande attendue")
        };
        assert!(shown.wanted);
        t.apply(
            Voice::Them,
            &partial(0, "Le RGPD est entré en application en 2020, non ?"),
            3.0,
        );
        t.speech(Voice::Them, false, 3.5);
        // Le calcul d'avance qui suit n'est pas voulu : gardé pour l'appui suivant.
        let later = asked(a.poll(&t, 4.25));
        assert!(!later.wanted);
        assert_eq!(a.press(&t, 6.0), Action::Show(later.id));
    }
}
