//! Sauvegarde externe — outil de sauvegarde personnel multiplateforme.
//!
//! L'utilisateur ouvre lui-même ce programme depuis le disque externe, vérifie
//! et confirme la liste des dossiers à sauvegarder, puis lance la copie. La
//! copie est incrémentale (façon rsync) : seuls les fichiers nouveaux ou
//! modifiés sont recopiés. Rien n'est copié avant un clic explicite sur
//! « Démarrer la sauvegarde » puis une confirmation.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod autostart;
mod checksum;
mod health;
#[cfg(target_os = "linux")]
mod desktop;
mod engine;
mod paths;
mod phone;
mod theme;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Color32, CornerRadius, Frame, Layout, Margin, Rect, RichText, Role, Sense, Shadow,
    Stroke, Ui, UiBuilder, Vec2, WidgetInfo, pos2, vec2,
};
use serde_json::{Value, json};

use engine::{FolderReport, Mode, Msg, Phase, Stats};
use paths::*;
use theme::{Icon, Kind, pal, regular, semibold};

const MAX_LOG_LINES: usize = 5000;

struct Row {
    /// identifiant stable (les messages du moteur s'y réfèrent)
    id: u64,
    category: String,
    path: String,
    enabled: bool,
    status: FolderStatus,
}

impl Row {
    /// Dossier d'un téléphone (et non de cet ordinateur).
    fn phone(&self) -> Option<phone::Location> {
        phone::Location::parse(&self.path)
    }
}

/// Téléphone déjà ajouté à la liste, et son dossier de sauvegarde.
#[derive(Clone, Debug, PartialEq)]
struct KnownPhone {
    serial: String,
    name: String,
    /// nom du dossier, à la racine du disque
    folder: String,
}

/// Recherche d'un téléphone à ajouter, tant que la boîte est ouverte.
struct PhoneSearch {
    rx: Receiver<Result<Vec<phone::Found>, phone::Trouble>>,
    cancel: Arc<AtomicBool>,
    /// dernier résultat ; `None` tant que rien n'est revenu
    state: Option<Result<Vec<phone::Found>, phone::Trouble>>,
    /// adresses des dossiers cochés
    chosen: HashSet<String>,
}

impl Drop for PhoneSearch {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Bilan mémorisé de la dernière sauvegarde réussie d'un dossier.
#[derive(Clone)]
struct Saved {
    when: String,
    files: u64,
    bytes: u64,
}

/// Ce que l'on sait de l'état d'un dossier sur le disque.
#[derive(Default)]
struct FolderStatus {
    /// `None` : pas encore vérifié
    phase: Option<Phase>,
    /// type d'exécution qui a produit `report`
    mode: Option<Mode>,
    report: FolderReport,
    saved: Option<Saved>,
}

#[derive(Clone, Copy, PartialEq)]
enum Tone {
    Ok,
    Warn,
    Bad,
    Busy,
    Neutral,
}

/// Ce qu'affiche la colonne d'état d'une ligne.
struct StatusView {
    chip: String,
    tone: Tone,
    spinner: bool,
    detail: String,
    /// part déjà sur le disque (ou progression), et ton de la barre
    bar: Option<(f32, Tone)>,
}

/// Fichiers et octets déjà présents (et à jour) sur le disque.
fn backed(st: &FolderStatus) -> (u64, u64) {
    let r = &st.report;
    if st.mode == Some(Mode::Backup) {
        (r.skipped + r.copied, r.skipped_bytes + r.copied_bytes)
    } else {
        (r.skipped, r.skipped_bytes)
    }
}

fn status_view(row: &Row, strict_mirror: bool, checking: bool) -> StatusView {
    let st = &row.status;
    let r = &st.report;
    let frac = |a: u64, b: u64| if b == 0 { 1.0 } else { (a as f64 / b as f64).clamp(0.0, 1.0) as f32 };
    let busy = |chip: String, detail: String, bar: Option<(f32, Tone)>| StatusView {
        chip,
        tone: Tone::Busy,
        spinner: true,
        detail,
        bar,
    };
    let analysing = st.mode == Some(Mode::Analyze);
    let saved_line = |s: &Saved| match french_when(&s.when) {
        Some(w) => format!("Sauvegardé {w} · {}", human_bytes(s.bytes as f64)),
        None => format!("{} · {}", plural(s.files, "fichier", "fichiers"), human_bytes(s.bytes as f64)),
    };

    if let Some(Phase::Phone(t)) = st.phase {
        return StatusView {
            chip: t.chip().into(),
            tone: Tone::Warn,
            spinner: false,
            // un téléphone n'est pas toujours là : rappeler sa dernière copie
            detail: match (&st.saved, t) {
                (Some(s), phone::Trouble::Absent) => saved_line(s),
                (_, phone::Trouble::Absent) => "Branchez-le, puis « Actualiser »".into(),
                (_, phone::Trouble::Locked) => "Choisir « Transfert de fichiers »".into(),
                (_, phone::Trouble::Busy) => "Utilisé par un autre programme".into(),
                (_, phone::Trouble::Denied) => "Le système refuse la lecture".into(),
                (_, phone::Trouble::Lost) => "Ne répond plus".into(),
                (_, phone::Trouble::Gone) => "Absent du téléphone".into(),
            },
            bar: None,
        };
    }
    if st.phase == Some(Phase::Missing)
        || (st.phase.is_none() && row.phone().is_none() && !Path::new(&row.path).is_dir())
    {
        return StatusView {
            chip: "Introuvable".into(),
            tone: Tone::Warn,
            spinner: false,
            detail: "Absent de cet ordinateur".into(),
            bar: None,
        };
    }
    if st.phase == Some(Phase::InsideBackup) {
        return StatusView {
            chip: "Ignoré".into(),
            tone: Tone::Bad,
            spinner: false,
            detail: "Dossier de sauvegarde".into(),
            bar: None,
        };
    }
    match st.phase {
        None => match (&st.saved, checking) {
            (Some(s), _) => StatusView {
                chip: if checking { "En attente…".into() } else { String::new() },
                tone: Tone::Neutral,
                spinner: false,
                detail: saved_line(s),
                bar: None,
            },
            (None, true) => StatusView {
                chip: "En attente…".into(),
                tone: Tone::Neutral,
                spinner: false,
                detail: String::new(),
                bar: None,
            },
            (None, false) => StatusView {
                chip: String::new(),
                tone: Tone::Neutral,
                spinner: false,
                detail: String::new(),
                bar: None,
            },
        },
        Some(Phase::Scanning) => {
            let chip = if analysing { "Vérification…" } else { "Recensement…" };
            let detail = if r.files > 0 { format!("{} trouvés", plural(r.files, "fichier", "fichiers")) } else { String::new() };
            busy(chip.into(), detail, None)
        }
        Some(Phase::Queued) => StatusView {
            chip: "En attente".into(),
            tone: Tone::Neutral,
            spinner: false,
            detail: format!("{} · {}", plural(r.files, "fichier", "fichiers"), human_bytes(r.bytes as f64)),
            bar: Some((0.0, Tone::Busy)),
        },
        Some(Phase::Working) => {
            let pct = (frac(r.processed_bytes, r.bytes) * 100.0) as u32;
            let detail = format!("{} / {} fichiers", fmt_int(r.processed), fmt_int(r.files));
            if analysing {
                busy(format!("Vérification… {pct} %"), detail, None)
            } else {
                StatusView {
                    chip: format!("{pct} %"),
                    tone: Tone::Busy,
                    spinner: false,
                    detail,
                    bar: Some((frac(r.processed_bytes, r.bytes), Tone::Busy)),
                }
            }
        }
        Some(Phase::Done) | Some(Phase::Interrupted) => {
            let (bf, bb) = backed(st);
            let missing = r.files.saturating_sub(bf);
            let missing_bytes = r.bytes.saturating_sub(bb);
            let bar_frac = frac(bb, r.bytes);
            let verified = st.mode == Some(Mode::Verify);
            let mut v = if st.phase == Some(Phase::Interrupted) {
                StatusView {
                    chip: "Interrompu".into(),
                    tone: Tone::Warn,
                    spinner: false,
                    detail: if r.files > 0 {
                        format!("{} encore à copier", plural(missing, "fichier", "fichiers"))
                    } else {
                        "Vérification interrompue".into()
                    },
                    bar: (r.files > 0).then_some((bar_frac, Tone::Warn)),
                }
            } else if verified && r.mismatched > 0 {
                StatusView {
                    chip: format!("{} différent{}", fmt_int(r.mismatched), if r.mismatched > 1 { "s" } else { "" }),
                    tone: Tone::Bad,
                    spinner: false,
                    detail: "Copies différentes de l'original".into(),
                    bar: Some((bar_frac, Tone::Warn)),
                }
            } else if verified && r.errors > 0 {
                StatusView {
                    chip: format!("{} illisible{}", fmt_int(r.errors), if r.errors > 1 { "s" } else { "" }),
                    tone: Tone::Bad,
                    spinner: false,
                    detail: "Voir le journal".into(),
                    bar: Some((bar_frac, Tone::Warn)),
                }
            } else if verified && missing == 0 && r.files > 0 {
                StatusView {
                    chip: "Vérifié".into(),
                    tone: Tone::Ok,
                    spinner: false,
                    detail: format!("{} identiques · {}", plural(r.files, "fichier", "fichiers"), human_bytes(r.bytes as f64)),
                    bar: Some((1.0, Tone::Ok)),
                }
            } else if r.files == 0 {
                StatusView { chip: "Vide".into(), tone: Tone::Neutral, spinner: false, detail: "Aucun fichier".into(), bar: None }
            } else if st.mode == Some(Mode::Backup) && r.errors > 0 {
                StatusView {
                    chip: plural(r.errors, "erreur", "erreurs"),
                    tone: Tone::Bad,
                    spinner: false,
                    detail: format!("{} non copiés · voir le journal", fmt_int(missing)),
                    bar: Some((bar_frac, Tone::Warn)),
                }
            } else if missing == 0 {
                StatusView {
                    chip: "À jour".into(),
                    tone: Tone::Ok,
                    spinner: false,
                    detail: format!("{} · {}", plural(r.files, "fichier", "fichiers"), human_bytes(r.bytes as f64)),
                    bar: Some((1.0, Tone::Ok)),
                }
            } else if bf == 0 {
                StatusView {
                    chip: "Jamais sauvegardé".into(),
                    tone: Tone::Warn,
                    spinner: false,
                    detail: format!("{} à copier", human_bytes(r.bytes as f64)),
                    bar: Some((0.0, Tone::Warn)),
                }
            } else {
                StatusView {
                    chip: format!("{} à copier", fmt_int(missing)),
                    tone: Tone::Warn,
                    spinner: false,
                    detail: format!("{} sur {} manquants", human_bytes(missing_bytes as f64), human_bytes(r.bytes as f64)),
                    bar: Some((bar_frac, Tone::Warn)),
                }
            };
            if strict_mirror && r.orphans > 0 && st.mode != Some(Mode::Backup) {
                v.detail.push_str(&format!(" · {} en trop", fmt_int(r.orphans)));
            }
            if r.excluded > 0 {
                v.detail.push_str(" · sauvegardes exclues");
            }
            v
        }
        Some(Phase::Missing | Phase::InsideBackup | Phase::Phone(_)) => unreachable!(),
    }
}

struct Analysis {
    rx: Receiver<Msg>,
    cancel: Arc<AtomicBool>,
}

struct Running {
    rx: Receiver<Msg>,
    cancel: Arc<AtomicBool>,
    handle: JoinHandle<()>,
    mode: Mode,
    /// réparation (recopie de fichiers trouvés différents par un contrôle)
    repair: bool,
}

/// Lance le moteur dans un thread ; les messages arrivent sur le récepteur.
fn spawn_engine(ctx: &egui::Context, params: engine::Params) -> (Receiver<Msg>, Arc<AtomicBool>, JoinHandle<()>) {
    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel2 = cancel.clone();
    let ctx2 = ctx.clone();
    let handle = std::thread::spawn(move || {
        engine::run(params, cancel2, |m| {
            let _ = tx.send(m);
            ctx2.request_repaint();
        });
    });
    (rx, cancel, handle)
}

/// Résultat de la dernière exécution, affiché dans la barre du bas.
struct Outcome {
    stats: Stats,
    mode: Mode,
    repair: bool,
    internal_error: bool,
}

impl Outcome {
    fn dry(&self) -> bool {
        self.mode == Mode::Simulate
    }
}

/// Disque de l'ordinateur et dossiers de la liste qui s'y trouvent.
struct SourceDisk {
    report: health::Report,
    rows: Vec<u64>,
}

/// Résultat d'une évaluation de santé (disque de sauvegarde + ordinateur).
struct HealthAll {
    dest: health::Report,
    sources: Vec<SourceDisk>,
}

/// Bilan du dernier contrôle du contenu (mémorisé sur le disque).
#[derive(Clone)]
struct VerifyInfo {
    when: String,
    identical: u64,
    mismatched: u64,
    unreadable: u64,
    outdated: u64,
}

enum Dialog {
    Confirm,
    ConfirmQuit,
    /// liste des copies différentes de l'original, pour les comparer
    Mismatches,
    /// choix des dossiers d'un téléphone
    AddPhone,
}

/// Demande issue du bilan affiché en bas.
#[derive(PartialEq)]
enum BannerAct {
    None,
    Repair,
    ShowMismatches,
}

#[derive(PartialEq)]
enum ConfirmAct {
    None,
    Start,
    Cancel,
}

#[derive(Clone, Copy, PartialEq)]
enum Overlap {
    None,
    /// le dossier contient le logiciel ou les sauvegardes (exclus de la copie)
    ContainsBackup,
    /// le dossier fait partie des sauvegardes : il est ignoré
    InsideBackup,
}

enum RowAction {
    Toggled,
    Remove,
}

struct App {
    rows: Vec<Row>,
    dry_run: bool,
    strict_mirror: bool,
    window: u32,
    dest: PathBuf,
    space: Option<Space>,
    last_backup: Option<String>,
    /// dossiers de sauvegarde présents sur ce disque (un par ordinateur et
    /// par compte), protégés contre les copies récursives
    backup_folders: Vec<String>,
    /// téléphones ajoutés, un dossier de sauvegarde chacun
    phones: Vec<KnownPhone>,
    phone_search: Option<PhoneSearch>,
    /// santé du disque de sauvegarde (None : en cours d'évaluation)
    health: Option<health::Report>,
    /// santé des disques de l'ordinateur qui portent les dossiers
    sources_health: Option<Vec<SourceDisk>>,
    health_rx: Option<Receiver<HealthAll>>,
    /// une nouvelle évaluation est demandée pendant qu'une autre tourne
    health_again: bool,
    last_verify: Option<VerifyInfo>,
    /// copies fausses à la relecture lors de la dernière sauvegarde (date, nombre)
    copy_check: Option<(String, u64)>,
    log: VecDeque<String>,
    show_log: bool,
    show_advanced: bool,
    current: String,
    /// `None` pendant l'analyse, puis (octets faits, total, fichiers faits, total)
    progress: Option<(u64, u64, u64, u64)>,
    running: Option<Running>,
    cancelling: bool,
    outcome: Option<Outcome>,
    log_file: Option<PathBuf>,
    dialog: Option<Dialog>,
    allow_close: bool,
    analysis: Option<Analysis>,
    analysis_started: bool,
    next_id: u64,
    ctx: Option<egui::Context>,
    /// ouvert par le système au branchement du disque
    plugged: bool,
    plugged_banner: bool,
    /// ouverture automatique sur cet ordinateur
    autostart: autostart::Support,
    autostart_on: bool,
    autostart_error: Option<String>,
}

impl Drop for App {
    /// Fenêtre fermée : les travaux en cours s'arrêtent (voir la fin de `main`).
    fn drop(&mut self) {
        let jobs = self.analysis.iter().map(|a| &a.cancel).chain(self.running.iter().map(|r| &r.cancel));
        jobs.for_each(|c| c.store(true, Ordering::Relaxed));
    }
}

impl App {
    fn new() -> Self {
        let mut app = App::empty(dest_base());
        app.load_sources();
        app.autostart = autostart::support();
        app.autostart_on = matches!(app.autostart, autostart::Support::Available { .. }) && autostart::is_enabled();
        app
    }

    fn empty(dest: PathBuf) -> Self {
        App {
            rows: Vec::new(),
            dry_run: false,
            strict_mirror: false,
            window: 2, // exFAT arrondit les dates : 2 s évite de tout recopier
            dest,
            space: disk_space(app_dir()),
            last_backup: None,
            backup_folders: Vec::new(),
            phones: Vec::new(),
            phone_search: None,
            health: None,
            sources_health: None,
            health_rx: None,
            health_again: false,
            last_verify: None,
            copy_check: None,
            log: VecDeque::new(),
            show_log: false,
            show_advanced: false,
            current: String::new(),
            progress: None,
            running: None,
            cancelling: false,
            outcome: None,
            log_file: None,
            dialog: None,
            allow_close: false,
            analysis: None,
            analysis_started: false,
            next_id: 1,
            ctx: None,
            plugged: false,
            plugged_banner: false,
            autostart: autostart::Support::Unavailable(String::new()),
            autostart_on: false,
            autostart_error: None,
        }
    }

