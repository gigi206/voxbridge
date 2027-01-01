//! Sous la chaîne : pastilles de disponibilité, ce qui manque pour démarrer
//! (clé, modèle à télécharger), ce qui part en ligne.

use eframe::egui::{self, Align, CornerRadius, Layout, Margin, RichText, Stroke, Ui};
use voxbridge_core::catalog::{self, Activity, Availability, EngineId, Langs, Pick, Slot};
use voxbridge_core::config::{Lang, ServiceConfig, Side, virtual_mic_description};
use voxbridge_core::offers::State;
use voxbridge_core::text::capitalized;
use voxbridge_core::usages::{self, LocalPart, Reach, Sink};
use voxbridge_core::validate::{Issue, Severity};

use super::{ChainState, Need, next_launch, state_text};
use crate::gpu;
use crate::gui::keys::Trouble;
use crate::gui::local_models::{self, Fetch, LocalModel};
use crate::gui::{Page, VoxApp};
use crate::i18n::{self, tr};
use crate::icons;
use crate::kit::{self, Badge, Button, mix};
use crate::language_names::lang_name;
use crate::theme::{pal, regular, semibold};

/// Où part ce que le moteur reçoit.
pub(super) fn place_badge(sink: &Sink) -> Badge {
    let p = pal();
    match sink {
        Sink::Local => Badge::new(icons::DESKTOP, tr!("chain.local"), p.local),
        Sink::Google => Badge::new(icons::CLOUD, "Google", p.cloud),
        Sink::Remote(host) => Badge::new(icons::CLOUD, host.clone(), p.cloud),
        Sink::Nowhere => Badge::new(icons::WARNING, tr!("chain.incomplete"), p.warn),
    }
}

/// Ce qui part en ligne, d'après les étapes qui servent.
fn privacy(
    activity: Activity,
    steps: &[catalog::Step],
    services: &[voxbridge_core::config::ServiceConfig],
) -> (Reach, String) {
    let online = |slots: &[Slot]| -> Option<String> {
        steps
            .iter()
            .filter(|s| slots.contains(&s.slot))
            .find_map(|s| match s.pick.sink(services) {
                Sink::Local | Sink::Nowhere => None,
                Sink::Google => Some("Google".to_owned()),
                Sink::Remote(host) => Some(host),
            })
    };
    if let Some(to) = online(&[Slot::Interpret, Slot::Listen]) {
        let text = if activity == Activity::MyVoice {
            tr!("chain.your_voice_is_sent_to_while")
        } else {
            tr!("chain.the_apps_sound_is_sent_to")
        };
        return (Reach::Sent, text);
    }
    if let Some(to) = online(&[Slot::Translate, Slot::Voice]) {
        return (Reach::Sent, tr!("chain.the_text_heard_is_sent_to"));
    }
    (
        Reach::Local,
        tr!("common.nothing_leaves_this_computer").to_owned(),
    )
}

/// Ce qui empêche de démarrer, dit à l'utilisateur.
fn issue_text(issue: &Issue) -> String {
    match issue {
        Issue::NoAppSelected => tr!("chain.pick_the_app_to_translate_click").into(),
        Issue::CapturingOwnProcess => tr!("chain.voxbridge_cant_translate_its_own_sound").into(),
        Issue::GeminiKeyMissing { .. } => tr!("chain.the_online_interpreter_needs_a_gemini").into(),
        Issue::LocalTargetUnsupported(lang) => {
            let name = lang_name(lang);
            tr!("chain.the_local_voice_doesnt_speak_pick")
        }
        Issue::LocalVoiceFrenchOnly(lang) => {
            let name = lang_name(lang);
            tr!("chain.the_siwis_voice_only_reads_french")
        }
        Issue::LocalListenNeedsLanguage(engine) => {
            tr!("chain.doesnt_recognise_the_language_by_itself")
        }
        Issue::LocalListenLanguage(engine, lang) => {
            let name = lang_name(lang);
            tr!("chain.doesnt_recognise")
        }
        Issue::UnsupportedPair { from, target, .. } => {
            let target = lang_name(target);
            tr!("chain.translation_from_into_isnt_supported")
        }
        Issue::InvalidLang { code, .. } => tr!("chain.unknown_language"),
        Issue::DuckingLevelOutOfRange(_) => tr!("chain.original_level_out_of_range").into(),
        Issue::LocalMissing(what) => what.clone(),
        Issue::HibikiWeightsMissing { .. } => tr!("chain.hibikis_weights_need_downloading").into(),
        Issue::HibikiCfgOutOfRange(_) => tr!("chain.voice_likeness_out_of_range_1").into(),
        Issue::OutgoingMicIsVirtual => {
            let mic = virtual_mic_description();
            tr!("chain.the_chosen_microphone_is_itself_pick")
        }
        Issue::LocalOnOutgoing => tr!("chain.step_by_step_translation_isnt_available").into(),
        Issue::HibikiOnIncoming => tr!("chain.hibiki_only_translates_your_voice").into(),
        // Écartés avant d'arriver ici ([`VoxApp::issues`]).
        Issue::NoFlowEnabled | Issue::BothFlowsOnGemini => issue.to_string(),
    }
}

