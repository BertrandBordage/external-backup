//! Moteur de synchronisation incrémentale (façon rsync), exécuté dans un
//! thread séparé. Il communique avec l'interface par messages, dossier par
//! dossier, pour que chaque ligne de la liste affiche son propre état.
//!
//! Trois modes :
//! - `Backup`   : copie réelle (et suppressions si miroir strict) ;
//! - `Simulate` : même parcours, sans rien écrire (journal compris) ;
//! - `Analyze`  : vérification silencieuse de l'état de la sauvegarde, sans
//!   journal, lancée au démarrage pour afficher ce qui manque ;
//! - `Verify`   : contrôle du contenu, sans rien écrire : chaque copie à jour
//!   est relue sur le disque et son empreinte comparée à celle de l'original.
//!
//! En mode `Backup`, chaque fichier copié est relu sur le disque (hors cache)
//! et comparé à l'original ; avec `Params::repair`, seuls les fichiers listés
//! sont recopiés (réparation après un contrôle).

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use unicode_normalization::UnicodeNormalization;

use crate::checksum;
use crate::paths::{APP_NAME, APP_VERSION, human_bytes, sanitize};
use crate::phone::{self, Trouble};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Backup,
    Simulate,
    Analyze,
    Verify,
}

/// Étape où en est un dossier.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    /// recensement des fichiers en cours
    Scanning,
    /// recensé, attend son tour de copie
    Queued,
    /// comparaison / copie en cours
    Working,
    Done,
    /// dossier source absent
    Missing,
    /// la source se trouve dans le dossier des sauvegardes : ignorée
    InsideBackup,
    /// annulé avant la fin
    Interrupted,
    /// dossier d'un téléphone illisible pour l'instant
    Phone(Trouble),
}

/// Compteurs d'un dossier (source + état de la copie sur le disque).
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct FolderReport {
    /// fichiers et octets présents à la source
    pub files: u64,
    pub bytes: u64,
    /// fichiers déjà examinés
    pub processed: u64,
    pub processed_bytes: u64,
    /// déjà à jour sur le disque
    pub skipped: u64,
    pub skipped_bytes: u64,
    /// copiés (Backup) ou à copier (Simulate / Analyze)
    pub copied: u64,
    pub copied_bytes: u64,
    pub errors: u64,
    /// taille actuelle sur le disque des anciennes copies que la copie
    /// remplacera (pour estimer la place nécessaire)
    pub replaced_bytes: u64,
    /// fichiers du disque absents de la source (supprimés en miroir strict)
    pub orphans: u64,
    pub orphan_bytes: u64,
    /// sous-dossiers illisibles à la source
    pub unreadable: u64,
    /// (Verify) copies dont le contenu diffère de l'original
    pub mismatched: u64,
    /// sous-dossiers non recopiés car ils contiennent les sauvegardes
    /// (ou le logiciel lui-même) : évite les sauvegardes récursives
    pub excluded: u64,
}

/// Copie trouvée différente de l'original (ou illisible) par le contrôle.
#[derive(Clone, Debug, PartialEq)]
pub struct Mismatch {
    /// ligne (dossier) concernée
    pub id: u64,
    /// chemin dans le dossier
    pub rel: PathBuf,
    /// fichier de l'ordinateur
    pub original: PathBuf,
    /// copie sur le disque de sauvegarde
    pub copy: PathBuf,
    pub size: u64,
    /// octets différents : (position du premier, nombre) ; `None` si la
    /// copie est illisible
    pub diff: Option<(u64, u64)>,
}

pub enum Msg {
    Log(String),
    /// octets faits / total, fichiers faits / total (toute la sauvegarde)
    Progress(u64, u64, u64, u64),
    Current(String),
    /// état d'un dossier, identifié par l'id de sa ligne
    Folder(u64, Phase, FolderReport),
    Done(Stats),
}

#[derive(Default)]
pub struct Stats {
    pub copied: u64,
    pub skipped: u64,
    pub deleted: u64,
    pub errors: u64,
    pub bytes_copied: u64,
    pub elapsed: f64,
    pub error_list: Vec<String>,
    pub cancelled: bool,
    /// (Verify) copies au contenu différent ou illisibles, à recopier pour
    /// réparer
    pub mismatched: Vec<Mismatch>,
    /// (Verify) copies illisibles sur le disque
    pub disk_read_errors: u64,
    /// (Backup) copies restées fausses à la relecture, même recopiées
    pub copy_check_failures: u64,
    /// arrêt parce que le disque de sauvegarde est plein
    pub disk_full: bool,
}

impl Stats {
    fn error(&mut self, msg: String) {
        self.errors += 1;
        if self.error_list.len() < 200 {
            self.error_list.push(msg);
        }
    }
}

pub struct Job {
    pub id: u64,
    pub category: String,
    /// dossier de l'ordinateur, ou adresse d'un dossier de téléphone
    pub src: PathBuf,
    /// dossier des sauvegardes où le ranger (un par ordinateur ou téléphone)
    pub dest: PathBuf,
}

pub struct Params {
    pub jobs: Vec<Job>,
    pub destination: PathBuf,
    /// tolérance sur la date de modification (s), utile pour exFAT
    pub window: f64,
    pub strict_mirror: bool,
    pub mode: Mode,
    /// journal sur le disque (absent en mode Analyze)
    pub log_file: Option<PathBuf>,
    /// Dossiers jamais recopiés lorsqu'ils se trouvent à l'intérieur d'un
    /// dossier à sauvegarder (dossier du logiciel, dossier des sauvegardes).
    /// La destination en fait toujours partie.
    pub skip: Vec<PathBuf>,
    /// Une source située dans l'un de ces dossiers n'est pas sauvegardée du
    /// tout : ce serait recopier des sauvegardes. La destination en fait
    /// toujours partie.
    pub forbidden: Vec<PathBuf>,
    /// Réparation : ne recopier que ces fichiers (chemins relatifs, par id de
    /// dossier), sans condition de taille ni de date.
    pub repair: Option<HashMap<u64, HashSet<PathBuf>>>,
}

/// Liens symboliques sous Wine.
///
/// Les liens ne sont jamais suivis : sous Linux et macOS, `file_type()` les
/// signale, sous Windows aussi (liens et jonctions). Mais Wine présente les
/// liens du système Linux comme des dossiers et fichiers ordinaires : la
/// version Windows lancée sous Wine recopiait alors deux fois un même
/// dossier (`.venv/lib64` -> `lib`), et ne retrouvait pas la sauvegarde faite
/// par la version Linux. Wine résout en revanche les liens dans le « chemin
/// final » d'un élément : s'il ne correspond pas au dossier parent suivi du
/// nom, c'est un lien.
mod links {
    use std::ffi::OsStr;
    use std::path::Path;

    pub struct Detector {
        #[cfg_attr(not(windows), allow(dead_code))]
        active: bool,
    }

    impl Detector {
        pub fn new() -> Self {
            Detector { active: under_wine() }
        }

        /// Chemin final (liens résolus), en minuscules ; `None` hors Wine.
        pub fn final_path(&self, p: &Path) -> Option<String> {
            #[cfg(windows)]
            if self.active {
                return final_path(p);
            }
            let _ = p;
            None
        }

        /// (est un lien déguisé, chemin final de l'élément)
        pub fn is_disguised_link(&self, parent_final: Option<&str>, name: &OsStr, p: &Path) -> (bool, Option<String>) {
            let (Some(parent), Some(own)) = (parent_final, self.final_path(p)) else { return (false, None) };
            let expected = format!("{}\\{}", parent.trim_end_matches('\\'), name.to_string_lossy().to_lowercase());
            (own != expected, Some(own))
        }
    }

    #[cfg(windows)]
    fn under_wine() -> bool {
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
        // SAFETY: chaînes terminées par un zéro ; ntdll est toujours chargé.
        unsafe {
            let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
            !ntdll.is_null() && GetProcAddress(ntdll, c"wine_get_version".as_ptr().cast()).is_some()
        }
    }

    #[cfg(not(windows))]
    fn under_wine() -> bool {
        false
    }

    #[cfg(windows)]
    fn final_path(p: &Path) -> Option<String> {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
            GetFinalPathNameByHandleW, OPEN_EXISTING,
        };
        let wide: Vec<u16> = p.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: chemin terminé par un zéro, tampon de taille annoncée, poignée refermée.
        unsafe {
            let h = CreateFileW(
                wide.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                std::ptr::null_mut(),
            );
            if h == INVALID_HANDLE_VALUE {
                return None;
            }
            let mut buf = vec![0u16; 4096];
            let n = GetFinalPathNameByHandleW(h, buf.as_mut_ptr(), buf.len() as u32, 0);
            CloseHandle(h);
            if n == 0 || n as usize >= buf.len() {
                return None;
            }
            Some(String::from_utf16_lossy(&buf[..n as usize]).to_lowercase())
        }
    }
}