    // ---------- sauvegardes récursives ----------
    /// Dossiers jamais recopiés s'ils se trouvent dans un dossier à
    /// sauvegarder : celui du logiciel (racine du disque, avec sa
    /// configuration) et celui des sauvegardes.
    /// Dossiers de sauvegarde de ce disque (de tous les ordinateurs).
    fn backup_dirs(&self) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = self.backup_folders.iter().map(|n| app_dir().join(n)).collect();
        if !v.contains(&self.dest) {
            v.push(self.dest.clone());
        }
        v.extend(self.phones.iter().map(|k| self.root().join(&k.folder)));
        v
    }

    /// Dossier qui contient ceux des sauvegardes (la racine du disque).
    fn root(&self) -> &Path {
        self.dest.parent().unwrap_or(app_dir())
    }

    /// Dossier des sauvegardes d'une source : celui de cet ordinateur, ou
    /// celui du téléphone.
    fn dest_of(&self, path: &str) -> PathBuf {
        let known = phone::Location::parse(path).and_then(|l| self.phones.iter().find(|k| k.serial == l.serial));
        known.map_or_else(|| self.dest.clone(), |k| self.root().join(&k.folder))
    }

    fn phone_name(&self, serial: &str) -> &str {
        self.phones.iter().find(|k| k.serial == serial).map_or("Téléphone", |k| k.name.as_str())
    }

    /// Emplacement d'une source, tel qu'affiché sous son nom.
    fn where_is(&self, row: &Row) -> String {
        match row.phone() {
            Some(l) => format!("{} · {}", self.phone_name(&l.serial), phone::pretty(&l)),
            None => short_path(&row.path),
        }
    }

    fn skip_dirs(&self) -> Vec<PathBuf> {
        let mut v = vec![app_dir().to_path_buf()];
        v.extend(self.backup_dirs());
        v
    }

    /// Une source située là-dedans ne serait qu'une copie de sauvegardes.
    fn forbidden_dirs(&self) -> Vec<PathBuf> {
        self.backup_dirs()
    }

    /// Relation entre un dossier à sauvegarder et le disque de sauvegarde.
    fn overlap(&self, row: &Row) -> Overlap {
        if row.phone().is_some() {
            return Overlap::None;
        }
        let src = engine::canon(Path::new(&row.path));
        if self.forbidden_dirs().iter().any(|f| engine::within(&src, &engine::canon(f))) {
            return Overlap::InsideBackup;
        }
        let contains = self.skip_dirs().iter().any(|s| {
            let s = engine::canon(s);
            engine::within(&s, &src) && s != src
        });
        if contains { Overlap::ContainsBackup } else { Overlap::None }
    }

    // ---------- noms des dossiers sur le disque ----------
    /// Ajoute un dossier sous son nom tel que l'utilisateur le voit
    /// (« Téléchargements » plutôt que « Downloads »), rendu unique.
    fn add_named_row(&mut self, fallback: &str, path: String) {
        let name = folder_category(Path::new(&path)).unwrap_or_else(|| fallback.to_string());
        let name = self.unique_category(&name, None);
        self.add_row(name, path, true);
    }

    /// Nom non encore pris par un autre dossier du même appareil (`serial` :
    /// téléphone ; `None` : cet ordinateur). Les disques exFAT ignorent la
    /// casse : « Documents », puis « Documents 2 »…
    fn unique_category(&self, name: &str, serial: Option<&str>) -> String {
        let taken = |n: &str| {
            self.rows.iter().any(|r| {
                r.phone().map(|l| l.serial).as_deref() == serial
                    && sanitize(&r.category).to_lowercase() == sanitize(n).to_lowercase()
            })
        };
        let mut candidate = name.to_string();
        let mut k = 2;
        while taken(&candidate) {
            candidate = format!("{name} {k}");
            k += 1;
        }
        candidate
    }

    fn add_row(&mut self, category: String, path: String, enabled: bool) -> &mut Row {
        let id = self.next_id;
        self.next_id += 1;
        self.rows.push(Row { id, category, path, enabled, status: FolderStatus::default() });
        self.rows.last_mut().unwrap()
    }

    fn row_mut(&mut self, id: u64) -> Option<&mut Row> {
        self.rows.iter_mut().find(|r| r.id == id)
    }

    // ---------- vérification de l'état (lecture seule) ----------
    /// Vérifie les dossiers dont l'état est inconnu (ou tous, si `all`).
    fn start_analysis(&mut self, all: bool) {
        if let Some(a) = self.analysis.take() {
            a.cancel.store(true, Ordering::Relaxed);
        }
        let Some(ctx) = self.ctx.clone() else { return };
        self.space = disk_space(app_dir());
        if all || self.health.is_none() {
            self.start_health_check();
        }
        let mut jobs = Vec::new();
        let dests: Vec<PathBuf> = self.rows.iter().map(|r| self.dest_of(&r.path)).collect();
        for (r, dest) in self.rows.iter_mut().zip(dests) {
            let stale = !matches!(r.status.phase, Some(Phase::Done | Phase::Missing | Phase::InsideBackup));
            if all || stale {
                r.status.phase = None;
                r.status.mode = None;
                jobs.push(engine::Job {
                    id: r.id,
                    category: r.category.clone(),
                    src: PathBuf::from(&r.path),
                    dest,
                });
            }
        }
        if jobs.is_empty() {
            return;
        }
        let params = engine::Params {
            jobs,
            destination: self.dest.clone(),
            window: self.window as f64,
            strict_mirror: self.strict_mirror,
            mode: Mode::Analyze,
            log_file: None,
            skip: self.skip_dirs(),
            forbidden: self.forbidden_dirs(),
            repair: None,
        };
        let (rx, cancel, _handle) = spawn_engine(&ctx, params);
        self.analysis = Some(Analysis { rx, cancel });
    }