/// Un modèle à télécharger : son nom (décalé de `indent`), puis sa taille,
/// sa progression ou une coche ; l'erreur du dernier essai dessous.
pub(in crate::gui) fn fetch_row(ui: &mut Ui, model: LocalModel, fetch: &Fetch, indent: f32) {
    let p = pal();
    ui.horizontal(|ui| {
        ui.add_space(indent);
        ui.label(
            RichText::new(model.title())
                .font(regular(13.5))
                .color(p.text),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| match fetch {
            Fetch::Present => {
                ui.label(RichText::new(icons::CHECK).color(p.local));
            }
            Fetch::Running { fraction, done } => {
                let text = local_models::progress_text(*done);
                // Le texte à droite, la barre dans la place qui reste (une
                // carte étroite de l'accueil).
                ui.label(RichText::new(text).font(regular(12.5)).color(p.sub));
                let width = (ui.available_width() - 12.0).clamp(40.0, 160.0);
                kit::progress_bar(ui, *fraction, width);
            }
            Fetch::Absent {
                size,
                blocked,
                busy,
                ..
            } => {
                let text = absent_text(*size, blocked.as_deref(), *busy);
                let color = if blocked.is_some() { p.warn } else { p.sub };
                ui.label(RichText::new(text).font(regular(12.8)).color(color));
            }
        });
    });
    if let Fetch::Absent { error: Some(e), .. } = fetch {
        ui.horizontal(|ui| {
            ui.add_space(indent);
            ui.add(egui::Label::new(RichText::new(e).font(regular(12.5)).color(p.live)).wrap());
        });
    }
}

/// Ce qui empêche ou retarde un téléchargement, sinon sa taille.
fn absent_text(size: Option<u64>, blocked: Option<&str>, busy: bool) -> String {
    match (blocked, busy) {
        (Some(why), _) => why.to_owned(),
        (None, true) => tr!("models_page.another_download_of_this_language_is").to_owned(),
        (None, false) => size.map_or_else(String::new, i18n::size),
    }
}

/// Ce qui se sert des modèles conseillés de la Conversation.
fn optional_reasons(models: &[LocalModel]) -> String {
    let prints = LocalModel::of_part(LocalPart::Speakers);
    let mut why: Vec<&str> = Vec::new();
    if models.iter().any(|m| !prints.contains(m)) {
        why.push(tr!("chain.used_by_the_backup_on_this"));
    }
    if models.iter().any(|m| prints.contains(m)) {
        why.push(tr!("chain.precise_speaker_tracking_uses_it_to"));
    }
    why.join(" ")
}

/// Pastille d'un choix ou d'un service dont la clé manque, ou que le
/// trousseau cache.
pub(in crate::gui) fn key_missing_badge(keyring: Option<&Trouble>) -> Badge {
    let text = match keyring {
        None => tr!("chain.key_missing"),
        Some(Trouble::Reading) => tr!("keys.waiting_badge"),
        Some(Trouble::Unreadable(_)) => tr!("keys.unreadable_badge"),
    };
    Badge::new(icons::KEY, text, pal().warn)
}

