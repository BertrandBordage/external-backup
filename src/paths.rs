//! Emplacements (racine du disque, destination, configuration), détection des
//! dossiers personnels et petites fonctions utilitaires.
//!
//! Port fidèle de `app/backup_tool.py` : mêmes noms de dossiers, même format
//! de `config.json`, mêmes catégories, pour réutiliser les sauvegardes
//! existantes sans tout recopier.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const APP_NAME: &str = "Sauvegarde externe";
pub const APP_VERSION: &str = "2.0";
pub const CONFIG_DIRNAME: &str = ".backup_tool";
/// Journaux, dans le dossier caché des réglages.
pub const LOGS_DIRNAME: &str = "journaux";
/// Ancienne organisation : Sauvegardes/<ordinateur>/<utilisateur>/…,
/// journaux dans Sauvegardes/_journaux/.
const OLD_BACKUP_DIRNAME: &str = "Sauvegardes";
const OLD_LOGS_DIRNAME: &str = "_journaux";

/// Dossier contenant l'exécutable : c'est la racine du disque externe, où
/// vivent la configuration et les sauvegardes.
pub fn app_dir() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("."));
        // Sous Unix on résout les liens symboliques (comme Path.resolve()).
        // Sous Windows on s'en abstient : canonicalize() ajouterait un
        // préfixe \\?\ disgracieux dans les chemins affichés.
        #[cfg(unix)]
        let exe = exe.canonicalize().unwrap_or(exe);
        let dir = exe.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));

        // macOS : l'exécutable est dans « X.app/Contents/MacOS/ ». La racine du
        // disque est le dossier qui contient le paquet .app, pas l'intérieur.
        #[cfg(target_os = "macos")]
        if dir.ends_with("Contents/MacOS")
            && let Some(bundle) = dir.parent().and_then(Path::parent)
            && bundle.extension().is_some_and(|e| e.eq_ignore_ascii_case("app"))
            && let Some(root) = bundle.parent()
        {
            return root.to_path_buf();
        }
        dir
    })
}

/// Rend un nom de fichier/dossier compatible exFAT & Windows.
pub fn sanitize(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if (c as u32) < 32 || "<>:\"/\\|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim_end_matches([' ', '.']);
    if trimmed.is_empty() {
        "_".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Taille lisible, à la française : « 1,2 Go ».
pub fn human_bytes(mut n: f64) -> String {
    for unit in ["o", "Ko", "Mo", "Go", "To"] {
        if n.abs() < 1024.0 {
            return format!("{n:.1} {unit}").replace('.', ",");
        }
        n /= 1024.0;
    }
    format!("{n:.1} Po").replace('.', ",")
}

/// Entier avec séparateur de milliers (espace fine insécable) : « 12 345 ».
pub fn fmt_int(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push('\u{202F}');
        }
        out.push(c);
    }
    out
}

/// Accord simple : « 1 fichier », « 3 fichiers ».
pub fn plural(n: u64, one: &str, many: &str) -> String {
    format!("{} {}", fmt_int(n), if n <= 1 { one } else { many })
}

/// Nom affiché d'une catégorie (la catégorie elle-même, stable et en anglais,
/// reste le nom du dossier dans la sauvegarde).
pub fn display_name(category: &str) -> &str {
    match category {
        "Desktop" => "Bureau",
        "Pictures" => "Images",
        "Downloads" => "Téléchargements",
        "Music" => "Musique",
        "Videos" => "Vidéos",
        other => other,
    }
}

/// Nom d'un dossier tel que l'utilisateur le voit dans son gestionnaire de
/// fichiers, dans la langue du système. Sous Linux, c'est le nom réel
/// (« Téléchargements ») ; sous Windows et macOS, les dossiers personnels
/// gardent un nom anglais sur le disque (Downloads) mais sont affichés
/// traduits : on reprend la traduction. `None` si le dossier n'existe pas.
pub fn localized_name(path: &Path) -> Option<String> {
    if !path.is_dir() {
        return None;
    }
    #[cfg(windows)]
    if let Some(n) = shell_display_name(path) {
        return Some(n);
    }
    #[cfg(target_os = "macos")]
    if let Some(n) = finder_display_name(path) {
        return Some(n);
    }
    path.file_name().map(|n| n.to_string_lossy().into_owned())
}