    fn poll_analysis(&mut self) {
        let Some(a) = &self.analysis else { return };
        let mut msgs = Vec::new();
        let mut finished = false;
        loop {
            match a.rx.try_recv() {
                Ok(m) => msgs.push(m),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    finished = true;
                    break;
                }
            }
        }
        for m in msgs {
            match m {
                Msg::Folder(id, ph, rep) => {
                    if let Some(r) = self.row_mut(id) {
                        r.status.phase = Some(ph);
                        r.status.mode = Some(Mode::Analyze);
                        r.status.report = rep;
                    }
                }
                Msg::Done(_) => finished = true,
                _ => {}
            }
        }
        if finished {
            self.analysis = None;
        }
    }

    // ---------- configuration ----------
    fn load_sources(&mut self) {
        let cfg = load_config();
        if let Some(Value::Array(sources)) = cfg.get("sources") {
            for s in sources {
                let get = |k: &str| s.get(k).and_then(Value::as_str).map(str::to_string);
                let num = |k: &str| s.get(k).and_then(Value::as_u64);
                let saved = match (get("last_backup"), num("files"), num("bytes")) {
                    (Some(when), Some(files), Some(bytes)) => Some(Saved { when, files, bytes }),
                    _ => None,
                };
                let row = self.add_row(
                    get("category").unwrap_or_else(|| "Dossier".into()),
                    get("path").unwrap_or_default(),
                    s.get("enabled").and_then(Value::as_bool).unwrap_or(true),
                );
                row.status.saved = saved;
            }
        }
        if let Some(Value::Array(phones)) = cfg.get("phones") {
            for k in phones {
                let get = |f: &str| k.get(f).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
                if let (Some(serial), Some(name), Some(folder)) = (get("serial"), get("name"), get("folder")) {
                    self.phones.push(KnownPhone { serial, name, folder: sanitize(&folder) });
                }
            }
        }
        if self.rows.is_empty() {
            for (category, path) in detect_personal_folders() {
                self.add_named_row(&category, path);
            }
        }
        self.strict_mirror = cfg.get("strict_mirror").and_then(Value::as_bool).unwrap_or(false);
        self.window = cfg.get("window").and_then(|v| v.as_f64()).map_or(2, |w| w.clamp(0.0, 10.0) as u32);
        self.last_backup = cfg.get("last_backup").and_then(Value::as_str).map(str::to_string);
        self.backup_folders = cfg
            .get("backup_folders")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        if let Some(v) = cfg.get("last_verify") {
            let n = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
            if let Some(when) = v.get("when").and_then(Value::as_str) {
                self.last_verify = Some(VerifyInfo {
                    when: when.into(),
                    identical: n("identical"),
                    mismatched: n("mismatched"),
                    unreadable: n("unreadable"),
                    outdated: n("outdated"),
                });
            }
        }
        if let Some(v) = cfg.get("copy_check")
            && let (Some(when), Some(count)) = (v.get("when").and_then(Value::as_str), v.get("failures").and_then(Value::as_u64))
        {
            self.copy_check = Some((when.into(), count));
        }
    }

    fn persist_config(&self) {
        let mut cfg = load_config();
        let sources: Vec<Value> = self
            .rows
            .iter()
            .map(|r| {
                let mut v = json!({"category": r.category, "path": r.path, "enabled": r.enabled});
                // bilan de la dernière sauvegarde du dossier
                if let Some(s) = &r.status.saved {
                    v["last_backup"] = json!(s.when);
                    v["files"] = json!(s.files);
                    v["bytes"] = json!(s.bytes);
                }
                v
            })
            .collect();
        cfg.insert("sources".into(), Value::Array(sources));
        cfg.insert("strict_mirror".into(), json!(self.strict_mirror));
        cfg.insert("window".into(), json!(self.window));
        let mut folders = self.backup_folders.clone();
        if self.dest.parent() == Some(app_dir())
            && let Some(name) = self.dest.file_name().map(|n| n.to_string_lossy().into_owned())
            && !folders.contains(&name)
        {
            folders.push(name);
        }
        cfg.insert("backup_folders".into(), json!(folders));
        let phones: Vec<Value> =
            self.phones.iter().map(|k| json!({"serial": k.serial, "name": k.name, "folder": k.folder})).collect();
        cfg.insert("phones".into(), Value::Array(phones));
        if let Some(t) = &self.last_backup {
            cfg.insert("last_backup".into(), json!(t));
        }
        if let Some(v) = &self.last_verify {
            cfg.insert(
                "last_verify".into(),
                json!({"when": v.when, "identical": v.identical, "mismatched": v.mismatched,
                       "unreadable": v.unreadable, "outdated": v.outdated}),
            );
        }
        if let Some((when, n)) = &self.copy_check {
            cfg.insert("copy_check".into(), json!({"when": when, "failures": n}));
        }
        save_config(&cfg);
    }

    fn checked(&self) -> usize {
        self.rows.iter().filter(|r| r.enabled).count()
    }

    fn on_add_folder(&mut self) {
        let picked = rfd::FileDialog::new()
            .set_title("Choisir un dossier à sauvegarder")
            .set_directory(home_dir())
            .pick_folder();
        if let Some(d) = picked {
            let cat = folder_category(&d).unwrap_or_else(|| "Dossier".into());
            let cat = self.unique_category(&cat, None);
            self.add_row(cat, d.to_string_lossy().into_owned(), true);
            self.persist_config();
            self.start_analysis(false);
            self.start_health_check();
        }
    }

    // ---------- téléphones ----------
    /// Ouvre la boîte d'ajout et cherche un téléphone, jusqu'à en trouver un
    /// lisible : l'utilisateur peut le brancher et le déverrouiller pendant ce
    /// temps.
    fn on_add_phone(&mut self, ctx: &egui::Context) {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (cancel2, ctx2) = (cancel.clone(), ctx.clone());
        std::thread::spawn(move || {
            let Some(session) = phone::Session::start(&cancel2) else { return };
            while !cancel2.load(Ordering::Relaxed) {
                let found = session.discover();
                let done = found.is_ok();
                if tx.send(found).is_err() || done {
                    break;
                }
                ctx2.request_repaint();
                for _ in 0..20 {
                    if cancel2.load(Ordering::Relaxed) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            drop(session);
            ctx2.request_repaint();
        });
        self.phone_search = Some(PhoneSearch { rx, cancel, state: None, chosen: HashSet::new() });
        self.dialog = Some(Dialog::AddPhone);
    }

    fn poll_phone_search(&mut self) {
        let Some(s) = &mut self.phone_search else { return };
        while let Ok(found) = s.rx.try_recv() {
            if let Ok(phones) = &found {
                let listed: HashSet<&str> = self.rows.iter().map(|r| r.path.as_str()).collect();
                let choices = phones.iter().flat_map(|f| &f.choices).filter(|c| c.suggested);
                s.chosen = choices.map(|c| c.location.to_path()).filter(|a| !listed.contains(a.as_str())).collect();
            }
            s.state = Some(found);
        }
    }

    /// Téléphone retenu, avec un dossier de sauvegarde à son nom. Deux
    /// téléphones du même modèle ont chacun le leur.
    fn know_phone(&mut self, serial: &str, name: &str) {
        if self.phones.iter().any(|k| k.serial == serial) {
            return;
        }
        let mut folder = sanitize(name);
        let taken = |f: &str| {
            let mut used = self.phones.iter().map(|k| k.folder.clone()).chain(self.backup_folders.iter().cloned());
            let own = self.dest.file_name().map(|n| n.to_string_lossy().to_lowercase());
            own.as_deref() == Some(&f.to_lowercase()) || used.any(|u| u.to_lowercase() == f.to_lowercase())
        };
        if taken(&folder) {
            folder = sanitize(&format!("{name} {serial}"));
        }
        self.phones.push(KnownPhone { serial: serial.into(), name: name.into(), folder });
    }

    /// Ajoute à la liste les dossiers cochés dans la boîte.
    fn add_chosen_folders(&mut self) {
        let Some(mut search) = self.phone_search.take() else { return };
        let Some(Ok(phones)) = search.state.take() else { return };
        for f in &phones {
            for c in f.choices.iter().filter(|c| search.chosen.contains(&c.location.to_path())) {
                self.know_phone(&f.serial, &f.name);
                let name = self.unique_category(&c.label, Some(&f.serial));
                self.add_row(name, c.location.to_path(), true);
            }
        }
        self.persist_config();
        self.start_analysis(false);
    }

    fn push_log(&mut self, line: String) {
        if self.log.len() >= MAX_LOG_LINES {
            self.log.pop_front();
        }
        self.log.push_back(line);
    }

    // ---------- exécution ----------
    fn start_backup(&mut self, ctx: &egui::Context) {
        let mode = if self.dry_run { Mode::Simulate } else { Mode::Backup };
        self.start_run(ctx, mode, None);
    }

    /// Contrôle du contenu : relit chaque copie et la compare à l'original.
    fn start_verify(&mut self, ctx: &egui::Context) {
        self.start_run(ctx, Mode::Verify, None);
    }

    /// Recopie les fichiers que le dernier contrôle a trouvés différents.
    fn start_repair(&mut self, ctx: &egui::Context) {
        let Some(o) = &self.outcome else { return };
        let mut todo: HashMap<u64, HashSet<PathBuf>> = HashMap::new();
        for m in &o.stats.mismatched {
            todo.entry(m.id).or_default().insert(m.rel.clone());
        }
        if !todo.is_empty() {
            self.start_run(ctx, Mode::Backup, Some(todo));
        }
    }

    fn start_run(&mut self, ctx: &egui::Context, mode: Mode, repair: Option<HashMap<u64, HashSet<PathBuf>>>) {
        self.persist_config();
        self.log.clear();
        self.outcome = None;
        let ts = chrono::Local::now().format("%Y%m%d-%H%M%S");
        let prefix = match (mode, repair.is_some()) {
            (_, true) => "reparation",
            (Mode::Verify, _) => "controle",
            _ => "sauvegarde",
        };
        let log_file = logs_dir().join(format!("{prefix}-{ts}.log"));
        self.log_file = Some(log_file.clone());
        // la vérification en cours s'efface devant le travail demandé
        if let Some(a) = self.analysis.take() {
            a.cancel.store(true, Ordering::Relaxed);
        }
        let mut jobs = Vec::new();
        let dests: Vec<PathBuf> = self.rows.iter().map(|r| self.dest_of(&r.path)).collect();
        for (r, dest) in self.rows.iter_mut().zip(dests) {
            let take = match &repair {
                Some(todo) => todo.contains_key(&r.id),
                None => r.enabled,
            };
            if !take {
                continue;
            }
            if repair.is_none() {
                r.status.phase = Some(Phase::Scanning);
                r.status.mode = Some(mode);
                r.status.report = FolderReport::default();
            }
            jobs.push(engine::Job {
                id: r.id,
                category: r.category.clone(),
                src: PathBuf::from(&r.path),
                dest,
            });
        }
        let is_repair = repair.is_some();
        let params = engine::Params {
            jobs,
            destination: self.dest.clone(),
            window: self.window as f64,
            strict_mirror: self.strict_mirror,
            mode,
            log_file: Some(log_file),
            skip: self.skip_dirs(),
            forbidden: self.forbidden_dirs(),
            repair,
        };
        let (rx, cancel, handle) = spawn_engine(ctx, params);
        self.progress = None;
        self.current = String::new();
        self.cancelling = false;
        self.running = Some(Running { rx, cancel, handle, mode, repair: is_repair });
    }

    /// Évalue la santé du disque en arrière-plan (commandes du système).
    fn start_health_check(&mut self) {
        let Some(ctx) = self.ctx.clone() else { return };
        if self.health_rx.is_some() {
            self.health_again = true;
            return;
        }
        // tous les dossiers présents (cochés ou non : cocher ne relance rien)
        let folders: Vec<(u64, PathBuf)> = self
            .rows
            .iter()
            .map(|r| (r.id, PathBuf::from(&r.path)))
            .filter(|(_, p)| p.is_dir())
            .collect();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let dest = health::check(app_dir(), true);
            // un bilan par volume, puis regroupement par disque physique
            let mut by_volume: Vec<(String, health::Report, Vec<u64>)> = Vec::new();
            for (id, path) in folders {
                let vk = health::volume_key(&path);
                match by_volume.iter_mut().find(|(k, _, _)| *k == vk) {
                    Some(v) => v.2.push(id),
                    None => by_volume.push((vk, health::check(&path, false), vec![id])),
                }
            }
            let mut sources: Vec<SourceDisk> = Vec::new();
            for (vk, report, ids) in by_volume {
                let key = report.disk.clone().unwrap_or(vk);
                let same = sources.iter_mut().find(|s| s.report.disk.clone().is_some_and(|d| d == key));
                match same {
                    Some(s) => s.rows.extend(ids),
                    None => sources.push(SourceDisk { report: health::Report { disk: Some(key), ..report }, rows: ids }),
                }
            }
            let _ = tx.send(HealthAll { dest, sources });
            ctx.request_repaint();
        });
        self.health_rx = Some(rx);
    }

    fn poll_health(&mut self) {
        if let Some(rx) = &self.health_rx {
            match rx.try_recv() {
                Ok(r) => {
                    self.health = Some(r.dest);
                    self.sources_health = Some(r.sources);
                    self.health_rx = None;
                }
                Err(TryRecvError::Disconnected) => self.health_rx = None,
                Err(TryRecvError::Empty) => {}
            }
            if self.health_rx.is_none() && std::mem::take(&mut self.health_again) {
                self.start_health_check();
            }
        }
    }

    /// Place que la sauvegarde en attente devrait prendre sur le disque
    /// (octets, négatif si elle en libère) ; `None` tant que l'état des
    /// dossiers n'est pas connu.
    fn space_needed(&self) -> Option<i64> {
        let block = self.space.map_or(4096, |s| s.block) as i64;
        let mut need = 0i64;
        for r in self.rows.iter().filter(|r| r.enabled) {
            let st = &r.status;
            match st.phase {
                Some(Phase::Done) => {}
                Some(Phase::Missing | Phase::InsideBackup | Phase::Phone(_)) => continue,
                _ => return None,
            }
            if !matches!(st.mode, Some(Mode::Analyze | Mode::Simulate)) {
                continue;
            }
            let rep = &st.report;
            need += rep.copied_bytes as i64 - rep.replaced_bytes as i64;
            // chaque fichier occupe un nombre entier de blocs : en moyenne un
            // demi-bloc de plus par fichier
            need += rep.copied as i64 * block / 2;
            if self.strict_mirror {
                need -= rep.orphan_bytes as i64;
            }
        }
        Some(need)
    }

    /// Manque de place prévu (octets), s'il y en a un.
    fn space_shortage(&self) -> Option<u64> {
        let free = self.space?.free as i64;
        let need = self.space_needed()?;
        // garde une petite marge (journal, dossiers…)
        let margin = 64 << 20;
        (need > 0 && need + margin > free).then(|| (need + margin - free) as u64)
    }

    fn on_cancel(&mut self) {
        if let Some(r) = &self.running {
            r.cancel.store(true, Ordering::Relaxed);
            self.cancelling = true;
        }
    }

    fn poll_worker(&mut self) {
        let Some(r) = &self.running else { return };
        let (mode, repair) = (r.mode, r.repair);
        let mut done: Option<Stats> = None;
        let mut disconnected = false;
        let mut logs = Vec::new();
        let mut folders = Vec::new();
        loop {
            match r.rx.try_recv() {
                Ok(Msg::Log(s)) => logs.push(s),
                Ok(Msg::Progress(a, b, c, d)) => self.progress = Some((a, b, c, d)),
                Ok(Msg::Current(s)) => self.current = s,
                Ok(Msg::Folder(id, ph, rep)) => folders.push((id, ph, rep)),
                Ok(Msg::Done(s)) => done = Some(s),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }
        for l in logs {
            self.push_log(l);
        }
        let now = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
        // réparation : les lignes seront revérifiées à la fin
        let folders = if repair { Vec::new() } else { folders };
        for (id, ph, rep) in folders {
            if let Some(r) = self.row_mut(id) {
                r.status.phase = Some(ph);
                r.status.mode = Some(mode);
                r.status.report = rep;
                // dossier entièrement sauvegardé : on mémorise son bilan
                if ph == Phase::Done && mode == Mode::Backup {
                    let (files, bytes) = backed(&r.status);
                    r.status.saved = Some(Saved { when: now.clone(), files, bytes });
                }
            }
        }
        if let Some(stats) = done {
            self.running = None;
            if mode == Mode::Backup && !repair && !stats.cancelled && !stats.disk_full {
                self.last_backup = Some(now.clone());
            }
            if mode == Mode::Backup {
                self.copy_check = Some((now.clone(), stats.copy_check_failures));
            }
            if mode == Mode::Verify && !stats.cancelled {
                let unreadable = stats.disk_read_errors;
                self.last_verify = Some(VerifyInfo {
                    when: now.clone(),
                    identical: stats.skipped,
                    mismatched: stats.mismatched.len() as u64 - unreadable,
                    unreadable,
                    outdated: stats.copied,
                });
            }
            self.persist_config();
            self.space = disk_space(app_dir());
            let stats_disk_full = stats.disk_full;
            self.outcome = Some(Outcome { stats, mode, repair, internal_error: false });
            if repair || stats_disk_full {
                self.start_analysis(true);
            }
            self.start_health_check();
        } else if disconnected {
            // Le thread s'est arrêté sans rapport final : erreur interne.
            self.running = None;
            self.outcome = Some(Outcome { stats: Stats::default(), mode, repair, internal_error: true });
        }
    }

    /// Résumé de l'état des dossiers cochés, pour l'en-tête de la carte.
    fn summary(&self, p: &theme::Palette) -> (String, Color32) {
        if self.running.is_some() {
            return (String::new(), p.muted);
        }
        if self.analysis.is_some() {
            return ("Vérification…".into(), p.muted);
        }
        let mut files = 0u64;
        let mut bytes = 0u64;
        let mut known = 0;
        let mut errors = 0;
        let mut unread = 0; // dossiers de téléphones illisibles pour l'instant
        let enabled: Vec<&Row> = self.rows.iter().filter(|r| r.enabled).collect();
        for r in &enabled {
            match r.status.phase {
                Some(Phase::Done) => {
                    let (bf, bb) = backed(&r.status);
                    files += r.status.report.files.saturating_sub(bf);
                    bytes += r.status.report.bytes.saturating_sub(bb);
                    if r.status.mode == Some(Mode::Backup) {
                        errors += r.status.report.errors;
                    }
                    known += 1;
                }
                Some(Phase::Missing | Phase::InsideBackup) => known += 1,
                Some(Phase::Phone(_)) => {
                    known += 1;
                    unread += 1;
                }
                _ => {}
            }
        }
        if enabled.is_empty() || known < enabled.len() {
            return (String::new(), p.muted);
        }
        let differing: u64 = enabled
            .iter()
            .filter(|r| r.status.mode == Some(Mode::Verify))
            .map(|r| r.status.report.mismatched)
            .sum();
        if differing > 0 {
            return (format!("{} {}", plural(differing, "copie", "copies"), if differing > 1 { "différentes" } else { "différente" }), p.danger);
        }
        if files == 0 && errors == 0 && unread == enabled.len() {
            (String::new(), p.muted)
        } else if files == 0 && errors == 0 && unread > 0 {
            ("Le reste est à jour".into(), p.success)
        } else if files == 0 && errors == 0 {
            ("Tout est à jour".into(), p.success)
        } else if files == 0 {
            (plural(errors, "erreur", "erreurs"), p.danger)
        } else {
            (format!("{} à copier", human_bytes(bytes as f64)), p.warning)
        }
    }

    fn on_open_dest(&self) {
        let _ = std::fs::create_dir_all(&self.dest);
        open_in_file_manager(&self.dest);
    }

    // ======================================================================
    // Interface
    // ======================================================================

    fn header(&self, ui: &mut Ui) {
        let p = pal(ui);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.label(RichText::new(APP_NAME).font(semibold(22.0)).color(p.text));
            ui.label(
                RichText::new(
                    "Copie les dossiers de cet ordinateur sur le disque de sauvegarde. \
                     Seuls les fichiers nouveaux ou modifiés sont recopiés.",
                )
                .color(p.muted),
            );
        });
    }

    fn destination_card(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        theme::card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                theme::icon_tile(ui, Icon::Drive, 42.0, p.accent, p.accent_soft);
                ui.add_space(4.0);
                let text_w = ui.available_width() - 190.0;
                ui.vertical(|ui| {
                    ui.set_width(text_w);
                    ui.spacing_mut().item_spacing.y = 4.0;
                    ui.label(RichText::new("Disque de sauvegarde").font(semibold(15.0)).color(p.text));
                    let path = self.dest.display().to_string();
                    let (r, resp) = ui.allocate_exact_size(vec2(text_w, 17.0), Sense::hover());
                    let lw = theme::paint_text(ui, r.min, "Copies rangées dans ", regular(12.5), p.muted, text_w).x;
                    theme::paint_text(ui, pos2(r.left() + lw, r.top()), &path, regular(12.5), p.text, text_w - lw);
                    resp.on_hover_text(&path);
                    ui.add_space(4.0);
                    self.space_view(ui, text_w);
                });
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    if theme::button(ui, Kind::Secondary, Some(Icon::External), "Voir les copies")
                        .on_hover_text("Ouvre le dossier des copies dans le gestionnaire de fichiers")
                        .clicked()
                    {
                        self.on_open_dest();
                    }
                });
            });
            ui.add_space(10.0);
            let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
            ui.painter().hline(line.x_range(), line.center().y, Stroke::new(1.0, p.border));
            ui.add_space(10.0);
            self.health_section(ui);
        });
    }

    /// Jauge d'espace libre, et ce que la sauvegarde en attente va prendre.
    fn space_view(&self, ui: &mut Ui, w: f32) {
        let p = pal(ui);
        let shortage = self.space_shortage();
        let notes = |ui: &mut Ui, text: String, color: Color32| {
            ui.add(egui::Label::new(RichText::new(text).font(regular(12.5)).color(color)).wrap());
        };
        if let Some(sp) = self.space {
            let frac = sp.free_frac();
            let low = frac < 0.10;
            let color = if shortage.is_some() {
                p.danger
            } else if low {
                p.warning
            } else {
                p.accent
            };
            // jauge : partie occupée
            let (r, resp) = ui.allocate_exact_size(vec2(w, 8.0), Sense::hover());
            ui.painter().rect_filled(r, CornerRadius::same(4), p.track);
            let used = Rect::from_min_size(r.min, vec2(r.width() * (1.0 - frac), r.height()));
            ui.painter().rect_filled(used, CornerRadius::same(4), color);
            resp.on_hover_text(format!(
                "{} occupés, {} libres",
                human_bytes(sp.total.saturating_sub(sp.free) as f64),
                human_bytes(sp.free as f64)
            ));
            let mut meta = vec![format!(
                "{} libres sur {} ({}\u{202f}%)",
                human_bytes(sp.free as f64),
                human_bytes(sp.total as f64),
                (frac * 100.0).round() as u32
            )];
            meta.push(match self.last_backup.as_deref().and_then(french_when) {
                Some(when) => format!("Dernière sauvegarde {when}"),
                None => "Aucune sauvegarde pour l'instant".into(),
            });
            let (r, _) = ui.allocate_exact_size(vec2(w, 17.0), Sense::hover());
            theme::paint_text(ui, r.min, &meta.join("  ·  "), regular(12.5), p.muted, w);
            if let Some(missing) = shortage {
                notes(
                    ui,
                    format!(
                        "Place insuffisante : il manque environ {} pour copier ce qui reste à sauvegarder. \
                         Libérez de la place sur ce disque, prenez un disque plus grand, ou décochez des dossiers.",
                        human_bytes(missing as f64)
                    ),
                    p.danger,
                );
            } else if let Some(need) = self.space_needed().filter(|n| *n > 0) {
                let after = sp.free.saturating_sub(need as u64);
                let pct = if sp.total > 0 { (after as f64 / sp.total as f64 * 100.0).round() as u32 } else { 0 };
                let c = if pct < 10 { p.warning } else { p.muted };
                notes(
                    ui,
                    format!(
                        "La sauvegarde va utiliser environ {} : il restera {} ({pct}\u{202f}%).",
                        human_bytes(need as f64),
                        human_bytes(after as f64)
                    ),
                    c,
                );
            } else if low {
                notes(
                    ui,
                    format!("Disque presque plein : il ne reste que {}\u{202f}% de place libre.", (frac * 100.0).round() as u32),
                    p.warning,
                );
            }
        } else {
            let txt = match self.last_backup.as_deref().and_then(french_when) {
                Some(when) => format!("Dernière sauvegarde {when}"),
                None => "Aucune sauvegarde pour l'instant".into(),
            };
            ui.label(RichText::new(txt).font(regular(12.5)).color(p.muted));
        }
        if self.backup_on_computer_disk() {
            notes(
                ui,
                "Attention : ces copies sont sur le même disque que vos dossiers. Si ce disque tombe en panne, \
                 vos fichiers et leurs copies seront perdus ensemble. Utilisez plutôt un disque externe."
                    .into(),
                p.warning,
            );
        }
    }

    /// Le disque de sauvegarde est-il aussi celui de dossiers sauvegardés ?
    fn backup_on_computer_disk(&self) -> bool {
        let Some(d) = self.health.as_ref().and_then(|h| h.disk.as_ref()) else { return false };
        self.sources_health.iter().flatten().any(|s| {
            s.report.disk.as_ref() == Some(d) && s.rows.iter().any(|id| self.rows.iter().any(|r| r.id == *id && r.enabled))
        })
    }

    /// Santé du disque de sauvegarde, dernier contrôle des copies, et bouton
    /// de contrôle.
    fn health_section(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        let mut verify = false;
        ui.horizontal_top(|ui| {
            ui.add_space(50.0); // aligné sur le texte du disque
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 3.0;
                let w = ui.available_width() - 190.0;
                ui.set_width(w);
                health_lines(ui, "État du disque", self.health.as_ref(), w, true);
                // copies restées fausses à la relecture
                if let Some((when, n)) = &self.copy_check
                    && *n > 0
                {
                    let w = french_when(when).unwrap_or_default();
                    let s = if *n > 1 { "s" } else { "" };
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "Sauvegarde {w} : {} relue{s} fausse{s} même après une nouvelle copie (non enregistrée{s}). \
                                 Le disque est peut-être défaillant.",
                                plural(*n, "copie", "copies"),
                            ))
                            .font(regular(12.5))
                            .color(p.danger),
                        )
                        .wrap(),
                    );
                }
                // dernier contrôle des copies
                let (txt, c) = match &self.last_verify {
                    None => ("Copies jamais vérifiées sur ce disque".to_string(), p.muted),
                    Some(v) => {
                        let when = french_when(&v.when).unwrap_or_default();
                        let bad = v.mismatched + v.unreadable;
                        if bad == 0 {
                            (format!("Copies vérifiées {when} : {} identiques", fmt_int(v.identical)), p.muted)
                        } else {
                            (
                                format!(
                                    "Copies vérifiées {when} : {} sur {}",
                                    plural(bad, "copie différente ou illisible", "copies différentes ou illisibles"),
                                    fmt_int(v.identical + bad)
                                ),
                                p.danger,
                            )
                        }
                    }
                };
                let (r, _) = ui.allocate_exact_size(vec2(w, 17.0), Sense::hover());
                theme::paint_text(ui, r.min, &txt, regular(12.5), c, w);
            });
            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                let idle = self.running.is_none() && self.checked() > 0;
                let r = ui
                    .add_enabled_ui(idle, |ui| theme::button(ui, Kind::Secondary, Some(Icon::Check), "Vérifier les copies"))
                    .inner
                    .on_hover_text(
                        "Relit chaque copie sur le disque de sauvegarde et la compare au fichier de l'ordinateur. \
                         Ne modifie rien. Peut prendre du temps : tout est relu.",
                    );
                if r.clicked() {
                    verify = true;
                }
            });
        });
        if verify {
            let ctx = ui.ctx().clone();
            self.start_verify(&ctx);
        }
    }

    /// État des disques de l'ordinateur qui portent les dossiers cochés.
    fn sources_health_view(&self, ui: &mut Ui) {
        let w = ui.available_width();
        let Some(list) = &self.sources_health else {
            health_lines(ui, "État du disque de l'ordinateur", None, w, false);
            return;
        };
        let shown: Vec<(&SourceDisk, Vec<&str>)> = list
            .iter()
            .map(|s| {
                let names = s
                    .rows
                    .iter()
                    .filter_map(|id| self.rows.iter().find(|r| r.id == *id && r.enabled))
                    .map(|r| r.category.as_str())
                    .collect::<Vec<_>>();
                (s, names)
            })
            .filter(|(_, names)| !names.is_empty())
            .collect();
        for (s, names) in &shown {
            let subject = if shown.len() == 1 {
                "État du disque de l'ordinateur".to_string()
            } else {
                format!("Disque {} ({})", s.report.model.as_deref().unwrap_or("sans nom"), names.join(", "))
            };
            health_lines(ui, &subject, Some(&s.report), w, false);
            if s.report.level == health::Level::Failing {
                let p = pal(ui);
                ui.add(
                    egui::Label::new(
                        RichText::new(
                            "Ce disque contient vos fichiers : sauvegardez-les dès maintenant, \
                             puis faites-le vérifier ou remplacer.",
                        )
                        .font(semibold(12.5))
                        .color(p.danger),
                    )
                    .wrap(),
                );
            }
        }
    }

    fn folders_card(&mut self, ui: &mut Ui, locked: bool) {
        let p = pal(ui);
        theme::card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let mut refresh = false;
            ui.horizontal(|ui| {
                ui.label(RichText::new("Dossiers à sauvegarder").font(semibold(15.0)).color(p.text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let idle = self.analysis.is_none() && self.running.is_none();
                    if ui
                        .add_enabled_ui(idle, |ui| theme::button(ui, Kind::Ghost, Some(Icon::Refresh), "Actualiser"))
                        .inner
                        .on_hover_text("Recompare les dossiers de l'ordinateur avec leurs copies, et revérifie l'état des disques")
                        .clicked()
                    {
                        refresh = true;
                    }
                    let (summary, color) = self.summary(&p);
                    let n = self.checked();
                    let sel = format!("{} sur {} sélectionné{}", n, self.rows.len(), if n > 1 { "s" } else { "" });
                    ui.label(RichText::new(sel).color(p.muted));
                    if !summary.is_empty() {
                        ui.label(RichText::new("·").color(p.muted));
                        ui.label(RichText::new(summary).font(semibold(13.5)).color(color));
                    }
                });
            });
            if refresh {
                self.start_analysis(true);
            }
            ui.add(
                egui::Label::new(
                    RichText::new(if self.rows.iter().any(|r| r.phone().is_some()) {
                        "Dossiers de cet ordinateur et de vos téléphones. Cochez ceux à copier sur le disque de sauvegarde."
                    } else {
                        "Dossiers de cet ordinateur. Cochez ceux à copier sur le disque de sauvegarde."
                    })
                    .color(p.muted),
                )
                .wrap(),
            );
            ui.add_space(4.0);
            self.sources_health_view(ui);
            ui.add_space(4.0);

            let mut remove = None;
            let mut changed = false;
            ui.spacing_mut().item_spacing.y = 2.0;
            for i in 0..self.rows.len() {
                if i > 0 {
                    let y = ui.cursor().top() - 1.0;
                    let r = ui.max_rect();
                    ui.painter().hline(r.left() + 84.0..=r.right(), y, Stroke::new(1.0, p.border));
                }
                match self.folder_row(ui, i, locked) {
                    Some(RowAction::Toggled) => changed = true,
                    Some(RowAction::Remove) => remove = Some(i),
                    None => {}
                }
            }
            if self.rows.is_empty() {
                ui.add_space(8.0);
                ui.label(RichText::new("Aucun dossier dans la liste. Ajoutez-en un ci-dessous.").color(p.muted));
                ui.add_space(4.0);
            }
            if let Some(i) = remove {
                self.rows.remove(i);
                changed = true;
            }
            if changed {
                self.persist_config();
            }
            ui.add_space(8.0);
            let (mut folder, mut phone) = (false, false);
            ui.add_enabled_ui(!locked, |ui| {
                ui.horizontal(|ui| {
                    folder = theme::button(ui, Kind::Ghost, Some(Icon::Plus), "Ajouter un dossier…").clicked();
                    phone = theme::button(ui, Kind::Ghost, Some(Icon::Phone), "Ajouter un téléphone…")
                        .on_hover_text("Photos, vidéos et fichiers d'un téléphone Android branché en USB")
                        .clicked();
                });
            });
            if folder {
                self.on_add_folder();
            }
            if phone {
                let ctx = ui.ctx().clone();
                self.on_add_phone(&ctx);
            }
        });
    }

    fn folder_row(&mut self, ui: &mut Ui, i: usize, locked: bool) -> Option<RowAction> {
        let p = pal(ui);
        let enabled = ui.is_enabled() && !locked;
        let dest_dir = self.dest_of(&self.rows[i].path).join(sanitize(&self.rows[i].category));
        let location = self.where_is(&self.rows[i]);
        let is_phone = self.rows[i].phone().is_some();
        let view = status_view(&self.rows[i], self.strict_mirror, self.analysis.is_some());
        let overlap = self.overlap(&self.rows[i]);
        let row = &mut self.rows[i];
        let name = row.category.as_str().to_string();
        let missing = view.chip == "Introuvable" || matches!(row.status.phase, Some(Phase::Phone(_)));
        let mut action = None;

        let w = ui.available_width();
        let sense = if locked { Sense::hover() } else { Sense::click() };
        let (rect, resp) = ui.allocate_exact_size(vec2(w, 60.0), sense);
        if resp.clicked() {
            row.enabled = !row.enabled;
            action = Some(RowAction::Toggled);
        }
        let a11y = format!("Sauvegarder {name}");
        let checked = row.enabled;
        resp.widget_info(|| WidgetInfo::selected(Role::CheckBox, enabled, checked, &a11y));
        let hot = enabled && ui.rect_contains_pointer(rect);
        if hot {
            ui.painter().rect_filled(rect.expand2(vec2(8.0, 0.0)), CornerRadius::same(8), p.hover);
        }

        let cy = rect.center().y;
        let chk = Rect::from_center_size(pos2(rect.left() + 11.0, cy), Vec2::splat(18.0));
        theme::paint_checkbox(ui, resp.id, chk, row.enabled, hot);

        let tile = Rect::from_center_size(pos2(rect.left() + 56.0, cy), Vec2::splat(34.0));
        let (fg, bg) = if missing { (p.warning, p.warning_soft) } else { (p.accent, p.accent_soft) };
        ui.painter().rect_filled(tile, CornerRadius::same(10), bg);
        let ic = if is_phone { Icon::Phone } else { Icon::Folder };
        theme::icon(ui.painter(), ic, Rect::from_center_size(tile.center(), Vec2::splat(18.0)), fg);

        let x = rect.left() + 84.0;
        let right = rect.right() - 40.0;
        let status_w = (rect.width() * 0.34).clamp(150.0, 230.0);
        let text_w = right - status_w - 16.0 - x;
        let name_color = if row.enabled { p.text } else { p.muted };
        theme::paint_text(ui, pos2(x, cy - 21.0), &name, semibold(14.5), name_color, text_w);
        theme::paint_text(ui, pos2(x, cy - 2.0), &location, regular(12.5), p.muted, text_w);

        // colonne d'état : pastille + détail, et barre « déjà sur le disque »
        let v = &view;
        let tone_colors = |t: Tone| match t {
            Tone::Ok => (p.success, p.success_soft),
            Tone::Warn => (p.warning, p.warning_soft),
            Tone::Bad => (p.danger, p.warning_soft),
            Tone::Busy => (p.accent, p.accent_soft),
            Tone::Neutral => (p.muted, p.hover),
        };
        let (fg, bg) = tone_colors(v.tone);
        if !v.chip.is_empty() {
            if v.tone == Tone::Neutral && v.chip.ends_with('…') {
                theme::paint_text_right(ui, pos2(right, cy - 19.0), &v.chip, regular(12.5), p.muted, status_w);
            } else if v.spinner {
                let w = theme::paint_text_right(ui, pos2(right, cy - 19.0), &v.chip, semibold(12.5), p.muted, status_w - 20.0);
                theme::paint_spinner(ui, pos2(right - w - 11.0, cy - 11.0), 5.5, p.accent);
            } else {
                theme::paint_badge(ui, pos2(right, cy - 11.0), &v.chip, fg, bg);
            }
        }
        if !v.detail.is_empty() {
            theme::paint_text_right(ui, pos2(right, cy + 3.0), &v.detail, regular(12.0), p.muted, status_w);
        }
        if let Some((f, t)) = v.bar {
            let bar = Rect::from_min_size(pos2(x, cy + 18.0), vec2(text_w.min(260.0), 4.0));
            let (fill, _) = tone_colors(if f >= 1.0 { Tone::Ok } else { t });
            let track = if t == Tone::Warn { p.warning_soft } else { p.track };
            ui.painter().rect_filled(bar, CornerRadius::same(2), track);
            if f > 0.0 {
                let w = (bar.width() * f).max(4.0);
                ui.painter().rect_filled(Rect::from_min_size(bar.min, vec2(w, 4.0)), CornerRadius::same(2), fill);
            }
        }

        let origin = if is_phone { &location } else { &row.path };
        let mut tip = format!("{origin}\nCopié dans : {}", dest_dir.display());
        if let Some(Phase::Phone(t)) = row.status.phase {
            tip.push_str(&format!("\n{t}"));
        }
        match overlap {
            Overlap::ContainsBackup => tip.push_str(&format!(
                "\nLe dossier de {APP_NAME} se trouve dans ce dossier : il n'est pas recopié dans lui-même."
            )),
            Overlap::InsideBackup => {
                tip.push_str("\nCe dossier est un dossier de sauvegarde : il ne sera pas sauvegardé.")
            }
            Overlap::None => {}
        }
        if let Some(sv) = &row.status.saved
            && let Some(w) = french_when(&sv.when) {
                tip.push_str(&format!("\nDernière sauvegarde complète de ce dossier {w}"));
            }
        resp.on_hover_text(tip);

        if !locked {
            let btn = Rect::from_center_size(pos2(rect.right() - 15.0, cy), Vec2::splat(30.0));
            let mut child = ui.new_child(UiBuilder::new().max_rect(btn));
            if theme::icon_button(&mut child, Icon::Close, &format!("Retirer {name} de la liste"), hot).clicked() {
                action = Some(RowAction::Remove);
            }
        }
        action
    }

    fn options_card(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        theme::card(ui).inner_margin(Margin::symmetric(16, 6)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            // en-tête cliquable : déplie / replie
            let w = ui.available_width();
            let (rect, resp) = ui.allocate_exact_size(vec2(w, 40.0), Sense::click());
            let open = self.show_advanced;
            resp.widget_info(|| WidgetInfo::selected(Role::Button, true, open, "Options avancées"));
            if resp.clicked() {
                self.show_advanced = !self.show_advanced;
            }
            let cy = rect.center().y;
            let chev = if self.show_advanced { Icon::ChevronDown } else { Icon::ChevronRight };
            theme::icon(ui.painter(), chev, Rect::from_center_size(pos2(rect.left() + 8.0, cy), Vec2::splat(14.0)), p.muted);
            theme::paint_text(ui, pos2(rect.left() + 26.0, cy - 10.0), "Options avancées", semibold(15.0), p.text, 220.0);
            let (mut summary, color) = if self.strict_mirror {
                (format!("Miroir strict activé  ·  tolérance {} s", self.window), p.warning)
            } else {
                (format!("Ajout et mise à jour uniquement  ·  tolérance {} s", self.window), p.muted)
            };
            if self.autostart_on {
                summary.push_str("  ·  ouverture au branchement");
            }
            let g = ui.painter().layout_no_wrap(summary, regular(13.0), color);
            let gx = rect.right() - g.size().x;
            if gx > rect.left() + 200.0 {
                ui.painter().galley(pos2(gx, cy - g.size().y / 2.0), g, color);
            }
            let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
            let _ = resp;

            if self.show_advanced {
                ui.add_space(4.0);
                let desc_color = if self.strict_mirror { p.warning } else { p.muted };
                if theme::toggle_row(
                    ui,
                    &mut self.strict_mirror,
                    "Miroir strict",
                    "Supprime aussi du disque les fichiers effacés de l'ordinateur (jamais ceux effacés d'un téléphone). \
                     Désactivé, rien n'est jamais effacé.",
                    desc_color,
                )
                .changed()
                {
                    self.persist_config();
                }
                ui.add_space(10.0);
                self.autostart_row(ui);
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.add_space(54.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Tolérance sur les dates").font(semibold(14.0)).color(p.text));
                            let r = ui.add(egui::DragValue::new(&mut self.window).range(0..=10).suffix(" s"));
                            if r.changed() {
                                self.persist_config();
                            }
                            if r.drag_stopped() || (r.changed() && !r.dragged()) {
                                self.start_analysis(true);
                            }
                        });
                        ui.label(
                            RichText::new(
                                "exFAT arrondit les dates de modification : 2 secondes évitent de tout recopier.",
                            )
                            .font(regular(13.0))
                            .color(p.muted),
                        );
                    });
                });
                ui.add_space(10.0);
            }
        });
    }

    /// Interrupteur « ouvrir au branchement » (propre à cet ordinateur).
    fn autostart_row(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        let (desc, color, available) = match (&self.autostart, &self.autostart_error) {
            (_, Some(err)) => (format!("Impossible de modifier ce réglage : {err}"), p.danger, true),
            (autostart::Support::Available { name }, None) => (
                format!(
                    "Sur cet ordinateur, la fenêtre s'ouvre dès que {name} est branché et vérifie vos dossiers. \
                     La sauvegarde attend toujours votre clic."
                ),
                p.muted,
                true,
            ),
            (autostart::Support::Unavailable(why), None) => (why.clone(), p.muted, false),
        };
        let mut on = self.autostart_on;
        let changed = ui
            .add_enabled_ui(available, |ui| {
                theme::toggle_row(ui, &mut on, "Ouvrir au branchement du disque", &desc, color).changed()
            })
            .inner;
        if changed {
            match autostart::set(on) {
                Ok(()) => {
                    self.autostart_on = on;
                    self.autostart_error = None;
                }
                Err(e) => {
                    self.autostart_on = autostart::is_enabled();
                    self.autostart_error = Some(e);
                }
            }
        }
    }

    /// Bandeau affiché quand le système a ouvert la fenêtre au branchement.
    fn plugged_banner(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        let (summary, color) = self.summary(&p);
        let mut close = false;
        theme::banner(p.accent_soft).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::hover());
                theme::icon(ui.painter(), Icon::Drive, r, p.accent);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Disque branché").font(semibold(14.0)).color(p.text));
                        if !summary.is_empty() {
                            ui.label(RichText::new("·").color(p.muted));
                            ui.label(RichText::new(&summary).font(semibold(14.0)).color(color));
                        }
                    });
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "La sauvegarde est prête : vérifiez les dossiers ci-dessous, puis cliquez sur \
                                 « Démarrer la sauvegarde ». Rien n'est copié sans votre accord.",
                            )
                            .color(p.muted),
                        )
                        .wrap(),
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    if theme::icon_button(ui, Icon::Close, "Masquer ce message", true).clicked() {
                        close = true;
                    }
                });
            });
        });
        if close {
            self.plugged_banner = false;
        }
    }

    // ---------- barre du bas ----------
    fn action_bar(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        if self.running.is_some() {
            self.running_view(ui);
            ui.add_space(12.0);
        } else if self.outcome.is_some() {
            match self.outcome_banner(ui) {
                BannerAct::Repair => {
                    let ctx = ui.ctx().clone();
                    self.start_repair(&ctx);
                }
                BannerAct::ShowMismatches => self.dialog = Some(Dialog::Mismatches),
                BannerAct::None => {}
            }
            ui.add_space(12.0);
        }

        if self.show_log {
            Frame::new()
                .fill(p.sunken)
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let row_h = ui.text_style_height(&egui::TextStyle::Monospace);
                    egui::ScrollArea::vertical()
                        .id_salt("journal")
                        .max_height(140.0)
                        .auto_shrink([false, false])
                        .stick_to_bottom(true)
                        .show_rows(ui, row_h, self.log.len(), |ui, range| {
                            for i in range {
                                ui.label(RichText::new(&self.log[i]).monospace().color(p.muted));
                            }
                        });
                });
            ui.add_space(10.0);
        }

        ui.horizontal(|ui| {
            let label = if self.show_log { "Masquer le journal" } else { "Afficher le journal" };
            if theme::button(ui, Kind::Ghost, Some(Icon::Journal), label).clicked() {
                self.show_log = !self.show_log;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.running.is_some() {
                    let txt = if self.cancelling { "Annulation…" } else { "Annuler" };
                    let r = ui.add_enabled_ui(!self.cancelling, |ui| theme::button(ui, Kind::Secondary, None, txt)).inner;
                    if r.clicked() {
                        self.on_cancel();
                    }
                } else {
                    let n = self.checked();
                    let txt = if self.dry_run { "Lancer la simulation" } else { "Démarrer la sauvegarde" };
                    let r = ui.add_enabled_ui(n > 0, |ui| theme::button(ui, Kind::Primary, None, txt)).inner;
                    if r.clicked() {
                        self.dialog = Some(Dialog::Confirm);
                    }
                    ui.add_space(10.0);
                    theme::toggle_inline(ui, &mut self.dry_run, "Simulation")
                        .on_hover_text("Montre ce qui serait copié, sans rien écrire sur le disque.");
                    if n == 0 {
                        ui.add_space(8.0);
                        ui.label(RichText::new("Cochez au moins un dossier à sauvegarder.").color(p.warning));
                    }
                }
            });
        });
    }

    fn running_view(&self, ui: &mut Ui) {
        let p = pal(ui);
        let (mode, repair) = self.running.as_ref().map_or((Mode::Backup, false), |r| (r.mode, r.repair));
        let scanning = self.progress.is_none();
        let frac = self
            .progress
            .map(|(db, tb, _, _)| if tb > 0 { (db as f64 / tb as f64).min(1.0) as f32 } else { 0.0 });

        ui.horizontal(|ui| {
            if self.cancelling {
                ui.add(egui::Spinner::new().size(16.0).color(p.warning));
                ui.label(RichText::new("Annulation en cours…").font(semibold(15.0)).color(p.text));
            } else if scanning {
                ui.add(egui::Spinner::new().size(16.0).color(p.accent));
                ui.label(RichText::new("Analyse des dossiers…").font(semibold(15.0)).color(p.text));
            } else {
                let title = match (mode, repair) {
                    (_, true) => "Réparation en cours",
                    (Mode::Verify, _) => "Vérification des copies en cours",
                    (Mode::Simulate, _) => "Simulation en cours",
                    _ => "Sauvegarde en cours",
                };
                ui.label(RichText::new(title).font(semibold(15.0)).color(p.text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let pct = (frac.unwrap_or(0.0) * 100.0) as u32;
                    ui.label(RichText::new(format!("{pct} %")).font(semibold(15.0)).color(p.accent));
                });
            }
        });
        ui.add_space(2.0);
        theme::progress_bar(ui, frac);
        ui.add_space(2.0);
        let w = ui.available_width();
        let line = match self.progress {
            Some((db, tb, df, tf)) => format!(
                "{} / {} fichiers  ·  {} sur {}",
                fmt_int(df),
                fmt_int(tf),
                human_bytes(db as f64),
                human_bytes(tb as f64)
            ),
            None => self.current.clone(),
        };
        let (r, _) = ui.allocate_exact_size(vec2(w, 18.0), Sense::hover());
        theme::paint_text(ui, r.min, &line, regular(13.0), p.muted, w);
        if !scanning {
            let (r, _) = ui.allocate_exact_size(vec2(w, 18.0), Sense::hover());
            theme::paint_text(ui, r.min, &self.current, regular(12.0), p.muted, w);
        }
    }

    /// Bilan de la dernière exécution ; renvoie `true` si l'utilisateur
    /// demande de recopier les fichiers trouvés différents.
    fn outcome_banner(&self, ui: &mut Ui) -> BannerAct {
        let p = pal(ui);
        let Some(o) = &self.outcome else { return BannerAct::None };
        let s = &o.stats;
        let verify = o.mode == Mode::Verify;
        let mismatched = s.mismatched.len() as u64;
        let what = match (o.mode, o.repair) {
            (_, true) => "Réparation",
            (Mode::Verify, _) => "Vérification des copies",
            (Mode::Simulate, _) => "Simulation",
            _ => "Sauvegarde",
        };
        let (fill, fg, ic, title) = if o.internal_error {
            (p.warning_soft, p.danger, Icon::Warning, format!("{what} interrompue par une erreur"))
        } else if s.disk_full {
            (p.warning_soft, p.danger, Icon::Warning, "Disque de sauvegarde plein : sauvegarde arrêtée".to_string())
        } else if s.cancelled {
            let t = format!("{what} annulée");
            (p.warning_soft, p.warning, Icon::Info, t)
        } else if verify && mismatched > 0 {
            let t = if s.disk_read_errors == mismatched {
                format!("{} illisible{} sur le disque", plural(mismatched, "copie", "copies"), if mismatched > 1 { "s" } else { "" })
            } else {
                format!(
                    "{} ne correspond{} pas à l'original",
                    plural(mismatched, "copie", "copies"),
                    if mismatched > 1 { "ent" } else { "" }
                )
            };
            (p.warning_soft, p.danger, Icon::Warning, t)
        } else if s.errors > 0 {
            (p.warning_soft, p.warning, Icon::Warning, format!("Terminé avec {}", plural(s.errors, "erreur", "erreurs")))
        } else if verify {
            (p.success_soft, p.success, Icon::Check, "Copies vérifiées : toutes sont identiques aux fichiers de l'ordinateur".to_string())
        } else {
            let t = if o.repair { "Réparation terminée".to_string() } else { format!("{what} terminée") };
            (p.success_soft, p.success, Icon::Check, t)
        };

        let detail = if o.internal_error {
            "Une erreur inattendue a arrêté le travail. Le journal contient le détail.".to_string()
        } else if s.disk_full {
            format!(
                "{} avant l'arrêt. Libérez de la place sur ce disque (ou prenez un disque plus grand), \
                 puis relancez : seuls les fichiers manquants seront copiés. Les copies déjà présentes restent intactes.",
                plural(s.copied, "fichier copié et vérifié", "fichiers copiés et vérifiés")
            )
        } else if verify {
            let mut parts = vec![format!("{} relus et comparés", plural(s.skipped + mismatched, "fichier", "fichiers"))];
            if s.copied > 0 {
                parts.push(format!("{} pas encore sauvegardés", fmt_int(s.copied)));
            }
            parts.push(format!("en {}", fmt_duration(s.elapsed)));
            parts.join("  ·  ")
        } else if o.repair {
            format!("{} recopiés et vérifiés  ·  en {}", fmt_int(s.copied), fmt_duration(s.elapsed))
        } else {
            let mut parts = Vec::new();
            let (one, many) =
                if o.dry() { ("fichier serait copié", "fichiers seraient copiés") } else { ("fichier copié", "fichiers copiés") };
            let checked = match s.copied {
                _ if o.dry() => "",
                0 => "",
                1 => " et vérifié",
                _ => " et vérifiés",
            };
            parts.push(format!("{}{checked} ({})", plural(s.copied, one, many), human_bytes(s.bytes_copied as f64)));
            parts.push(format!("{} déjà à jour", fmt_int(s.skipped)));
            if s.deleted > 0 {
                let (one, many) =
                    if o.dry() { ("serait supprimé", "seraient supprimés") } else { ("supprimé", "supprimés") };
                parts.push(plural(s.deleted, one, many));
            }
            parts.push(format!("en {}", fmt_duration(s.elapsed)));
            parts.join("  ·  ")
        };
        // fichiers à montrer : différences (contrôle), sinon erreurs
        let name_of = |id: u64| self.rows.iter().find(|r| r.id == id).map_or("?", |r| r.category.as_str());
        // (les copies différentes sont affichées avec leurs liens, plus bas)
        let lines: Vec<String> = if (verify && mismatched > 0) || s.disk_full {
            Vec::new()
        } else {
            s.error_list.iter().take(3).cloned().collect()
        };
        let can_repair = verify && mismatched > 0 && !s.cancelled;

        let mut act = BannerAct::None;
        theme::banner(fill).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
                theme::icon(ui.painter(), ic, r.shrink(2.0), fg);
                ui.add_space(2.0);
                let has_log = self.log_file.as_ref().is_some_and(|f| f.exists());
                let reserve = if can_repair { 200.0 } else if has_log { 160.0 } else { 0.0 };
                let text_w = ui.available_width() - reserve;
                ui.vertical(|ui| {
                    ui.set_width(text_w);
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(RichText::new(&title).font(semibold(15.0)).color(p.text));
                    ui.label(RichText::new(&detail).color(p.muted));
                    for e in &lines {
                        let (r, _) = ui.allocate_exact_size(vec2(text_w, 16.0), Sense::hover());
                        theme::paint_text(ui, r.min, &format!("•  {e}"), regular(12.0), p.muted, text_w);
                    }
                    if verify {
                        for m in s.mismatched.iter().take(3) {
                            ui.horizontal(|ui| {
                                let name = format!("•  {}/{}", name_of(m.id), m.rel.display());
                                let w = text_w - 140.0;
                                let (r, resp) = ui.allocate_exact_size(vec2(w, 20.0), Sense::hover());
                                theme::paint_text(ui, pos2(r.left(), r.top() + 2.0), &name, regular(12.0), p.text, w);
                                resp.on_hover_text(diff_text(m));
                                mismatch_links(ui, m);
                            });
                        }
                        if mismatched > 3 && theme::link(ui, &format!("Voir les {mismatched} fichiers…")).clicked() {
                            act = BannerAct::ShowMismatches;
                        }
                    }
                    if can_repair {
                        ui.add_space(2.0);
                        ui.add(
                            egui::Label::new(
                                RichText::new(
                                    "Ouvrez l'original et la copie pour les comparer. « Recopier » remplace ces copies par les \
                                     fichiers de l'ordinateur, puis les relit pour vérifier.",
                                )
                                .font(regular(12.0))
                                .color(p.muted),
                            )
                            .wrap(),
                        );
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if can_repair {
                        if theme::button(ui, Kind::Primary, None, "Recopier ces fichiers").clicked() {
                            act = BannerAct::Repair;
                        }
                    } else if has_log
                        && theme::button(ui, Kind::Ghost, Some(Icon::Journal), "Voir le journal").clicked()
                        && let Some(f) = &self.log_file
                    {
                        open_in_file_manager(f);
                    }
                });
            });
        });
        act
    }

    // ---------- boîtes de dialogue ----------
    fn dialogs(&mut self, ctx: &egui::Context) {
        if matches!(self.dialog, Some(Dialog::Mismatches)) {
            self.mismatch_dialog(ctx);
            return;
        }
        if matches!(self.dialog, Some(Dialog::AddPhone)) {
            self.phone_dialog(ctx);
            return;
        }
        let confirm = match &self.dialog {
            None => return,
            Some(d) => matches!(d, Dialog::Confirm),
        };
        enum Act {
            None,
            Close,
            Start,
            Quit,
        }
        let mut act = Act::None;
        let p = if ctx.global_style().visuals.dark_mode { theme::DARK } else { theme::LIGHT };
        let frame = Frame::new()
            .fill(p.card)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(Margin::same(24))
            .shadow(Shadow { offset: [0, 10], blur: 30, spread: 0, color: Color32::from_black_alpha(60) });
        let id = egui::Id::unique(("dialogue", if confirm { "confirmation" } else { "quitter" }));
        let resp = egui::Modal::new(id).frame(frame).backdrop_color(Color32::from_black_alpha(90)).show(ctx, |ui| {
            ui.set_width(500.0);
            if confirm {
                return self.confirm_contents(ui);
            }
            ui.label(RichText::new("Une sauvegarde est en cours").font(semibold(18.0)).color(p.text));
            ui.add_space(6.0);
            ui.label(
                RichText::new(
                    "Si vous quittez maintenant, elle sera interrompue. Les fichiers déjà copiés restent sur le disque.",
                )
                .color(p.muted),
            );
            ui.add_space(18.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::button(ui, Kind::Danger, None, "Quitter").clicked() {
                    act = Act::Quit;
                }
                if theme::button(ui, Kind::Secondary, None, "Continuer la sauvegarde").clicked() {
                    act = Act::Close;
                }
            });
            ConfirmAct::None
        });
        match resp.inner {
            ConfirmAct::Start => act = Act::Start,
            ConfirmAct::Cancel => act = Act::Close,
            ConfirmAct::None => {}
        }
        if matches!(act, Act::None) && resp.should_close() {
            act = Act::Close;
        }
        match act {
            Act::None => {}
            Act::Close => self.dialog = None,
            Act::Start => {
                self.dialog = None;
                self.start_backup(ctx);
            }
            Act::Quit => {
                self.dialog = None;
                if let Some(r) = self.running.take() {
                    r.cancel.store(true, Ordering::Relaxed);
                    // laisse au plus 3 s au thread pour finir proprement le fichier en cours
                    let t0 = Instant::now();
                    while !r.handle.is_finished() && t0.elapsed() < Duration::from_secs(3) {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
                self.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    /// Ajout d'un téléphone : marche à suivre tant qu'il n'est pas lisible,
    /// puis choix des dossiers.
    fn phone_dialog(&mut self, ctx: &egui::Context) {
        let p = if ctx.global_style().visuals.dark_mode { theme::DARK } else { theme::LIGHT };
        let frame = Frame::new()
            .fill(p.card)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(Margin::same(24))
            .shadow(Shadow { offset: [0, 10], blur: 30, spread: 0, color: Color32::from_black_alpha(60) });
        let listed: HashSet<String> = self.rows.iter().map(|r| r.path.clone()).collect();
        let Some(search) = &mut self.phone_search else {
            self.dialog = None;
            return;
        };
        let (mut add, mut close) = (false, false);
        let resp = egui::Modal::new(egui::Id::unique("dialogue-telephone"))
            .frame(frame)
            .backdrop_color(Color32::from_black_alpha(90))
            .show(ctx, |ui| {
                ui.set_width(500.0);
                ui.label(RichText::new("Ajouter un téléphone").font(semibold(18.0)).color(p.text));
                ui.add_space(4.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(
                            "Téléphone Android branché en USB. Il est seulement lu : rien n'y est jamais écrit ni effacé.",
                        )
                        .color(p.muted),
                    )
                    .wrap(),
                );
                ui.add_space(10.0);
                let mut ready = false;
                match &search.state {
                    Some(Ok(phones)) => {
                        ready = true;
                        Frame::new()
                            .fill(p.sunken)
                            .stroke(Stroke::new(1.0, p.border))
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin::symmetric(12, 8))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                                    ui.spacing_mut().item_spacing.y = 0.0;
                                    for f in phones {
                                        phone_choices(ui, f, &listed, &mut search.chosen);
                                    }
                                });
                            });
                    }
                    state => {
                        if let Some(Err(t)) = state {
                            theme::banner(p.warning_soft).show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    let (r, _) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
                                    theme::icon(ui.painter(), Icon::Phone, r.shrink(1.0), p.warning);
                                    ui.add(egui::Label::new(RichText::new(t.advice()).color(p.text)).wrap());
                                });
                            });
                            ui.add_space(8.0);
                        }
                        ui.horizontal(|ui| {
                            ui.add(egui::Spinner::new().size(16.0).color(p.accent));
                            ui.label(RichText::new("Recherche du téléphone…").color(p.muted));
                        });
                    }
                }
                ui.add_space(18.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ready {
                        let n = search.chosen.len();
                        let txt = if n == 0 { "Ajouter".into() } else { format!("Ajouter {}", plural(n as u64, "dossier", "dossiers")) };
                        add = ui.add_enabled_ui(n > 0, |ui| theme::button(ui, Kind::Primary, None, &txt)).inner.clicked();
                    }
                    close = theme::button(ui, Kind::Secondary, None, "Annuler").clicked();
                });
            });
        if add {
            self.dialog = None;
            self.add_chosen_folders();
        } else if close || resp.should_close() {
            self.dialog = None;
            self.phone_search = None;
        }
    }

    /// Toutes les copies différentes, avec de quoi ouvrir chaque original et
    /// chaque copie.
    fn mismatch_dialog(&mut self, ctx: &egui::Context) {
        let p = if ctx.global_style().visuals.dark_mode { theme::DARK } else { theme::LIGHT };
        let frame = Frame::new()
            .fill(p.card)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(Margin::same(24))
            .shadow(Shadow { offset: [0, 10], blur: 30, spread: 0, color: Color32::from_black_alpha(60) });
        let mut act = BannerAct::None;
        let mut close = false;
        let resp = egui::Modal::new(egui::Id::unique("dialogue-differences"))
            .frame(frame)
            .backdrop_color(Color32::from_black_alpha(90))
            .show(ctx, |ui| {
                ui.set_width(620.0);
                let Some(o) = &self.outcome else { return };
                ui.label(RichText::new("Copies différentes de l'original").font(semibold(18.0)).color(p.text));
                ui.add_space(4.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(
                            "« Original » ouvre le fichier de cet ordinateur, « Copie » celui du disque de sauvegarde. \
                             Ouvrez les deux pour voir la différence. Les programmes ne sont jamais lancés : ils sont \
                             montrés dans leur dossier.",
                        )
                        .color(p.muted),
                    )
                    .wrap(),
                );
                ui.add_space(8.0);
                Frame::new()
                    .fill(p.sunken)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                            for m in &o.stats.mismatched {
                                let name = self.rows.iter().find(|r| r.id == m.id).map_or("?", |r| r.category.as_str());
                                ui.horizontal(|ui| {
                                    let w = ui.available_width() - 140.0;
                                    let (r, resp) = ui.allocate_exact_size(vec2(w, 38.0), Sense::hover());
                                    let file = format!("{name}/{}", m.rel.display());
                                    theme::paint_text(ui, r.min, &file, semibold(13.0), p.text, w);
                                    theme::paint_text(ui, r.min + vec2(0.0, 19.0), &diff_text(m), regular(12.0), p.muted, w);
                                    resp.on_hover_text(format!(
                                        "Original : {}\nCopie : {}",
                                        m.original.display(),
                                        m.copy.display()
                                    ));
                                    mismatch_links(ui, m);
                                });
                            }
                        });
                    });
                ui.add_space(16.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if !o.stats.cancelled && theme::button(ui, Kind::Primary, None, "Recopier ces fichiers").clicked() {
                        act = BannerAct::Repair;
                    }
                    if theme::button(ui, Kind::Secondary, None, "Fermer").clicked() {
                        close = true;
                    }
                });
            });
        if close || resp.should_close() || act == BannerAct::Repair {
            self.dialog = None;
        }
        if act == BannerAct::Repair {
            self.start_repair(ctx);
        }
    }

    fn confirm_contents(&self, ui: &mut Ui) -> ConfirmAct {
        let p = pal(ui);
        let mut act = ConfirmAct::None;
        let title = if self.dry_run { "Lancer la simulation ?" } else { "Démarrer la sauvegarde ?" };
        ui.label(RichText::new(title).font(semibold(18.0)).color(p.text));
        ui.add_space(4.0);
        let jobs: Vec<&Row> = self.rows.iter().filter(|r| r.enabled).collect();
        let mut dests: Vec<PathBuf> = jobs.iter().map(|r| self.dest_of(&r.path)).collect();
        dests.sort();
        dests.dedup();
        let (intro, dest) = match dests.as_slice() {
            [one] => ("Ces dossiers seront copiés sur le disque de sauvegarde, dans :", one.clone()),
            _ => ("Ces dossiers seront copiés dans un dossier par appareil, sur le disque de sauvegarde :", self.root().to_path_buf()),
        };
        ui.label(RichText::new(intro).color(p.muted));
        let w = ui.available_width();
        let (r, _) = ui.allocate_exact_size(vec2(w, 20.0), Sense::hover());
        theme::paint_text(ui, r.min, &dest.display().to_string(), semibold(13.5), p.text, w);
        ui.add_space(6.0);

        let absent = |r: &Row| r.phone().is_none() && !Path::new(&r.path).is_dir();
        let missing: Vec<&str> = jobs.iter().filter(|r| absent(r)).map(|r| r.category.as_str()).collect();
        // un avis par téléphone illisible à la dernière vérification
        let mut phones: Vec<String> = Vec::new();
        for r in &jobs {
            if let (Some(l), Some(Phase::Phone(t))) = (r.phone(), r.status.phase) {
                let who = if t == phone::Trouble::Gone { r.category.as_str() } else { self.phone_name(&l.serial) };
                let text = format!("{who} : {} Sinon, il sera ignoré.", t.advice());
                if !phones.contains(&text) {
                    phones.push(text);
                }
            }
        }
        let overlaps: Vec<(Overlap, &str)> = jobs
            .iter()
            .filter(|r| Path::new(&r.path).is_dir())
            .map(|r| (self.overlap(r), r.category.as_str()))
            .filter(|(o, _)| *o != Overlap::None)
            .collect();
        let inside: Vec<&str> =
            overlaps.iter().filter(|(o, _)| *o == Overlap::InsideBackup).map(|(_, n)| *n).collect();
        let contains: Vec<&str> =
            overlaps.iter().filter(|(o, _)| *o == Overlap::ContainsBackup).map(|(_, n)| *n).collect();
        Frame::new()
            .fill(p.sunken)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::vertical().max_height(230.0).show(ui, |ui| {
                    for r in &jobs {
                        let w = ui.available_width();
                        let (rect, _) = ui.allocate_exact_size(vec2(w, 40.0), Sense::hover());
                        let trouble = matches!(r.status.phase, Some(Phase::Phone(_)));
                        let gone = absent(r) || trouble || inside.contains(&r.category.as_str());
                        let color = if gone { p.warning } else { p.accent };
                        let ic = Rect::from_center_size(pos2(rect.left() + 9.0, rect.center().y), Vec2::splat(16.0));
                        let shape = if r.phone().is_some() { Icon::Phone } else { Icon::Folder };
                        theme::icon(ui.painter(), shape, ic, color);
                        let x = rect.left() + 28.0;
                        let tw = rect.right() - x;
                        let name_col = if gone { p.muted } else { p.text };
                        let name = r.category.as_str();
                        theme::paint_text(ui, pos2(x, rect.top() + 2.0), name, semibold(13.5), name_col, tw);
                        let place = if r.phone().is_some() { self.where_is(r) } else { r.path.clone() };
                        theme::paint_text(ui, pos2(x, rect.top() + 21.0), &place, regular(12.0), p.muted, tw);
                    }
                });
            });

        let notice = |ui: &mut Ui, ic: Icon, fg: Color32, bg: Color32, text: &str| {
            ui.add_space(8.0);
            theme::banner(bg).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
                    theme::icon(ui.painter(), ic, r.shrink(1.0), fg);
                    ui.add(egui::Label::new(RichText::new(text).color(p.text)).wrap());
                });
            });
        };
        if self.dry_run {
            notice(ui, Icon::Info, p.accent, p.accent_soft, "Simulation : rien ne sera écrit sur le disque.");
        }
        if let Some(missing) = self.space_shortage() {
            notice(
                ui,
                Icon::Warning,
                p.danger,
                p.warning_soft,
                &format!(
                    "Place probablement insuffisante : il manque environ {} sur le disque de sauvegarde. \
                     La copie s'arrêtera quand il sera plein ; ce qui aura été copié restera utilisable.",
                    human_bytes(missing as f64)
                ),
            );
        }
        if self.strict_mirror {
            notice(
                ui,
                Icon::Warning,
                p.warning,
                p.warning_soft,
                "Miroir strict : les fichiers effacés de l'ordinateur seront aussi supprimés du disque de sauvegarde.",
            );
        }
        for text in &phones {
            notice(ui, Icon::Phone, p.warning, p.warning_soft, text);
        }
        if !missing.is_empty() {
            let txt = if missing.len() == 1 {
                format!("{} est introuvable sur cet ordinateur : ce dossier sera ignoré.", missing[0])
            } else {
                format!("Introuvables sur cet ordinateur, ils seront ignorés : {}.", missing.join(", "))
            };
            notice(ui, Icon::Warning, p.warning, p.warning_soft, &txt);
        }
        if !inside.is_empty() {
            let txt = format!(
                "{} {} dans un dossier de sauvegarde : {} ignoré{}.",
                inside.join(", "),
                if inside.len() > 1 { "se trouvent" } else { "se trouve" },
                if inside.len() > 1 { "ils seront" } else { "il sera" },
                if inside.len() > 1 { "s" } else { "" },
            );
            notice(ui, Icon::Warning, p.warning, p.warning_soft, &txt);
        }
        if !contains.is_empty() {
            let txt = format!(
                "Le dossier de {APP_NAME} se trouve dans {} : il ne sera pas recopié dans lui-même.",
                contains.join(", ")
            );
            notice(ui, Icon::Info, p.accent, p.accent_soft, &txt);
        }

        ui.add_space(18.0);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let go = if self.dry_run { "Simuler" } else { "Démarrer" };
            if theme::button(ui, Kind::Primary, None, go).clicked() || ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                act = ConfirmAct::Start;
            }
            if theme::button(ui, Kind::Secondary, None, "Annuler").clicked() {
                act = ConfirmAct::Cancel;
            }
        });
        act
    }
}

