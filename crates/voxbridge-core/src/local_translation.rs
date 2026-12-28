//! Traduction des sous-titres sur cette machine : Hy-MT3 1.8B (Tencent,
//! Apache-2.0) servi par `llama-server` (llama.cpp), et la façon d'afficher
//! la traduction d'une parole encore en cours.
//!
//! Mesures du 2026-12-18 (vidéo anglaise de 5 min, Nemotron, RTX 3050 Ti) :
//! 0,16 s par traduction avec CUDA, 0,18 s avec le llama.cpp Vulkan officiel,
//! 1,6 Gio de mémoire graphique. Premier français 1,1 s après l'anglais,
//! phrase complète 2,2 s après la fin de la parole, 1,7 réécriture par
//! minute à l'écran (32 en retraduisant tout à chaque texte en cours).
//! Le 2026-12-24, la même vidéo rejouée hors du rythme réel : 4,4 réécritures
//! par minute et 0,26 s pour la phrase finie quand elle continuait le début
//! affiché ; 8,6 et 0,44 s traduite d'un bloc, retenue pour sa justesse.
//! Seul l'anglais vers le français a été mesuré.
//!
//! [`Streaming`] : les phrases terminées sont figées (traduites une fois) ;
//! la fin ouverte est retraduite à mesure ; la première traduction s'affiche
//! tout de suite, ensuite seuls les mots (les caractères, dans une écriture
//! qui ne sépare pas les mots) sur lesquels deux traductions successives
//! s'accordent ; le français affiché de la fin ouverte est imposé comme début
//! de sa traduction suivante, qui ne fait que le compléter. La phrase finie
//! est au contraire traduite d'un bloc : tenu de continuer un début deviné
//! sur une phrase inachevée, le modèle traduit nettement moins bien, parfois
//! à contresens (essais du 2026-12-24).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::OsString;
use std::path::Path;

use crate::config::Lang;
use crate::llama;
use crate::stt::SttEvent;
use crate::text::{
    common_start, ends_sentence, join, sentence_ends, units, without_last_unit, word_count,
};

/// Fichier du modèle (dépôt `tencent/Hy-MT3-1.8B-GGUF`), sa taille et son
/// SHA-256.
pub const GGUF_NAME: &str = "Hy-MT3-1.8B-Q4_K_M.gguf";
pub const GGUF_SIZE: u64 = 1_348_432_160;
pub const GGUF_SHA256: &str = "bae6e591103654ff43ef0de7d1492f6e6df1f955505f6bb2cc52e86fc399a942";
pub const GGUF_REVISION: &str = "02969629feae5b30a9c084179517a5de188f8862";

/// Adresse de téléchargement, à la version épinglée.
pub fn gguf_url() -> String {
    format!("https://huggingface.co/tencent/Hy-MT3-1.8B-GGUF/resolve/{GGUF_REVISION}/{GGUF_NAME}")
}

/// Mémoire graphique libre exigée avant le lancement (Mio) : 1 633 à 1 707
/// mesurés, plus une marge.
pub const VRAM_NEEDED_MIB: u64 = 1_800;

/// Nom du modèle servi.
pub const MODEL_ALIAS: &str = "hy-mt3";

/// Arguments de `llama-server`, sur la carte `device` (`CUDA0`, `Vulkan1`…) :
/// tout le modèle sur la carte, deux places.
pub fn server_args(gguf: &Path, port: u16, device: &str) -> Vec<OsString> {
    // Deux places : le serveur est partagé par toute l'appli (une traduction
    // par langue d'arrivée), chacune garde son début de consigne en cache.
    let settings = ["-c", "4096", "-np", "2", "-ngl", "99"];
    llama::server_args(gguf, port, device, MODEL_ALIAS, &settings)
}

/// Langues de Hy-MT3 (fiche du modèle) : code, nom anglais (celui de la
/// consigne).
const LANGUAGES: &[(&str, &str)] = &[
    ("zh", "Chinese"),
    ("zh-Hans", "Chinese"),
    ("zh-Hant", "Traditional Chinese"),
    ("yue", "Cantonese"),
    ("en", "English"),
    ("fr", "French"),
    ("pt", "Portuguese"),
    ("es", "Spanish"),
    ("ja", "Japanese"),
    ("tr", "Turkish"),
    ("ru", "Russian"),
    ("ar", "Arabic"),
    ("ko", "Korean"),
    ("th", "Thai"),
    ("it", "Italian"),
    ("de", "German"),
    ("vi", "Vietnamese"),
    ("ms", "Malay"),
    ("id", "Indonesian"),
    ("tl", "Filipino"),
    ("fil", "Filipino"),
    ("hi", "Hindi"),
    ("pl", "Polish"),
    ("cs", "Czech"),
    ("nl", "Dutch"),
    ("km", "Khmer"),
    ("my", "Burmese"),
    ("fa", "Persian"),
    ("gu", "Gujarati"),
    ("ur", "Urdu"),
    ("te", "Telugu"),
    ("mr", "Marathi"),
    ("he", "Hebrew"),
    ("bn", "Bengali"),
    ("ta", "Tamil"),
    ("uk", "Ukrainian"),
    ("bo", "Tibetan"),
    ("ug", "Uyghur"),
    ("el", "Greek"),
    ("cy", "Welsh"),
    ("si", "Sinhala"),
    ("ro", "Romanian"),
    ("ca", "Catalan"),
    ("pa", "Punjabi"),
    ("hu", "Hungarian"),
    ("gl", "Galician"),
    ("sd", "Sindhi"),
    ("bg", "Bulgarian"),
    ("eu", "Basque"),
    ("as", "Assamese"),
    ("sr", "Serbian"),
    ("af", "Afrikaans"),
    ("or", "Odia"),
    ("hr", "Croatian"),
    ("lb", "Luxembourgish"),
    ("kn", "Kannada"),
    ("sk", "Slovak"),
    ("mt", "Maltese"),
    ("ml", "Malayalam"),
    ("sl", "Slovenian"),
    ("eo", "Esperanto"),
    ("sa", "Sanskrit"),
    ("sq", "Albanian"),
    ("yi", "Yiddish"),
    ("lo", "Lao"),
    ("mk", "Macedonian"),
    ("hy", "Armenian"),
    ("jv", "Javanese"),
    ("be", "Belarusian"),
    ("ka", "Georgian"),
    ("su", "Sundanese"),
    ("lt", "Lithuanian"),
    ("az", "Azerbaijani"),
    ("ceb", "Cebuano"),
    ("lv", "Latvian"),
    ("uz", "Uzbek"),
    ("war", "Waray"),
    ("et", "Estonian"),
    ("ky", "Kyrgyz"),
    ("sw", "Swahili"),
    ("fi", "Finnish"),
    ("tk", "Turkmen"),
    ("am", "Amharic"),
    ("sv", "Swedish"),
    ("tg", "Tajik"),
    ("so", "Somali"),
    ("da", "Danish"),
    ("tt", "Tatar"),
    ("mg", "Malagasy"),
    ("nb", "Norwegian"),
    ("no", "Norwegian"),
    ("ba", "Bashkir"),
    ("ht", "Haitian Creole"),
    ("nn", "Norwegian Nynorsk"),
    ("ku", "Kurdish"),
    ("is", "Icelandic"),
    ("ckb", "Central Kurdish"),
    ("ga", "Irish"),
    ("ps", "Pashto"),
    ("gd", "Scottish Gaelic"),
    ("ne", "Nepali"),
];