/// Nom du dossier de sauvegarde d'une source : son nom localisé, rendu
/// compatible exFAT.
pub fn folder_category(path: &Path) -> Option<String> {
    let name = sanitize(&localized_name(path)?);
    Some(if name == "_" { "Dossier".into() } else { name })
}

#[cfg(windows)]
fn shell_display_name(path: &Path) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
    use windows_sys::Win32::UI::Shell::{SHFILEINFOW, SHGFI_DISPLAYNAME, SHGetFileInfoW};
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: chaîne terminée par un zéro, structure de sortie de la bonne taille.
    unsafe {
        // déjà initialisé par la fenêtre en général : sans effet dans ce cas
        CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        let mut info: SHFILEINFOW = std::mem::zeroed();
        let ok = SHGetFileInfoW(
            wide.as_ptr(),
            0,
            &mut info,
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_DISPLAYNAME,
        );
        if ok == 0 {
            return None;
        }
        let len = info.szDisplayName.iter().position(|&c| c == 0).unwrap_or(info.szDisplayName.len());
        let name = String::from_utf16_lossy(&info.szDisplayName[..len]);
        (!name.trim().is_empty()).then_some(name)
    }
}

#[cfg(target_os = "macos")]
fn finder_display_name(path: &Path) -> Option<String> {
    use objc2_foundation::{NSFileManager, NSString};
    let p = NSString::from_str(&path.to_string_lossy());
    let name = NSFileManager::defaultManager().displayNameAtPath(&p).to_string();
    (!name.trim().is_empty()).then_some(name)
}

/// Espace disque du volume qui contient `path`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Space {
    /// octets disponibles pour l'utilisateur
    pub free: u64,
    /// taille totale du volume
    pub total: u64,
    /// taille d'un bloc (cluster) : chaque fichier occupe un nombre entier
    /// de blocs, ce qui compte avec beaucoup de petits fichiers
    pub block: u64,
}

impl Space {
    /// part libre, de 0 à 1
    pub fn free_frac(&self) -> f32 {
        if self.total == 0 { 0.0 } else { (self.free as f64 / self.total as f64).clamp(0.0, 1.0) as f32 }
    }
}

pub fn disk_space(path: &Path) -> Option<Space> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
            return None;
        }
        #[allow(clippy::unnecessary_cast)]
        Some(Space {
            free: st.f_bavail as u64 * st.f_frsize as u64,
            total: st.f_blocks as u64 * st.f_frsize as u64,
            block: (st.f_frsize as u64).max(512),
        })
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDiskFreeSpaceW, GetVolumePathNameW};
        let (mut avail, mut total) = (0u64, 0u64);
        if unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, std::ptr::null_mut()) } == 0 {
            return None;
        }
        // taille de cluster : demande la racine du volume
        let mut root = [0u16; 512];
        let mut block = 4096u64;
        if unsafe { GetVolumePathNameW(wide.as_ptr(), root.as_mut_ptr(), root.len() as u32) } != 0 {
            let (mut spc, mut bps, mut nf, mut nt) = (0u32, 0u32, 0u32, 0u32);
            if unsafe { GetDiskFreeSpaceW(root.as_ptr(), &mut spc, &mut bps, &mut nf, &mut nt) } != 0 && spc * bps > 0 {
                block = spc as u64 * bps as u64;
            }
        }
        Some(Space { free: avail, total, block })
    }
}