/// Dossiers d'un téléphone, à cocher.
fn phone_choices(ui: &mut Ui, f: &phone::Found, listed: &HashSet<String>, chosen: &mut HashSet<String>) {
    let p = pal(ui);
    ui.label(RichText::new(&f.name).font(semibold(14.0)).color(p.text));
    ui.add_space(4.0);
    let free: Vec<&phone::Choice> = f.choices.iter().filter(|c| !listed.contains(&c.location.to_path())).collect();
    if free.is_empty() {
        let txt = if f.choices.is_empty() { "Aucun dossier." } else { "Tous ses dossiers sont déjà dans la liste." };
        ui.label(RichText::new(txt).color(p.muted));
    }
    for c in free {
        let address = c.location.to_path();
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::click());
        if resp.clicked() && !chosen.remove(&address) {
            chosen.insert(address.clone());
        }
        let on = chosen.contains(&address);
        resp.widget_info(|| WidgetInfo::selected(Role::CheckBox, true, on, &c.label));
        let hot = ui.rect_contains_pointer(rect);
        let cy = rect.center().y;
        theme::paint_checkbox(ui, resp.id, Rect::from_center_size(pos2(rect.left() + 10.0, cy), Vec2::splat(18.0)), on, hot);
        let hint = if c.label == "Android media" { "  (photos reçues par WhatsApp…)" } else { "" };
        let color = if on { p.text } else { p.muted };
        theme::paint_text(ui, pos2(rect.left() + 28.0, cy - 9.0), &format!("{}{hint}", c.label), regular(13.5), color, rect.width() - 32.0);
    }
    ui.add_space(6.0);
}