/// Nom anglais de la langue d'arrivée, si Hy-MT3 la connaît : le code
/// complet, puis sans ses dernières sous-étiquettes.
pub fn target_name(lang: &Lang) -> Option<&'static str> {
    // Écrits en chinois traditionnel, sans le dire.
    const TRADITIONAL: [&str; 3] = ["zh-TW", "zh-HK", "zh-MO"];
    let is = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
    let mut code = lang.as_str();
    if TRADITIONAL.iter().any(|c| is(c, code)) {
        code = "zh-Hant";
    }
    loop {
        if let Some((_, name)) = LANGUAGES.iter().find(|(c, _)| is(c, code)) {
            return Some(name);
        }
        code = code.rsplit_once(['-', '_'])?.0;
    }
}

/// Langues de la fiche absentes de [`LANGUAGES`] : écrites de deux façons,
/// aucune de leurs écritures n'a été essayée à l'arrivée.
const READ_ONLY: [&str; 2] = ["kk", "mn"];

/// La fiche de Hy-MT3 annonce-t-elle cette langue d'origine ? Pour une autre,
/// elle traduit sans rien promettre. « auto » : langue inconnue, rien à dire.
pub fn reads(lang: &Lang) -> bool {
    let code = lang.model_primary();
    lang.is_auto() || READ_ONLY.contains(&code.as_str()) || target_name(&Lang::new(code)).is_some()
}

/// Requête brute de `/completion` : la consigne de la fiche dans le gabarit
/// de discussion du modèle, suivie de `prefix`, début imposé de la réponse.
pub fn prompt(target: &str, text: &str, prefix: &str) -> String {
    format!(
        "<｜hy_begin▁of▁sentence｜><｜hy_User｜>Translate the following text into {target}. \
         Note that you should only output the translated result without any additional \
         explanation:\n\n{text}<｜hy_Assistant｜>{prefix}"
    )
}

/// Traduction complète, début imposé compris.
pub fn completed(prefix: &str, continuation: &str) -> String {
    if prefix.is_empty() {
        continuation.trim().to_owned()
    } else {
        format!("{prefix}{continuation}").trim().to_owned()
    }
}

/// Au-delà de ce nombre de mots sans fin de phrase, la fin ouverte est
/// figée à sa dernière virgule (6 mots au moins).
const COMMA_WORDS: usize = 18;
const COMMA_MIN_WORDS: usize = 6;

/// Texte à traduire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub segment: u64,
    pub kind: JobKind,
    /// Anglais (langue d'origine).
    pub text: String,
    /// Début imposé de la traduction : le français déjà affiché d'une fin
    /// ouverte ; vide pour une phrase finie.
    pub prefix: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum JobKind {
    /// Phrase figée numéro `n` du segment.
    Frozen(usize),
    /// Fin ouverte, retraduite à mesure.
    Tail,
    /// Reste du texte définitif.
    Final,
}

#[derive(Debug, Default)]
struct Segment {
    frozen: Vec<String>,
    frozen_tr: BTreeMap<usize, String>,
    /// Morceaux laissés dans leur langue, faute de traduction.
    as_is: BTreeSet<JobKind>,
    /// Fin ouverte demandée, et nombre de ses mots déjà traduits.
    tail: String,
    tail_words: usize,
    /// Français affiché de la fin ouverte.
    tail_tr: String,
    /// Traduction précédente de la fin ouverte (accord).
    prev_tr: String,
    /// Texte définitif : bornes, provisoire, traduction du reste, et ce
    /// reste (une traduction d'un texte définitif réécrit depuis ne compte
    /// plus).
    last: Option<(Option<f64>, Option<f64>, bool)>,
    final_tr: Option<String>,
    final_src: String,
    shown: String,
    /// Texte d'origine définitif, rendu avec sa traduction.
    source: String,
}

impl Segment {
    fn reset_tail(&mut self) {
        // La fin demandée ne vaut plus : sa traduction en route sera refusée.
        self.tail.clear();
        self.tail_tr.clear();
        self.tail_words = 0;
        self.prev_tr.clear();
    }

    /// Ne garde que les `keep` premières phrases figées.
    fn truncate(&mut self, keep: usize) {
        self.frozen.truncate(keep);
        self.frozen_tr.retain(|&i, _| i < keep);
        self.as_is
            .retain(|kind| !matches!(kind, JobKind::Frozen(n) if *n >= keep));
    }

