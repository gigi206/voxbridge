//! État d'une chaîne : ce que la page sait de ses étapes (registre, modèles
//! qui manquent) et ce qui change quand on choisit.

use std::collections::HashMap;

use voxbridge_core::catalog::{
    self, Activity, Availability, Chain, Change, EngineId, Langs, Pick, Slot, Unrepresentable,
};
use voxbridge_core::config::Side;
use voxbridge_core::offers::State;
use voxbridge_core::usages::LocalPart;
use voxbridge_core::validate::Severity;

use super::{
    ChainState, Tile, TileKind, World, card_trouble, engine_detail, hibiki_version, next_launch,
    stage_icon, stage_name, state_text,
};
use crate::dictation::Listener;
use crate::gpu;
use crate::gui::VoxApp;
use crate::gui::local_models::{self, LocalModel};
use crate::i18n::tr;
use crate::icons;
use crate::language_names::lang_name;

impl VoxApp {
    /// Chaîne, langues, états et blocages de `activity` d'après le seul
    /// registre (sans la validation d'un flux). `app` : voie de l'appli
    /// ouverte (conversation).
    pub(in crate::gui) fn registry_state(
        &mut self,
        activity: Activity,
        app: bool,
        running: bool,
    ) -> ChainState {
        let chain = self.chain(activity);
        let langs = catalog::langs(&self.cfg, activity);
        let world = self.world(activity, &langs);
        let steps = catalog::active(activity, &chain, &langs, app);
        let mut states = world.with(|cx| catalog::check_chain(activity, &steps, &langs, cx));
        for (step, state) in steps.iter().zip(&mut states) {
            if catalog::idle(&self.cfg, activity, step.slot) {
                *state = Availability::Ready;
            }
        }
        // La correction et la traduction de la dictée n'empêchent rien : sans
        // elles, le texte est écrit tel que reconnu (la page le dit).
        let (gating, gating_states): (Vec<catalog::Step>, Vec<Availability>) = steps
            .iter()
            .cloned()
            .zip(states.iter().cloned())
            .filter(|(s, _)| !(activity == Activity::Dictation && activity.can_turn_off(s.slot)))
            .unzip();
        let missing = self.missing_models(activity, &gating, &gating_states);
        // Le premier relais prêt de l'étape.
        let rescuer = |step: &catalog::Step| {
            // Le relais de la traduction en direct (Hy-MT3) traduit après
            // l'écoute : vérifié à cette place-là.
            let slot = match step.slot {
                Slot::LiveTranslate => Slot::Translate,
                slot => slot,
            };
            let idle = catalog::idle(&self.cfg, activity, slot);
            world.with(|cx| {
                let ready =
                    |b: &&Pick| idle || catalog::check(activity, slot, b, &langs, cx).usable();
                let mut backups = step.backups.iter();
                match activity {
                    // La dictée ne prend que le premier qui transcrit un
                    // énoncé entier.
                    Activity::Dictation => backups
                        .find(|b| Listener::of(b, &self.cfg.services).takes_whole())
                        .filter(ready),
                    _ => backups.find(ready),
                }
                .cloned()
            })
        };
        // Clé absente : bloque, sauf si un relais prêt prend la suite (les
        // sous-titres passent alors au moteur local). Service retiré : de même
        // là où le moteur sait s'en passer ; sinon un autre choix est demandé.
        let mut waits: Vec<(Pick, Option<Pick>)> = Vec::new();
        let (mut others, mut others_states) = (Vec::new(), Vec::new());
        for (step, state) in gating.into_iter().zip(gating_states) {
            let spared = matches!(activity, Activity::Dictation | Activity::Reading);
            let by = match state {
                Availability::Model(State::NoKey) => Some(rescuer(&step)),
                Availability::Model(State::ServiceGone) if spared => rescuer(&step).map(Some),
                _ => None,
            };
            if let Some(by) = by {
                waits.push((step.pick, by));
            } else {
                others.push(step);
                others_states.push(state);
            }
        }
        let stuck = self.stuck_steps(&others, &others_states, false);
        // Une étape sans relais d'abord : c'est elle qui bloque.
        let key_wait = waits.into_iter().min_by_key(|(_, by)| by.is_some());
        let no_key = key_wait.as_ref().is_some_and(|(_, by)| by.is_none());
        let optional = if activity == Activity::Conversation {
            self.optional_models(&missing)
        } else {
            Vec::new()
        };
        let blocked = !missing.is_empty()
            || !stuck.is_empty()
            || no_key
            || self.pw_lost.load(std::sync::atomic::Ordering::Relaxed);
        let mut cs = ChainState {
            activity,
            running,
            app,
            chain,
            langs,
            world,
            steps,
            states,
            issues: Vec::new(),
            missing,
            stuck,
            key_wait,
            optional,
            blocked,
            linked: true,
            shown_pick: Vec::new(),
        };
        self.block_while_analysing(&mut cs);
        cs
    }

