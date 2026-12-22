//! Lecture des téléphones Android branchés en USB (protocole MTP).
//!
//! Un téléphone n'est pas un disque : ses fichiers n'ont pas de chemin et se
//! demandent un par un. Ce module les présente au moteur comme des dossiers
//! ordinaires, désignés par une adresse `mtp://<série>/<mémoire>/<dossier>`.
//!
//! Rien n'est jamais écrit ni supprimé sur le téléphone : seules les fonctions
//! de liste et de lecture de la bibliothèque sont utilisées.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, SystemTime};

use futures::executor::block_on;
use mtp_rs::mtp::{DateTime, FileDownload, ListingItem, MtpDevice, MtpDeviceInfo, ObjectHandle, Storage};
use mtp_rs::{ByteRange, CancelToken, DEFAULT_CANCEL_TIMEOUT, Error};

/// Numéro d'un fichier sur le téléphone, valable tant qu'il est ouvert.
pub type Handle = ObjectHandle;

const SCHEME: &str = "mtp://";
/// Dossier fictif : les fichiers posés à la racine, hors de tout dossier.
pub const LOOSE: &str = ".";
/// Photos et vidéos reçues par certaines messageries (WhatsApp). Le reste
/// du dossier « Android » appartient aux applications et n'est pas lisible.
const APP_MEDIA: &str = "Android/media";

/// Pourquoi un téléphone (ou l'un de ses dossiers) n'est pas lisible.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Trouble {
    /// aucun téléphone branché (ou pas celui-là)
    Absent,
    /// branché, mais il ne montre aucun fichier
    Locked,
    /// un autre programme s'en sert
    Busy,
    /// le système refuse l'accès (règles udev manquantes)
    Denied,
    /// débranché ou muet en cours de route
    Lost,
    /// le dossier n'existe plus sur le téléphone
    Gone,
}

impl Trouble {
    /// État court, pour la pastille d'une ligne.
    pub fn chip(self) -> &'static str {
        match self {
            Trouble::Absent => "Non branché",
            Trouble::Locked => "Verrouillé",
            Trouble::Busy => "Occupé",
            Trouble::Denied => "Accès refusé",
            Trouble::Lost => "Déconnecté",
            Trouble::Gone => "Introuvable",
        }
    }

    /// Ce qu'il faut faire, en une phrase.
    pub fn advice(self) -> &'static str {
        match self {
            Trouble::Absent => "Branchez le téléphone avec un câble USB qui transmet les données, puis déverrouillez-le.",
            Trouble::Locked => {
                "Déverrouillez le téléphone, puis choisissez « Transfert de fichiers » dans sa notification USB."
            }
            Trouble::Busy if cfg!(target_os = "macos") => {
                "Un autre programme utilise le téléphone : fermez Photos, Transfert d'images et Android File Transfer."
            }
            Trouble::Busy => {
                "Un autre programme utilise le téléphone : fermez les fenêtres qui montrent ses fichiers."
            }
            Trouble::Denied => "Le système refuse l'accès au téléphone. Sous Linux, installez le paquet « libmtp-common ».",
            Trouble::Lost => "Le téléphone a été débranché ou ne répond plus. Rebranchez-le et déverrouillez-le.",
            Trouble::Gone => "Ce dossier n'existe plus sur le téléphone.",
        }
    }

    /// Le téléphone entier est-il devenu illisible (et pas un seul fichier) ?
    fn from_error(e: &Error) -> Option<Trouble> {
        match e {
            Error::NoDevice => Some(Trouble::Absent),
            Error::ExclusiveAccess => Some(Trouble::Busy),
            Error::PermissionDenied => Some(Trouble::Denied),
            Error::Disconnected | Error::Timeout | Error::DeviceReset => Some(Trouble::Lost),
            _ => None,
        }
    }
}

impl fmt::Display for Trouble {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(self.advice())
    }
}

impl std::error::Error for Trouble {}