    /// Phrases figées en tête de `text`, et leur longueur.
    fn kept(&self, text: &str) -> (usize, usize) {
        let mut covered = 0;
        let mut keep = 0;
        for sentence in &self.frozen {
            // Une espace entre deux phrases, ou aucune (chinois, japonais).
            let rest = text[covered..].trim_start();
            let Some(after) = rest.strip_prefix(sentence.as_str()) else {
                break;
            };
            // Elle doit toujours s'arrêter là : « It costs 3. » n'est pas la
            // phrase de « It costs 3.5 million. », ni « am 3. » celle de « am
            // 3. Mai ». Une virgule n'en finit pas : on a choisi d'y couper,
            // sauf si elle est devenue celle d'un nombre (« 25,000 »).
            let whole = after.is_empty()
                || sentence.ends_with(['，', '、'])
                || (sentence.ends_with(',') && after.starts_with(' '))
                || sentence_ends(rest).contains(&sentence.len());
            if !whole {
                break;
            }
            covered = text.len() - rest.len() + sentence.len();
            keep += 1;
        }
        (keep, covered)
    }

    /// Français à l'écran : phrases figées traduites, dans l'ordre, puis la
    /// fin (définitive ou ouverte) quand toutes le sont.
    fn display(&self) -> String {
        let mut shown = String::new();
        for i in 0..self.frozen.len() {
            match self.frozen_tr.get(&i) {
                Some(t) => shown = join(&shown, t),
                None => return shown,
            }
        }
        join(&shown, self.final_tr.as_deref().unwrap_or(&self.tail_tr))
    }
}

/// Octet qui suit la dernière virgule de `text` où l'on peut couper : suivie
/// d'une espace (pas celle d'un nombre, « 25,000 »), ou chinoise et japonaise.
fn last_comma(text: &str) -> Option<usize> {
    let spaced = text.rfind(", ").map(|at| at + 1);
    let wide = text
        .rmatch_indices(['，', '、'])
        .next()
        .map(|(at, comma)| at + comma.len());
    spaced.max(wide)
}

/// Phrases finies de `rest`, avec l'octet où chacune finit.
fn sentences(rest: &str) -> Vec<(String, usize)> {
    let mut start = 0;
    let mut out: Vec<(String, usize)> = sentence_ends(rest)
        .into_iter()
        .map(|end| {
            let sentence = rest[start..end].trim().to_owned();
            start = end;
            (sentence, end)
        })
        .collect();
    out.retain(|(s, _)| !s.is_empty());
    out
}

/// Morceaux d'un texte donné à traduire, phrase par phrase : une demande
/// trop longue serait coupée par la limite de réponse du modèle. Une phrase
/// sans fin est coupée au-delà de [`PIECE_MAX`] caractères entre deux mots ou
/// après une virgule ; sans l'un ni l'autre (thaï), au double.
pub fn pieces(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut piece = String::new();
        let mut ends = sentence_ends(line).into_iter().peekable();
        for (i, c) in line.char_indices() {
            piece.push(c);
            let ended = ends.next_if_eq(&(i + c.len_utf8())).is_some()
                || (piece.chars().count() >= PIECE_MAX
                    && (c.is_whitespace() || matches!(c, '，' | '、' | '；')))
                || piece.chars().count() >= 2 * PIECE_MAX;
            if ended {
                out.push(std::mem::take(&mut piece));
            }
        }
        out.push(piece);
    }
    out.iter()
        .map(|p| p.trim().to_owned())
        .filter(|p| !p.is_empty())
        .collect()
}

/// Caractères d'un morceau sans ponctuation, au plus (à un mot près).
pub const PIECE_MAX: usize = 300;

/// Ajoute à `text` la phrase traduite suivante, dans la langue `to` : une
/// espace entre les deux, sauf en chinois et en japonais.
pub fn append(text: &mut String, next: &str, to: &Lang) {
    if !text.is_empty() && !matches!(to.primary().as_str(), "zh" | "ja") {
        text.push(' ');
    }
    text.push_str(next);
}

fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Traduction d'une voie en direct : reçoit le texte en cours et définitif
/// de la reconnaissance vocale, donne les textes à traduire un par un, et
/// le français à afficher.
#[derive(Debug, Default)]
pub struct Streaming {
    segments: BTreeMap<u64, Segment>,
    /// Traductions obligatoires, dans l'ordre (figées, définitives).
    jobs: VecDeque<Job>,
    /// Dernière fin ouverte demandée, la seule traduite.
    tail: Option<(u64, String)>,
    /// Phrases rendues en tout ou en partie dans leur langue, jusqu'à
    /// [`Self::left_as_is`].
    left: BTreeSet<u64>,
}

impl Streaming {
    pub fn new() -> Self {
        Self::default()
    }

    /// Événement de la reconnaissance vocale (identifiants et bornes de la
    /// voie) ; rend le texte d'origine en cours, ou l'événement s'il n'est pas
    /// à traduire, et la phrase confirmée telle qu'elle est déjà traduite.
    pub fn push(&mut self, event: SttEvent) -> Vec<SttEvent> {
        match event {
            SttEvent::Partial { id, text } => {
                let text = normalize(&text);
                self.partial(id, &text);
                vec![SttEvent::OriginalPartial { id: Some(id), text }]
            }
            SttEvent::Final {
                id,
                text,
                start,
                end,
                provisional,
            } => {
                let mut out = vec![SttEvent::OriginalPartial {
                    id: Some(id),
                    text: String::new(),
                }];
                out.extend(self.finish(id, &normalize(&text), (start, end, provisional)));
                out
            }
            other => vec![other],
        }
    }

    fn freeze(&mut self, id: u64, sentence: String) {
        let s = self.segments.entry(id).or_default();
        s.frozen.push(sentence.clone());
        self.jobs.push_back(Job {
            segment: id,
            kind: JobKind::Frozen(s.frozen.len() - 1),
            text: sentence,
            prefix: String::new(),
        });
        s.reset_tail();
        self.forget_tail(id);
    }

    /// La fin ouverte en attente pour ce segment est périmée.
    fn forget_tail(&mut self, id: u64) {
        if self.tail.as_ref().is_some_and(|(t, _)| *t == id) {
            self.tail = None;
        }
    }