/// « aujourd'hui à 14:20 », « hier à 09:05 », « le 3 déc. 2026 à 18:42 ».
pub fn french_when(iso: &str) -> Option<String> {
    use chrono::{Datelike, NaiveDateTime};
    let t = NaiveDateTime::parse_from_str(iso, "%Y-%m-%dT%H:%M:%S").ok()?;
    let today = chrono::Local::now().date_naive();
    let hm = t.format("%H:%M");
    let d = t.date();
    if d == today {
        return Some(format!("aujourd'hui à {hm}"));
    }
    if Some(d) == today.pred_opt() {
        return Some(format!("hier à {hm}"));
    }
    const MOIS: [&str; 12] = [
        "janv.", "févr.", "mars", "avr.", "mai", "juin", "juil.", "août", "sept.", "oct.", "nov.", "déc.",
    ];
    Some(format!("le {} {} {} à {hm}", d.day(), MOIS[d.month0() as usize], d.year()))
}

pub fn open_in_file_manager(path: &Path) {
    #[cfg(windows)]
    let cmd = "explorer";
    #[cfg(target_os = "macos")]
    let cmd = "open";
    #[cfg(all(unix, not(target_os = "macos")))]
    let cmd = "xdg-open";
    let _ = std::process::Command::new(cmd).arg(path).spawn();
}

/// Fichier qu'ouvrir avec l'application par défaut reviendrait à exécuter
/// (programme, script, raccourci) : on le montre dans son dossier à la place.
pub fn runs_when_opened(path: &Path) -> bool {
    const RISKY: &[&str] = &[
        "exe", "com", "bat", "cmd", "msi", "msc", "scr", "pif", "cpl", "ps1", "psm1", "vbs", "vbe", "js", "jse",
        "wsf", "wsh", "hta", "lnk", "url", "reg", "jar", "sh", "bash", "zsh", "csh", "command", "tool", "app",
        "desktop", "appimage", "run", "bin", "py", "pyw", "pl", "rb", "deb", "rpm", "pkg", "dmg", "scpt", "workflow",
    ];
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if RISKY.contains(&ext.as_str()) {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0) {
            return true;
        }
    }
    false
}

/// Ouvre un fichier avec l'application habituelle (image, texte, document…),
/// ou le montre dans son dossier s'il s'agit d'un programme.
pub fn open_file(path: &Path) {
    if runs_when_opened(path) {
        reveal_in_file_manager(path);
    } else {
        open_in_file_manager(path);
    }
}

/// Ouvre le dossier d'un fichier en le sélectionnant.
pub fn reveal_in_file_manager(path: &Path) {
    use std::process::Command;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut arg = std::ffi::OsString::from("/select,\"");
        arg.push(path.as_os_str());
        arg.push("\"");
        let _ = Command::new("explorer").raw_arg(arg).spawn();
    }
    #[cfg(target_os = "macos")]
    let _ = Command::new("open").arg("-R").arg(path).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        // interface commune des gestionnaires de fichiers (Nautilus, Dolphin,
        // Nemo, Caja…) ; à défaut, le dossier sans sélection
        let uri = file_uri(path);
        let shown = Command::new("gdbus")
            .args([
                "call",
                "--session",
                "--dest",
                "org.freedesktop.FileManager1",
                "--object-path",
                "/org/freedesktop/FileManager1",
                "--method",
                "org.freedesktop.FileManager1.ShowItems",
                &format!("['{}']", uri.replace('\'', "%27")),
                "",
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !shown && let Some(dir) = path.parent() {
            open_in_file_manager(dir);
        }
    }
}