/// Chemin absolu sans liens symboliques ni « .. », pour comparer des dossiers
/// donnés sous des formes différentes. Fonctionne aussi pour un chemin qui
/// n'existe pas encore (la partie existante est résolue, le reste ajouté).
pub fn canon(p: &Path) -> PathBuf {
    let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let mut base = abs.as_path();
    let mut rest = Vec::new();
    loop {
        if let Ok(c) = fs::canonicalize(base) {
            return rest.iter().rev().fold(c, |acc: PathBuf, n| acc.join(n));
        }
        match (base.parent(), base.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                base = parent;
            }
            _ => return abs,
        }
    }
}

/// `inner` est-il `outer` ou l'un de ses sous-dossiers ? (chemins `canon`)
pub fn within(inner: &Path, outer: &Path) -> bool {
    if cfg!(windows) {
        // Windows ignore la casse
        let low = |p: &Path| p.to_string_lossy().to_lowercase();
        Path::new(&low(inner)).starts_with(low(outer))
    } else {
        inner.starts_with(outer)
    }
}

struct Entry {
    rel: PathBuf,
    /// chemin complet, ou adresse sur le téléphone
    abs: PathBuf,
    size: u64,
    /// absente si le téléphone n'indique pas de date
    mtime: Option<SystemTime>,
    atime: SystemTime,
    /// fichier d'un téléphone : lu par l'intermédiaire de celui-ci
    phone: Option<(Rc<phone::Phone>, phone::Handle)>,
}

impl Entry {
    fn open(&self, cancel: &Arc<AtomicBool>) -> std::io::Result<Box<dyn Read>> {
        Ok(match &self.phone {
            Some((phone, handle)) => Box::new(phone.open(*handle, cancel)?),
            None => Box::new(File::open(&self.abs)?),
        })
    }
}

struct Scanned {
    job: Job,
    /// nom du dossier sur le disque
    dest_name: String,
    files: Vec<Entry>,
    unreadable: Vec<PathBuf>,
    report: FolderReport,
}

fn secs(t: SystemTime) -> f64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs_f64(),
        Err(e) => -e.duration().as_secs_f64(),
    }
}

/// Clé de comparaison de chemins : insensible à la casse et à la forme Unicode
/// (exFAT ignore la casse ; macOS peut renvoyer des noms décomposés). Évite de
/// supprimer par erreur un fichier qui est bien à jour.
fn key(p: &Path) -> String {
    p.to_string_lossy().nfc().collect::<String>().to_lowercase()
}

/// Chemin de destination : chaque composant est rendu compatible exFAT.
fn dest_for(destination: &Path, category: &str, rel: &Path) -> PathBuf {
    let mut out = destination.join(sanitize(category));
    for c in rel.components() {
        if let Component::Normal(name) = c {
            out.push(sanitize(&name.to_string_lossy()));
        }
    }
    out
}

const TICK: Duration = Duration::from_millis(100);

/// Suffixe des copies en cours d'écriture (remplacent l'ancienne copie une
/// fois vérifiées ; un reste éventuel est supprimé à la sauvegarde suivante).
const TEMP_SUFFIX: &str = ".sauvegarde-en-cours";

/// Nom provisoire à côté de `dst`, sauf si le nom deviendrait trop long.
fn temp_name(dst: &Path) -> Option<PathBuf> {
    let name = dst.file_name()?.to_string_lossy();
    let tmp = format!(".{name}{TEMP_SUFFIX}");
    (tmp.len() <= 250).then(|| dst.with_file_name(tmp))
}

fn is_temp_name(name: &str) -> bool {
    name.starts_with('.') && name.ends_with(TEMP_SUFFIX)
}

/// Fichier trop gros pour le système de fichiers (FAT32 : 4 Go au plus).
fn is_too_large(err: &std::io::Error) -> bool {
    // EFBIG (27) ; Windows : ERROR_FILE_TOO_LARGE (223)
    err.kind() == std::io::ErrorKind::FileTooLarge || err.raw_os_error() == Some(if cfg!(windows) { 223 } else { 27 })
}

/// Erreur « disque plein » (ou quota dépassé).
pub fn is_disk_full(err: &std::io::Error) -> bool {
    use std::io::ErrorKind::{QuotaExceeded, StorageFull};
    // ENOSPC (28) ; Windows : ERROR_HANDLE_DISK_FULL (39), ERROR_DISK_FULL (112)
    let codes: &[i32] = if cfg!(windows) { &[39, 112] } else { &[28] };
    matches!(err.kind(), StorageFull | QuotaExceeded) || err.raw_os_error().is_some_and(|c| codes.contains(&c))
}

struct Worker<F: Fn(Msg)> {
    p: Params,
    cancel: Arc<AtomicBool>,
    send: F,
    log_fh: Option<File>,
    /// téléphones ouverts, le cas échéant, jusqu'à la fin du travail
    phones: Option<phone::Session>,
    /// arrêt forcé : disque de sauvegarde plein
    disk_full: bool,
}

impl<F: Fn(Msg)> Worker<F> {
    /// Arrêt demandé par l'utilisateur, ou imposé (disque plein).
    fn cancelled(&self) -> bool {
        self.disk_full || self.cancel.load(Ordering::Relaxed)
    }

    fn quiet(&self) -> bool {
        self.p.mode == Mode::Analyze
    }

    fn dry(&self) -> bool {
        self.p.mode != Mode::Backup
    }

    fn log(&mut self, msg: impl Into<String>) {
        if self.quiet() {
            return;
        }
        let msg = msg.into();
        if let Some(fh) = self.log_fh.as_mut() {
            let ts = chrono::Local::now().format("%H:%M:%S");
            let _ = writeln!(fh, "[{ts}] {msg}");
        }
        (self.send)(Msg::Log(msg));
    }

    /// Liste les fichiers ordinaires de `root`, sans suivre les liens
    /// symboliques ni les jonctions. Renvoie aussi les sous-dossiers illisibles,
    /// pour ne jamais supprimer leur copie en mode miroir.
    fn scan(&self, id: u64, root: &Path, skip: &[PathBuf]) -> (Vec<Entry>, u64, Vec<PathBuf>) {
        let mut files = Vec::new();
        let mut total = 0u64;
        let mut unreadable = Vec::new();
        let links = links::Detector::new();
        let mut stack = vec![(root.to_path_buf(), links.final_path(root))];
        let mut last = Instant::now();
        while let Some((dir, dir_final)) = stack.pop() {
            if self.cancelled() {
                break;
            }
            let rd = match fs::read_dir(&dir) {
                Ok(rd) => rd,
                Err(_) => {
                    unreadable.push(dir.strip_prefix(root).unwrap_or(&dir).to_path_buf());
                    continue;
                }
            };
            for entry in rd.flatten() {
                let Ok(ft) = entry.file_type() else { continue };
                let path = entry.path();
                // liens symboliques déguisés (Wine) : ignorés, comme sous Linux
                let link_check = |p: &Path| links.is_disguised_link(dir_final.as_deref(), &entry.file_name(), p);
                if ft.is_dir() {
                    if !skip.contains(&path) {
                        let (is_link, fin) = link_check(&path);
                        if !is_link {
                            stack.push((path, fin));
                        }
                    }
                } else if ft.is_file() {
                    if link_check(&path).0 {
                        continue;
                    }
                    let Ok(md) = fs::symlink_metadata(&path) else { continue };
                    let Ok(mtime) = md.modified() else { continue };
                    let atime = md.accessed().unwrap_or(mtime);
                    let rel = path.strip_prefix(root).unwrap_or(&path).to_path_buf();
                    total += md.len();
                    files.push(Entry { rel, abs: path, size: md.len(), mtime: Some(mtime), atime, phone: None });
                }
            }
            if last.elapsed() > TICK {
                last = Instant::now();
                let rep = FolderReport { files: files.len() as u64, bytes: total, ..Default::default() };
                (self.send)(Msg::Folder(id, Phase::Scanning, rep));
                if !self.quiet() {
                    (self.send)(Msg::Current(format!("Analyse… {} fichiers", files.len())));
                }
            }
        }
        (files, total, unreadable)
    }