/// Chemin affiché : le dossier personnel devient « ~ » (Linux, macOS).
fn short_path(path: &str) -> String {
    if cfg!(windows) {
        return path.to_string();
    }
    let home = home_dir().to_string_lossy().into_owned();
    match path.strip_prefix(&home) {
        Some(rest) if !home.is_empty() && (rest.is_empty() || rest.starts_with('/')) => format!("~{rest}"),
        _ => path.to_string(),
    }
}

fn fmt_duration(secs: f64) -> String {
    if secs < 60.0 {
        format!("{secs:.1} s").replace('.', ",")
    } else {
        let s = secs.round() as u64;
        if s < 3600 {
            format!("{} min {:02} s", s / 60, s % 60)
        } else {
            format!("{} h {:02} min", s / 3600, (s % 3600) / 60)
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if self.ctx.is_none() {
            self.ctx = Some(ctx.clone());
        }
        if !self.analysis_started {
            self.analysis_started = true;
            self.start_analysis(false);
        }
        self.poll_health();
        self.poll_analysis();
        self.poll_worker();
        self.poll_phone_search();
        if self.running.is_some() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }

        // fermeture de la fenêtre pendant une sauvegarde : demander confirmation
        if ctx.input(|i| i.viewport().close_requested()) && self.running.is_some() && !self.allow_close {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.dialog = Some(Dialog::ConfirmQuit);
        }

        let p = pal(ui);
        let running = self.running.is_some();
        egui::Panel::bottom("actions")
            .resizable(false)
            .frame(Frame::new().fill(p.card).inner_margin(Margin { left: 24, right: 24, top: 14, bottom: 14 }))
            .show(ui, |ui| self.action_bar(ui));
        egui::CentralPanel::no_frame().frame(Frame::new().fill(p.bg)).show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                Frame::new().inner_margin(Margin { left: 24, right: 24, top: 18, bottom: 18 }).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    self.header(ui);
                    ui.add_space(12.0);
                    if self.plugged_banner {
                        if self.running.is_some() || self.outcome.is_some() {
                            self.plugged_banner = false;
                        } else {
                            self.plugged_banner(ui);
                            ui.add_space(12.0);
                        }
                    }
                    self.destination_card(ui);
                    ui.add_space(12.0);
                    // la liste reste lisible pendant la copie (états en direct),
                    // mais n'est plus modifiable
                    self.folders_card(ui, running);
                    ui.add_space(12.0);
                    ui.add_enabled_ui(!running, |ui| self.options_card(ui));
                });
            });
        });
        self.dialogs(&ctx);
    }
}