    fn partial(&mut self, id: u64, text: &str) {
        if self.segments.get(&id).is_some_and(|s| s.last.is_some()) {
            return;
        }
        let s = self.segments.entry(id).or_default();
        let (keep, _) = s.kept(text);
        if keep < s.frozen.len() {
            s.truncate(keep);
            self.jobs
                .retain(|j| j.segment != id || !matches!(j.kind, JobKind::Frozen(n) if n >= keep));
            s.reset_tail();
            self.forget_tail(id);
        }
        let s = &self.segments[&id];
        let (_, covered) = s.kept(text);
        let rest = text[covered..].trim().to_owned();
        let all = ends_sentence(&rest);
        for (sentence, end) in sentences(&rest) {
            // Complète si le texte continue après elle, ou s'arrête sur une
            // fin de phrase.
            if end < rest.len() || all {
                self.freeze(id, sentence);
            }
        }
        let s = &self.segments[&id];
        let (_, covered) = s.kept(text);
        let mut rest = text[covered..].trim().to_owned();
        let body = rest
            .char_indices()
            .next_back()
            .map_or("", |(last, _)| &rest[..last]);
        if word_count(&rest) > COMMA_WORDS
            && let Some(end) = last_comma(body)
        {
            let cut = rest[..end].trim().to_owned();
            if word_count(&cut) >= COMMA_MIN_WORDS {
                rest = rest[end..].trim().to_owned();
                self.freeze(id, cut);
            }
        }
        // Le dernier mot peut être coupé : gardé seulement après une
        // ponctuation.
        if !(rest.ends_with([',', '，', '、']) || ends_sentence(&rest)) {
            rest = without_last_unit(&rest).to_owned();
        }
        let s = self.segments.get_mut(&id).expect("segment");
        let words = word_count(&rest);
        if words >= 3 && words >= s.tail_words + 2 {
            s.tail = rest.clone();
            self.tail = Some((id, rest));
        }
    }

    /// Texte définitif de la phrase ; rend sa traduction si elle est déjà faite.
    fn finish(
        &mut self,
        id: u64,
        text: &str,
        span: (Option<f64>, Option<f64>, bool),
    ) -> Vec<SttEvent> {
        self.forget_tail(id);
        let s = self.segments.entry(id).or_default();
        if s.last.is_some() && s.source == text {
            // Confirmé tel quel : sa traduction, faite ou en route, vaut.
            s.last = Some(span);
            return self.settled(id).unwrap_or_default();
        }
        s.source = text.to_owned();
        if s.last.is_some() {
            // Texte définitif réécrit (Cohere, ou coupé par voix) : tout est
            // retraduit ; ce qui attendait l'ancien ne sert plus.
            s.last = Some(span);
            s.truncate(0);
            s.as_is.clear();
            s.final_tr = None;
            s.final_src = text.to_owned();
            s.reset_tail();
            self.jobs.retain(|j| j.segment != id);
            self.jobs.push_back(Job {
                segment: id,
                kind: JobKind::Final,
                text: text.to_owned(),
                prefix: String::new(),
            });
            return Vec::new();
        }
        let (keep, covered) = s.kept(text);
        s.truncate(keep);
        s.last = Some(span);
        let rest = text[covered..].trim().to_owned();
        // Les traductions figées en attente au-delà du texte définitif ne
        // servent plus (la suite viendra dans le segment suivant).
        self.jobs
            .retain(|j| !(j.segment == id && matches!(j.kind, JobKind::Frozen(n) if n >= keep)));
        s.final_src = rest.clone();
        self.jobs.push_back(Job {
            segment: id,
            kind: JobKind::Final,
            text: rest,
            prefix: String::new(),
        });
        Vec::new()
    }

    /// Phrase finie dont tout est traduit : sa traduction et son original.
    fn settled(&mut self, id: u64) -> Option<Vec<SttEvent>> {
        let s = self.segments.get_mut(&id)?;
        let (start, end, provisional) = s.last?;
        if s.final_tr.is_none() || s.frozen.len() != s.frozen_tr.len() {
            return None;
        }
        s.shown = s.display();
        if !s.as_is.is_empty() {
            self.left.insert(id);
        }
        let out = vec![
            SttEvent::Final {
                id,
                text: s.shown.clone(),
                start,
                end,
                provisional,
            },
            SttEvent::Original {
                id,
                text: s.source.clone(),
            },
        ];
        // Segment clos : son état ne sert plus qu'à une réécriture.
        if !provisional {
            self.segments.remove(&id);
        }
        Some(out)
    }

    /// Prochaine traduction : les obligatoires d'abord, sinon la dernière fin
    /// ouverte.
    pub fn next_job(&mut self) -> Option<Job> {
        if let Some(job) = self.jobs.pop_front() {
            return Some(job);
        }
        let (segment, text) = self.tail.take()?;
        let prefix = self.segments.get(&segment)?.tail_tr.clone();
        Some(Job {
            segment,
            kind: JobKind::Tail,
            text,
            prefix,
        })
    }

    /// Rien en attente de traduction.
    pub fn idle(&self) -> bool {
        self.jobs.is_empty() && self.tail.is_none()
    }

    /// `job` n'a pas pu être traduit : une phrase finie reste telle quelle ;
    /// d'une fin ouverte, rien, sa source serait imposée en début des
    /// traductions suivantes.
    pub fn failed(&mut self, job: &Job) -> Vec<SttEvent> {
        match job.kind {
            JobKind::Tail => Vec::new(),
            JobKind::Frozen(_) | JobKind::Final => self.place(job, job.text.clone(), true),
        }
    }

    /// La phrase `id` vient d'être rendue ([`SttEvent::Final`]) en tout ou en
    /// partie dans sa langue ; ne le dit qu'une fois.
    pub fn left_as_is(&mut self, id: u64) -> bool {
        self.left.remove(&id)
    }

    /// Traduction de `job` reçue (`fr` : début imposé compris) ; renvoie le
    /// français à afficher.
    pub fn done(&mut self, job: &Job, fr: String) -> Vec<SttEvent> {
        self.place(job, fr, false)
    }