    /// Une analyse écrit dans la séance : rien d'autre n'y démarre.
    fn block_while_analysing(&self, cs: &mut ChainState) {
        let writes = matches!(
            cs.activity,
            Activity::MyVoice | Activity::AppAudio | Activity::Conversation
        );
        if writes && self.analysis.running() {
            cs.block(tr!("chain.a_file_analysis_is_running_wait").to_owned());
        }
    }

    /// L'assistant de la conversation : « à dire », fiches, tri (avec les
    /// fiches), résumé, côte à côte, sans liaisons.
    pub(in crate::gui) fn assistant_state(&mut self, running: bool) -> ChainState {
        let activity = Activity::Conversation;
        let chain = self.chain(activity);
        let langs = catalog::langs(&self.cfg, activity);
        let world = self.world(activity, &langs);
        let a = &self.cfg.assistant;
        let (auto, per_mode) = (a.auto, a.per_mode);
        let serving = catalog::assistant(&chain);
        let pick_of = |slot| {
            serving
                .iter()
                .find(|s: &&catalog::Step| s.slot == slot)
                .cloned()
        };
        let mut steps: Vec<catalog::Step> = [Slot::Ask, Slot::Cards, Slot::Triage, Slot::Recap]
            .into_iter()
            .filter(|&slot| slot != Slot::Triage || auto)
            .filter_map(pick_of)
            .collect();
        // Tri éteint : sa tuile le dit, il ne bloque rien.
        for step in &mut steps {
            if step.slot == Slot::Triage {
                step.on = a.triage.enabled;
            }
        }
        let mut shown_pick = Vec::new();
        if !per_mode {
            // Avec les fiches : « Comme les fiches » coché par la page ; sans
            // elles, le modèle qui répond vraiment.
            let serving = (!auto)
                .then(|| pick_of(Slot::Ask).map(|s| s.pick))
                .flatten();
            shown_pick.push((Slot::Ask, serving));
        }
        if chain.on(Slot::Recap).is_none() {
            shown_pick.push((Slot::Recap, None));
        }
        let states = world.with(|cx| catalog::check_chain(activity, &steps, &langs, cx));
        // Ce qui manque est dit par la page (`assistant_status`) : seul un
        // modèle de texte inutilisable empêche l'assistant de démarrer, et
        // jamais la conversation.
        ChainState {
            activity,
            running,
            app: self.cfg.subtitles.app.is_some(),
            chain,
            langs,
            world,
            steps,
            states,
            issues: Vec::new(),
            missing: Vec::new(),
            stuck: Vec::new(),
            key_wait: None,
            optional: Vec::new(),
            blocked: false,
            linked: false,
            shown_pick,
        }
    }