/// Ampleur de la différence entre un original et sa copie, en clair.
fn diff_text(m: &engine::Mismatch) -> String {
    match m.diff {
        None => "Copie illisible sur le disque de sauvegarde".into(),
        Some((_, n)) if n >= m.size && m.size > 0 => format!("Entièrement différente ({})", human_bytes(m.size as f64)),
        Some((first, n)) => format!(
            "{} sur {}, {}",
            plural(n, "octet différent", "octets différents"),
            human_bytes(m.size as f64),
            if first == 0 { "dès le début".to_string() } else { format!("à {} du début", human_bytes(first as f64)) }
        ),
    }
}

/// Liens « Original » et « Copie » d'une copie différente.
fn mismatch_links(ui: &mut Ui, m: &engine::Mismatch) {
    let tip = |p: &Path| {
        if runs_when_opened(p) {
            format!("Montrer dans son dossier (programme, non lancé) :\n{}", p.display())
        } else {
            format!("Ouvrir :\n{}", p.display())
        }
    };
    if phone::is_phone_path(&m.original.to_string_lossy()) {
        let p = pal(ui);
        ui.label(RichText::new("Sur le téléphone").font(regular(12.5)).color(p.muted));
    } else if theme::link(ui, "Original").on_hover_text(tip(&m.original)).clicked() {
        open_file(&m.original);
    }
    if theme::link(ui, "Copie").on_hover_text(tip(&m.copy)).clicked() {
        open_file(&m.copy);
    }
}

/// Ligne d'état de santé d'un disque : pastille, « sujet : état », mesures ;
/// puis les problèmes, en clair. `explain` : expliquer un état inconnu.
fn health_lines(ui: &mut Ui, subject: &str, h: Option<&health::Report>, w: f32, explain: bool) {
    let p = pal(ui);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 20.0), Sense::hover());
    let (state, color) = match h.map(|h| h.level) {
        None => ("évaluation…", p.muted),
        Some(health::Level::Good) => ("en bonne santé", p.success),
        Some(health::Level::Warning) => ("à surveiller", p.warning),
        Some(health::Level::Failing) => ("défaillant", p.danger),
        Some(health::Level::Unknown) => ("non communiqué", p.muted),
    };
    let cy = rect.center().y;
    if h.is_none() {
        theme::paint_spinner(ui, pos2(rect.left() + 5.0, cy), 5.0, p.accent);
    } else {
        ui.painter().circle_filled(pos2(rect.left() + 5.0, cy), 4.5, color);
    }
    let mut x = rect.left() + 16.0;
    x += theme::paint_text(ui, pos2(x, cy - 9.0), &format!("{subject} : "), regular(13.5), p.text, rect.right() - x).x;
    let state_col = if h.is_some_and(|h| h.level == health::Level::Good) { p.success } else { color };
    x += theme::paint_text(ui, pos2(x, cy - 9.0), state, semibold(13.5), state_col, rect.right() - x).x;
    let Some(h) = h else { return };
    let mut info: Vec<String> = h.model.iter().cloned().collect();
    info.extend(h.details.iter().cloned());
    x += 10.0;
    if !info.is_empty() && x < rect.right() - 40.0 {
        theme::paint_text(ui, pos2(x, cy - 8.0), &info.join("  ·  "), regular(12.5), p.muted, rect.right() - x);
    }
    let mut tip = info.clone();
    tip.extend(h.problems.iter().cloned());
    tip.extend(h.note.iter().cloned());
    if !tip.is_empty() {
        resp.on_hover_text(tip.join("\n"));
    }
    let c = if h.level == health::Level::Failing { p.danger } else { p.warning };
    for t in &h.problems {
        ui.add(egui::Label::new(RichText::new(t).font(regular(12.5)).color(c)).wrap());
    }
    if explain && h.level == health::Level::Unknown {
        ui.add(
            egui::Label::new(
                RichText::new(
                    "Ce disque ne donne pas d'informations sur son usure (courant pour les clés USB et les \
                     disques externes). « Vérifier les copies » permet de s'assurer qu'elles sont intactes.",
                )
                .font(regular(12.5))
                .color(p.muted),
            )
            .wrap(),
        );
    }
}