/// Problème de téléphone transporté par une erreur de lecture, s'il y en a un.
pub fn trouble_of(e: &io::Error) -> Option<Trouble> {
    e.get_ref().and_then(|e| e.downcast_ref::<Trouble>()).copied()
}

/// Adresse d'un dossier de téléphone.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Location {
    pub serial: String,
    /// nom de la mémoire (« Stockage interne », « Carte SD »)
    pub storage: String,
    /// chemin dans la mémoire, séparé par des « / » ; `LOOSE` pour la racine
    pub folder: String,
}

impl Location {
    pub fn parse(path: &str) -> Option<Location> {
        let mut parts = path.strip_prefix(SCHEME)?.splitn(3, '/');
        let mut next = || parts.next().filter(|s| !s.is_empty()).map(str::to_string);
        Some(Location { serial: next()?, storage: next()?, folder: next()? })
    }

    pub fn to_path(&self) -> String {
        format!("{SCHEME}{}/{}/{}", self.serial, self.storage.replace('/', "_"), self.folder)
    }

    /// Nom proposé pour la ligne et pour le dossier de sauvegarde.
    pub fn label(&self) -> String {
        match self.folder.as_str() {
            LOOSE => "Fichiers hors dossiers".into(),
            APP_MEDIA => "Android media".into(),
            f => f.into(),
        }
    }
}

pub fn is_phone_path(path: &str) -> bool {
    path.starts_with(SCHEME)
}

/// Fichier trouvé sur le téléphone.
pub struct PhoneFile {
    pub rel: PathBuf,
    pub handle: ObjectHandle,
    pub size: u64,
    /// absent si le téléphone n'indique pas de date
    pub modified: Option<SystemTime>,
}

/// Contenu d'un dossier et de ses sous-dossiers.
#[derive(Default)]
pub struct Tree {
    pub files: Vec<PhoneFile>,
    /// sous-dossiers (ou fichiers) que le téléphone refuse de lire
    pub unreadable: Vec<PathBuf>,
}

/// Dossier proposé à la sauvegarde.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub location: Location,
    pub label: String,
    /// coché d'office
    pub suggested: bool,
}

/// Téléphone lisible et ses dossiers.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub serial: String,
    pub name: String,
    pub choices: Vec<Choice>,
}

/// Téléphones visibles sur le bus USB (sans les ouvrir).
fn devices() -> Vec<MtpDeviceInfo> {
    let mut v = MtpDevice::list_devices().unwrap_or_default();
    v.retain(|d| d.serial_number.as_deref().is_some_and(|s| !s.is_empty()));
    // les tests ne touchent jamais à un vrai téléphone resté branché
    #[cfg(test)]
    v.retain(|d| tests::allowed(d.serial_number.as_deref().unwrap_or_default()));
    v
}

/// Un téléphone n'accepte qu'un interlocuteur : la vérification au démarrage,
/// la sauvegarde et l'ajout d'un téléphone passent chacun leur tour.
static TURN: Mutex<()> = Mutex::new(());

/// Accès aux téléphones pour la durée d'un travail. Tout est rendu à la fin
/// (téléphones refermés, puis reconnectés au gestionnaire de fichiers).
pub struct Session {
    // l'ordre compte : les téléphones se ferment avant que le bureau ne les
    // reprenne, et le tour est rendu en dernier
    open: RefCell<HashMap<String, Result<Rc<Phone>, Trouble>>>,
    desktop: RefCell<desktop::Released>,
    _turn: MutexGuard<'static, ()>,
}

/// À la fermeture du logiciel : attend que le téléphone soit refermé et rendu
/// au bureau. Coupé en pleine liste, il ne répondrait plus.
pub fn finish(max: Duration) {
    let t0 = std::time::Instant::now();
    while matches!(TURN.try_lock(), Err(TryLockError::WouldBlock)) && t0.elapsed() < max {
        std::thread::sleep(Duration::from_millis(50));
    }
}