    fn needs_copy(&self, e: &Entry, dst: &Path) -> bool {
        let Ok(md) = fs::metadata(dst) else { return true };
        if md.len() != e.size {
            return true;
        }
        match (md.modified(), e.mtime) {
            (Ok(t), Some(m)) if e.phone.is_some() => !phone::same_date(secs(t), secs(m), self.p.window),
            (Ok(t), Some(m)) => (secs(t) - secs(m)).abs() > self.p.window,
            // sans date, la taille seule fait foi
            (Ok(_), None) => false,
            (Err(_), _) => true,
        }
    }

    /// Copie le contenu dans `out` puis reporte les dates de la source. Les
    /// droits Unix ne sont pas recopiés : exFAT ne les gère pas, et tenter de
    /// le faire y provoque des erreurs.
    fn copy_file(&self, e: &Entry, out: &Path) -> std::io::Result<checksum::Digest> {
        let digest = {
            let mut src = e.open(&self.cancel)?;
            let mut f = File::create(out)?;
            checksum::copy_hashing(&mut src, &mut f)?
        };
        if let Some(mtime) = e.mtime {
            filetime::set_file_times(
                out,
                filetime::FileTime::from_system_time(e.atime),
                filetime::FileTime::from_system_time(mtime),
            )?;
        }
        Ok(digest)
    }

    /// Copie, relit la copie sur le disque (hors cache) et la compare à ce qui
    /// a été lu de l'original. La copie est écrite à côté, sous un nom
    /// provisoire, et ne remplace l'ancienne qu'une fois vérifiée : si le
    /// disque est plein ou défaillant, l'ancienne copie reste intacte.
    /// Une copie fausse est refaite une fois ; si elle l'est encore, elle est
    /// abandonnée (supprimée).
    fn copy_verified(&self, e: &Entry, dst: &Path, stats: &mut Stats) -> std::io::Result<bool> {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        // Une ancienne copie en lecture seule (Windows) bloquerait le remplacement.
        if let Ok(md) = fs::symlink_metadata(dst) {
            let mut perm = md.permissions();
            if perm.readonly() {
                #[allow(clippy::permissions_set_readonly_false)]
                perm.set_readonly(false);
                let _ = fs::set_permissions(dst, perm);
            }
        }
        let tmp = temp_name(dst);
        let work = tmp.as_deref().unwrap_or(dst);
        let res = self.write_checked(e, work, stats);
        match (&res, &tmp) {
            (Ok(_), Some(t)) => {
                if let Err(err) = fs::rename(t, dst) {
                    let _ = fs::remove_file(t);
                    return Err(err);
                }
            }
            (Err(_), _) => {
                let _ = fs::remove_file(work);
            }
            _ => {}
        }
        res
    }

    fn write_checked(&self, e: &Entry, out: &Path, stats: &mut Stats) -> std::io::Result<bool> {
        let mut retried = false;
        for _ in 0..2 {
            let want = self.copy_file(e, out)?;
            match checksum::hash_from_disk(out) {
                Ok(got) if got == want => return Ok(retried),
                Ok(_) => retried = true,
                Err(err) => {
                    return Err(std::io::Error::new(err.kind(), format!("copie illisible après écriture ({err})")));
                }
            }
        }
        stats.copy_check_failures += 1;
        Err(std::io::Error::other(
            "la copie relue sur le disque diffère de l'original, même refaite : copie abandonnée (disque défectueux ?)",
        ))
    }

    /// Recense un dossier de téléphone (ou signale ce qui empêche de le lire).
    fn scan_phone(&mut self, job: Job, at: phone::Location, stats: &mut Stats) -> Option<Scanned> {
        (self.send)(Msg::Folder(job.id, Phase::Scanning, FolderReport::default()));
        if !self.quiet() {
            (self.send)(Msg::Current(format!("Lecture du téléphone… {}", job.category)));
        }
        if self.phones.is_none() {
            self.phones = phone::Session::start(&self.cancel);
        }
        let Some(session) = &self.phones else {
            (self.send)(Msg::Folder(job.id, Phase::Interrupted, FolderReport::default()));
            return None;
        };
        let found = session.phone(&at.serial).and_then(|p| {
            let tree = p.tree(&at, &self.cancel, |files, bytes| {
                let rep = FolderReport { files: files as u64, bytes, ..Default::default() };
                (self.send)(Msg::Folder(job.id, Phase::Scanning, rep));
            })?;
            Ok((p, tree))
        });
        let (phone, tree) = match found {
            Ok(f) => f,
            Err(_) if self.cancelled() => {
                (self.send)(Msg::Folder(job.id, Phase::Interrupted, FolderReport::default()));
                return None;
            }
            Err(t) => {
                self.phone_trouble(&at, &job.category, t, stats);
                (self.send)(Msg::Folder(job.id, Phase::Phone(t), FolderReport::default()));
                return None;
            }
        };
        let now = SystemTime::now();
        let files: Vec<Entry> = tree
            .files
            .into_iter()
            .map(|f| Entry {
                abs: phone::file_address(&job.src, &f.rel),
                rel: f.rel,
                size: f.size,
                mtime: f.modified,
                atime: f.modified.unwrap_or(now),
                phone: Some((phone.clone(), f.handle)),
            })
            .collect();
        let bytes = files.iter().map(|e| e.size).sum();
        let report = FolderReport {
            files: files.len() as u64,
            bytes,
            unreadable: tree.unreadable.len() as u64,
            ..Default::default()
        };
        self.log(format!("  {} ({}) : {} fichiers, {}", job.category, phone.name, files.len(), human_bytes(bytes as f64)));
        for d in &tree.unreadable {
            self.log(format!("    (illisible sur le téléphone, ignoré) {}", d.display()));
        }
        Some(Scanned { dest_name: sanitize(&job.category), job, files, unreadable: tree.unreadable, report })
    }

    /// Note un téléphone illisible : une seule fois par téléphone, et comme
    /// une erreur (ses fichiers n'ont pas été sauvegardés).
    fn phone_trouble(&mut self, at: &phone::Location, category: &str, t: Trouble, stats: &mut Stats) {
        if t == Trouble::Lost
            && let Some(s) = &self.phones
        {
            s.mark_lost(&at.serial);
        }
        self.log(format!("  (ignoré) {category} : {t}"));
        let msg = if t == Trouble::Gone { format!("{category} : {t}") } else { format!("Téléphone non sauvegardé. {t}") };
        if !self.quiet() && !stats.error_list.contains(&msg) {
            stats.error(msg);
        }
    }

    /// Recense un dossier (ou le signale absent).
    fn scan_job(&mut self, job: Job, stats: &mut Stats) -> Option<Scanned> {
        if let Some(at) = phone::Location::parse(&job.src.to_string_lossy()) {
            return self.scan_phone(job, at, stats);
        }
        if !job.src.is_dir() {
            self.log(format!("  (ignoré, introuvable) {}", job.src.display()));
            (self.send)(Msg::Folder(job.id, Phase::Missing, FolderReport::default()));
            return None;
        }
        // Sauvegardes récursives : la source ne doit pas être dans le dossier
        // des sauvegardes, et celui-ci n'est jamais recopié s'il est dans la source.
        let root = canon(&job.src);
        let mut forbidden = vec![canon(&self.p.destination)];
        forbidden.extend(self.p.forbidden.iter().map(|f| canon(f)));
        if forbidden.iter().any(|f| within(&root, f)) {
            self.log(format!("  (ignoré, se trouve dans le dossier des sauvegardes) {}", job.src.display()));
            (self.send)(Msg::Folder(job.id, Phase::InsideBackup, FolderReport::default()));
            return None;
        }
        let mut skip: Vec<PathBuf> = Vec::new();
        for s in std::iter::once(&self.p.destination).chain(&self.p.skip) {
            let s = canon(s);
            if within(&s, &root) && s.components().count() > root.components().count() {
                // même chemin, exprimé à partir de la source telle que parcourue
                let rel: PathBuf = s.components().skip(root.components().count()).collect();
                let walked = job.src.join(rel);
                // un dossier exclu contenu dans un autre l'est déjà
                if !skip.iter().any(|k| walked.starts_with(k)) {
                    skip.retain(|k| !k.starts_with(&walked));
                    skip.push(walked);
                }
            }
        }
        // seuls les dossiers existants comptent (le bilan les dénombre)
        let skip: Vec<PathBuf> = skip.into_iter().filter(|k| k.is_dir()).collect();
        let dest_name = sanitize(&job.category);
        (self.send)(Msg::Folder(job.id, Phase::Scanning, FolderReport::default()));
        let (files, total, unreadable) = self.scan(job.id, &job.src, &skip);
        let report = FolderReport {
            files: files.len() as u64,
            bytes: total,
            unreadable: unreadable.len() as u64,
            excluded: skip.len() as u64,
            ..Default::default()
        };
        self.log(format!("  {} : {} fichiers, {}", job.category, files.len(), human_bytes(total as f64)));
        for d in &unreadable {
            self.log(format!("    (dossier illisible, ignoré) {}", job.src.join(d).display()));
        }
        for d in &skip {
            self.log(format!("    (dossier de la sauvegarde elle-même, non recopié) {}", d.display()));
        }
        Some(Scanned { job, dest_name, files, unreadable, report })
    }