    /// Pose le texte de `job` à sa place ; `as_is` : resté dans sa langue.
    fn place(&mut self, job: &Job, fr: String, as_is: bool) -> Vec<SttEvent> {
        let Some(s) = self.segments.get_mut(&job.segment) else {
            return Vec::new();
        };
        match job.kind {
            JobKind::Frozen(n) => {
                if s.frozen.get(n) != Some(&job.text) {
                    return Vec::new();
                }
                s.frozen_tr.insert(n, fr);
            }
            JobKind::Final => {
                if job.text != s.final_src {
                    return Vec::new();
                }
                s.final_tr = Some(fr);
            }
            JobKind::Tail => {
                if s.last.is_some() || (job.text != s.tail && !s.tail.starts_with(&job.text)) {
                    return Vec::new();
                }
                if s.prev_tr.is_empty() && s.tail_tr.is_empty() {
                    // Première traduction : affichée tout de suite.
                    s.tail_tr = fr.clone();
                } else if !s.prev_tr.is_empty() {
                    let agreed = common_start(&s.prev_tr, &fr);
                    if units(agreed).len() > units(&s.tail_tr).len() {
                        s.tail_tr = agreed.to_owned();
                    }
                }
                s.prev_tr = fr;
                s.tail_words = word_count(&job.text);
            }
        }
        if as_is {
            s.as_is.insert(job.kind);
        } else {
            s.as_is.remove(&job.kind);
        }
        let id = job.segment;
        let display = s.display();
        if let Some(settled) = self.settled(id) {
            return settled;
        }
        let s = self.segments.get_mut(&id).expect("segment en cours");
        if display.is_empty() || display == s.shown {
            return Vec::new();
        }
        s.shown = display.clone();
        vec![SttEvent::Partial { id, text: display }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn partial(id: u64, text: &str) -> SttEvent {
        SttEvent::Partial {
            id,
            text: text.into(),
        }
    }

    fn fin(id: u64, text: &str) -> SttEvent {
        SttEvent::Final {
            id,
            text: text.into(),
            start: Some(1.0),
            end: Some(2.0),
            provisional: false,
        }
    }

    fn original(id: u64, text: &str) -> SttEvent {
        SttEvent::Original {
            id,
            text: text.into(),
        }
    }

    #[test]
    fn reads_what_its_card_declares() {
        for code in [
            "auto",
            "fr",
            "pt-BR",
            "zh-Hant",
            "cmn-Hans-CN",
            "kk-KZ",
            "mn-MN",
        ] {
            assert!(reads(&Lang::new(code)), "{code}");
        }
        for code in ["ha-NG", "bs-BA", "ln-CD", "rup-BG", "kea-CV"] {
            assert!(!reads(&Lang::new(code)), "{code}");
        }
    }

    /// Figée sa phrase, une fin ouverte en attente ou en route ne vaut plus :
    /// sinon l'écran montrerait le début de la phrase après elle.
    #[test]
    fn an_open_end_is_dropped_once_its_sentence_is_frozen() {
        let mut s = Streaming::new();
        s.push(partial(1, "The sons of the old"));
        s.push(partial(1, "The sons of the old king left. They"));
        let job = s.next_job().unwrap();
        assert_eq!(job.kind, JobKind::Frozen(0));
        assert!(s.idle(), "la fin ouverte périmée est partie");
        s.push(partial(2, "We will see you"));
        let tail = std::iter::from_fn(|| s.next_job())
            .find(|j| j.kind == JobKind::Tail)
            .unwrap();
        s.push(partial(2, "We will see you soon. Bye"));
        assert!(s.done(&tail, "Nous verrons".into()).is_empty());
    }

    /// Un point en fin de texte en cours peut être celui d'un nombre pas
    /// encore fini : la phrase figée est reprise entière.
    #[test]
    fn a_number_cut_at_its_point_is_translated_whole() {
        let mut s = Streaming::new();
        s.push(partial(1, "It costs 3."));
        s.push(partial(1, "It costs 3.5 million dollars."));
        let texts: Vec<String> = std::iter::from_fn(|| s.next_job())
            .map(|j| j.text)
            .collect();
        assert_eq!(texts, ["It costs 3.5 million dollars."]);
    }

    /// De même quand la suite montre que le point abrégeait, ou faisait un
    /// ordinal ; une vraie phrase reste figée.
    #[test]
    fn a_point_that_did_not_end_the_sentence_is_taken_back() {
        let texts = |first: &str, then: &str| {
            let mut s = Streaming::new();
            s.push(partial(1, first));
            s.push(partial(1, then));
            std::iter::from_fn(|| s.next_job())
                .map(|j| j.text)
                .collect::<Vec<_>>()
        };
        for (first, then) in [
            (
                "Wir treffen uns am 3.",
                "Wir treffen uns am 3. Mai in Berlin.",
            ),
            ("Voir la page p.", "Voir la page p. 12 du livre."),
            ("Des pommes, etc.", "Des pommes, etc. et des poires."),
        ] {
            assert_eq!(texts(first, then), [then]);
        }
        assert_eq!(
            texts("Il en a 3.", "Il en a 3. Mais non."),
            ["Il en a 3.", "Mais non."]
        );
    }

    /// Sans fin de phrase : coupé après une virgule chinoise, ou d'office.
    #[test]
    fn text_without_spaces_is_still_cut() {
        for (text, longest) in [
            ("会议改到下周四下午，".repeat(100), PIECE_MAX + 10),
            ("ประชุม".repeat(300), 2 * PIECE_MAX),
        ] {
            let got = pieces(&text);
            assert!(got.len() > 1);
            assert!(got.iter().all(|p| p.chars().count() <= longest));
            assert_eq!(got.concat(), text);
        }
    }

    #[test]
    fn a_given_text_is_cut_into_sentences() {
        assert_eq!(
            pieces("Un. Deux ? Version 2.5 du jeu\n\n好。再见！ fin"),
            [
                "Un.",
                "Deux ?",
                "Version 2.5 du jeu",
                "好。",
                "再见！",
                "fin"
            ]
        );
        let long = "mot ".repeat(200);
        let cut = pieces(&long);
        assert!(cut.len() > 2 && cut.iter().all(|c| c.chars().count() <= 304));
        assert_eq!(cut.join(" "), long.trim());
    }

    #[test]
    fn the_original_in_progress_is_given_back() {
        let mut s = Streaming::new();
        assert_eq!(
            s.push(partial(0, "Hello  there")),
            [SttEvent::OriginalPartial {
                id: Some(0),
                text: "Hello there".into(),
            }]
        );
        assert_eq!(
            s.push(fin(0, "Hello there.")),
            [SttEvent::OriginalPartial {
                id: Some(0),
                text: String::new(),
            }]
        );
    }

    /// Écrite provisoire, puis confirmée une fois les voix connues : une seule
    /// traduction, que le texte soit confirmé avant ou après elle.
    #[test]
    fn a_confirmed_sentence_is_not_translated_again() {
        let provisional = |text: &str| SttEvent::Final {
            id: 0,
            text: text.into(),
            start: Some(1.0),
            end: Some(2.5),
            provisional: true,
        };
        let done = |provisional, end| {
            vec![
                SttEvent::Final {
                    id: 0,
                    text: "Bonjour à tous.".into(),
                    start: Some(1.0),
                    end: Some(end),
                    provisional,
                },
                original(0, "Hello everyone."),
            ]
        };
        // Déjà traduite : rendue aussitôt, définitive.
        let mut s = Streaming::new();
        s.push(provisional("Hello everyone."));
        let job = s.next_job().unwrap();
        assert_eq!(s.done(&job, "Bonjour à tous.".into()), done(true, 2.5));
        assert_eq!(s.push(fin(0, "Hello everyone."))[1..], done(false, 2.0));
        assert!(s.idle());
        // En route : celle-là sert.
        let mut s = Streaming::new();
        s.push(provisional("Hello everyone."));
        let job = s.next_job().unwrap();
        assert_eq!(s.push(fin(0, "Hello everyone.")).len(), 1);
        assert!(s.idle());
        assert_eq!(s.done(&job, "Bonjour à tous.".into()), done(false, 2.0));
        // Réécrite : retraduite.
        let mut s = Streaming::new();
        s.push(provisional("Hello every one."));
        let job = s.next_job().unwrap();
        s.push(fin(0, "Hello everyone."));
        assert!(s.done(&job, "Bonjour chacun.".into()).is_empty());
        assert_eq!(s.next_job().unwrap().text, "Hello everyone.");
    }

    /// Traducteur d'essai : « FR(texte) », début imposé respecté.
    fn run(s: &mut Streaming, tr: impl Fn(&str) -> String) -> Vec<SttEvent> {
        let mut out = Vec::new();
        while let Some(job) = s.next_job() {
            let full = tr(&job.text);
            let fr = match full.strip_prefix(job.prefix.as_str()) {
                Some(rest) if !job.prefix.is_empty() => completed(&job.prefix, rest),
                _ => full,
            };
            out.extend(s.done(&job, fr));
        }
        out
    }

    fn upper(t: &str) -> String {
        t.to_uppercase()
    }

    /// En japonais, aucune espace entre les phrases : figées une fois, elles
    /// ne sont pas retraduites aux textes suivants, et se rejoignent sans.
    #[test]
    fn sentences_without_spaces_are_translated_once() {
        let mut s = Streaming::new();
        let asked = std::cell::RefCell::new(Vec::new());
        let mut shown = Vec::new();
        for event in [
            partial(0, "今日は。明日は"),
            partial(0, "今日は。明日は。晴れ"),
            partial(0, "今日は。明日は。晴れ"),
            fin(0, "今日は。明日は。晴れです。"),
        ] {
            s.push(event);
            shown.extend(run(&mut s, |t| {
                asked.borrow_mut().push(t.to_owned());
                t.to_owned()
            }));
        }
        assert_eq!(asked.into_inner(), ["今日は。", "明日は。", "晴れです。"]);
        assert_eq!(
            shown[shown.len() - 2..],
            [
                fin(0, "今日は。明日は。晴れです。"),
                original(0, "今日は。明日は。晴れです。")
            ]
        );
    }

    /// Sans espaces entre les mots, la phrase en cours se traduit quand
    /// même, sans son dernier caractère, peut-être coupé.
    #[test]
    fn an_open_sentence_without_spaces_is_translated() {
        let mut s = Streaming::new();
        s.push(partial(0, "今日はとてもいい"));
        let job = s.next_job().expect("traduction en cours de phrase");
        assert_eq!(
            (job.kind, job.text.as_str()),
            (JobKind::Tail, "今日はとてもい")
        );
    }

    /// Une traduction sans espaces avance caractère par caractère, sur ce
    /// que deux traductions successives partagent.
    #[test]
    fn a_translation_without_spaces_grows_on_agreed_signs() {
        let mut s = Streaming::new();
        let mut shown = Vec::new();
        for (heard, told) in [
            ("The weather is very", "今天天气很"),
            ("The weather is very nice and", "今天天气很好而且"),
            (
                "The weather is very nice and warm today",
                "今天天气很好而且很暖和",
            ),
        ] {
            s.push(partial(0, heard));
            let job = s.next_job().expect("fin ouverte");
            shown.extend(s.done(&job, told.into()));
        }
        assert_eq!(
            shown,
            [partial(0, "今天天气很"), partial(0, "今天天气很好而且")]
        );
    }

    /// Une longue phrase chinoise ou japonaise se fige à sa dernière virgule.
    #[test]
    fn a_long_sentence_is_kept_up_to_a_wide_comma() {
        let mut s = Streaming::new();
        let head = "会议改到下周四下午三点在二楼的大会议室举行，";
        s.push(partial(
            0,
            &format!("{head}请大家准时参加并带好上次的会议记录"),
        ));
        let job = s.next_job().expect("phrase figée");
        assert_eq!((job.kind, job.text.as_str()), (JobKind::Frozen(0), head));
    }

    /// La fin ouverte continue le français affiché ; la phrase finie, figée en
    /// route ou définitive, est traduite d'un bloc.
    #[test]
    fn a_finished_sentence_never_continues_what_is_shown() {
        let mut s = Streaming::new();
        s.push(partial(0, "The sons of the"));
        let tail = s.next_job().expect("fin ouverte");
        s.done(&tail, "Les fils".into());
        s.push(partial(0, "The sons of the old king"));
        let tail = s.next_job().expect("fin ouverte");
        assert_eq!(
            (tail.kind, tail.prefix.as_str()),
            (JobKind::Tail, "Les fils")
        );
        s.push(partial(0, "The sons of the old king left. They"));
        let frozen = s.next_job().expect("phrase figée");
        assert_eq!(
            (frozen.kind, frozen.prefix.as_str()),
            (JobKind::Frozen(0), "")
        );
        s.push(fin(
            0,
            "The sons of the old king left. They never came back.",
        ));
        let jobs: Vec<Job> = std::iter::from_fn(|| s.next_job()).collect();
        assert_eq!(jobs.len(), 1);
        assert_eq!(
            (jobs[0].kind, jobs[0].prefix.as_str()),
            (JobKind::Final, "")
        );
    }

    #[test]
    fn finished_sentences_are_translated_once_and_kept() {
        let mut s = Streaming::new();
        s.push(partial(0, "Hello there. How are"));
        let jobs: Vec<Job> = std::iter::from_fn(|| s.next_job()).collect();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].text, "Hello there.");
        assert_eq!(jobs[0].kind, JobKind::Frozen(0));
        let out = s.done(&jobs[0], "Bonjour.".into());
        assert_eq!(out, [partial(0, "Bonjour.")]);
    }