/// « file:///chemin%20encodé » (RFC 8089).
#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
pub fn file_uri(path: &Path) -> String {
    let mut out = String::from("file://");
    #[cfg(unix)]
    let bytes = std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()).to_vec();
    #[cfg(not(unix))]
    let bytes = path.to_string_lossy().into_owned().into_bytes();
    for b in bytes {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn home_dir() -> PathBuf {
    std::env::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

// --------------------------------------------------------------------------
// Détection des dossiers personnels
// --------------------------------------------------------------------------

/// Lit ~/.config/user-dirs.dirs (Linux) pour obtenir les vrais chemins
/// localisés (Bureau, Images, Téléchargements, ...).
fn read_xdg_dirs(home: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let Ok(text) = std::fs::read(home.join(".config").join("user-dirs.dirs")) else {
        return out;
    };
    let text = String::from_utf8_lossy(&text);
    let home_s = home.to_string_lossy();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let val = val.trim().trim_matches('"').replace("$HOME", &home_s);
        out.push((key.trim().to_string(), val));
    }
    out
}

/// Sous Windows, demande au système l'emplacement réel du dossier (gère la
/// redirection OneDrive, activée par défaut sur Windows 11).
#[cfg(windows)]
fn known_folder(category: &str) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::*;

    let id = match category {
        "Documents" => FOLDERID_Documents,
        "Desktop" => FOLDERID_Desktop,
        "Pictures" => FOLDERID_Pictures,
        "Downloads" => FOLDERID_Downloads,
        "Music" => FOLDERID_Music,
        "Videos" => FOLDERID_Videos,
        _ => return None,
    };
    unsafe {
        let mut p: windows_sys::core::PWSTR = std::ptr::null_mut();
        let hr = SHGetKnownFolderPath(&id, 0, std::ptr::null_mut(), &mut p);
        let result = if hr >= 0 && !p.is_null() {
            let mut len = 0usize;
            while *p.add(len) != 0 {
                len += 1;
            }
            let wide = std::slice::from_raw_parts(p, len);
            Some(PathBuf::from(std::ffi::OsString::from_wide(wide)))
        } else {
            None
        };
        if !p.is_null() {
            CoTaskMemFree(p as *const _);
        }
        result
    }
}

/// Retourne la liste (catégorie, chemin source) des dossiers perso trouvés.
/// La catégorie (ASCII, stable) sert de nom de dossier côté sauvegarde, pour
/// rester cohérent d'une machine à l'autre même si le dossier source est
/// localisé (ex. « Bureau » -> catégorie « Desktop »).
pub fn detect_personal_folders() -> Vec<(String, String)> {
    let home = home_dir();
    let xdg = read_xdg_dirs(&home);
    let spec: [(&str, &str, &[&str]); 6] = [
        ("Documents", "XDG_DOCUMENTS_DIR", &["Documents"]),
        ("Desktop", "XDG_DESKTOP_DIR", &["Desktop", "Bureau"]),
        ("Pictures", "XDG_PICTURES_DIR", &["Pictures", "Images"]),
        (
            "Downloads",
            "XDG_DOWNLOAD_DIR",
            &["Downloads", "Téléchargements", "Telechargements"],
        ),
        ("Music", "XDG_MUSIC_DIR", &["Music", "Musique"]),
        ("Videos", "XDG_VIDEOS_DIR", &["Videos", "Vidéos", "Vide\u{301}os"]),
    ];

    let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let real_home = real(&home);
    let mut found = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();

    for (category, xdg_key, names) in spec {
        let mut candidate: Option<PathBuf> = None;

        #[cfg(windows)]
        if let Some(p) = known_folder(category).filter(|p| p.is_dir()) {
            candidate = Some(p);
        }

        if candidate.is_none() {
            // Comme le script Python : la dernière définition de la clé gagne.
            if let Some((_, v)) = xdg.iter().rev().find(|(k, _)| k == xdg_key)
                && Path::new(v).is_dir() {
                    candidate = Some(PathBuf::from(v));
                }
        }
        if candidate.is_none() {
            candidate = names.iter().map(|n| home.join(n)).find(|p| p.is_dir());
        }

        if let Some(c) = candidate {
            let rp = real(&c);
            if rp == real_home {
                continue; // on évite de prendre le dossier personnel entier par erreur
            }
            if seen.insert(rp) {
                found.push((category.to_string(), c.to_string_lossy().into_owned()));
            }
        }
    }
    found
}