    /// La page d'un flux (ma voix, une appli) : le registre, plus la
    /// validation du flux.
    pub(in crate::gui) fn chain_state(&mut self, activity: Activity, side: Side) -> ChainState {
        let running = self.flow_ui(side).running();
        let mut cs = self.registry_state(activity, false, running);
        cs.issues = self.issues(side);
        if cs.issues.iter().any(|i| i.severity() == Severity::Error) {
            // La validation dit déjà ce qui cloche avec les langues.
            cs.stuck = self.stuck_steps(&cs.steps, &cs.states, true);
            cs.blocked = true;
            self.block_while_analysing(&mut cs);
        }
        cs
    }

    /// Les étapes de moteur, telles que la page les dessine.
    pub(in crate::gui) fn engine_tiles(&mut self, cs: &ChainState) -> Vec<Tile> {
        let mut tiles = Vec::new();
        for (step, state) in cs.steps.iter().zip(&cs.states) {
            let pick = &step.pick;
            let detail = match (step.slot, &pick.engine) {
                (_, EngineId::Hibiki) => {
                    let (version, _) = hibiki_version(self.cfg.hibiki.weights);
                    tr!("chain.french_english_version")
                }
                (Slot::Translate | Slot::Interpret, _) => {
                    cs.langs.target.as_ref().map_or_else(String::new, |t| {
                        format!("{} {}", icons::ARROW_RIGHT, lang_name(t))
                    })
                }
                (Slot::Voice, EngineId::Pocket) => {
                    local_models::pocket_voice_label(&if cs.activity == Activity::Reading {
                        self.reading_pocket_voice()
                    } else {
                        self.cfg.incoming.local_voice.clone()
                    })
                }
                _ => engine_detail(cs.activity, &pick.engine)
                    .trim_end_matches('.')
                    .to_owned(),
            };
            let sink = pick.sink(&self.cfg.services);
            let wanting = !state.usable() && !matches!(state, Availability::Untried);
            let badge = self.choice_badge(state, &sink, step.slot, &cs.langs);
            tiles.push(Tile {
                kind: TileKind::Engine(step.slot),
                icon: stage_icon(step.slot),
                stage: stage_name(step.slot),
                name: self.pick_name(pick),
                detail,
                badge,
                wanting,
            });
        }
        tiles
    }

    /// Étapes choisies qui ne peuvent pas tourner, et pourquoi (les
    /// téléchargements ont leur propre encadré ; une langue refusée est déjà
    /// dite par la validation quand elle a trouvé quelque chose).
    pub(in crate::gui) fn stuck_steps(
        &self,
        steps: &[catalog::Step],
        states: &[Availability],
        validated: bool,
    ) -> Vec<String> {
        steps
            .iter()
            .zip(states)
            .filter_map(|(step, state)| {
                let (stage, name) = (stage_name(step.slot), self.pick_name(&step.pick));
                Some(match state {
                    Availability::Gpu => {
                        let (engine, hibiki) = (&step.pick.engine, self.cfg.hibiki.weights);
                        let why = card_trouble(engine, hibiki)?;
                        if next_launch(engine, hibiki) || why == gpu::restart() {
                            tr!("chain.next_launch")
                        } else {
                            tr!("chain.pick_another_one")
                        }
                    }
                    Availability::Language if !validated => {
                        tr!("chain.doesnt_support_these_languages_change_the")
                    }
                    Availability::Unknown => tr!("chain.engine_unknown_to_this_version_pick"),
                    Availability::Model(state) if state.unavailable() && *state != State::NoKey => {
                        let why = state_text(state);
                        tr!("chain.pick_another_one")
                    }
                    _ => return None,
                })
            })
            .collect()
    }

    fn world(&mut self, activity: Activity, langs: &Langs) -> World {
        let hibiki = self.cfg.hibiki.weights;
        let parts: Vec<LocalPart> = EngineId::BUILTINS
            .iter()
            .flat_map(|engine| engine.parts(activity, langs, hibiki))
            .map(|(part, _)| part)
            .collect();
        let mut world = self.world_of(parts);
        // La voix choisie compte : sa langue seule ne suffit pas à lire.
        if let Some(voice) = self.pocket_voice_of(activity)
            && let Some(here) = world.installed.get_mut(&voice.part())
        {
            *here = self.local_model_present(voice);
        }
        world
    }