impl VoxApp {
    /// Nom d'un choix : modèle Gemini (nom donné par Google), service et
    /// modèle, moteur.
    pub(in crate::gui) fn pick_name(&self, pick: &Pick) -> String {
        match &pick.engine {
            EngineId::Gemini(_) => pick
                .model
                .as_deref()
                .map_or_else(|| "Gemini".to_owned(), |m| self.models.name(m)),
            EngineId::Service(id) => {
                let service = self.cfg.services.iter().find(|s| &s.id == id);
                match (service, &pick.model) {
                    (Some(s), Some(m)) => s.label(m),
                    (Some(s), None) => s.name.clone(),
                    (None, m) => m.clone().unwrap_or_else(|| id.clone()),
                }
            }
            EngineId::Server => tr!("chain.server").into(),
            EngineId::Unknown(name) => name.clone(),
            builtin => usages::engine_name(builtin).unwrap_or_default().into(),
        }
    }

    /// Pastille d'un choix pris hors des listes du registre (le relais de la
    /// dictée) : où vont ses données s'il peut servir, sinon ce qui manque.
    pub(in crate::gui) fn pick_badge(
        &mut self,
        cs: &ChainState,
        slot: Slot,
        pick: &Pick,
    ) -> Option<Badge> {
        let sink = pick.sink(&self.cfg.services);
        self.choice_badge(&cs.availability(slot, pick), &sink, slot, &cs.langs)
    }

    /// Où vont les données d'un choix qui peut servir, sinon ce qui lui
    /// manque.
    pub(in crate::gui) fn choice_badge(
        &mut self,
        a: &Availability,
        sink: &Sink,
        slot: Slot,
        langs: &Langs,
    ) -> Option<Badge> {
        if a.usable() {
            Some(place_badge(sink))
        } else {
            self.availability_badge(a, slot, langs)
        }
    }

    /// Ce qui manque à un choix, en une pastille.
    pub(in crate::gui) fn availability_badge(
        &mut self,
        a: &Availability,
        slot: Slot,
        langs: &Langs,
    ) -> Option<Badge> {
        let p = pal();
        // Écoute qui ne reconnaît pas la langue d'elle-même : il suffit de
        // la dire (« De »).
        let needs_spoken = slot == Slot::Listen && langs.spoken.iter().any(Lang::is_auto);
        Some(match a {
            Availability::Language if needs_spoken => {
                Badge::new(icons::WARNING, tr!("chain.pick_the_language_heard"), p.warn)
            }
            Availability::Ready => return None,
            Availability::Download(parts) => {
                let size: u64 = parts
                    .iter()
                    .flat_map(|&part| LocalModel::of_part(part))
                    .filter(|&m| !self.local_model_present(m))
                    .filter_map(|m| m.sizes().map(|(download, _)| download))
                    .sum();
                let text = if size > 0 {
                    i18n::size(size)
                } else {
                    tr!("chain.to_download").into()
                };
                Badge::new(icons::DOWNLOAD_SIMPLE, text, p.warn)
            }
            Availability::Model(State::NoKey) => {
                key_missing_badge(self.keys.any_trouble().as_ref())
            }
            Availability::Model(state) if state.unavailable() => {
                Badge::new(icons::WARNING, state_text(state), p.warn)
            }
            Availability::Model(_) => return None,
            Availability::Untried => {
                Badge::new(icons::WARNING, tr!("chain.not_tried_here_yet"), p.warn)
            }
            Availability::Language => {
                Badge::new(icons::WARNING, tr!("chain.language_not_supported"), p.warn)
            }
            Availability::Gpu if gpu::restart_awaited() => Badge::new(
                icons::ARROWS_CLOCKWISE,
                tr!("chain.after_a_restart"),
                p.warn,
            ),
            // Hibiki est seul à y demander la carte.
            Availability::Gpu
                if slot == Slot::Interpret
                    && next_launch(&EngineId::Hibiki, self.cfg.hibiki.weights) =>
            {
                Badge::new(
                    icons::ARROWS_CLOCKWISE,
                    tr!("chain.at_the_next_launch"),
                    p.warn,
                )
            }
            Availability::Gpu => Badge::new(icons::WARNING, tr!("chain.cant_run_here"), p.warn),
            Availability::Reserved => {
                Badge::new(icons::WARNING, tr!("chain.reserved_for_my_voice"), p.sub)
            }
            Availability::Unknown => {
                Badge::new(icons::WARNING, tr!("chain.unknown_engine"), p.live)
            }
        })
    }