fn user_name() -> String {
    // Même ordre que getpass.getuser() en Python.
    ["LOGNAME", "USER", "LNAME", "USERNAME"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .find(|v| !v.is_empty())
        .unwrap_or_else(|| "utilisateur".to_string())
}

fn host_name() -> String {
    let host = gethostname::gethostname().to_string_lossy().into_owned();
    if host.is_empty() { "ordinateur".to_string() } else { host }
}

/// Nom du dossier de sauvegarde de cet ordinateur : « utilisateur machine ».
fn backup_folder_name(user: &str, host: &str) -> String {
    sanitize(&format!("{user} {host}"))
}

/// Dossier de sauvegarde de ce compte sur cet ordinateur, à côté de
/// l'exécutable : « <utilisateur> <ordinateur>/ ».
pub fn dest_base() -> PathBuf {
    app_dir().join(backup_folder_name(&user_name(), &host_name()))
}

/// Dossier caché des réglages et des journaux (caché aussi sous Windows).
pub fn config_dir() -> PathBuf {
    app_dir().join(CONFIG_DIRNAME)
}

pub fn logs_dir() -> PathBuf {
    config_dir().join(LOGS_DIRNAME)
}

/// Crée le dossier des réglages s'il manque, et le cache. Le point en tête
/// du nom le cache déjà sous Linux et macOS ; Windows demande un attribut.
pub fn ensure_config_dir() {
    let dir = config_dir();
    let _ = std::fs::create_dir_all(&dir);
    hide(&dir);
}

/// Cache un fichier ou un dossier sous Windows (sans effet ailleurs, où le
/// point en tête du nom suffit).
pub fn hide(#[allow(unused)] dir: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_HIDDEN, GetFileAttributesW, INVALID_FILE_ATTRIBUTES, SetFileAttributesW,
        };
        let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        // SAFETY: chaîne terminée par un zéro, valide pendant l'appel.
        unsafe {
            let attrs = GetFileAttributesW(wide.as_ptr());
            if attrs != INVALID_FILE_ATTRIBUTES && attrs & FILE_ATTRIBUTE_HIDDEN == 0 {
                SetFileAttributesW(wide.as_ptr(), attrs | FILE_ATTRIBUTE_HIDDEN);
            }
        }
    }
}

/// Passe de l'ancienne organisation à la nouvelle, pour tous les
/// ordinateurs présents sur le disque : Sauvegardes/<machine>/<utilisateur>/
/// devient « <utilisateur> <machine>/ » à côté de l'exécutable, et les
/// journaux vont dans le dossier caché. Simples renommages : rien n'est
/// recopié. Un dossier dont le nouveau nom est déjà pris reste en place.
/// Renvoie les noms des dossiers de sauvegarde créés.
pub fn migrate_layout(app: &Path) -> Vec<String> {
    let old = app.join(OLD_BACKUP_DIRNAME);
    let mut moved = Vec::new();
    let Ok(hosts) = std::fs::read_dir(&old) else { return moved };
    for h in hosts.flatten() {
        if !h.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let host = h.file_name().to_string_lossy().into_owned();
        if host == OLD_LOGS_DIRNAME {
            let logs = app.join(CONFIG_DIRNAME).join(LOGS_DIRNAME);
            let _ = std::fs::create_dir_all(&logs);
            for f in std::fs::read_dir(h.path()).into_iter().flatten().flatten() {
                let target = logs.join(f.file_name());
                if !target.exists() {
                    let _ = std::fs::rename(f.path(), target);
                }
            }
            let _ = std::fs::remove_dir(h.path());
            continue;
        }
        for u in std::fs::read_dir(h.path()).into_iter().flatten().flatten() {
            if !u.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let name = backup_folder_name(&u.file_name().to_string_lossy(), &host);
            let target = app.join(&name);
            if !target.exists() && std::fs::rename(u.path(), &target).is_ok() {
                moved.push(name);
            }
        }
        let _ = std::fs::remove_dir(h.path()); // seulement s'il est vide
    }
    let _ = std::fs::remove_dir(&old);
    moved
}