    #[test]
    fn the_first_tail_shows_at_once_then_only_agreed_words() {
        let mut s = Streaming::new();
        s.push(partial(0, "one two three four"));
        let job = s.next_job().unwrap();
        assert_eq!(
            (job.kind, job.text.as_str()),
            (JobKind::Tail, "one two three")
        );
        assert_eq!(
            s.done(&job, "un deux trois".into()),
            [partial(0, "un deux trois")]
        );
        s.push(partial(0, "one two three four five six"));
        let job = s.next_job().unwrap();
        assert_eq!(job.prefix, "un deux trois");
        // Désaccord sur la suite : rien de nouveau à l'écran.
        assert!(s.done(&job, "un deux trois quatre cinq".into()).is_empty());
        s.push(partial(0, "one two three four five six seven eight"));
        let job = s.next_job().unwrap();
        assert_eq!(
            s.done(&job, "un deux trois quatre cinq six sept".into()),
            [partial(0, "un deux trois quatre cinq")]
        );
    }

    #[test]
    fn the_final_text_is_translated_whole() {
        let mut s = Streaming::new();
        s.push(partial(0, "one two three four"));
        run(&mut s, upper);
        s.push(fin(0, "one two three four five"));
        let job = s.next_job().unwrap();
        assert_eq!((job.kind, job.prefix.as_str()), (JobKind::Final, ""));
        let out = s.done(&job, "ONE TWO THREE FOUR FIVE".into());
        assert_eq!(
            out,
            [
                fin(0, "ONE TWO THREE FOUR FIVE"),
                original(0, "one two three four five")
            ]
        );
        assert!(s.idle());
    }