impl Session {
    /// Attend son tour ; `None` si le travail est annulé entre-temps.
    pub fn start(cancel: &AtomicBool) -> Option<Session> {
        loop {
            match TURN.try_lock() {
                Ok(turn) => {
                    return Some(Session { open: Default::default(), desktop: Default::default(), _turn: turn });
                }
                Err(TryLockError::Poisoned(p)) => {
                    return Some(Session {
                        open: Default::default(),
                        desktop: Default::default(),
                        _turn: p.into_inner(),
                    });
                }
                Err(TryLockError::WouldBlock) if cancel.load(Ordering::Relaxed) => return None,
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(50)),
            }
        }
    }

    /// Le téléphone demandé, ouvert au premier appel. Un échec est retenu :
    /// les autres dossiers du même téléphone n'attendent pas pour rien.
    pub fn phone(&self, serial: &str) -> Result<Rc<Phone>, Trouble> {
        if let Some(r) = self.open.borrow().get(serial) {
            return r.clone();
        }
        let r = match devices().iter().find(|d| d.serial_number.as_deref() == Some(serial)) {
            Some(d) => self.open_device(d, serial).map(Rc::new),
            None => Err(Trouble::Absent),
        };
        self.open.borrow_mut().insert(serial.to_string(), r.clone());
        r
    }

    /// À appeler quand un téléphone lâche en route.
    pub fn mark_lost(&self, serial: &str) {
        self.open.borrow_mut().insert(serial.to_string(), Err(Trouble::Lost));
    }

    /// Téléphones lisibles et leurs dossiers ; sinon, ce qui bloque.
    pub fn discover(&self) -> Result<Vec<Found>, Trouble> {
        self.open.borrow_mut().clear();
        let mut found = Vec::new();
        let mut trouble = Trouble::Absent;
        for d in devices() {
            let serial = d.serial_number.clone().unwrap_or_default();
            match self.phone(&serial).and_then(|p| p.choices(&serial).map(|c| (p.name.clone(), c))) {
                Ok((name, choices)) => found.push(Found { serial, name, choices }),
                Err(t) => trouble = t,
            }
        }
        // refermés tout de suite : changer de mode USB reconnecte le téléphone
        self.open.borrow_mut().clear();
        if found.is_empty() { Err(trouble) } else { Ok(found) }
    }

    fn open_device(&self, d: &MtpDeviceInfo, serial: &str) -> Result<Phone, Trouble> {
        let open = || block_on(MtpDevice::open_by_location(d.location_id));
        let mut res = open();
        if matches!(res, Err(Error::ExclusiveAccess)) && self.desktop.borrow_mut().release(serial) {
            // le système met un instant à libérer le port
            for _ in 0..10 {
                res = open();
                if !matches!(res, Err(Error::ExclusiveAccess)) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(300));
            }
        }
        let device = res.map_err(|e| Trouble::from_error(&e).unwrap_or(Trouble::Lost))?;
        let name = display_name(&device.device_info().manufacturer, &device.device_info().model);
        // verrouillé, ou branché pour la charge seule : aucune mémoire visible
        let storages = match block_on(device.storages()) {
            Ok(s) => s,
            Err(e) => {
                let t = Trouble::from_error(&e).unwrap_or(Trouble::Locked);
                let _ = block_on(device.close());
                return Err(t);
            }
        };
        let phone = Phone { device: Some(device), name, storages };
        if phone.storages.is_empty() { Err(Trouble::Locked) } else { Ok(phone) }
    }
}

/// « samsung » + « SM-S908B » -> « Samsung SM-S908B ».
fn display_name(maker: &str, model: &str) -> String {
    let (maker, model) = (maker.trim(), model.trim());
    let full = if maker.is_empty() || model.to_lowercase().starts_with(&maker.to_lowercase()) {
        model.to_string()
    } else {
        format!("{maker} {model}")
    };
    let mut c = full.trim().chars();
    match c.next() {
        Some(first) => first.to_uppercase().chain(c).collect(),
        None => "Téléphone".into(),
    }
}