    /// Contrôle d'un fichier : copie absente ou pas à jour (comptée « à
    /// copier »), identique, différente ou illisible.
    /// Renvoie le problème si le téléphone ne répond plus.
    fn verify_one(
        &mut self,
        id: u64,
        e: &Entry,
        dst: &Path,
        rep: &mut FolderReport,
        stats: &mut Stats,
    ) -> Option<Trouble> {
        if self.needs_copy(e, dst) {
            rep.copied += 1;
            rep.copied_bytes += e.size;
            stats.copied += 1;
            stats.bytes_copied += e.size;
            return None;
        }
        let ours = e.open(&self.cancel).and_then(|mut f| checksum::hash_original(&mut f));
        if e.phone.is_some()
            && let Err(err) = &ours
        {
            if self.cancelled() {
                return None;
            }
            if let Some(t) = phone::trouble_of(err) {
                return Some(t);
            }
        }
        let theirs = checksum::hash_from_disk(dst);
        match (ours, theirs) {
            (Ok(a), Ok(b)) if a == b => {
                rep.skipped += 1;
                rep.skipped_bytes += e.size;
                stats.skipped += 1;
            }
            (Ok(_), Ok(_)) => {
                rep.mismatched += 1;
                let diff = e.open(&self.cancel).and_then(|f| checksum::compare(f, dst)).ok();
                let how = match diff {
                    Some((first, n)) => format!(" ({n} octet(s) différent(s), le premier à la position {first})"),
                    None => String::new(),
                };
                self.log(format!("  contenu différent de l'original{how} : {}", dst.display()));
                stats.mismatched.push(Mismatch {
                    id,
                    rel: e.rel.clone(),
                    original: e.abs.clone(),
                    copy: dst.to_path_buf(),
                    size: e.size,
                    diff,
                });
            }
            (Ok(_), Err(err)) => {
                rep.errors += 1;
                stats.disk_read_errors += 1;
                stats.mismatched.push(Mismatch {
                    id,
                    rel: e.rel.clone(),
                    original: e.abs.clone(),
                    copy: dst.to_path_buf(),
                    size: e.size,
                    diff: None,
                });
                stats.error(format!("illisible sur le disque : {} ({err})", dst.display()));
            }
            (Err(err), _) => {
                rep.errors += 1;
                let place = if e.phone.is_some() { "le téléphone" } else { "l'ordinateur" };
                stats.error(format!("illisible sur {place} : {} ({err})", e.abs.display()));
            }
        }
        None
    }

    /// Compare (et copie, en mode Backup) les fichiers d'un dossier, puis
    /// traite les fichiers en trop sur le disque.
    fn process(&mut self, s: &mut Scanned, global: &mut (u64, u64, u64, u64), stats: &mut Stats) {
        let id = s.job.id;
        let category = s.dest_name.clone();
        let dest = s.job.dest.clone();
        let phone_at = phone::Location::parse(&s.job.src.to_string_lossy());
        let mut lost: Option<Trouble> = None;
        let rep = &mut s.report;
        (self.send)(Msg::Folder(id, Phase::Working, *rep));
        let mut last = Instant::now() - TICK;
        let repair = self.p.repair.as_ref().map(|r| r.get(&id).cloned().unwrap_or_default());

        // Fichiers du disque qui n'existent plus à la source : comptés toujours,
        // supprimés seulement en miroir strict (et jamais en simulation). Fait
        // avant la copie, pour libérer d'abord la place qu'ils occupent.
        if repair.is_none() {
            let expected: HashSet<String> =
                s.files.iter().map(|e| key(&dest_for(&dest, &category, &e.rel))).collect();
            let dest_cat = dest.join(sanitize(&category));
            let protected: Vec<String> =
                s.unreadable.iter().map(|d| key(&dest_for(&dest, &category, d))).collect();
            // Jamais pour un téléphone : on y efface souvent des photos pour
            // faire de la place, justement parce qu'elles sont sauvegardées.
            let delete = self.p.strict_mirror
                && phone_at.is_none()
                && matches!(self.p.mode, Mode::Backup | Mode::Simulate);
            let extra = self.orphans(&dest_cat, &expected, &protected, delete, stats);
            if phone_at.is_none() {
                (rep.orphans, rep.orphan_bytes) = extra;
            }
        }

        for e in &s.files {
            if self.cancelled() {
                break;
            }
            if repair.as_ref().is_some_and(|set| !set.contains(&e.rel)) {
                continue;
            }
            let dst = dest_for(&dest, &category, &e.rel);
            if self.p.mode == Mode::Verify {
                lost = self.verify_one(id, e, &dst, rep, stats);
                if lost.is_some() {
                    break;
                }
            } else if repair.is_some() || self.needs_copy(e, &dst) {
                let old = fs::metadata(&dst).map_or(0, |m| m.len());
                let res = if self.dry() { Ok(false) } else { self.copy_verified(e, &dst, stats) };
                match res {
                    Ok(retried) => {
                        if retried {
                            self.log(format!("  copie refaite (la première relecture différait) : {}", e.rel.display()));
                        }
                        rep.copied += 1;
                        rep.copied_bytes += e.size;
                        rep.replaced_bytes += old;
                        stats.copied += 1;
                        stats.bytes_copied += e.size;
                    }
                    // lecture interrompue par l'annulation : pas une erreur
                    Err(_) if e.phone.is_some() && self.cancelled() => break,
                    Err(err) if phone::trouble_of(&err).is_some() => {
                        lost = phone::trouble_of(&err);
                        break;
                    }
                    Err(err) if is_disk_full(&err) => {
                        // inutile d'essayer les fichiers suivants : on s'arrête
                        self.disk_full = true;
                        stats.disk_full = true;
                        rep.errors += 1;
                        stats.error(format!(
                            "{} : le disque de sauvegarde est plein ({}). Sauvegarde arrêtée.",
                            e.abs.display(),
                            human_bytes(e.size as f64)
                        ));
                        break;
                    }
                    Err(err) if is_too_large(&err) => {
                        rep.errors += 1;
                        stats.error(format!(
                            "{} : fichier trop gros pour ce disque ({}) ; les disques au format FAT32 \
                             n'acceptent pas les fichiers de plus de 4 Go (le format exFAT, si)",
                            e.abs.display(),
                            human_bytes(e.size as f64)
                        ));
                    }
                    Err(err) => {
                        rep.errors += 1;
                        stats.error(format!("{} : {err}", e.abs.display()));
                    }
                }
            } else {
                rep.skipped += 1;
                rep.skipped_bytes += e.size;
                stats.skipped += 1;
            }
            rep.processed += 1;
            rep.processed_bytes += e.size;
            global.0 += e.size;
            global.2 += 1;
            if last.elapsed() > TICK || e.size > 5 * 1024 * 1024 {
                last = Instant::now();
                (self.send)(Msg::Folder(id, Phase::Working, *rep));
                if !self.quiet() {
                    (self.send)(Msg::Current(format!("{category}/{}", e.rel.display())));
                    (self.send)(Msg::Progress(global.0, global.1, global.2, global.3));
                }
            }
        }

        // inutile d'essayer les fichiers suivants d'un téléphone débranché
        let phase = match (lost, &phone_at) {
            (Some(t), Some(at)) => {
                rep.errors += 1;
                self.phone_trouble(at, &category, t, stats);
                Phase::Phone(t)
            }
            _ if self.cancelled() => Phase::Interrupted,
            _ => Phase::Done,
        };
        (self.send)(Msg::Folder(id, phase, *rep));
    }