    /// Ce qui part en ligne sur la page d'un flux (ma voix, une appli),
    /// d'après les étapes de sa chaîne : celle qui tourne, ou la choisie.
    pub(in crate::gui) fn flow_privacy(&self, activity: Activity, side: Side) -> (Reach, String) {
        let (cfg, chains) = self.flow_settings(side);
        let chain = catalog::chain_of(cfg, chains, activity);
        let langs = catalog::langs(cfg, activity);
        let steps = catalog::active(activity, &chain, &langs, false);
        privacy(activity, &steps, &cfg.services)
    }

    /// Ce qui manque pour démarrer, et les relais qui servent à la place.
    pub(in crate::gui) fn chain_status(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        cs: &ChainState,
    ) {
        let (issues, missing, stuck) = (&cs.issues, &cs.missing, &cs.stuck);
        let p = pal();
        for text in stuck {
            kit::callout(ui, p.warn, text);
            ui.add_space(6.0);
        }
        let errors: Vec<&Issue> = issues
            .iter()
            .filter(|i| i.severity() == Severity::Error)
            .collect();
        // « Modèle absent » : déjà dit par l'encadré des téléchargements, ou
        // conséquence d'un autre problème (une langue sans voix).
        let alone = errors.len() == 1 && missing.is_empty() && stuck.is_empty();
        let absent = |i: &Issue| {
            matches!(
                i,
                Issue::LocalMissing(_) | Issue::HibikiWeightsMissing { .. }
            )
        };
        let errors: Vec<&Issue> = errors.into_iter().filter(|i| alone || !absent(i)).collect();
        if !missing.is_empty() {
            self.download_box(ui, ctx, missing, Need::Required);
            ui.add_space(8.0);
        }
        let key_said = errors
            .iter()
            .any(|i| matches!(i, Issue::GeminiKeyMissing { .. }));
        let keyring = self.keys.any_trouble();
        for issue in &errors {
            let key = matches!(issue, Issue::GeminiKeyMissing { .. });
            let text = match &keyring {
                Some(trouble) if key => trouble.text(),
                _ => issue_text(issue),
            };
            kit::callout_with(ui, p.warn, &text, |ui| {
                if key {
                    self.add_key_button(ui, None);
                }
            });
            ui.add_space(6.0);
        }
        // Sans validation de flux (conversation) : la clé que le registre
        // attend.
        if let Some((pick, None)) = &cs.key_wait
            && !key_said
        {
            let text = match &keyring {
                Some(trouble) => trouble.text(),
                None => {
                    let missing = self.no_key_for(pick);
                    tr!("chain.add_it_in_models_and_services")
                }
            };
            kit::callout_with(ui, p.warn, &text, |ui| {
                self.add_key_button(ui, Some(pick));
            });
            ui.add_space(6.0);
        }
        if !cs.optional.is_empty() && errors.is_empty() && stuck.is_empty() {
            self.download_box(ui, ctx, &cs.optional, Need::Optional);
            ui.add_space(8.0);
        }
        let blocked_by_key = matches!(cs.key_wait, Some((_, None)));
        if !errors.is_empty() || !missing.is_empty() || !stuck.is_empty() || blocked_by_key {
            return;
        }
        if let Some((pick, Some(by))) = &cs.key_wait {
            let gone =
                matches!(pick.engine, EngineId::Service(_)) && self.service_of(pick).is_none();
            let missing = if gone {
                let model = self.pick_name(pick);
                capitalized(&tr!("common.the_service_of_was_removed"))
            } else {
                self.no_key_for(pick)
            };
            let reads = cs.activity == Activity::Reading;
            let text = if by.sink(&self.cfg.services) == Sink::Local {
                if reads {
                    tr!("chain.the_voice_on_this_computer_reads")
                } else {
                    tr!("chain.the_backup_on_this_computer_writes")
                }
            } else {
                let by = self.pick_name(by);
                if reads {
                    tr!("chain.reads_instead")
                } else {
                    tr!("chain.writes_instead")
                }
            };
            kit::callout_with(ui, p.sub, &text, |ui| {
                if !gone {
                    self.add_key_button(ui, Some(pick));
                }
            });
            ui.add_space(6.0);
        }
    }