/// Téléphone ouvert.
pub struct Phone {
    device: Option<MtpDevice>,
    pub name: String,
    storages: Vec<Storage>,
}

impl Drop for Phone {
    fn drop(&mut self) {
        if let Some(d) = self.device.take() {
            let _ = block_on(d.close());
        }
    }
}

/// Fichiers sans intérêt : vignettes recréées par le téléphone, corbeille,
/// photos en cours d'enregistrement.
fn is_junk(name: &str) -> bool {
    name == ".thumbnails" || name.starts_with(".trashed-") || name.starts_with(".pending-")
}

impl Phone {
    /// Dossiers à proposer, mémoire par mémoire.
    fn choices(&self, serial: &str) -> Result<Vec<Choice>, Trouble> {
        let mut out = Vec::new();
        let fail = |e: Error| Trouble::from_error(&e).unwrap_or(Trouble::Locked);
        for (i, s) in self.storages.iter().enumerate() {
            let storage = s.info().description.replace('/', "_");
            let storage = if storage.trim().is_empty() { format!("Mémoire {}", i + 1) } else { storage };
            let mut names: Vec<String> = Vec::new();
            let mut loose = false;
            for o in block_on(s.list_objects(None)).map_err(fail)? {
                if !o.is_folder() {
                    loose |= !is_junk(&o.filename);
                } else if o.filename.eq_ignore_ascii_case("Android") {
                    let inside = block_on(s.list_objects(Some(o.handle))).unwrap_or_default();
                    if inside.iter().any(|m| m.is_folder() && m.filename.eq_ignore_ascii_case("media")) {
                        names.push(APP_MEDIA.into());
                    }
                } else if !o.filename.starts_with('.') {
                    names.push(o.filename);
                }
            }
            // les photos d'abord, puis l'ordre alphabétique
            names.sort_by_key(|n| (n != "DCIM", n != "Pictures", n.to_lowercase()));
            if loose {
                names.push(LOOSE.into());
            }
            for folder in names {
                // sonneries fournies avec le téléphone : proposées, non cochées
                let suggested = !["Alarms", "Notifications", "Ringtones"].contains(&folder.as_str());
                let location = Location { serial: serial.into(), storage: storage.clone(), folder };
                let label =
                    if i == 0 { location.label() } else { format!("{} ({storage})", location.label()) };
                out.push(Choice { location, label, suggested });
            }
        }
        Ok(out)
    }

    fn storage(&self, name: &str) -> Option<&Storage> {
        let exact = self
            .storages
            .iter()
            .enumerate()
            .find(|(i, s)| {
                let d = s.info().description.replace('/', "_");
                d == name || (d.trim().is_empty() && name == format!("Mémoire {}", i + 1))
            })
            .map(|(_, s)| s);
        // le nom suit la langue du téléphone : s'il n'y a qu'une mémoire, c'est elle
        exact.or(match self.storages.as_slice() {
            [only] => Some(only),
            _ => None,
        })
    }