    fn run(mut self) {
        let mut stats = Stats::default();
        let t0 = Instant::now();

        if let Some(log_file) = self.p.log_file.clone() {
            let opened = log_file.parent().map_or(Ok(()), fs::create_dir_all).and_then(|_| File::create(&log_file));
            match opened {
                Ok(fh) => self.log_fh = Some(fh),
                Err(e) => (self.send)(Msg::Log(format!("Impossible d'ouvrir le journal : {e}"))),
            }
        }
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
        self.log(format!("{APP_NAME} {APP_VERSION} — {now}"));
        self.log(format!("Destination : {}", self.p.destination.display()));
        if self.p.mode == Mode::Simulate {
            self.log(">>> MODE SIMULATION : aucun fichier ne sera réellement copié.");
        }
        if self.p.mode == Mode::Verify {
            self.log(">>> CONTRÔLE DU CONTENU : chaque copie est relue sur le disque et comparée à l'original. Rien n'est écrit.");
        }
        if let Some(r) = &self.p.repair {
            let n: usize = r.values().map(HashSet::len).sum();
            self.log(format!(">>> RÉPARATION : {n} fichiers à recopier."));
        }

        let mut jobs = std::mem::take(&mut self.p.jobs);
        // les téléphones, plus lents à recenser, après l'ordinateur
        jobs.sort_by_key(|j| phone::is_phone_path(&j.src.to_string_lossy()));
        if self.p.mode == Mode::Analyze {
            // Vérification : un dossier après l'autre, pour que les premiers
            // résultats s'affichent vite.
            for job in jobs {
                if self.cancelled() {
                    (self.send)(Msg::Folder(job.id, Phase::Interrupted, FolderReport::default()));
                    continue;
                }
                if let Some(mut s) = self.scan_job(job, &mut stats) {
                    let mut g = (0, s.report.bytes, 0, s.report.files);
                    self.process(&mut s, &mut g, &mut stats);
                }
            }
        } else {
            // 1) recensement de tous les dossiers (pour la progression globale)
            self.log("Analyse des dossiers…");
            let mut scanned = Vec::new();
            for job in jobs {
                if self.cancelled() {
                    (self.send)(Msg::Folder(job.id, Phase::Interrupted, FolderReport::default()));
                    continue;
                }
                if let Some(s) = self.scan_job(job, &mut stats) {
                    (self.send)(Msg::Folder(s.job.id, Phase::Queued, s.report));
                    scanned.push(s);
                }
            }
            let (grand_bytes, grand_files) = match &self.p.repair {
                // réparation : seuls les fichiers listés comptent
                Some(r) => scanned.iter().fold((0u64, 0u64), |acc, s| {
                    let set = r.get(&s.job.id);
                    let sel = s.files.iter().filter(|e| set.is_some_and(|set| set.contains(&e.rel)));
                    sel.fold(acc, |(b, f), e| (b + e.size, f + 1))
                }),
                None => (
                    scanned.iter().map(|s| s.report.bytes).sum(),
                    scanned.iter().map(|s| s.report.files).sum(),
                ),
            };
            self.log(format!("Total à examiner : {grand_files} fichiers, {}", human_bytes(grand_bytes as f64)));

            // 2) copie incrémentale, dossier par dossier
            let mut g = (0u64, grand_bytes.max(1), 0u64, grand_files);
            (self.send)(Msg::Progress(g.0, g.1, g.2, g.3));
            for s in &mut scanned {
                if self.cancelled() {
                    (self.send)(Msg::Folder(s.job.id, Phase::Interrupted, s.report));
                    continue;
                }
                self.process(s, &mut g, &mut stats);
            }
            (self.send)(Msg::Progress(g.0, g.1, g.2, g.3));
        }

        // téléphones rendus au gestionnaire de fichiers
        self.phones = None;
        stats.elapsed = t0.elapsed().as_secs_f64();
        stats.cancelled = self.cancel.load(Ordering::Relaxed);
        if stats.cancelled {
            self.log("Sauvegarde ANNULÉE par l'utilisateur.");
        }
        if self.disk_full {
            self.log("Sauvegarde ARRÊTÉE : le disque de sauvegarde est plein. Libérez de la place, puis relancez la sauvegarde ; elle reprendra là où elle s'est arrêtée.");
        }
        let elapsed = format!("{:.1} s", stats.elapsed).replace('.', ",");
        if self.p.mode == Mode::Verify {
            self.log(format!(
                "Contrôle terminé : {} identiques, {} différents de l'original, {} illisibles sur le disque, {} pas encore sauvegardés, en {elapsed}.",
                stats.skipped,
                stats.mismatched.len() as u64 - stats.disk_read_errors,
                stats.disk_read_errors,
                stats.copied,
            ));
        } else if self.p.mode == Mode::Simulate {
            self.log(format!(
                "Simulation terminée : {} seraient copiés ({}), {} inchangés, {} seraient supprimés, {} erreurs, en {elapsed}. Rien n'a été écrit.",
                stats.copied,
                human_bytes(stats.bytes_copied as f64),
                stats.skipped,
                stats.deleted,
                stats.errors,
            ));
        } else {
            self.log(format!(
                "Terminé : {} copiés, {} inchangés, {} supprimés, {} erreurs, {} écrits en {elapsed}.",
                stats.copied,
                stats.skipped,
                stats.deleted,
                stats.errors,
                human_bytes(stats.bytes_copied as f64),
            ));
        }
        if !stats.error_list.is_empty() {
            let list = stats.error_list.clone();
            self.log("Erreurs :");
            for e in list {
                self.log(format!("  • {e}"));
            }
        }
        self.log_fh = None;
        (self.send)(Msg::Done(stats));
    }

    /// Parcourt la copie d'un dossier sur le disque et compte les fichiers qui
    /// n'existent plus à la source ; les supprime si `delete` (miroir strict).
    fn orphans(
        &mut self,
        dest_cat: &Path,
        expected: &HashSet<String>,
        protected: &[String],
        delete: bool,
        stats: &mut Stats,
    ) -> (u64, u64) {
        if !dest_cat.is_dir() {
            return (0, 0);
        }
        let sep = std::path::MAIN_SEPARATOR;
        let is_protected = |k: &str| {
            protected.iter().any(|p| k == p || (k.starts_with(p.as_str()) && k[p.len()..].starts_with(sep)))
        };
        let (mut count, mut bytes) = (0, 0);
        let mut stack = vec![dest_cat.to_path_buf()];
        while let Some(dir) = stack.pop() {
            if self.cancelled() {
                break;
            }
            let Ok(rd) = fs::read_dir(&dir) else { continue };
            for entry in rd.flatten() {
                let Ok(ft) = entry.file_type() else { continue };
                let path = entry.path();
                if ft.is_dir() {
                    stack.push(path);
                    continue;
                }
                let k = key(&path);
                if expected.contains(&k) || is_protected(&k) {
                    continue;
                }
                // reste d'une copie interrompue : jamais une vraie copie
                if is_temp_name(&entry.file_name().to_string_lossy()) {
                    if self.p.mode == Mode::Backup {
                        let _ = fs::remove_file(&path);
                    }
                    continue;
                }
                count += 1;
                bytes += entry.metadata().map_or(0, |m| m.len());
                if !delete {
                    continue;
                }
                let rel = path.strip_prefix(dest_cat).unwrap_or(&path).display().to_string();
                let res = if self.dry() { Ok(()) } else { fs::remove_file(&path) };
                match res {
                    Ok(()) => {
                        stats.deleted += 1;
                        if self.dry() {
                            self.log(format!("  serait supprimé (absent à la source) : {rel}"));
                        } else {
                            self.log(format!("  supprimé (absent à la source) : {rel}"));
                        }
                    }
                    Err(err) => stats.error(format!("suppression {} : {err}", path.display())),
                }
            }
        }
        (count, bytes)
    }
}