    /// « Pas de clé Gemini », « Pas de clé pour openrouter » : à qui manque
    /// la clé de `pick`.
    pub(in crate::gui) fn no_key_for(&self, pick: &Pick) -> String {
        if let Some(trouble) = self.keys.any_trouble() {
            return trouble.short().to_owned();
        }
        match self.service_of(pick) {
            Some(s) => tr!("chain.no_key_for", s.name),
            None => tr!("chain.no_gemini_key").to_owned(),
        }
    }

    /// Service déclaré qui sert `pick`.
    fn service_of(&self, pick: &Pick) -> Option<&ServiceConfig> {
        match &pick.engine {
            EngineId::Service(id) => self.cfg.services.iter().find(|s| &s.id == id),
            _ => None,
        }
    }

    /// Mène à la clé qui manque à `pick` : la fenêtre de son service, pour
    /// la coller ; sinon celle de Google Gemini (s'il n'est pas déclaré),
    /// sinon la page « Modèles et services ».
    pub(in crate::gui) fn add_key_button(&mut self, ui: &mut Ui, pick: Option<&Pick>) {
        // Trousseau pas lu : la clé est peut-être là.
        match self.keys.any_trouble() {
            Some(Trouble::Reading) => return,
            Some(Trouble::Unreadable(_)) => return self.retry_keys_button(ui),
            None => {}
        }
        let service = pick.and_then(|p| self.service_of(p)).cloned();
        let label = match &service {
            Some(s) => tr!("chain.add_the_key", s.name),
            None if self.gemini_source().is_none() => {
                crate::gui::declared::add_gemini_label().to_owned()
            }
            None => tr!("chain.add_a_key").to_owned(),
        };
        let open = kit::button(ui, icons::KEY, &label, Button::Quiet, true);
        if open.clicked() {
            self.page = Page::Models;
            match &service {
                Some(s) => self.open_service_key(s),
                None if self.gemini_source().is_none() => self.open_add_gemini(),
                None => {}
            }
        }
    }