    /// La voix Pocket qui lirait pour `activity`, dans sa langue de sortie.
    fn pocket_voice_of(&self, activity: Activity) -> Option<LocalModel> {
        match activity {
            Activity::AppAudio => LocalModel::pocket_voice(
                &self.cfg.incoming.flow.target_lang,
                &self.cfg.incoming.local_voice,
            ),
            Activity::Reading => {
                LocalModel::pocket_voice(&self.cfg.reader.language, &self.reading_pocket_voice())
            }
            _ => None,
        }
    }

    /// Machine et comptes, en cherchant ces modèles.
    pub(in crate::gui) fn world_of(&mut self, parts: Vec<LocalPart>) -> World {
        let mut installed = HashMap::new();
        for part in parts {
            if installed.contains_key(&part) {
                continue;
            }
            let models = LocalModel::of_part(part);
            let here =
                !models.is_empty() && models.into_iter().all(|m| self.local_model_present(m));
            installed.insert(part, here);
        }
        World {
            key: self.gemini_source().is_some(),
            listing: self.models.catalog(),
            services: self.cfg.services.clone(),
            keys: self.service_keys(),
            installed,
            hibiki: self.cfg.hibiki.weights,
        }
    }

    /// « Tout sur cet ordinateur » pour `activity` (accueil du premier
    /// lancement) : [`catalog::keep_local`] avec ce que cette machine a.
    pub(in crate::gui) fn keep_local(
        &mut self,
        activity: Activity,
    ) -> Result<catalog::Chain, catalog::NotLocal> {
        let chain = self.chain(activity);
        let langs = catalog::langs(&self.cfg, activity);
        let app = self.cfg.subtitles.app.is_some();
        let world = self.world(activity, &langs);
        world.with(|cx| catalog::keep_local(activity, &chain, &langs, app, cx))
    }

    /// Modèles qui manquent à `activity` telle qu'elle est réglée, comme sa
    /// page les compte.
    pub(in crate::gui) fn models_missing(&mut self, activity: Activity) -> Vec<LocalModel> {
        let app = self.cfg.subtitles.app.is_some();
        self.registry_state(activity, app, false).missing
    }

    /// Modèles locaux qui manquent aux étapes choisies, sans doublon.
    pub(in crate::gui) fn missing_models(
        &mut self,
        activity: Activity,
        steps: &[catalog::Step],
        states: &[Availability],
    ) -> Vec<LocalModel> {
        let wanted = states.iter().filter_map(|state| match state {
            Availability::Download(parts) => Some(parts),
            _ => None,
        });
        let mut out = self.absent_models(wanted.flatten().copied());
        // Voix Pocket : la voix choisie, qui apporte sa langue (et manque
        // seule quand la langue est déjà là).
        let pocket = steps
            .iter()
            .any(|s| s.slot == Slot::Voice && s.pick.engine == EngineId::Pocket);
        if let (true, Some(voice)) = (pocket, self.pocket_voice_of(activity)) {
            out.retain(|m| m.pocket_language().is_none());
            if !self.local_model_present(voice) {
                out.push(voice);
            }
        }
        out
    }

    /// Conversation : modèles des sous-titres qui manquent sans bloquer
    /// (relais derrière Gemini, découpage de Silero, traduction du relais), et
    /// serviraient ici.
    fn optional_models(&mut self, missing: &[LocalModel]) -> Vec<LocalModel> {
        let parts = voxbridge_core::usages::useful_subtitles_parts(&self.cfg.subtitles);
        let mut out = self.absent_models(parts);
        out.retain(|model| !missing.contains(model) && model.unusable().is_none());
        out
    }