/// Lance le travail ; `send` reçoit les messages destinés à l'interface.
pub fn run(p: Params, cancel: Arc<AtomicBool>, send: impl Fn(Msg)) {
    Worker { p, cancel, send, log_fh: None, phones: None, disk_full: false }.run();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn sanitize_for_exfat() {
        assert_eq!(sanitize("a:b?c"), "a_b_c");
        assert_eq!(sanitize("nom. "), "nom");
        assert_eq!(sanitize("..."), "_");
        assert_eq!(sanitize("x\ty"), "x_y");
    }

    #[test]
    fn mirror_key_ignores_case_and_unicode_form() {
        assert_eq!(key(Path::new("/a/Vidéos/F.TXT")), key(Path::new("/a/vide\u{301}os/f.txt")));
    }

    /// Lance une exécution ; renvoie le bilan et le dernier état du dossier.
    fn run_once(src: &Path, dst: &Path, mirror: bool, mode: Mode) -> (Stats, Phase, FolderReport) {
        let p = Params {
            jobs: vec![Job { id: 7, category: "Documents".into(), src: src.to_path_buf(), dest: dst.to_path_buf() }],
            destination: dst.to_path_buf(),
            window: 2.0,
            strict_mirror: mirror,
            mode,
            log_file: (mode != Mode::Analyze).then(|| dst.join("_journaux").join("test.log")),
            skip: Vec::new(),
            forbidden: Vec::new(),
            repair: None,
        };
        let out = Mutex::new(None);
        let folder = Mutex::new(None);
        run(p, Arc::new(AtomicBool::new(false)), |m| match m {
            Msg::Done(s) => *out.lock().unwrap() = Some(s),
            Msg::Folder(id, ph, r) => {
                assert_eq!(id, 7);
                *folder.lock().unwrap() = Some((ph, r));
            }
            _ => {}
        });
        let (ph, r) = folder.into_inner().unwrap().expect("aucun état de dossier");
        (out.into_inner().unwrap().expect("pas de rapport final"), ph, r)
    }

    #[test]
    fn incremental_copy_mirror_and_analysis() {
        let base = std::env::temp_dir().join(format!("sauvegarde-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let src = base.join("src");
        let dst = base.join("dst");
        fs::create_dir_all(src.join("sous/dossier")).unwrap();
        fs::write(src.join("a.txt"), "alpha").unwrap();
        fs::write(src.join("sous/dossier/b:c?.txt"), "beta").unwrap();
        fs::write(src.join("Vidéo.txt"), "gamma").unwrap();

        // vérification initiale : tout manque, rien n'est écrit
        let (_, ph, r) = run_once(&src, &dst, false, Mode::Analyze);
        assert_eq!(ph, Phase::Done);
        assert_eq!((r.files, r.bytes, r.skipped, r.copied, r.copied_bytes), (3, 14, 0, 3, 14));
        assert!(!dst.exists(), "la vérification ne doit rien créer");

        // simulation : rien n'est écrit
        let (s, _, _) = run_once(&src, &dst, false, Mode::Simulate);
        assert_eq!((s.copied, s.errors), (3, 0));
        assert!(!dst.join("Documents").exists());

        // 1re passe : tout est copié, noms adaptés à exFAT, dates conservées
        let (s, ph, r) = run_once(&src, &dst, false, Mode::Backup);
        assert_eq!((s.copied, s.skipped, s.errors), (3, 0, 0));
        assert_eq!((ph, r.processed, r.copied), (Phase::Done, 3, 3));
        let copied = dst.join("Documents/sous/dossier/b_c_.txt");
        assert_eq!(fs::read_to_string(&copied).unwrap(), "beta");
        let t_src = fs::metadata(src.join("a.txt")).unwrap().modified().unwrap();
        let t_dst = fs::metadata(dst.join("Documents/a.txt")).unwrap().modified().unwrap();
        assert!((secs(t_src) - secs(t_dst)).abs() < 0.01);

        // vérification : tout est à jour
        let (_, _, r) = run_once(&src, &dst, false, Mode::Analyze);
        assert_eq!((r.skipped, r.copied, r.orphans), (3, 0, 0));

        // 2e passe : rien à recopier
        let (s, _, _) = run_once(&src, &dst, true, Mode::Backup);
        assert_eq!((s.copied, s.skipped, s.deleted), (0, 3, 0));

        // modification + suppression à la source
        fs::write(src.join("a.txt"), "alpha modifié").unwrap();
        fs::remove_file(src.join("Vidéo.txt")).unwrap();
        // la vérification voit 1 fichier à recopier et 1 en trop, sans rien toucher
        let (_, _, r) = run_once(&src, &dst, false, Mode::Analyze);
        assert_eq!((r.files, r.skipped, r.copied, r.orphans), (2, 1, 1, 1));
        assert!(dst.join("Documents/Vidéo.txt").exists());
        // sans miroir : rien n'est supprimé sur le disque
        let (s, _, r) = run_once(&src, &dst, false, Mode::Backup);
        assert_eq!((s.copied, s.skipped, s.deleted, r.orphans), (1, 1, 0, 1));
        assert!(dst.join("Documents/Vidéo.txt").exists());
        // miroir strict : la copie orpheline est supprimée, le reste est intact
        let (s, _, _) = run_once(&src, &dst, true, Mode::Backup);
        assert_eq!((s.copied, s.skipped, s.deleted, s.errors), (0, 2, 1, 0));
        assert!(!dst.join("Documents/Vidéo.txt").exists());
        assert!(copied.exists());
        assert_eq!(fs::read_to_string(dst.join("Documents/a.txt")).unwrap(), "alpha modifié");

        // journal écrit
        assert!(fs::read_to_string(dst.join("_journaux/test.log")).unwrap().contains("Terminé"));
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn missing_source_is_reported() {
        let base = std::env::temp_dir().join(format!("sauvegarde-absent-{}", std::process::id()));
        let (_, ph, r) = run_once(&base.join("nulle-part"), &base.join("dst"), false, Mode::Analyze);
        assert_eq!((ph, r), (Phase::Missing, FolderReport::default()));
    }

    /// Le disque de sauvegarde est lui-même dans le dossier sauvegardé (cas
    /// d'un essai sur l'ordinateur) : il n'est jamais recopié dans lui-même.
    #[test]
    fn backup_folder_inside_source_is_not_copied_into_itself() {
        let base = std::env::temp_dir().join(format!("sauvegarde-recursif-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let src = base.join("Téléchargements");
        let app = src.join("external-backup"); // dossier du logiciel
        let dst = app.join("moi pc"); // dossier de sauvegarde, à côté du logiciel
        fs::create_dir_all(&dst).unwrap();
        fs::write(src.join("a.txt"), "a").unwrap();
        fs::write(app.join("sauvegarde-linux"), "exe").unwrap();

        // une ancienne copie récursive traîne sur le disque : elle est orpheline
        fs::create_dir_all(dst.join("Documents/external-backup")).unwrap();
        fs::write(dst.join("Documents/external-backup/vieux"), "x").unwrap();

        let mut s1 = None;
        let mut last = None;
        let run_it = |mode: Mode, mirror: bool, s1: &mut Option<Stats>, last: &mut Option<(Phase, FolderReport)>| {
            let p = Params {
                jobs: vec![Job { id: 1, category: "Documents".into(), src: src.join("./"), dest: dst.clone() }],
                destination: dst.clone(),
                window: 2.0,
                strict_mirror: mirror,
                mode,
                log_file: None,
                skip: vec![app.clone(), dst.clone()],
                forbidden: vec![dst.clone()],
                repair: None,
            };
            let st = Mutex::new(None);
            let ph = Mutex::new(None);
            run(p, Arc::new(AtomicBool::new(false)), |m| match m {
                Msg::Done(s) => *st.lock().unwrap() = Some(s),
                Msg::Folder(_, p, r) => *ph.lock().unwrap() = Some((p, r)),
                _ => {}
            });
            *s1 = st.into_inner().unwrap();
            *last = ph.into_inner().unwrap();
        };
        // deux passes : la seconde ne doit pas retrouver la première copie
        for _ in 0..2 {
            run_it(Mode::Backup, false, &mut s1, &mut last);
            let (ph, r) = last.unwrap();
            assert_eq!(ph, Phase::Done);
            assert_eq!((r.files, r.excluded), (1, 1), "seul a.txt est recensé");
        }
        assert!(dst.join("Documents/a.txt").exists());
        assert!(!dst.join("Documents/external-backup/sauvegarde-linux").exists());
        // miroir strict : l'ancienne copie récursive est nettoyée
        run_it(Mode::Backup, true, &mut s1, &mut last);
        assert_eq!(s1.as_ref().unwrap().deleted, 1);
        assert!(!dst.join("Documents/external-backup/vieux").exists());

        // une source située dans un dossier de sauvegarde est refusée
        let p = Params {
            jobs: vec![Job { id: 2, category: "X".into(), src: dst.join("Documents"), dest: dst.clone() }],
            destination: dst.clone(),
            window: 2.0,
            strict_mirror: false,
            mode: Mode::Backup,
            log_file: None,
            skip: vec![app.clone()],
            forbidden: vec![dst.clone()],
            repair: None,
        };
        let ph = Mutex::new(None);
        run(p, Arc::new(AtomicBool::new(false)), |m| {
            if let Msg::Folder(_, p, _) = m {
                *ph.lock().unwrap() = Some(p);
            }
        });
        assert_eq!(ph.into_inner().unwrap(), Some(Phase::InsideBackup));
        assert!(!dst.join("X").exists());

        // le dossier du logiciel lui-même peut être sauvegardé (sauf le dossier de sauvegarde)
        let p = Params {
            jobs: vec![Job { id: 3, category: "Appli".into(), src: app.clone(), dest: dst.clone() }],
            destination: dst.clone(),
            window: 2.0,
            strict_mirror: false,
            mode: Mode::Analyze,
            log_file: None,
            skip: vec![app.clone(), dst.clone()],
            forbidden: vec![dst.clone()],
            repair: None,
        };
        let rep = Mutex::new(None);
        run(p, Arc::new(AtomicBool::new(false)), |m| {
            if let Msg::Folder(_, p, r) = m {
                *rep.lock().unwrap() = Some((p, r));
            }
        });
        let (ph, r) = rep.into_inner().unwrap().unwrap();
        assert_eq!((ph, r.files, r.excluded), (Phase::Done, 1, 1));
        fs::remove_dir_all(&base).unwrap();
    }

    /// Une copie abîmée sur le disque (même taille, même date) échappe à la
    /// sauvegarde ordinaire ; le contrôle du contenu la trouve, la réparation
    /// la recopie.
    #[test]
    fn verify_finds_silent_corruption_and_repair_fixes_it() {
        // sur ext4 (dossier target/) : vraie lecture directe
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("target/test-controle-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let src = base.join("src");
        let dst = base.join("dst");
        fs::create_dir_all(src.join("sous")).unwrap();
        fs::write(src.join("a.txt"), "alpha").unwrap();
        fs::write(src.join("sous/b.bin"), vec![7u8; 100_000]).unwrap();
        fs::write(src.join("c.txt"), "gamma").unwrap();
        let go = |mode: Mode, repair: Option<HashMap<u64, HashSet<PathBuf>>>| {
            let p = Params {
                jobs: vec![Job { id: 4, category: "Documents".into(), src: src.clone(), dest: dst.clone() }],
                destination: dst.clone(),
                window: 2.0,
                strict_mirror: false,
                mode,
                log_file: None,
                skip: Vec::new(),
                forbidden: Vec::new(),
                repair,
            };
            let out = Mutex::new((None, None));
            run(p, Arc::new(AtomicBool::new(false)), |m| match m {
                Msg::Done(s) => out.lock().unwrap().0 = Some(s),
                Msg::Folder(_, _, r) => out.lock().unwrap().1 = Some(r),
                _ => {}
            });
            let (s, r) = out.into_inner().unwrap();
            (s.unwrap(), r.unwrap())
        };
        let (s, _) = go(Mode::Backup, None);
        assert_eq!((s.copied, s.errors, s.copy_check_failures), (3, 0, 0));

        // tout est identique
        let (s, r) = go(Mode::Verify, None);
        assert_eq!((s.skipped, r.mismatched, s.copied), (3, 0, 0));

        // corruption silencieuse : un octet change, taille et date conservées
        let bad = dst.join("Documents/sous/b.bin");
        let t = fs::metadata(&bad).unwrap().modified().unwrap();
        let mut data = fs::read(&bad).unwrap();
        data[54_321] = 8;
        fs::write(&bad, &data).unwrap();
        filetime::set_file_mtime(&bad, filetime::FileTime::from_system_time(t)).unwrap();
        // la sauvegarde ordinaire ne voit rien…
        let (s, _) = go(Mode::Backup, None);
        assert_eq!((s.copied, s.skipped), (0, 3));
        // … le contrôle, si, sans rien écrire
        let (s, r) = go(Mode::Verify, None);
        assert_eq!(r.mismatched, 1);
        assert_eq!(s.mismatched.len(), 1);
        let m = &s.mismatched[0];
        assert_eq!((m.id, m.rel.as_path(), m.diff), (4, Path::new("sous/b.bin"), Some((54_321, 1))));
        assert_eq!((m.original.clone(), m.copy.clone()), (src.join("sous/b.bin"), bad.clone()));
        assert_eq!(fs::read(&bad).unwrap()[54_321], 8);

        // réparation : seul ce fichier est recopié
        let mut todo: HashMap<u64, HashSet<PathBuf>> = HashMap::new();
        for m in s.mismatched {
            todo.entry(m.id).or_default().insert(m.rel);
        }
        let (s, _) = go(Mode::Backup, Some(todo));
        assert_eq!((s.copied, s.skipped, s.errors), (1, 0, 0));
        assert_eq!(fs::read(&bad).unwrap()[54_321], 7);
        let (s, r) = go(Mode::Verify, None);
        assert_eq!((s.skipped, r.mismatched), (3, 0));

        // reste d'une copie interrompue : ni compté, ni gardé
        let leftover = dst.join(format!("Documents/sous/.b.bin{TEMP_SUFFIX}"));
        fs::write(&leftover, "partiel").unwrap();
        let (s, r) = go(Mode::Backup, None);
        assert_eq!((s.copied, r.orphans), (0, 0));
        assert!(!leftover.exists());
        fs::remove_dir_all(&base).unwrap();
    }

    /// Essai sur un vrai petit volume (image disque montée), à lancer à la main :
    /// PETIT_DISQUE=/media/.../X cargo test --release disk_full -- --ignored
    #[test]
    #[ignore]
    fn disk_full_on_real_volume() {
        let vol = PathBuf::from(std::env::var("PETIT_DISQUE").expect("PETIT_DISQUE"));
        let base = std::env::temp_dir().join(format!("sauvegarde-plein-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let src = base.join("src");
        let dst = vol.join("moi pc");
        let _ = fs::remove_dir_all(&dst);
        fs::create_dir_all(&src).unwrap();
        // une petite copie existante, puis bien plus que la place libre
        fs::write(src.join("a-petit.txt"), "première version").unwrap();
        let go = |mode: Mode| {
            let p = Params {
                jobs: vec![Job { id: 1, category: "Documents".into(), src: src.clone(), dest: dst.clone() }],
                destination: dst.clone(),
                window: 2.0,
                strict_mirror: false,
                mode,
                log_file: None,
                skip: Vec::new(),
                forbidden: Vec::new(),
                repair: None,
            };
            let out = Mutex::new(None);
            run(p, Arc::new(AtomicBool::new(false)), |m| {
                if let Msg::Done(s) = m {
                    *out.lock().unwrap() = Some(s);
                }
            });
            out.into_inner().unwrap().unwrap()
        };
        assert_eq!(go(Mode::Backup).copied, 1);
        let free = crate::paths::disk_space(&vol).unwrap().free;
        std::thread::sleep(Duration::from_millis(2100));
        fs::write(src.join("a-petit.txt"), "deuxième version, plus longue que la première".repeat(1000)).unwrap();
        for i in 0..6 {
            fs::write(src.join(format!("gros-{i}.bin")), vec![i as u8; (free / 3) as usize]).unwrap();
        }
        let s = go(Mode::Backup);
        eprintln!("{:?}", s.error_list);
        assert!(s.disk_full, "arrêt attendu");
        assert_eq!(s.errors, 1, "un seul message, pas un par fichier");
        assert!(s.copied >= 1 && s.copied < 7);
        // aucune copie partielle ni fichier provisoire ne reste
        for e in fs::read_dir(dst.join("Documents")).unwrap().flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            assert!(!is_temp_name(&n), "reste provisoire : {n}");
            if n.starts_with("gros-") {
                assert_eq!(e.metadata().unwrap().len(), free / 3, "copie partielle : {n}");
            }
        }
        // l'analyse annonce ce qui manque
        let p = Params {
            jobs: vec![Job { id: 1, category: "Documents".into(), src: src.clone(), dest: dst.clone() }],
            destination: dst.clone(),
            window: 2.0,
            strict_mirror: false,
            mode: Mode::Analyze,
            log_file: None,
            skip: Vec::new(),
            forbidden: Vec::new(),
            repair: None,
        };
        let rep = Mutex::new(FolderReport::default());
        run(p, Arc::new(AtomicBool::new(false)), |m| {
            if let Msg::Folder(_, Phase::Done, r) = m {
                *rep.lock().unwrap() = r;
            }
        });
        let r = rep.into_inner().unwrap();
        eprintln!("à copier : {} fichiers, {} octets", r.copied, r.copied_bytes);
        assert!(r.copied_bytes > crate::paths::disk_space(&vol).unwrap().free);
        fs::remove_dir_all(&dst).unwrap();
        fs::remove_dir_all(&base).unwrap();
    }

    /// Câble débranché en pleine sauvegarde : une seule erreur, les copies
    /// déjà faites restent, et la sauvegarde reprend où elle s'était arrêtée.
    /// Le miroir strict ne supprime jamais les copies d'un téléphone.
    #[test]
    fn phone_unplugged_midway_then_resumed() {
        let base = std::env::temp_dir().join(format!("sauvegarde-tel-coupe-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (tel, dst) = (base.join("telephone"), base.join("disque/Acme"));
        fs::create_dir_all(tel.join("DCIM")).unwrap();
        fs::create_dir_all(tel.join("Download")).unwrap();
        for i in 0..5 {
            fs::write(tel.join(format!("DCIM/{i}.jpg")), vec![i as u8; 20_000]).unwrap();
        }
        fs::write(tel.join("Download/a.pdf"), "a").unwrap();
        // copie d'une photo effacée du téléphone depuis
        fs::create_dir_all(dst.join("DCIM")).unwrap();
        fs::write(dst.join("DCIM/ancienne.jpg"), "souvenir").unwrap();

        let go = |serial: &str| {
            let job = |id, folder: &str| Job {
                id,
                category: folder.into(),
                src: format!("mtp://{serial}/Stockage interne/{folder}").into(),
                dest: dst.clone(),
            };
            let p = Params {
                jobs: vec![job(1, "DCIM"), job(2, "Download")],
                destination: base.join("disque/moi pc"),
                window: 2.0,
                strict_mirror: true,
                mode: Mode::Backup,
                log_file: None,
                skip: Vec::new(),
                forbidden: Vec::new(),
                repair: None,
            };
            let out = Mutex::new((Vec::<(u64, Phase, FolderReport)>::new(), None::<Stats>));
            run(p, Arc::new(AtomicBool::new(false)), |m| match m {
                Msg::Folder(id, ph, rep) => out.lock().unwrap().0.push((id, ph, rep)),
                Msg::Done(s) => out.lock().unwrap().1 = Some(s),
                _ => {}
            });
            let (msgs, stats) = out.into_inner().unwrap();
            let last = |id| msgs.iter().rev().find(|m| m.0 == id).map(|m| (m.1, m.2)).unwrap();
            (last(1), last(2), stats.unwrap())
        };

        let unplug = phone::tests::simulate("sim-coupe", &tel);
        phone::tests::cut_after("sim-coupe", 2);
        let (dcim, download, stats) = go("sim-coupe");
        assert_eq!(dcim.0, Phase::Phone(Trouble::Lost));
        assert_eq!((stats.copied, stats.errors), (2, 1), "{:?}", stats.error_list);
        assert_eq!(dcim.1.copied, 2);
        assert_eq!(download.0, Phase::Phone(Trouble::Lost), "inutile d'insister sur le dossier suivant");
        let names = |d: &str| {
            let mut v: Vec<String> =
                fs::read_dir(dst.join(d)).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            v.sort();
            v
        };
        assert_eq!(names("DCIM").len(), 3, "pas de reste provisoire : {:?}", names("DCIM"));
        unplug();
        assert_eq!(go("sim-coupe").2.errors, 1, "débranché : signalé une seule fois");

        // rebranché (autre identité : le « câble » de la première est coupé)
        let unplug = phone::tests::simulate("sim-repris", &tel);
        let (dcim, download, stats) = go("sim-repris");
        assert_eq!((dcim.0, download.0), (Phase::Done, Phase::Done));
        assert_eq!((stats.copied, stats.skipped, stats.errors, stats.deleted), (4, 2, 0, 0));
        assert_eq!(dcim.1.orphans, 0);
        assert_eq!(names("DCIM"), ["0.jpg", "1.jpg", "2.jpg", "3.jpg", "4.jpg", "ancienne.jpg"]);
        assert_eq!(fs::read(dst.join("DCIM/3.jpg")).unwrap(), vec![3u8; 20_000]);
        assert_eq!(fs::read_to_string(dst.join("DCIM/ancienne.jpg")).unwrap(), "souvenir");
        assert_eq!(go("sim-repris").2.copied, 0);
        unplug();
        fs::remove_dir_all(&base).unwrap();
    }

    /// Sur un vrai téléphone branché : liste, copie du plus petit dossier,
    /// reprise sans rien recopier, annulation au milieu d'une vidéo.
    /// PHONE_SERIAL=… cargo test real_phone -- --ignored --nocapture
    #[test]
    #[ignore]
    fn real_phone() {
        let serial = std::env::var("PHONE_SERIAL").expect("PHONE_SERIAL");
        let base = std::env::temp_dir().join(format!("sauvegarde-vrai-tel-{}", std::process::id()));
        let cancel = Arc::new(AtomicBool::new(false));
        let t = Instant::now();
        let session = phone::Session::start(&cancel).unwrap();
        let found = session.discover().map_err(|t| t.advice()).unwrap();
        let found = found.into_iter().find(|f| f.serial == serial).unwrap();
        println!("{} : {} dossiers proposés en {:.1?}", found.name, found.choices.len(), t.elapsed());

        // recensement de tous les dossiers (sans afficher de noms de fichiers)
        let tel = session.phone(&serial).unwrap();
        let mut trees = Vec::new();
        for c in &found.choices {
            let t = Instant::now();
            let tree = tel.tree(&c.location, &cancel, |_, _| {}).unwrap();
            let bytes: u64 = tree.files.iter().map(|f| f.size).sum();
            println!(
                "  {} : {} fichiers, {}, {} sans date, {} illisibles, en {:.1?}",
                c.label,
                tree.files.len(),
                human_bytes(bytes as f64),
                tree.files.iter().filter(|f| f.modified.is_none()).count(),
                tree.unreadable.len(),
                t.elapsed()
            );
            trees.push((bytes, c.clone(), tree));
        }

        // annulation au milieu du plus gros fichier : rapide, et le téléphone
        // répond encore ensuite
        let big = trees.iter().flat_map(|(_, _, t)| &t.files).max_by_key(|f| f.size).unwrap();
        let mut r = tel.open(big.handle, &cancel).unwrap();
        let mut buf = vec![0u8; 1 << 20];
        let (t, mut got) = (Instant::now(), 0);
        while got < (100 << 20).min(big.size / 2) {
            got += r.read(&mut buf).unwrap() as u64;
        }
        println!("  débit : {}/s", human_bytes(got as f64 / t.elapsed().as_secs_f64()));
        cancel.store(true, Ordering::Relaxed);
        let t = Instant::now();
        while r.read(&mut buf).is_ok() {}
        println!("  lecture de {} annulée en {:.1?}", human_bytes(big.size as f64), t.elapsed());
        drop(r);
        cancel.store(false, Ordering::Relaxed);

        // copie du plus petit dossier d'au moins 10 fichiers, puis seconde passe
        let (bytes, c, tree) = trees.iter().filter(|(_, _, t)| t.files.len() >= 10).min_by_key(|(b, _, _)| *b).unwrap();
        assert!(*bytes < 500 << 20, "trop gros pour un essai");
        let (job, n) = ((c.location.to_path(), c.label.clone()), tree.files.len() as u64);
        drop((tel, session));
        let go = |mode| {
            let p = Params {
                jobs: vec![Job { id: 1, category: job.1.clone(), src: job.0.clone().into(), dest: base.join("tel") }],
                destination: base.join("pc"),
                window: 2.0,
                strict_mirror: false,
                mode,
                log_file: None,
                skip: Vec::new(),
                forbidden: Vec::new(),
                repair: None,
            };
            let out = Mutex::new(None);
            run(p, cancel.clone(), |m| {
                if let Msg::Done(s) = m {
                    *out.lock().unwrap() = Some(s);
                }
            });
            out.into_inner().unwrap().unwrap()
        };
        let first = go(Mode::Backup);
        println!("  copie de « {} » : {} copiés, {} erreurs, en {:.1} s", job.1, first.copied, first.errors, first.elapsed);
        let again = go(Mode::Backup);
        println!("  seconde passe : {} copiés, {} à jour", again.copied, again.skipped);
        let check = go(Mode::Verify);
        println!("  contrôle : {} identiques, {} différents", check.skipped, check.mismatched.len());
        let _ = fs::remove_dir_all(&base);
        // fenêtre fermée pendant la longue liste des photos : le téléphone est
        // rendu, et répond encore
        let dcim = found.choices.iter().find(|c| c.label == "DCIM").unwrap().location.clone();
        let (c2, s2) = (cancel.clone(), serial.clone());
        let work = std::thread::spawn(move || {
            let s = phone::Session::start(&c2).unwrap();
            let _ = s.phone(&s2).unwrap().tree(&dcim, &c2, |_, _| {});
        });
        std::thread::sleep(Duration::from_secs(2));
        cancel.store(true, Ordering::Relaxed);
        let t = Instant::now();
        phone::finish(Duration::from_secs(40));
        println!("  liste des photos abandonnée : téléphone rendu en {:.1?}", t.elapsed());
        work.join().unwrap();
        cancel.store(false, Ordering::Relaxed);
        assert_eq!(go(Mode::Analyze).copied, n, "le téléphone répond encore");
        assert_eq!((first.copied, first.errors), (n, 0), "{:?}", first.error_list);
        assert_eq!((again.copied, again.skipped), (0, n));
        assert_eq!((check.skipped, check.mismatched.len()), (n, 0));
    }
}