    /// Recense un dossier et ses sous-dossiers. `progress` reçoit le nombre de
    /// fichiers et d'octets trouvés jusque-là.
    pub fn tree(
        &self,
        at: &Location,
        cancel: &Arc<AtomicBool>,
        mut progress: impl FnMut(usize, u64),
    ) -> Result<Tree, Trouble> {
        let storage = self.storage(&at.storage).ok_or(Trouble::Gone)?;
        let mut tree = Tree::default();
        let mut bytes = 0u64;
        let mut stack: Vec<(Option<ObjectHandle>, PathBuf)> = Vec::new();
        if at.folder == LOOSE {
            stack.push((None, PathBuf::new()));
        } else {
            // descend jusqu'au dossier, nom après nom
            let mut dir = None;
            for name in at.folder.split('/') {
                let items = block_on(storage.list_objects(dir))
                    .map_err(|e| Trouble::from_error(&e).unwrap_or(Trouble::Gone))?;
                let next = items.iter().find(|o| o.is_folder() && o.filename.eq_ignore_ascii_case(name));
                dir = Some(next.ok_or(Trouble::Gone)?.handle);
            }
            stack.push((dir, PathBuf::new()));
        }
        while let Some((dir, rel)) = stack.pop() {
            let token = CancelToken::new();
            let listing = block_on(async {
                let mut found = Vec::new();
                let mut l = storage.list_objects_stream_with_cancel(dir, Some(&token)).await?;
                while let Some(item) = l.next().await {
                    if cancel.load(Ordering::Relaxed) {
                        token.cancel();
                    }
                    found.push(item?);
                }
                Ok::<_, Error>(found)
            });
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let items = match listing {
                Ok(items) => items,
                Err(e) => match Trouble::from_error(&e) {
                    Some(t) => return Err(t),
                    // ce dossier seulement : sa copie existante est conservée
                    None if rel.as_os_str().is_empty() => return Err(Trouble::Gone),
                    None => {
                        tree.unreadable.push(rel);
                        continue;
                    }
                },
            };
            for item in items {
                let o = match item {
                    ListingItem::Object(o) => o,
                    // le téléphone ne dit même pas son nom : au moins le signaler
                    ListingItem::Skipped(_) => {
                        tree.unreadable.push(rel.join("(élément illisible)"));
                        continue;
                    }
                };
                if is_junk(&o.filename) {
                    continue;
                }
                let path = rel.join(&o.filename);
                if o.is_folder() {
                    if at.folder != LOOSE {
                        stack.push((Some(o.handle), path));
                    }
                    continue;
                }
                bytes += o.size;
                tree.files.push(PhoneFile {
                    rel: path,
                    handle: o.handle,
                    size: o.size,
                    modified: o.modified.and_then(instant),
                });
            }
            progress(tree.files.len(), bytes);
        }
        Ok(tree)
    }

    /// Ouvre un fichier en lecture. L'annulation interrompt la lecture même au
    /// milieu d'une longue vidéo.
    pub fn open(self: &Rc<Self>, handle: ObjectHandle, cancel: &Arc<AtomicBool>) -> io::Result<Reader> {
        #[cfg(test)]
        tests::cable(&self.name)?;
        // toutes les mémoires partagent les mêmes numéros de fichiers
        let storage = self.storages.first().ok_or_else(|| io::Error::other(Trouble::Locked))?;
        let download = block_on(storage.download(handle, ByteRange::Full)).map_err(io_error)?;
        Ok(Reader { download, chunk: Default::default(), cancel: cancel.clone(), _phone: self.clone() })
    }
}

fn io_error(e: Error) -> io::Error {
    match Trouble::from_error(&e) {
        Some(t) => io::Error::other(t),
        None => match e {
            Error::NotFound | Error::StaleHandle => {
                io::Error::new(io::ErrorKind::NotFound, "déplacé ou supprimé du téléphone entre-temps")
            }
            Error::AccessDenied => io::Error::new(io::ErrorKind::PermissionDenied, "lecture refusée par le téléphone"),
            e => io::Error::other(format!("lecture du téléphone : {e}")),
        },
    }
}

/// Date indiquée par le téléphone. Android l'écrit à l'heure locale, sans
/// fuseau : on la lit à l'heure de cet ordinateur (voir `same_date`).
fn instant(d: DateTime) -> Option<SystemTime> {
    use chrono::{Local, NaiveDate, TimeDelta, TimeZone};
    if let Some(s) = d.to_unix_seconds() {
        return Some(chrono::DateTime::from_timestamp(s, 0)?.into());
    }
    let naive = NaiveDate::from_ymd_opt(d.year.into(), d.month.into(), d.day.into())?.and_hms_opt(
        d.hour.into(),
        d.minute.into(),
        d.second.into(),
    )?;
    let local = Local
        .from_local_datetime(&naive)
        .earliest()
        // heure sautée au passage à l'heure d'été
        .or_else(|| Local.from_local_datetime(&(naive + TimeDelta::hours(1))).earliest())?;
    Some(local.into())
}