    /// Modèles à télécharger avant de démarrer : la liste, l'état de
    /// chacun, et un seul bouton pour tout.
    /// `need` : ce qu'ils empêchent, ou ce qu'ils apportent ; sans les
    /// modèles conseillés (relais, découpage), on démarre quand même.
    pub(in crate::gui) fn download_box(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        missing: &[LocalModel],
        need: Need,
    ) {
        let p = pal();
        let tone = if matches!(need, Need::Optional | Need::Relay | Need::VoiceRelay) {
            p.sub
        } else {
            p.warn
        };
        let states: Vec<(LocalModel, Fetch)> =
            missing.iter().map(|&m| (m, self.fetch_state(m))).collect();
        let running = states.iter().any(|(_, f)| f.running());
        let startable: Vec<LocalModel> = states
            .iter()
            .filter(|(_, f)| f.startable())
            .map(|(m, _)| *m)
            .collect();
        let total: u64 = states.iter().map(|(_, f)| f.missing_bytes()).sum();
        egui::Frame::new()
            .fill(mix(p.canvas, tone, 0.07))
            .stroke(Stroke::new(1.0, mix(p.canvas, tone, 0.4)))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(18, 14))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(icons::DOWNLOAD_SIMPLE)
                            .font(regular(17.0))
                            .color(tone),
                    );
                    ui.vertical(|ui| {
                        // La place du bouton, à droite : le texte se replie avant.
                        ui.set_max_width((ui.available_width() - 250.0).max(180.0));
                        let reasons: String;
                        let (title, sub) = match need {
                            Need::Required => (
                                if self.page == Page::Reading {
                                    tr!("chain.to_download_before_reading")
                                } else {
                                    tr!("chain.to_download_before_starting")
                                },
                                tr!("chain.only_once_then_everything_stays_on"),
                            ),
                            Need::Translation => (
                                tr!("chain.to_download_to_translate"),
                                tr!("chain.without_this_download_the_text_is"),
                            ),
                            Need::Relay => (
                                tr!("chain.recommended_for_the_backup"),
                                tr!("chain.without_it_nothing_is_written_when"),
                            ),
                            Need::VoiceRelay => (
                                tr!("chain.recommended_for_the_backup_2"),
                                tr!("chain.without_it_reading_stops_when_the"),
                            ),
                            Need::Triage => (
                                tr!("chain.to_download_for_the_triage"),
                                tr!("chain.the_chosen_triage_needs_it_only"),
                            ),
                            Need::Optional => {
                                reasons = optional_reasons(missing);
                                (tr!("chain.recommended_not_required"), reasons.as_str())
                            }
                        };
                        ui.label(RichText::new(title).font(semibold(14.5)).color(p.text));
                        ui.add(
                            egui::Label::new(RichText::new(sub).font(regular(12.8)).color(p.sub))
                                .wrap(),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if running {
                            let cancel =
                                kit::button(ui, "", tr!("common.cancel"), Button::Quiet, true);
                            if cancel.clicked() {
                                for (m, f) in &states {
                                    if matches!(f, Fetch::Running { .. }) {
                                        self.cancel_local_download(*m);
                                    }
                                }
                            }
                        } else {
                            let label = if total > 0 {
                                format!("{} · {}", tr!("common.download_all"), i18n::size(total))
                            } else {
                                tr!("common.download_all").to_owned()
                            };
                            let go = kit::button(
                                ui,
                                icons::DOWNLOAD_SIMPLE,
                                &label,
                                Button::Primary,
                                !startable.is_empty(),
                            );
                            if go.clicked() {
                                self.start_downloads(startable.iter().copied(), ctx);
                            }
                        }
                    });
                });
                ui.add_space(10.0);
                for (i, (model, fetch)) in states.iter().enumerate() {
                    if i > 0 {
                        kit::divider(ui);
                    }
                    ui.add_space(6.0);
                    fetch_row(ui, *model, fetch, 29.0);
                    ui.add_space(6.0);
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use voxbridge_core::config::Side;

    use super::*;

    /// « Tout télécharger » grisé : la ligne dit ce qu'on attend.
    #[test]
    fn a_row_says_what_holds_its_download() {
        let wait = tr!("models_page.another_download_of_this_language_is");
        assert_eq!(absent_text(Some(1_000_000), None, true), wait);
        assert_eq!(
            absent_text(Some(1_000_000), None, false),
            i18n::size(1_000_000)
        );
        assert_eq!(absent_text(Some(1), Some("carte"), true), "carte");
        assert_eq!(absent_text(None, None, false), "");
    }

    #[test]
    fn each_recommended_model_says_what_uses_it() {
        let silero = LocalModel::of_part(LocalPart::Silero);
        let prints = LocalModel::of_part(LocalPart::Speakers);
        let (cut, voices) = (optional_reasons(&silero), optional_reasons(&prints));
        assert!(!cut.is_empty() && !voices.is_empty() && cut != voices);
        let both = [silero, prints].concat();
        assert_eq!(optional_reasons(&both), format!("{cut} {voices}"));
    }

    /// Chaque problème a un texte, sans le préfixe technique de l'ancien
    /// message (« flux entrant : »).
    #[test]
    fn every_issue_reads_without_the_old_prefix() {
        let lang = Lang::new("ja");
        let issues = [
            Issue::NoAppSelected,
            Issue::CapturingOwnProcess,
            Issue::GeminiKeyMissing {
                side: Side::Incoming,
            },
            Issue::LocalTargetUnsupported(lang.clone()),
            Issue::LocalVoiceFrenchOnly(lang.clone()),
            Issue::LocalListenNeedsLanguage("Cohere"),
            Issue::LocalListenLanguage("Cohere", lang.clone()),
            Issue::InvalidLang {
                side: Side::Incoming,
                code: "xx".into(),
            },
            Issue::HibikiWeightsMissing {
                side: Side::Outgoing,
            },
            Issue::HibikiCfgOutOfRange(12.0),
            Issue::OutgoingMicIsVirtual,
            Issue::LocalOnOutgoing,
            Issue::HibikiOnIncoming,
        ];
        for issue in issues {
            let text = issue_text(&issue);
            assert!(!text.contains("flux "), "{text}");
            assert!(!text.is_empty());
        }
    }
}