// --------------------------------------------------------------------------
// Configuration (.backup_tool/config.json), même format que la version Python
// --------------------------------------------------------------------------

pub fn config_path() -> PathBuf {
    app_dir().join(CONFIG_DIRNAME).join("config.json")
}

pub fn load_config() -> serde_json::Map<String, serde_json::Value> {
    std::fs::read(config_path())
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| match v {
            serde_json::Value::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default()
}

pub fn save_config(cfg: &serde_json::Map<String, serde_json::Value>) {
    let p = config_path();
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string_pretty(cfg) {
        let _ = std::fs::write(p, text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_dir_is_hidden_everywhere() {
        let dir = std::env::temp_dir().join(format!("sauvegarde-cache-{}/.backup_tool", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        hide(&dir);
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            assert_ne!(std::fs::metadata(&dir).unwrap().file_attributes() & 0x2, 0, "attribut « caché »");
        }
        assert!(dir.file_name().unwrap().to_string_lossy().starts_with('.'));
        std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }

    #[test]
    fn old_layout_is_moved_not_copied() {
        let app = std::env::temp_dir().join(format!("sauvegarde-migration-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&app);
        let old = app.join("Sauvegardes");
        std::fs::create_dir_all(old.join("portable/alice/Documents")).unwrap();
        std::fs::write(old.join("portable/alice/Documents/a.txt"), "a").unwrap();
        std::fs::create_dir_all(old.join("fixe/bob/Images")).unwrap();
        std::fs::create_dir_all(old.join("_journaux")).unwrap();
        std::fs::write(old.join("_journaux/sauvegarde-1.log"), "journal").unwrap();
        // nouveau nom déjà pris : on ne mélange rien
        std::fs::create_dir_all(old.join("fixe/carol")).unwrap();
        std::fs::create_dir_all(app.join("carol fixe")).unwrap();

        let mut moved = migrate_layout(&app);
        moved.sort();
        assert_eq!(moved, ["alice portable", "bob fixe"]);
        assert_eq!(std::fs::read_to_string(app.join("alice portable/Documents/a.txt")).unwrap(), "a");
        assert!(app.join("bob fixe/Images").is_dir());
        assert_eq!(std::fs::read_to_string(app.join(".backup_tool/journaux/sauvegarde-1.log")).unwrap(), "journal");
        assert!(old.join("fixe/carol").is_dir(), "laissé en place");
        assert!(!old.join("portable").exists() && !old.join("_journaux").exists());
        // une seconde fois : rien à faire
        assert!(migrate_layout(&app).is_empty());
        std::fs::remove_dir_all(old.join("fixe/carol")).unwrap();
        migrate_layout(&app);
        assert!(!old.exists(), "ancien dossier vide retiré");
        std::fs::remove_dir_all(&app).unwrap();
    }

    #[test]
    fn programs_are_never_opened_and_uris_are_encoded() {
        assert!(runs_when_opened(Path::new("/x/Setup.EXE")));
        assert!(runs_when_opened(Path::new("/x/lancer.sh")));
        assert!(!runs_when_opened(Path::new("/nexiste/pas/photo.jpg")));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let f = std::env::temp_dir().join(format!("sauvegarde-exec-{}", std::process::id()));
            std::fs::write(&f, "#!/bin/sh").unwrap();
            std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert!(runs_when_opened(&f), "fichier exécutable sans extension");
            std::fs::remove_file(&f).unwrap();
        }
        assert_eq!(file_uri(Path::new("/home/a/Vidéo l'été.mp4")), "file:///home/a/Vid%C3%A9o%20l%27%C3%A9t%C3%A9.mp4");
    }
}