    #[test]
    fn a_final_waits_for_its_frozen_sentences() {
        let mut s = Streaming::new();
        s.push(partial(0, "First one. Second"));
        s.push(fin(0, "First one. Second one."));
        let out = run(&mut s, upper);
        assert_eq!(
            out[out.len() - 2..],
            [
                fin(0, "FIRST ONE. SECOND ONE."),
                original(0, "First one. Second one.")
            ]
        );
    }

    #[test]
    fn frozen_sentences_no_longer_heard_are_dropped() {
        let mut s = Streaming::new();
        s.push(partial(0, "Hello there. And"));
        run(&mut s, upper);
        // La reconnaissance a réécrit le début.
        s.push(partial(0, "Hello their friends and family"));
        let out = run(&mut s, upper);
        assert_eq!(out, [partial(0, "HELLO THEIR FRIENDS AND")]);
    }

    #[test]
    fn a_long_tail_is_frozen_at_its_last_comma() {
        let mut s = Streaming::new();
        let long = "a b c d e f g h, i j k l m n o p q r s t u";
        s.push(partial(0, long));
        let job = s.next_job().unwrap();
        assert_eq!(
            (job.kind, job.text.as_str()),
            (JobKind::Frozen(0), "a b c d e f g h,")
        );
    }

    #[test]
    fn a_comma_inside_a_number_is_not_a_cut() {
        for number in ["25,000", "3,5"] {
            let mut s = Streaming::new();
            let long = format!("a b c d e f g h i j k l m n o p q r {number} s t u");
            s.push(partial(0, &long));
            let job = s.next_job().unwrap();
            assert_eq!(job.kind, JobKind::Tail);
            assert!(job.text.contains(number), "{:?}", job.text);
        }
    }

    /// Une phrase ratée puis reprise en entier n'est plus laissée dans sa
    /// langue ; ratée en partie, elle l'est.
    #[test]
    fn a_sentence_is_left_as_is_only_while_a_part_of_it_is() {
        let text = |events: Vec<SttEvent>| match events.first() {
            Some(SttEvent::Final { text, .. }) => text.clone(),
            other => panic!("{other:?}"),
        };
        // Le texte provisoire rate, le définitif est traduit.
        let mut s = Streaming::new();
        let mut first = fin(0, "He went home");
        if let SttEvent::Final { provisional, .. } = &mut first {
            *provisional = true;
        }
        s.push(first);
        let job = s.next_job().unwrap();
        assert_eq!(text(s.failed(&job)), "He went home");
        assert!(s.left_as_is(0));
        s.push(fin(0, "He went home."));
        let job = s.next_job().unwrap();
        assert_eq!(
            text(s.done(&job, "Il est rentré.".into())),
            "Il est rentré."
        );
        assert!(!s.left_as_is(0));
        // Une phrase figée rate, la suite est traduite.
        s.push(partial(1, "He went home. Then he"));
        let frozen = s.next_job().unwrap();
        assert_eq!(frozen.kind, JobKind::Frozen(0));
        s.failed(&frozen);
        s.push(fin(1, "He went home. Then he slept."));
        let job = s.next_job().unwrap();
        s.done(&job, "Puis il a dormi.".into());
        assert!(s.left_as_is(1) && !s.left_as_is(1));
        // … ou elle est reconnue autrement : retraduite, elle ne l'est plus.
        s.push(partial(2, "He went home. Then he"));
        let frozen = s.next_job().unwrap();
        s.failed(&frozen);
        s.push(fin(2, "He went away. Then he slept."));
        let job = s.next_job().unwrap();
        assert_eq!(job.text, "He went away. Then he slept.");
        s.done(&job, "Il est parti. Puis il a dormi.".into());
        assert!(!s.left_as_is(2));
    }