/// Même date, au fuseau horaire près ? Après un voyage, le téléphone décale
/// d'un bloc les dates de tous ses fichiers ; le disque peut aussi passer d'un
/// ordinateur à l'autre. Les fuseaux diffèrent d'un multiple d'un quart
/// d'heure, jusqu'à 26 heures : un tel écart ne signale pas une modification.
pub fn same_date(a: f64, b: f64, window: f64) -> bool {
    const QUARTER: f64 = 900.0;
    let gap = (a - b).abs();
    let off = gap % QUARTER;
    gap <= 26.0 * 3600.0 + window && (off <= window || QUARTER - off <= window)
}

/// Fichier du téléphone, lu comme un fichier ordinaire.
pub struct Reader {
    download: FileDownload,
    chunk: std::io::Cursor<Vec<u8>>,
    cancel: Arc<AtomicBool>,
    /// garde le téléphone ouvert pendant la lecture
    _phone: Rc<Phone>,
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let n = self.chunk.read(buf)?;
            if n > 0 || buf.is_empty() {
                return Ok(n);
            }
            if self.cancel.load(Ordering::Relaxed) {
                let _ = block_on(self.download.cancel(DEFAULT_CANCEL_TIMEOUT));
                return Err(io::Error::other("lecture annulée"));
            }
            match block_on(self.download.next_chunk()) {
                Some(Ok(c)) => self.chunk = std::io::Cursor::new(c.to_vec()),
                Some(Err(e)) => return Err(io_error(e)),
                None if self.download.bytes_received() < self.download.size() => {
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "fichier reçu incomplet du téléphone"));
                }
                None => return Ok(0),
            }
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        // abandon en cours de route (disque plein…) : laisse le téléphone
        // terminer son envoi, sinon il ne répond plus au fichier suivant
        if self.download.holds_session() {
            let _ = block_on(self.download.cancel(DEFAULT_CANCEL_TIMEOUT));
        }
    }
}

/// Chemin lisible d'un dossier de téléphone : « Stockage interne › DCIM ».
pub fn pretty(loc: &Location) -> String {
    let folder = if loc.folder == LOOSE { "fichiers à la racine".into() } else { loc.folder.replace('/', " › ") };
    format!("{} › {folder}", loc.storage)
}

/// Adresse d'un fichier dans un dossier de téléphone (affichage, journal).
pub fn file_address(folder: &Path, rel: &Path) -> PathBuf {
    PathBuf::from(format!("{}/{}", folder.display(), rel.display()))
}

/// Partage du téléphone avec le bureau (Linux).
///
/// GNOME et ses cousins se connectent au téléphone dès qu'il est branché, et
/// lui seul peut alors le lire. On ferme cette connexion, comme « Éjecter »
/// dans Fichiers, le temps du travail, puis on la rétablit.
#[cfg(target_os = "linux")]
mod desktop {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    #[derive(Default)]
    pub struct Released(Vec<String>);

    /// Lance `gio` en français ou non, sans jamais attendre indéfiniment.
    fn gio(args: &[&str]) -> Option<String> {
        let mut child = Command::new("gio")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let t0 = Instant::now();
        loop {
            match child.try_wait().ok()? {
                Some(s) if s.success() => {
                    let out = child.wait_with_output().ok()?;
                    return Some(String::from_utf8_lossy(&out.stdout).into_owned());
                }
                Some(_) => return None,
                None if t0.elapsed() > Duration::from_secs(20) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                None => std::thread::sleep(Duration::from_millis(50)),
            }
        }
    }