/// Verrou « une seule fenêtre par disque » : le système peut signaler
/// plusieurs fois le même branchement. `None` si une autre fenêtre est ouverte.
fn instance_lock() -> Option<Option<std::fs::File>> {
    let dir = app_dir().join(CONFIG_DIRNAME);
    let _ = std::fs::create_dir_all(&dir);
    let Ok(f) = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("instance.lock")) else {
        return Some(None); // disque en lecture seule, etc. : on n'empêche rien
    };
    match f.try_lock() {
        Ok(()) => Some(Some(f)),
        Err(std::fs::TryLockError::WouldBlock) => None,
        Err(_) => Some(None),
    }
}

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().skip(1).collect();
    for (flag, on) in [(autostart::INSTALL_ARG, true), (autostart::REMOVE_ARG, false)] {
        if args.iter().any(|a| a == flag) {
            return match autostart::set(on) {
                Ok(()) if on => {
                    println!("La fenêtre s'ouvrira au branchement de ce disque sur cet ordinateur.");
                    Ok(())
                }
                Ok(()) => {
                    println!("Ouverture au branchement retirée de cet ordinateur.");
                    Ok(())
                }
                Err(e) => {
                    eprintln!("Échec : {e}");
                    std::process::exit(1)
                }
            };
        }
    }
    let plugged = args.iter().any(|a| a == autostart::PLUG_ARG);
    // icône dans la barre des tâches (Wayland) : lanceur à installer avant la fenêtre
    #[cfg(target_os = "linux")]
    desktop::install();
    let lock = instance_lock();
    if plugged && lock.is_none() {
        return Ok(()); // déjà ouvert : rien à faire
    }
    ensure_config_dir();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(APP_NAME)
            .with_app_id("external-backup") // = desktop::APP_ID
            .with_icon(theme::app_icon())
            .with_inner_size([820.0, 840.0])
            .with_min_inner_size([600.0, 520.0]),
        ..Default::default()
    };
    let result = eframe::run_native(
        APP_NAME,
        options,
        Box::new(|cc| {
            theme::setup(&cc.egui_ctx);
            let mut app = App::new();
            app.plugged = plugged;
            app.plugged_banner = plugged;
            Ok(Box::new(app))
        }),
    );
    // fenêtre déjà fermée : au plus le temps que le téléphone finisse sa liste
    phone::finish(Duration::from_secs(40));
    drop(lock);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    fn harness(app: App) -> Harness<'static, App> {
        Harness::builder().with_size(egui::vec2(820.0, 760.0)).build_eframe(|cc| {
            theme::setup(&cc.egui_ctx);
            app
        })
    }

    /// Attend la fin de la vérification de l'état des dossiers.
    fn wait_check(h: &mut Harness<'static, App>) {
        h.step();
        let t0 = Instant::now();
        while h.state().analysis.is_some() || !h.state().analysis_started || h.state().health_rx.is_some() {
            assert!(t0.elapsed() < Duration::from_secs(10), "la vérification ne se termine pas");
            std::thread::sleep(Duration::from_millis(20));
            h.step();
        }
        h.run_steps(4);
    }

    /// Ouvre la confirmation, valide, puis attend la fin réelle de la copie.
    fn run_backup(h: &mut Harness<'static, App>) {
        h.get_by_label("Démarrer la sauvegarde").click();
        h.run_steps(6);
        // le premier clic peut arriver avant que la boîte ait trouvé sa place : on réessaie
        for _ in 0..5 {
            if h.state().dialog.is_none() {
                break;
            }
            h.get_by_label("Démarrer").click();
            h.run_steps(3);
        }
        assert!(h.state().dialog.is_none(), "la confirmation ne s'est pas fermée");
        let t0 = Instant::now();
        while h.state().running.is_some() || h.state().outcome.is_none() {
            assert!(t0.elapsed() < Duration::from_secs(10), "la sauvegarde ne se termine pas");
            std::thread::sleep(Duration::from_millis(20));
            h.step();
        }
        h.run_steps(8);
    }

    /// Les noms anglais de l'ancienne configuration deviennent les noms
    /// localisés des dossiers ; l'ancien nom est retenu pour le renommage.
    #[test]
    fn rows_take_localized_folder_names() {
        let base = std::env::temp_dir().join(format!("sauvegarde-loc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        for d in ["Téléchargements", "Documents", "autre/Documents"] {
            std::fs::create_dir_all(base.join(d)).unwrap();
        }
        let mut app = App::empty(base.join("dst"));
        app.add_named_row("Downloads", base.join("Téléchargements").display().to_string());
        app.add_named_row("Documents", base.join("Documents").display().to_string());
        app.add_named_row("Documents", base.join("autre/Documents").display().to_string());
        app.add_named_row("Musique", base.join("Musique-absente").display().to_string());
        let names: Vec<&str> = app.rows.iter().map(|r| r.category.as_str()).collect();
        assert_eq!(names, ["Téléchargements", "Documents", "Documents 2", "Musique"]);
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// Le disque de sauvegarde est rangé dans le dossier à sauvegarder (essai
    /// sur l'ordinateur) : pas de copie récursive, et l'interface l'explique.
    #[test]
    fn ui_backup_folder_inside_source() {
        let base = std::env::temp_dir().join(format!("sauvegarde-ui-rec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let src = base.join("Téléchargements");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("a.txt"), "a").unwrap();
        let dest = src.join("Disque/moi pc");

        let mut app = App::empty(dest.clone());
        app.add_row("Téléchargements".into(), src.display().to_string(), true);
        app.add_row("Documents".into(), dest.join("Téléchargements").display().to_string(), true);
        std::fs::create_dir_all(dest.join("Téléchargements")).unwrap();
        let mut h = harness(app);
        wait_check(&mut h);
        let view = |h: &Harness<'static, App>, i: usize| {
            let a = h.state();
            status_view(&a.rows[i], a.strict_mirror, a.analysis.is_some())
        };
        assert_eq!(view(&h, 1).chip, "Ignoré");

        // la confirmation prévient des deux situations
        h.get_by_label("Démarrer la sauvegarde").click();
        h.run_steps(6);
        assert!(h.query_by_label_contains("ne sera pas recopié dans lui-même").is_some());
        assert!(h.query_by_label_contains("dans un dossier de sauvegarde").is_some());
        h.get_by_label("Annuler").click();
        h.run_steps(6);

        for _ in 0..2 {
            run_backup(&mut h);
            assert_eq!(view(&h, 0).chip, "À jour");
            assert!(view(&h, 0).detail.contains("sauvegardes exclues"));
        }
        assert!(dest.join("Téléchargements/a.txt").exists());
        assert!(!dest.join("Téléchargements/Disque").exists(), "copie récursive");
        assert_eq!(h.state().outcome.as_ref().unwrap().stats.copied, 0);
        // nouvelle vérification : toujours à jour (la sauvegarde ne se voit pas elle-même)
        h.get_by_label("Actualiser").click();
        h.step();
        wait_check(&mut h);
        assert_eq!(view(&h, 0).chip, "À jour");
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// Copie abîmée sur le disque : le contrôle la trouve, « Recopier » la répare.
    #[test]
    fn ui_verify_and_repair() {
        // sur ext4 (dossier target/) : vraie relecture directe du disque
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("target/test-ui-controle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let src = base.join("Images");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("a.jpg"), vec![1u8; 50_000]).unwrap();
        std::fs::write(src.join("b.jpg"), vec![2u8; 50_000]).unwrap();
        let dest = base.join("Disque/moi pc");
        let mut app = App::empty(dest.clone());
        app.add_row("Images".into(), src.display().to_string(), true);
        let mut h = harness(app);
        wait_check(&mut h);
        run_backup(&mut h);
        assert!(h.query_by_label_contains("2 fichiers copiés et vérifiés").is_some());

        // corruption silencieuse sur le disque (taille et date inchangées)
        let bad = dest.join("Images/b.jpg");
        let t = std::fs::metadata(&bad).unwrap().modified().unwrap();
        let mut d = std::fs::read(&bad).unwrap();
        d[40_000] = 9;
        std::fs::write(&bad, d).unwrap();
        filetime::set_file_mtime(&bad, filetime::FileTime::from_system_time(t)).unwrap();

        let wait_run = |h: &mut Harness<'static, App>| {
            let t0 = Instant::now();
            while h.state().running.is_some() || h.state().analysis.is_some() {
                assert!(t0.elapsed() < Duration::from_secs(20), "le travail ne se termine pas");
                std::thread::sleep(Duration::from_millis(20));
                h.step();
            }
            h.run_steps(6);
        };
        h.get_by_label("Vérifier les copies").click();
        h.run_steps(3);
        wait_run(&mut h);
        assert!(h.query_by_label("1 copie ne correspond pas à l'original").is_some());
        let id = h.state().rows[0].id;
        let ms = h.state().outcome.as_ref().unwrap().stats.mismatched.clone();
        assert_eq!(ms.len(), 1);
        assert_eq!((ms[0].id, ms[0].rel.clone(), ms[0].diff), (id, PathBuf::from("b.jpg"), Some((40_000, 1))));
        assert_eq!(ms[0].copy, dest.join("Images/b.jpg"));
        assert!(h.query_by_label("Original").is_some() && h.query_by_label("Copie").is_some());
        assert_eq!(h.state().rows[0].status.report.mismatched, 1);
        assert_eq!(h.state().last_verify.as_ref().map(|v| (v.identical, v.mismatched)), Some((1, 1)));
        assert_eq!(std::fs::read(&bad).unwrap()[40_000], 9, "le contrôle ne doit rien écrire");

        h.get_by_label("Recopier ces fichiers").click();
        h.run_steps(3);
        wait_run(&mut h);
        assert!(h.query_by_label("Réparation terminée").is_some());
        assert_eq!(std::fs::read(&bad).unwrap()[40_000], 2);
        assert_eq!(h.state().outcome.as_ref().unwrap().stats.copied, 1);
        // la ligne a été revérifiée après la réparation
        let a = h.state();
        assert_eq!(status_view(&a.rows[0], a.strict_mirror, false).chip, "À jour");
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// Parcours complet : Démarrer -> confirmation -> copie -> bilan, deux fois.
    #[test]
    fn ui_full_backup_flow() {
        let base = std::env::temp_dir().join(format!("sauvegarde-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let src = base.join("Mes documents");
        std::fs::create_dir_all(src.join("sous")).unwrap();
        std::fs::write(src.join("sous/note.txt"), "bonjour").unwrap();
        let dest = base.join("Disque/moi pc");

        let mut app = App::empty(dest.clone());
        app.add_row("Documents".into(), src.display().to_string(), true);
        app.add_row("Bureau".into(), base.join("nope").display().to_string(), true);
        let mut h = harness(app);
        wait_check(&mut h);
        // vérification au démarrage : rien n'est encore sur le disque
        let view = |h: &Harness<'static, App>, i: usize| {
            let a = h.state();
            status_view(&a.rows[i], a.strict_mirror, a.analysis.is_some())
        };
        assert_eq!(view(&h, 0).chip, "Jamais sauvegardé");
        assert_eq!(view(&h, 1).chip, "Introuvable");
        assert!(!dest.exists(), "la vérification ne doit rien écrire");
        assert!(h.query_by_label("Sauvegarder Bureau").is_some());

        h.get_by_label("Démarrer la sauvegarde").click();
        h.run();
        assert!(h.query_by_label("Démarrer la sauvegarde ?").is_some());
        assert!(h.query_by_label_contains("Bureau est introuvable").is_some());
        h.get_by_label("Annuler").click();
        h.run();
        assert!(h.state().dialog.is_none());

        run_backup(&mut h);
        assert!(h.query_by_label("Sauvegarde terminée").is_some());
        assert!(h.query_by_label_contains("1 fichier copié").is_some());
        assert_eq!(std::fs::read_to_string(dest.join("Documents/sous/note.txt")).unwrap(), "bonjour");
        assert!(h.state().last_backup.is_some());
        // état du dossier après la copie, et bilan mémorisé
        assert_eq!(view(&h, 0).chip, "À jour");
        assert_eq!(h.state().rows[0].status.saved.as_ref().map(|s| s.files), Some(1));

        // un nouveau fichier à la source : « 1 à copier » après actualisation
        std::fs::write(src.join("nouveau.txt"), "salut").unwrap();
        h.get_by_label("Actualiser").click();
        h.step();
        wait_check(&mut h);
        assert_eq!(view(&h, 0).chip, "1 à copier");
        std::fs::remove_file(src.join("nouveau.txt")).unwrap();
        h.get_by_label("Actualiser").click();
        h.step();
        wait_check(&mut h);

        // 2e passe : rien à recopier
        run_backup(&mut h);
        assert!(h.query_by_label_contains("0 fichier copié").is_some());
        assert!(h.query_by_label_contains("1 déjà à jour").is_some());
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// Ajout d'un téléphone par la fenêtre, sauvegarde, contrôle et
    /// débranchement, avec un téléphone simulé.
    #[test]
    fn ui_phone_flow() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("target/test-ui-tel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let tel = base.join("telephone");
        for d in ["DCIM/Camera", "Download", "Ringtones"] {
            std::fs::create_dir_all(tel.join(d)).unwrap();
        }
        std::fs::write(tel.join("DCIM/Camera/a.jpg"), vec![1u8; 50_000]).unwrap();
        std::fs::write(tel.join("DCIM/Camera/b.jpg"), vec![2u8; 50_000]).unwrap();
        std::fs::write(tel.join("Download/billet.pdf"), "pdf").unwrap();
        let docs = base.join("Documents");
        std::fs::create_dir_all(&docs).unwrap();
        std::fs::write(docs.join("note.txt"), "bonjour").unwrap();
        let dest = base.join("Disque/moi pc");
        let copies = base.join("Disque/Acme Phone sim-fenetre");
        let mut app = App::empty(dest.clone());
        app.add_row("Documents".into(), docs.display().to_string(), true);
        let mut h = harness(app);
        wait_check(&mut h);
        let chips = |h: &Harness<'static, App>| -> Vec<String> {
            let a = h.state();
            a.rows.iter().map(|r| status_view(r, a.strict_mirror, false).chip).collect()
        };

        // rien de branché : la boîte dit quoi faire, puis trouve le téléphone
        h.get_by_label("Ajouter un téléphone…").click();
        h.run_steps(6);
        let unplug = phone::tests::simulate("sim-fenetre", &tel);
        let t0 = Instant::now();
        let mine = |h: &Harness<'static, App>| {
            let s = h.state().phone_search.as_ref().unwrap();
            matches!(&s.state, Some(Ok(f)) if f.iter().any(|f| f.serial == "sim-fenetre"))
        };
        while !mine(&h) {
            assert!(t0.elapsed() < Duration::from_secs(15), "téléphone introuvable");
            std::thread::sleep(Duration::from_millis(20));
            h.step();
            // un autre test a pu brancher le sien au même moment
            if matches!(h.state().phone_search.as_ref().unwrap().state, Some(Ok(_))) && !mine(&h) {
                let ctx = h.state().ctx.clone().unwrap();
                h.state_mut().on_add_phone(&ctx);
            }
        }
        // ne garde que ce téléphone, si un autre test en a branché un
        let s = h.state_mut().phone_search.as_mut().unwrap();
        s.chosen.retain(|a| a.contains("sim-fenetre"));
        assert_eq!(s.chosen.len(), 2, "les sonneries ne sont pas cochées d'office : {:?}", s.chosen);
        h.run_steps(4);
        h.get_by_label("Ajouter 2 dossiers").click();
        h.run_steps(2);
        wait_check(&mut h);
        assert!(h.state().dialog.is_none());
        assert_eq!(chips(&h), ["Jamais sauvegardé", "Jamais sauvegardé", "Jamais sauvegardé"]);
        assert!(!copies.exists(), "la vérification ne doit rien écrire");

        // un dossier par appareil ; dates conservées
        run_backup(&mut h);
        assert!(h.query_by_label_contains("4 fichiers copiés et vérifiés").is_some());
        assert_eq!(chips(&h), ["À jour", "À jour", "À jour"]);
        assert_eq!(std::fs::read(copies.join("DCIM/Camera/b.jpg")).unwrap(), vec![2u8; 50_000]);
        assert!(dest.join("Documents/note.txt").exists() && copies.join("Download/billet.pdf").exists());
        assert!(!copies.join("Ringtones").exists());

        // corruption silencieuse et changement de fuseau horaire : la première
        // se voit au contrôle, le second ne fait rien recopier
        let bad = copies.join("DCIM/Camera/b.jpg");
        let t = std::fs::metadata(&bad).unwrap().modified().unwrap();
        let mut d = std::fs::read(&bad).unwrap();
        d[40_000] = 9;
        std::fs::write(&bad, d).unwrap();
        filetime::set_file_mtime(&bad, filetime::FileTime::from_system_time(t - Duration::from_secs(7200))).unwrap();
        let wait_run = |h: &mut Harness<'static, App>| {
            h.run_steps(3);
            let t0 = Instant::now();
            while h.state().running.is_some() || h.state().analysis.is_some() {
                assert!(t0.elapsed() < Duration::from_secs(20), "le travail ne se termine pas");
                std::thread::sleep(Duration::from_millis(20));
                h.step();
            }
            h.run_steps(6);
        };
        h.get_by_label("Vérifier les copies").click();
        wait_run(&mut h);
        assert_eq!(h.state().last_verify.as_ref().map(|v| (v.identical, v.mismatched, v.outdated)), Some((3, 1, 0)));
        assert!(h.query_by_label("Sur le téléphone").is_some(), "l'original ne s'ouvre pas depuis l'ordinateur");
        h.get_by_label("Recopier ces fichiers").click();
        wait_run(&mut h);
        assert_eq!(std::fs::read(&bad).unwrap()[40_000], 2);

        // photo effacée du téléphone : sa copie reste, même en miroir strict
        std::fs::remove_file(tel.join("DCIM/Camera/a.jpg")).unwrap();
        h.state_mut().strict_mirror = true;
        run_backup(&mut h);
        assert_eq!(h.state().outcome.as_ref().unwrap().stats.deleted, 0);
        assert!(copies.join("DCIM/Camera/a.jpg").exists());

        // débranché : signalé, et les copies restent
        unplug();
        h.get_by_label("Actualiser").click();
        h.step();
        wait_check(&mut h);
        assert_eq!(chips(&h), ["À jour", "Non branché", "Non branché"]);
        run_backup(&mut h);
        assert_eq!(h.state().outcome.as_ref().unwrap().stats.errors, 1);
        assert!(copies.join("DCIM/Camera/a.jpg").exists() && bad.exists());
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// Noms de dossiers et de fichiers d'autres langues : les polices
    /// embarquées doivent les afficher (le harnais de test échoue sur un
    /// caractère manquant).
    #[test]
    fn ui_shows_names_in_other_scripts() {
        let mut app = App::empty(PathBuf::from("dest"));
        for (name, path) in [
            ("Документы", "/home/иван/Документы"),
            ("Έγγραφα", "/home/ελένη/Έγγραφα"),
            ("Tài liệu", "/home/nguyễn/Tài liệu"),
            ("E\u{301}te\u{301}", "/Users/zoe\u{308}/E\u{301}te\u{301}"), // macOS : accents décomposés
        ] {
            app.add_row(name.into(), path.into(), true);
        }
        let mut h = harness(app);
        wait_check(&mut h);
        assert!(h.query_by_label("Sauvegarder Документы").is_some());
    }

    #[test]
    fn ui_toggle_remove_and_nothing_checked() {
        let mut app = App::empty(PathBuf::from("dest"));
        app.add_row("Documents".into(), "/x".into(), true);
        app.add_row("Musique".into(), "/y".into(), false);
        let mut h = harness(app);
        wait_check(&mut h);
        // clic sur la ligne : décoche
        h.get_by_label("Sauvegarder Documents").click();
        h.run();
        assert!(!h.state().rows[0].enabled);
        assert!(h.query_by_label("Cochez au moins un dossier à sauvegarder.").is_some());
        // retrait d'une ligne
        h.get_by_label("Retirer Musique de la liste").click();
        h.run();
        assert_eq!(h.state().rows.len(), 1);
        // mode simulation : le bouton principal change de libellé
        h.get_by_label("Sauvegarder Documents").click();
        h.run();
        h.get_by_label("Simulation").click();
        h.run();
        assert!(h.query_by_label("Lancer la simulation").is_some());
    }

    fn mismatches(a: &App) -> Vec<engine::Mismatch> {
        let base = PathBuf::from(&a.rows[2].path);
        let m = |rel: &str, size: u64, diff: Option<(u64, u64)>| engine::Mismatch {
            id: a.rows[2].id,
            rel: rel.into(),
            original: base.join(rel),
            copy: a.dest.join("Images").join(rel),
            size,
            diff,
        };
        vec![
            m("Vacances 2026/Bretagne/IMG_2041.jpg", 3_400_000, Some((1_048_576, 4096))),
            m("Vacances 2026/Bretagne/IMG_2042.jpg", 2_900_000, Some((0, 2_900_000))),
            m("Vacances 2026/Bretagne/IMG_2050.jpg", 3_100_000, Some((2_007_040, 1))),
            m("Famille/anniversaire.mp4", 850_000_000, None),
            m("Famille/scan-livret.pdf", 420_000, Some((65_536, 12))),
        ]
    }

    /// Captures d'écran de chaque état, pour relecture visuelle :
    /// SNAP_DIR=/chemin cargo test --release render_screens -- --ignored
    #[test]
    #[ignore]
    fn render_screens() {
        let out = PathBuf::from(std::env::var("SNAP_DIR").expect("SNAP_DIR"));
        let base = out.join("donnees");
        let _ = std::fs::remove_dir_all(&base);
        let make = || {
            let mut app = App::empty(PathBuf::from("/media/alice/DISQUE/alice portable"));
            for n in ["Documents", "Bureau", "Images", "Téléchargements", "Musique", "Vidéos"] {
                let d = base.join(n);
                if n != "Musique" {
                    std::fs::create_dir_all(&d).unwrap();
                }
                app.add_row(n.into(), d.display().to_string(), n != "Vidéos");
            }
            app.analysis_started = true; // pas de vérification réelle : états fabriqués ci-dessous
            app.space = Some(Space { free: 812 << 30, total: 2000 << 30, block: 128 << 10 });
            app.last_backup = Some(chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string());
            app.health = Some(health::Report {
                level: health::Level::Good,
                model: Some("Samsung PSSD T7".into()),
                details: vec!["33 °C".into(), "412 h d'utilisation".into(), "usure 1 %".into()],
                problems: Vec::new(),
                note: None,
                disk: Some("ext".into()),
            });
            app.last_verify = Some(VerifyInfo {
                when: (chrono::Local::now() - chrono::Duration::days(12)).format("%Y-%m-%dT%H:%M:%S").to_string(),
                identical: 44_061,
                mismatched: 0,
                unreadable: 0,
                outdated: 0,
            });
            let ids: Vec<u64> = app.rows.iter().map(|r| r.id).collect();
            app.sources_health = Some(vec![SourceDisk {
                report: health::Report {
                    level: health::Level::Good,
                    model: Some("KINGSTON SNV3S4000G".into()),
                    details: vec!["35 °C".into(), "1\u{202f}147 h d'utilisation".into(), "usure 1 %".into()],
                    problems: Vec::new(),
                    note: None,
                    disk: Some("int".into()),
                },
                rows: ids,
            }]);
            app
        };
        let shot = |name: &str, theme: egui::Theme, app: App, setup: &dyn Fn(&mut Harness<'static, App>)| {
            let mut h = Harness::builder()
                .with_size(egui::vec2(820.0, if name.starts_with('3') || name.starts_with('8') || name.starts_with('9') { 1120.0 } else { 840.0 }))
                .with_theme(theme)
                .wgpu()
                .build_eframe(move |cc| {
                    theme::setup(&cc.egui_ctx);
                    app
                });
            h.run_steps(4);
            setup(&mut h);
            h.run_steps(12);
            h.render().unwrap().save(out.join(format!("{name}.png"))).unwrap();
        };
        // états typiques après vérification
        let checked = || {
            let mut a = make();
            let gb = 1024 * 1024 * 1024u64;
            let set = |a: &mut App, i: usize, ph: Phase, r: FolderReport| {
                a.rows[i].status = FolderStatus { phase: Some(ph), mode: Some(Mode::Analyze), report: r, saved: None };
            };
            let full = |files: u64, bytes: u64| FolderReport {
                files, bytes, processed: files, processed_bytes: bytes, skipped: files, skipped_bytes: bytes, ..Default::default()
            };
            set(&mut a, 0, Phase::Done, full(5310, 581 * 1024 * 1024));
            set(&mut a, 1, Phase::Done, full(2, 8000));
            let mut r = full(5147, 22 * gb);
            r.skipped = 5135;
            r.skipped_bytes = 22 * gb - 310 * 1024 * 1024;
            r.copied = 12;
            r.copied_bytes = 310 * 1024 * 1024;
            set(&mut a, 2, Phase::Done, r);
            let mut r = full(33589, 12 * gb);
            r.skipped = 0;
            r.skipped_bytes = 0;
            r.copied = 33589;
            r.copied_bytes = 12 * gb;
            set(&mut a, 3, Phase::Done, r);
            set(&mut a, 4, Phase::Missing, FolderReport::default());
            set(&mut a, 5, Phase::Done, full(15, 136 * 1024 * 1024));
            a
        };
        shot("1-accueil-clair", egui::Theme::Light, checked(), &|_| {});
        shot("2-accueil-sombre", egui::Theme::Dark, checked(), &|_| {});
        // téléphones : l'un branché, l'autre non ; boîte d'ajout et confirmation
        let phones = || {
            let mut a = checked();
            a.rows.truncate(3);
            for (serial, name) in [("S1", "Samsung SM-S908B"), ("P1", "Google Pixel 9")] {
                a.know_phone(serial, name);
                a.add_row("DCIM".into(), format!("mtp://{serial}/Stockage interne/DCIM"), true);
            }
            let r = FolderReport {
                files: 6642, bytes: 58 << 30, skipped: 6600, skipped_bytes: 57 << 30, copied: 42, copied_bytes: 1 << 30, ..Default::default()
            };
            a.rows[3].status = FolderStatus { phase: Some(Phase::Done), mode: Some(Mode::Analyze), report: r, saved: None };
            a.rows[4].status.phase = Some(Phase::Phone(phone::Trouble::Absent));
            a.rows[4].status.saved = Some(Saved { when: "2026-12-08T18:42:00".into(), files: 5140, bytes: 21 << 30 });
            a
        };
        let search = |state| {
            let (tx, rx) = mpsc::channel();
            std::mem::forget(tx);
            Some(PhoneSearch { rx, cancel: Arc::default(), state, chosen: HashSet::new() })
        };
        shot("15-telephones", egui::Theme::Light, phones(), &|_| {});
        shot("16-telephones-confirmation-sombre", egui::Theme::Dark, phones(), &|h| {
            h.get_by_label("Démarrer la sauvegarde").click();
        });
        let mut a = phones();
        a.dialog = Some(Dialog::AddPhone);
        a.phone_search = search(Some(Err(phone::Trouble::Locked)));
        shot("17-telephone-verrouille", egui::Theme::Light, a, &|_| {});
        let mut a = phones();
        a.dialog = Some(Dialog::AddPhone);
        let folders = ["DCIM", "Pictures", "Android/media", "Documents", "Download", "Movies", "Music", "Ringtones", phone::LOOSE];
        let choices: Vec<phone::Choice> = folders
            .iter()
            .map(|f| {
                let l = phone::Location { serial: "X".into(), storage: "Stockage interne".into(), folder: f.to_string() };
                phone::Choice { label: l.label(), location: l, suggested: *f != "Ringtones" }
            })
            .collect();
        a.phone_search = search(None);
        let s = a.phone_search.as_mut().unwrap();
        s.chosen = choices.iter().filter(|c| c.suggested).map(|c| c.location.to_path()).collect();
        s.state = Some(Ok(vec![phone::Found { serial: "X".into(), name: "Samsung SM-S908B".into(), choices }]));
        shot("18-telephone-dossiers-sombre", egui::Theme::Dark, a, &|_| {});
        // vérification en cours
        let mut a = make();
        a.rows[0].status = FolderStatus {
            phase: Some(Phase::Done),
            mode: Some(Mode::Analyze),
            report: FolderReport { files: 5310, bytes: 581 << 20, skipped: 5310, skipped_bytes: 581 << 20, ..Default::default() },
            saved: None,
        };
        a.rows[1].status = FolderStatus {
            phase: Some(Phase::Working),
            mode: Some(Mode::Analyze),
            report: FolderReport { files: 2, bytes: 8000, processed: 1, processed_bytes: 4000, ..Default::default() },
            saved: None,
        };
        a.rows[2].status.saved = Some(Saved { when: "2026-12-08T18:42:00".into(), files: 5140, bytes: 21 << 30 });
        let (tx, rx) = mpsc::channel();
        std::mem::forget(tx);
        a.analysis = Some(Analysis { rx, cancel: Arc::new(AtomicBool::new(false)) });
        shot("0-verification", egui::Theme::Light, a, &|_| {});
        let mut a = make();
        a.show_advanced = true;
        a.strict_mirror = true;
        shot("3-options-avancees", egui::Theme::Light, a, &|_| {});
        // ouverture par le système au branchement : bandeau + option active
        let mut a = make();
        a.plugged = true;
        a.plugged_banner = true;
        a.show_advanced = true;
        a.autostart = autostart::Support::Available { name: "/media/alice/DISQUE".into() };
        a.autostart_on = true;
        shot("8-branchement", egui::Theme::Light, a, &|_| {});
        let mut a = make();
        a.show_advanced = true;
        a.autostart = autostart::Support::Unavailable("Disponible lorsque le logiciel est lancé depuis un disque externe.".into());
        shot("9-branchement-indisponible-sombre", egui::Theme::Dark, a, &|_| {});
        let mut a = make();
        a.strict_mirror = true;
        shot("4-confirmation", egui::Theme::Light, a, &|h| {
            h.get_by_label("Démarrer la sauvegarde").click();
        });
        // copie en cours (état simulé)
        let mut a = make();
        let (tx, rx) = mpsc::channel();
        std::mem::forget(tx);
        a.running = Some(Running {
            rx,
            cancel: Arc::new(AtomicBool::new(false)),
            handle: std::thread::spawn(|| {}),
            mode: Mode::Backup,
            repair: false,
        });
        a.progress = Some((1_300_000_000, 4_800_000_000, 1234, 5678));
        let mk = |ph: Phase, files: u64, bytes: u64, done: u64, done_b: u64| FolderStatus {
            phase: Some(ph),
            mode: Some(Mode::Backup),
            report: FolderReport {
                files, bytes, processed: done, processed_bytes: done_b, skipped: done, skipped_bytes: done_b, ..Default::default()
            },
            saved: None,
        };
        a.rows[0].status = mk(Phase::Done, 5310, 581 << 20, 5310, 581 << 20);
        a.rows[1].status = mk(Phase::Done, 2, 8000, 2, 8000);
        a.rows[2].status = mk(Phase::Working, 5147, 22 << 30, 2100, 9 << 30);
        a.rows[3].status = mk(Phase::Queued, 33589, 12 << 30, 0, 0);
        a.rows[4].status = FolderStatus { phase: Some(Phase::Missing), ..Default::default() };
        a.current = "Pictures/Vacances 2026/Bretagne/IMG_2041.jpg".into();
        shot("5-en-cours", egui::Theme::Light, a, &|_| {});
        let mut a = make();
        a.outcome = Some(Outcome {
            stats: Stats { copied: 152, skipped: 3400, bytes_copied: 1_234_567_890, elapsed: 83.0, ..Default::default() },
            mode: Mode::Backup,
            repair: false,
            internal_error: false,
        });
        shot("6-termine", egui::Theme::Light, a, &|_| {});
        let mut a = make();
        a.outcome = Some(Outcome {
            stats: Stats {
                copied: 150,
                skipped: 3400,
                errors: 2,
                bytes_copied: 1_234_567_890,
                elapsed: 83.0,
                error_list: vec![
                    "/home/alice/Documents/verrou.lock : Permission non accordée (os error 13)".into(),
                    "/home/alice/Images/fichier:invalide.png : Argument invalide (os error 22)".into(),
                ],
                ..Default::default()
            },
            mode: Mode::Backup,
            repair: false,
            internal_error: false,
        });
        a.show_log = true;
        a.log = ["Analyse des dossiers…", "  Documents : 1 204 fichiers, 2,1 Go", "Terminé : 150 copiés, 3400 inchangés"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        shot("7-erreurs-sombre", egui::Theme::Dark, a, &|_| {});

        // contrôle du contenu : deux copies abîmées, disque à surveiller
        let mut a = make();
        let full = |files: u64, bytes: u64| FolderReport {
            files, bytes, processed: files, processed_bytes: bytes, skipped: files, skipped_bytes: bytes, ..Default::default()
        };
        for (i, r) in [full(5310, 581 << 20), full(2, 8000), full(5147, 22 << 30), full(33589, 12 << 30)].into_iter().enumerate() {
            a.rows[i].status = FolderStatus { phase: Some(Phase::Done), mode: Some(Mode::Verify), report: r, saved: None };
        }
        a.rows[2].status.report.mismatched = 5;
        a.rows[2].status.report.skipped -= 5;
        a.rows[4].status = FolderStatus { phase: Some(Phase::Missing), mode: Some(Mode::Verify), ..Default::default() };
        a.health = Some(health::Report {
            level: health::Level::Warning,
            model: Some("WDC WD20EARX".into()),
            details: vec!["38 °C".into(), "31 240 h d'utilisation (environ 3 ans)".into(), "4 secteurs défectueux".into()],
            problems: vec!["4 secteur(s) défectueux : surveillez ce disque, il peut se dégrader.".into()],
            note: None,
            disk: Some("ext".into()),
        });
        a.outcome = Some(Outcome {
            stats: Stats {
                skipped: 44_046,
                elapsed: 1210.0,
                mismatched: mismatches(&a),
                ..Default::default()
            },
            mode: Mode::Verify,
            repair: false,
            internal_error: false,
        });
        shot("10-controle-differences", egui::Theme::Light, a, &|_| {});
        let mut a = make();
        a.outcome = Some(Outcome {
            stats: Stats { skipped: 44_046, mismatched: mismatches(&a), ..Default::default() },
            mode: Mode::Verify,
            repair: false,
            internal_error: false,
        });
        a.dialog = Some(Dialog::Mismatches);
        shot("14-liste-differences-sombre", egui::Theme::Dark, a, &|_| {});
        let mut a = make();
        a.health = Some(health::Report {
            level: health::Level::Unknown,
            model: Some("SanDisk Ultra".into()),
            details: Vec::new(),
            problems: Vec::new(),
            note: Some("…".into()),
            disk: Some("ext".into()),
        });
        a.last_verify = None;
        shot("11-sante-inconnue-sombre", egui::Theme::Dark, a, &|_| {});

        // place insuffisante (estimation), puis arrêt sur disque plein
        let mut a = checked();
        a.space = Some(Space { free: 5 << 30, total: 500 << 30, block: 128 << 10 });
        shot("12-place-insuffisante", egui::Theme::Light, a, &|_| {});
        let mut a = checked();
        a.space = Some(Space { free: 3 << 20, total: 500 << 30, block: 128 << 10 });
        a.rows[3].status.phase = Some(Phase::Interrupted);
        a.outcome = Some(Outcome {
            stats: Stats {
                copied: 1840,
                skipped: 5312,
                errors: 1,
                bytes_copied: 5 << 30,
                elapsed: 400.0,
                disk_full: true,
                error_list: vec!["/home/alice/Téléchargements/film.mkv : le disque de sauvegarde est plein".into()],
                ..Default::default()
            },
            mode: Mode::Backup,
            repair: false,
            internal_error: false,
        });
        shot("13-disque-plein-sombre", egui::Theme::Dark, a, &|_| {});
    }
}