    /// Chaîne d'une activité telle qu'elle tourne.
    pub(in crate::gui) fn chain(&self, activity: Activity) -> Chain {
        catalog::chain_of(&self.cfg, &self.chains, activity)
    }

    /// Donne sa chaîne à une activité ([`catalog::set_chain`]) : rien ne
    /// change si la configuration ne sait pas la dire.
    pub(in crate::gui) fn set_chain(
        &mut self,
        activity: Activity,
        chain: Chain,
    ) -> Result<(), Unrepresentable> {
        catalog::set_chain(&mut self.cfg, &mut self.chains, activity, chain)
    }

    /// Remplace le secours de l'étape `slot` (aucun sans `pick`).
    pub(in crate::gui) fn set_backup(
        &mut self,
        activity: Activity,
        chain: &Chain,
        slot: Slot,
        pick: Option<Pick>,
    ) {
        let mut next = chain.clone();
        if let Some(step) = next.steps.iter_mut().find(|s| s.slot == slot) {
            step.backups = pick.into_iter().collect();
        }
        self.apply_chain(activity, &next, &[]);
    }

    /// Garde ou écrit la chaîne, et note ce qui a changé en plus (ou
    /// pourquoi rien n'a changé).
    pub(in crate::gui) fn apply_chain(
        &mut self,
        activity: Activity,
        chain: &Chain,
        changes: &[Change],
    ) {
        self.apply_chain_on(self.cfg.clone(), activity, chain, changes);
    }

    /// Comme [`Self::apply_chain`], sur une configuration déjà retouchée
    /// (les langues qu'un moteur impose) : rien n'est écrit si la chaîne est
    /// refusée.
    pub(super) fn apply_chain_on(
        &mut self,
        mut next: voxbridge_core::config::AppConfig,
        activity: Activity,
        chain: &Chain,
        changes: &[Change],
    ) {
        let mut chains = self.chains.clone();
        match catalog::set_chain(&mut next, &mut chains, activity, chain.clone()) {
            Ok(()) => {
                self.cfg = next;
                self.chains = chains;
                let text: Vec<String> =
                    changes.iter().filter_map(|c| self.change_text(c)).collect();
                self.chain_views.get(activity).note =
                    (!text.is_empty()).then(|| (text.join(" "), false));
            }
            Err(why) => {
                let text = self.refusal_text(&why);
                self.chain_views.get(activity).note = Some((text, true));
            }
        }
    }

    pub(super) fn change_text(&self, change: &Change) -> Option<String> {
        match change {
            // Le passage d'un mode à l'autre se voit à la chaîne.
            Change::Switched { .. } => None,
            Change::Replaced { slot, from, to } => {
                let (stage, from, to) =
                    (stage_name(*slot), self.pick_name(from), self.pick_name(to));
                Some(tr!("chain.replaced_by_to_stay_a_tested"))
            }
            Change::Added { slot, pick } => {
                let (stage, name) = (stage_name(*slot), self.pick_name(pick));
                Some(tr!("chain.added"))
            }
        }
    }

    fn refusal_text(&self, why: &Unrepresentable) -> String {
        match why {
            Unrepresentable::Engine(slot, engine) => {
                let (stage, name) = (
                    stage_name(*slot),
                    self.pick_name(&Pick::engine(engine.clone())),
                );
                tr!("chain.cant_be_used_here_yet_nothing")
            }
            Unrepresentable::Relays(slot) => {
                let stage = stage_name(*slot);
                tr!("chain.no_fallback_for_here_yet_nothing")
            }
            Unrepresentable::Missing(slot) => {
                let stage = stage_name(*slot);
                tr!("chain.the_step_is_missing_nothing_changed")
            }
            Unrepresentable::WithInterpreter(slot) => {
                let stage = stage_name(*slot);
                tr!("chain.isnt_used_with_the_interpreter_nothing")
            }
        }
    }
}