    /// La virgule où l'on a coupé devient celle d'un nombre : la coupe est
    /// reprise.
    #[test]
    fn a_cut_after_a_comma_is_undone_inside_a_number() {
        let head = "a b c d e f g h i j k l m n o p q 25,";
        let mut s = Streaming::new();
        s.push(partial(0, &format!("{head} r s t")));
        let job = s.next_job().unwrap();
        assert_eq!((job.kind, job.text.as_str()), (JobKind::Frozen(0), head));
        s.done(&job, "début".into());
        s.push(fin(0, &format!("{head}000 dollars.")));
        let job = s.next_job().unwrap();
        assert_eq!(job.text, format!("{head}000 dollars."));
    }

    /// Fin ouverte non traduite : la source n'est ni affichée ni imposée en
    /// début des traductions suivantes.
    #[test]
    fn a_failed_tail_leaves_nothing_behind() {
        let mut s = Streaming::new();
        s.push(partial(0, "one two three four"));
        let job = s.next_job().unwrap();
        assert_eq!(job.kind, JobKind::Tail);
        assert!(s.failed(&job).is_empty());
        s.push(partial(0, "one two three four five six"));
        assert_eq!(s.next_job().unwrap().prefix, "");
        s.push(fin(0, "one two three four five six"));
        let job = s.next_job().unwrap();
        assert_eq!((job.kind, job.prefix.as_str()), (JobKind::Final, ""));
        // Phrase finie non traduite : laissée telle quelle.
        assert_eq!(
            s.failed(&job),
            [
                fin(0, "one two three four five six"),
                original(0, "one two three four five six")
            ]
        );
    }

    #[test]
    fn a_rewritten_final_is_translated_again_whole() {
        let mut s = Streaming::new();
        s.push(SttEvent::Final {
            id: 3,
            text: "Rough text.".into(),
            start: None,
            end: None,
            provisional: true,
        });
        let out = run(&mut s, upper);
        assert!(
            matches!(&out[..], [SttEvent::Final { provisional: true, text, .. }, SttEvent::Original { text: o, .. }] if text == "ROUGH TEXT." && o == "Rough text.")
        );
        s.push(fin(3, "Good text."));
        let job = s.next_job().unwrap();
        assert_eq!((job.kind, job.prefix.as_str()), (JobKind::Final, ""));
        assert_eq!(
            s.done(&job, "BON.".into()),
            [fin(3, "BON."), original(3, "Good text.")]
        );
    }

    /// Texte provisoire, puis définitif réécrit pendant que le provisoire se
    /// traduit : la traduction du provisoire, arrivée après, ne passe pas
    /// pour celle du définitif.
    #[test]
    fn a_translation_of_a_rewritten_text_arriving_late_is_dropped() {
        let mut s = Streaming::new();
        s.push(SttEvent::Final {
            id: 4,
            text: "One two, three four".into(),
            start: Some(0.0),
            end: Some(1.0),
            provisional: true,
        });
        let stale = s.next_job().unwrap();
        s.push(fin(4, "One two."));
        assert!(s.done(&stale, "UN DEUX, TROIS QUATRE".into()).is_empty());
        let job = s.next_job().unwrap();
        assert_eq!((job.kind, job.text.as_str()), (JobKind::Final, "One two."));
        assert_eq!(
            s.done(&job, "UN DEUX.".into()),
            [fin(4, "UN DEUX."), original(4, "One two.")]
        );
        assert!(s.next_job().is_none());
    }

    /// Le texte provisoire attend sa traduction quand le définitif arrive :
    /// seule celle du définitif est demandée.
    #[test]
    fn a_rewritten_text_drops_the_waiting_translations_of_the_old_one() {
        let mut s = Streaming::new();
        s.push(partial(5, "Hello there. How are"));
        s.push(SttEvent::Final {
            id: 5,
            text: "Hello there. How are you".into(),
            start: None,
            end: None,
            provisional: true,
        });
        s.push(fin(5, "Hello there."));
        let jobs: Vec<Job> = std::iter::from_fn(|| s.next_job()).collect();
        assert_eq!(jobs.len(), 1);
        assert_eq!(
            (jobs[0].kind, jobs[0].text.as_str()),
            (JobKind::Final, "Hello there.")
        );
    }

    #[test]
    fn known_languages_have_their_english_name() {
        assert_eq!(target_name(&Lang::new("fr")), Some("French"));
        assert_eq!(target_name(&Lang::new("pt-BR")), Some("Portuguese"));
        assert_eq!(
            target_name(&Lang::new("zh-Hant")),
            Some("Traditional Chinese")
        );
        for code in ["zh-TW", "zh-hk", "zh-MO", "zh-Hant-TW"] {
            assert_eq!(
                target_name(&Lang::new(code)),
                Some("Traditional Chinese"),
                "{code}"
            );
        }
        for code in ["zh-CN", "zh-Hans-HK"] {
            assert_eq!(target_name(&Lang::new(code)), Some("Chinese"), "{code}");
        }
        assert_eq!(target_name(&Lang::new("xx")), None);
    }

    #[test]
    fn the_prompt_ends_with_the_imposed_start() {
        let p = prompt("French", "Hello", "Bon");
        assert!(p.ends_with("Hello<｜hy_Assistant｜>Bon"));
        assert_eq!(completed("Bonjour", " à tous"), "Bonjour à tous");
    }

    #[test]
    fn translated_sentences_are_joined_as_the_language_writes_them() {
        let join = |to: &str| {
            let mut text = String::new();
            for next in ["A.", "B."] {
                append(&mut text, next, &Lang::new(to));
            }
            text
        };
        assert_eq!((join("en"), join("zh-CN")), ("A. B.".into(), "A.B.".into()));
    }
}