    /// Adresse sous laquelle le bureau a connecté ce téléphone.
    pub fn mounted(list: &str, serial: &str) -> Option<String> {
        list.split_whitespace()
            .find(|w| w.strip_prefix("mtp://").is_some_and(|h| h.trim_end_matches('/').ends_with(serial)))
            .map(str::to_string)
    }

    impl Released {
        /// Ferme la connexion du bureau à ce téléphone ; `false` s'il n'y en
        /// a pas (un autre programme l'utilise) ou si elle résiste.
        pub fn release(&mut self, serial: &str) -> bool {
            let Some(uri) = gio(&["mount", "-l"]).and_then(|l| mounted(&l, serial)) else { return false };
            if gio(&["mount", "-u", &uri]).is_none() {
                return false;
            }
            if !self.0.contains(&uri) {
                self.0.push(uri);
            }
            true
        }
    }

    impl Drop for Released {
        fn drop(&mut self) {
            for uri in &self.0 {
                let _ = gio(&["mount", uri]);
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod desktop {
    #[derive(Default)]
    pub struct Released;

    impl Released {
        pub fn release(&mut self, _serial: &str) -> bool {
            false
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use mtp_rs::virtual_device::{VirtualDeviceConfig, VirtualStorageConfig, register_virtual_device, unregister_virtual_device};

    /// Téléphone simulé dont la mémoire est un dossier de cet ordinateur.
    /// Renvoie de quoi le « débrancher ».
    pub fn simulate(serial: &str, dir: &Path) -> impl FnOnce() + use<> {
        assert!(serial.starts_with("sim-"));
        let info = register_virtual_device(&VirtualDeviceConfig {
            manufacturer: "acme".into(),
            model: format!("Phone {serial}"),
            serial: serial.into(),
            storages: vec![VirtualStorageConfig {
                description: "Stockage interne".into(),
                capacity: 64 << 30,
                backing_dir: dir.to_path_buf(),
                read_only: true,
            }],
            ..Default::default()
        });
        move || unregister_virtual_device(info.location_id)
    }

    /// Téléphones dont le câble lâche après un certain nombre de fichiers lus.
    static CUT: Mutex<Vec<(String, usize)>> = Mutex::new(Vec::new());

    pub fn cut_after(serial: &str, files: usize) {
        CUT.lock().unwrap().push((format!("Acme Phone {serial}"), files));
    }

    pub fn cable(name: &str) -> io::Result<()> {
        match CUT.lock().unwrap().iter_mut().find(|(n, _)| n == name) {
            Some((_, 0)) => Err(io::Error::other(Trouble::Lost)),
            Some((_, left)) => {
                *left -= 1;
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// Seuls les téléphones simulés, sauf demande explicite (PHONE_SERIAL).
    pub fn allowed(serial: &str) -> bool {
        serial.starts_with("sim-") || std::env::var("PHONE_SERIAL").is_ok_and(|s| s == serial)
    }

    #[test]
    fn addresses_round_trip() {
        let l = Location { serial: "R5".into(), storage: "Carte SD".into(), folder: "Android/media".into() };
        assert_eq!(Location::parse(&l.to_path()), Some(l.clone()));
        assert_eq!(l.label(), "Android media");
        assert!(is_phone_path(&l.to_path()));
        for bad in ["/home/a", "mtp://", "mtp://R5", "mtp://R5/Carte SD", "mtp://R5//DCIM", "C:\\Users"] {
            assert_eq!(Location::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn names_are_readable() {
        assert_eq!(display_name("samsung", "SM-S908B"), "Samsung SM-S908B");
        assert_eq!(display_name("Google", "Google Pixel 9"), "Google Pixel 9");
        assert_eq!(display_name("", " "), "Téléphone");
    }

    #[test]
    fn dates_match_across_time_zones() {
        let t = 1_800_000_000.0;
        assert!(same_date(t, t + 2.0, 2.0), "arrondi exFAT");
        assert!(same_date(t, t + 3600.0, 2.0) && same_date(t + 3601.0, t, 2.0), "heure d'été");
        assert!(same_date(t, t - 12.75 * 3600.0, 2.0), "îles Chatham");
        assert!(!same_date(t, t + 60.0, 2.0) && !same_date(t, t + 3600.0 + 60.0, 2.0), "vraie modification");
        assert!(!same_date(t, t + 7.0 * 86400.0, 2.0), "une semaine plus tard");
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn finds_the_desktop_connection() {
        let list = "Drive(0): KINGSTON\nMount(0): SAMSUNG Android -> mtp://SAMSUNG_SAMSUNG_Android_R5CT/\n\
                    Mount(1): Pixel -> mtp://Google_Pixel_AB12/\n";
        assert_eq!(desktop::mounted(list, "AB12").as_deref(), Some("mtp://Google_Pixel_AB12/"));
        assert_eq!(desktop::mounted(list, "R5CT").as_deref(), Some("mtp://SAMSUNG_SAMSUNG_Android_R5CT/"));
        assert_eq!(desktop::mounted(list, "ZZ"), None);
    }

    #[test]
    fn lists_and_reads_a_phone() {
        let base = std::env::temp_dir().join(format!("sauvegarde-tel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        for d in ["DCIM/Camera", "DCIM/.thumbnails", "Ringtones", "Android/media/com.whatsapp", "Android/data"] {
            std::fs::create_dir_all(base.join(d)).unwrap();
        }
        let photo: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(base.join("DCIM/Camera/été.jpg"), &photo).unwrap();
        std::fs::write(base.join("DCIM/Camera/.trashed-17-x.jpg"), "x").unwrap();
        std::fs::write(base.join("DCIM/.thumbnails/1.jpg"), "x").unwrap();
        std::fs::write(base.join("billet.pdf"), "pdf").unwrap();
        let unplug = simulate("sim-liste", &base);

        let cancel = Arc::new(AtomicBool::new(false));
        let s = Session::start(&cancel).unwrap();
        assert_eq!(s.phone("sim-inconnu").err(), Some(Trouble::Absent));
        let found = s.discover().unwrap().into_iter().find(|f| f.serial == "sim-liste").unwrap();
        let labels: Vec<(&str, bool)> = found.choices.iter().map(|c| (c.label.as_str(), c.suggested)).collect();
        assert_eq!(
            labels,
            [("DCIM", true), ("Android media", true), ("Ringtones", false), ("Fichiers hors dossiers", true)]
        );

        let phone = s.phone("sim-liste").unwrap();
        let tree = |i: usize| phone.tree(&found.choices[i].location, &cancel, |_, _| {}).unwrap();
        let dcim = tree(0);
        assert_eq!(dcim.files.len(), 1, "vignettes et corbeille ignorées");
        assert_eq!((dcim.files[0].rel.as_path(), dcim.files[0].size), (Path::new("Camera/été.jpg"), 3_000_000));
        assert!(dcim.files[0].modified.is_some());
        assert_eq!(tree(3).files.iter().map(|f| f.rel.clone()).collect::<Vec<_>>(), [PathBuf::from("billet.pdf")]);

        let mut got = Vec::new();
        phone.open(dcim.files[0].handle, &cancel).unwrap().read_to_end(&mut got).unwrap();
        assert_eq!(got, photo);
        let gone = Location { folder: "Nexiste pas".into(), ..found.choices[0].location.clone() };
        assert_eq!(phone.tree(&gone, &cancel, |_, _| {}).err(), Some(Trouble::Gone));

        // l'annulation arrête une lecture en cours
        cancel.store(true, Ordering::Relaxed);
        assert!(phone.open(dcim.files[0].handle, &cancel).unwrap().read_to_end(&mut got).is_err());
        drop(phone);
        drop(s);
        unplug();
        std::fs::remove_dir_all(&base).unwrap();
    }
}
