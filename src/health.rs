//! État de santé du disque de sauvegarde.
//!
//! Les disques tiennent eux-mêmes des compteurs (SMART) : secteurs
//! défectueux, usure, erreurs, température… On les lit par les services du
//! système, sans droits d'administrateur :
//! - Linux   : udisks (`udisksctl`, `gdbus`), qui les relève régulièrement ;
//! - Windows : module Storage de PowerShell (`Get-Disk`, compteurs de
//!   fiabilité quand ils sont accessibles) ;
//! - macOS   : `diskutil info`.
//!
//! Beaucoup de clés USB et de boîtiers USB ne transmettent pas ces données :
//! l'état est alors « inconnu », et seules les vérifications de contenu
//! (relecture des copies) renseignent sur le disque.

use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Good,
    Unknown,
    Warning,
    Failing,
}

#[derive(Clone, Debug)]
pub struct Report {
    pub level: Level,
    /// nom du disque (modèle), si connu
    pub model: Option<String>,
    /// mesures : « 35 °C », « 1 147 h d'utilisation », « usure 1 % »…
    pub details: Vec<String>,
    /// explications des avertissements, en clair
    pub problems: Vec<String>,
    /// pourquoi l'état est inconnu
    pub note: Option<String>,
    /// identifiant du disque physique (pour regrouper les dossiers d'un même
    /// disque et repérer une sauvegarde faite sur le disque de l'ordinateur)
    pub disk: Option<String>,
}

impl Report {
    fn unknown(note: &str) -> Self {
        Report {
            level: Level::Unknown,
            model: None,
            details: Vec::new(),
            problems: Vec::new(),
            note: Some(note.into()),
            disk: None,
        }
    }
    fn raise(&mut self, level: Level, problem: String) {
        self.level = self.level.max(level);
        self.problems.push(problem);
    }
}

const NO_SMART: &str = "Ce disque ne transmet pas ses données de santé (fréquent pour les clés USB et les \
                        boîtiers USB). « Vérifier les copies » reste le meilleur moyen de s'assurer qu'elles sont intactes.";

/// Bilan du disque qui contient `dir` (peut prendre une à deux secondes).
/// `probe_write` : vérifier aussi qu'on peut y écrire (disque de sauvegarde
/// seulement : on n'écrit jamais dans les dossiers de l'utilisateur).
pub fn check(dir: &Path, probe_write: bool) -> Report {
    let mut r = platform_check(dir);
    // un disque passé en lecture seule a souvent rencontré des erreurs
    if probe_write
        && let Err(e) = write_probe(dir)
        && e.kind() == std::io::ErrorKind::ReadOnlyFilesystem
    {
        r.raise(Level::Failing, "Le disque est en lecture seule : le système l'a peut-être protégé après des erreurs.".into());
    }
    r
}

/// Identifiant du volume qui contient `dir` : évite d'interroger plusieurs
/// fois le même disque pour des dossiers voisins.
pub fn volume_key(dir: &Path) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Ok(m) = std::fs::metadata(dir) {
            return format!("dev{}", m.dev());
        }
    }
    let s = dir.to_string_lossy();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    s.chars().take(2).collect::<String>().to_uppercase()
}

fn write_probe(dir: &Path) -> std::io::Result<()> {
    let p = dir.join(format!(".essai-ecriture-{}", std::process::id()));
    std::fs::write(&p, b"ok")?;
    std::fs::remove_file(&p)
}

#[allow(dead_code)]
fn fmt_hours(h: u64) -> String {
    if h >= 24 * 365 {
        format!("{} h d'utilisation (environ {} ans)", crate::paths::fmt_int(h), h / (24 * 365))
    } else {
        format!("{} h d'utilisation", crate::paths::fmt_int(h))
    }
}

// ==========================================================================
// Linux : udisks
// ==========================================================================

/// Propriétés « Clé: valeur » de `udisksctl info`, par interface.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_udisks(text: &str) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    let mut iface = String::new();
    for line in text.lines() {
        let t = line.trim();
        if let Some(name) = t.strip_suffix(':')
            && name.starts_with("org.freedesktop.UDisks2.")
        {
            iface = name.trim_start_matches("org.freedesktop.UDisks2.").to_string();
            continue;
        }
        if let Some((k, v)) = t.split_once(':') {
            out.push((iface.clone(), k.trim().to_string(), v.trim().trim_matches('\'').to_string()));
        }
    }
    out
}

/// Valeurs numériques de la réponse GVariant de SmartGetAttributes.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn gvariant_number(text: &str, key: &str) -> Option<u64> {
    let start = text.find(&format!("'{key}': <"))? + key.len() + 5;
    let rest = &text[start..];
    let end = rest.find('>')?;
    let v = rest[..end].split_whitespace().last()?;
    if let Some(hex) = v.strip_prefix("0x") { u64::from_str_radix(hex, 16).ok() } else { v.parse().ok() }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn linux_report(drive: &str, nvme_attrs: Option<&str>) -> Report {
    let props = parse_udisks(drive);
    let get = |iface: &str, k: &str| {
        props.iter().find(|(i, kk, _)| i == iface && kk == k).map(|(_, _, v)| v.as_str()).filter(|v| !v.is_empty())
    };
    let num = |iface: &str, k: &str| get(iface, k).and_then(|v| v.split_whitespace().next()?.parse::<f64>().ok());
    let model = [get("Drive", "Vendor"), get("Drive", "Model")].into_iter().flatten().collect::<Vec<_>>().join(" ");
    let model = (!model.trim().is_empty()).then(|| model.trim().to_string());
    let mut r = Report { level: Level::Good, model, details: Vec::new(), problems: Vec::new(), note: None, disk: None };
    let celsius = |k: f64| k - 273.15;

    if get("Drive.Ata", "SmartSupported") == Some("true") && num("Drive.Ata", "SmartUpdated").unwrap_or(0.0) > 0.0 {
        if let Some(t) = num("Drive.Ata", "SmartTemperature").filter(|t| *t > 0.0) {
            let c = celsius(t);
            r.details.push(format!("{c:.0} °C"));
            if c >= 60.0 {
                r.raise(Level::Warning, format!("Température élevée : {c:.0} °C."));
            }
        }
        if let Some(s) = num("Drive.Ata", "SmartPowerOnSeconds").filter(|s| *s > 0.0) {
            r.details.push(fmt_hours((s / 3600.0) as u64));
        }
        if let Some(b) = num("Drive.Ata", "SmartNumBadSectors").filter(|b| *b >= 0.0) {
            r.details.push(format!("{} secteur{} défectueux", b as u64, if b >= 2.0 { "s" } else { "" }));
            if b > 0.0 {
                r.raise(Level::Warning, format!("{b:.0} secteur(s) défectueux : surveillez ce disque, il peut se dégrader."));
            }
        }
        if num("Drive.Ata", "SmartNumAttributesFailing").unwrap_or(0.0) > 0.0 {
            r.raise(Level::Warning, "Certains indicateurs SMART dépassent leur seuil.".into());
        }
        if get("Drive.Ata", "SmartFailing") == Some("true") {
            r.raise(Level::Failing, "Le disque annonce lui-même une panne prochaine : remplacez-le.".into());
        }
        if let Some(st) = get("Drive.Ata", "SmartSelftestStatus")
            && (st == "fatal" || st.starts_with("error"))
        {
            r.raise(Level::Failing, "Le dernier auto-test du disque a échoué.".into());
        }
        return r;
    }

    if get("NVMe.Controller", "SmartUpdated").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) > 0 {
        if let Some(t) = num("NVMe.Controller", "SmartTemperature").filter(|t| *t > 0.0) {
            let c = celsius(t);
            r.details.push(format!("{c:.0} °C"));
            if c >= 70.0 {
                r.raise(Level::Warning, format!("Température élevée : {c:.0} °C."));
            }
        }
        if let Some(h) = num("NVMe.Controller", "SmartPowerOnHours") {
            r.details.push(fmt_hours(h as u64));
        }
        if let Some(w) = get("NVMe.Controller", "SmartCriticalWarning") {
            r.raise(Level::Failing, format!("Le disque signale un avertissement critique ({w})."));
        }
        if let Some(st) = get("NVMe.Controller", "SmartSelftestStatus")
            && (st.contains("fail") || st.contains("error") || st == "fatal")
        {
            r.raise(Level::Failing, "Le dernier auto-test du disque a échoué.".into());
        }
        if let Some(a) = nvme_attrs {
            if let Some(u) = gvariant_number(a, "percent_used") {
                r.details.push(format!("usure {u} %"));
                if u >= 90 {
                    r.raise(Level::Warning, format!("Usure avancée ({u} % de la durée de vie prévue)."));
                }
            }
            if let (Some(sp), Some(th)) = (gvariant_number(a, "avail_spare"), gvariant_number(a, "spare_thresh"))
                && sp <= th
            {
                r.raise(Level::Failing, "Réserve de cellules de remplacement épuisée.".into());
            }
            if let Some(m) = gvariant_number(a, "media_errors") {
                if m > 0 {
                    r.raise(Level::Warning, format!("{m} erreur(s) de lecture du support enregistrée(s)."));
                } else {
                    r.details.push("aucune erreur du support".into());
                }
            }
        }
        return r;
    }

    let mut u = Report::unknown(NO_SMART);
    u.model = r.model;
    u
}

/// Disque réel sous un volume chiffré (LUKS) ou logique (LVM) :
/// /dev/mapper/x -> /dev/dm-0 -> /sys/class/block/dm-0/slaves/nvme0n1p3.
#[cfg(target_os = "linux")]
fn underlying_device(dev: &str) -> String {
    let mut cur = std::fs::canonicalize(dev).map_or(dev.to_string(), |p| p.display().to_string());
    for _ in 0..4 {
        let Some(name) = cur.rsplit('/').next() else { break };
        let slaves = std::fs::read_dir(format!("/sys/class/block/{name}/slaves"));
        let Some(first) = slaves.ok().and_then(|mut d| d.next()).and_then(Result::ok) else { break };
        cur = format!("/dev/{}", first.file_name().to_string_lossy());
    }
    cur
}

#[cfg(target_os = "linux")]
fn platform_check(dir: &Path) -> Report {
    use std::process::Command;
    let Ok(mi) = std::fs::read_to_string("/proc/self/mountinfo") else {
        return Report::unknown(NO_SMART);
    };
    // point de montage le plus profond contenant `dir`, et son périphérique
    let dir = crate::engine::canon(dir);
    let src = mi
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split(' ').collect();
            let mp = f.get(4)?.replace("\\040", " ");
            let dash = f.iter().position(|x| *x == "-")?;
            Some((std::path::PathBuf::from(mp), f.get(dash + 2)?.to_string()))
        })
        .filter(|(mp, _)| dir.starts_with(mp))
        .max_by_key(|(mp, _)| mp.components().count())
        .map(|(_, src)| src);
    let Some(dev) = src.filter(|s| s.starts_with("/dev/")) else {
        return Report::unknown("Ce dossier n'est pas sur un disque local : état de santé indisponible.");
    };
    let dev = underlying_device(&dev);
    let out = |c: &mut Command| c.output().ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
    let Some(block) = out(Command::new("udisksctl").args(["info", "-b", &dev])) else {
        return Report::unknown("Le service udisks est indisponible : état de santé inconnu.");
    };
    let Some(drive_path) = parse_udisks(&block).into_iter().find(|(_, k, _)| k == "Drive").map(|(_, _, v)| v) else {
        return Report { disk: Some(dev), ..Report::unknown(NO_SMART) };
    };
    let unknown = |dev: &str| Report { disk: Some(dev.to_string()), ..Report::unknown(NO_SMART) };
    let Some(name) = drive_path.rsplit('/').next().filter(|n| !n.is_empty()) else {
        return unknown(&dev);
    };
    let Some(drive) = out(Command::new("udisksctl").args(["info", "-d", name])) else {
        return unknown(&dev);
    };
    let attrs = drive.contains("NVMe.Controller:").then(|| {
        out(Command::new("gdbus").args([
            "call",
            "--system",
            "--dest",
            "org.freedesktop.UDisks2",
            "--object-path",
            &drive_path,
            "--method",
            "org.freedesktop.UDisks2.NVMe.Controller.SmartGetAttributes",
            "{}",
        ]))
    });
    let mut r = linux_report(&drive, attrs.flatten().as_deref());
    r.disk = Some(drive_path);
    r
}

// ==========================================================================
// Windows : PowerShell (module Storage)
// ==========================================================================

#[cfg_attr(not(windows), allow(dead_code))]
fn windows_report(json: &str) -> Report {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else {
        return Report::unknown(NO_SMART);
    };
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::trim).filter(|x| !x.is_empty());
    let n = |k: &str| v.get(k).and_then(|x| x.as_f64());
    let disk = v.get("Number").and_then(|x| x.as_u64()).map(|n| format!("disque {n}"));
    let mut r = Report { level: Level::Good, model: s("Model").map(String::from), details: Vec::new(), problems: Vec::new(), note: None, disk };
    match s("Health") {
        Some("Healthy") => {}
        Some("Warning") => r.raise(Level::Warning, "Windows signale un avertissement sur ce disque.".into()),
        Some("Unhealthy") => r.raise(Level::Failing, "Windows signale ce disque comme défaillant : remplacez-le.".into()),
        _ => return Report { model: r.model, disk: r.disk, ..Report::unknown(NO_SMART) },
    }
    if let Some(t) = n("Temp").filter(|t| *t > 0.0) {
        r.details.push(format!("{t:.0} °C"));
        if t >= 60.0 {
            r.raise(Level::Warning, format!("Température élevée : {t:.0} °C."));
        }
    }
    if let Some(h) = n("Hours").filter(|h| *h > 0.0) {
        r.details.push(fmt_hours(h as u64));
    }
    if let Some(w) = n("Wear") {
        r.details.push(format!("usure {w:.0} %"));
        if w >= 90.0 {
            r.raise(Level::Warning, format!("Usure avancée ({w:.0} % de la durée de vie prévue)."));
        }
    }
    if let Some(e) = n("ReadErr").filter(|e| *e > 0.0) {
        r.raise(Level::Warning, format!("{e:.0} erreur(s) de lecture non corrigée(s) enregistrée(s)."));
    }
    r
}

#[cfg(windows)]
fn platform_check(dir: &Path) -> Report {
    use std::os::windows::process::CommandExt;
    let path = dir.to_string_lossy();
    let path = path.strip_prefix(r"\\?\").unwrap_or(&path);
    let Some(letter) = path.chars().next().filter(|c| c.is_ascii_alphabetic() && path[1..].starts_with(':')) else {
        return Report::unknown("Ce dossier n'est pas sur un disque local : état de santé indisponible.");
    };
    let script = format!(
        "$ErrorActionPreference='SilentlyContinue'; \
         $d = Get-Partition -DriveLetter {letter} | Get-Disk; \
         $p = Get-PhysicalDisk | Where-Object {{ $_.DeviceId -eq [string]$d.Number }}; \
         $r = $p | Get-StorageReliabilityCounter; \
         [pscustomobject]@{{ Number=$d.Number; Model=[string]$d.FriendlyName; Health=[string]$d.HealthStatus; \
           Temp=$r.Temperature; Hours=$r.PowerOnHours; Wear=$r.Wear; ReadErr=$r.ReadErrorsUncorrected }} \
         | ConvertTo-Json -Compress"
    );
    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .creation_flags(0x0800_0000)
        .output();
    match out {
        Ok(o) if o.status.success() => windows_report(String::from_utf8_lossy(&o.stdout).trim()),
        _ => Report::unknown(NO_SMART),
    }
}

// ==========================================================================
// macOS : diskutil
// ==========================================================================

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn plist_string(plist: &str, key: &str) -> Option<String> {
    let after = &plist[plist.find(&format!("<key>{key}</key>"))?..];
    let start = after.find("<string>")? + 8;
    let end = after[start..].find("</string>")?;
    Some(after[start..start + end].trim().to_string()).filter(|s| !s.is_empty())
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn macos_report(plist: &str) -> Report {
    let model = plist_string(plist, "MediaName");
    let disk = plist_string(plist, "ParentWholeDisk");
    let mut r = Report { level: Level::Good, model: model.clone(), details: Vec::new(), problems: Vec::new(), note: None, disk: disk.clone() };
    match plist_string(plist, "SMARTStatus").as_deref() {
        Some("Verified") => r.details.push("SMART vérifié".into()),
        Some("Failing") => r.raise(Level::Failing, "macOS signale ce disque comme défaillant : remplacez-le.".into()),
        _ => return Report { model, disk, ..Report::unknown(NO_SMART) },
    }
    r
}

#[cfg(target_os = "macos")]
fn platform_check(dir: &Path) -> Report {
    let out = std::process::Command::new("diskutil").arg("info").arg("-plist").arg(dir).output();
    match out {
        Ok(o) if o.status.success() => macos_report(&String::from_utf8_lossy(&o.stdout)),
        _ => Report::unknown(NO_SMART),
    }
}

#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
fn platform_check(_: &Path) -> Report {
    Report::unknown(NO_SMART)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NVME: &str = "\
/org/freedesktop/UDisks2/drives/KINGSTON_SNV3S4000G_0000000000000000:
  org.freedesktop.UDisks2.Drive:
    Model:                      KINGSTON SNV3S4000G
    Vendor:
  org.freedesktop.UDisks2.NVMe.Controller:
    SmartCriticalWarning:
    SmartPowerOnHours:                  1147
    SmartSelftestStatus:                success
    SmartTemperature:                   308
    SmartUpdated:                       1796831340
";
    const ATTRS: &str = "({'avail_spare': <byte 0x64>, 'spare_thresh': <byte 0x0a>, 'percent_used': <byte 0x01>, \
                         'media_errors': <uint64 0>, 'num_err_log_entries': <uint64 0>},)";

    #[test]
    fn nvme_healthy() {
        let r = linux_report(NVME, Some(ATTRS));
        assert_eq!(r.level, Level::Good, "{r:?}");
        assert_eq!(r.model.as_deref(), Some("KINGSTON SNV3S4000G"));
        assert_eq!(r.details[0], "35 °C");
        assert!(r.details.iter().any(|d| d.starts_with("1\u{202f}147 h")));
        assert!(r.details.contains(&"usure 1 %".to_string()));
    }

    #[test]
    fn nvme_worn_with_errors() {
        let attrs = ATTRS.replace("0x01", "0x5f").replace("'media_errors': <uint64 0>", "'media_errors': <uint64 3>");
        let r = linux_report(NVME, Some(&attrs));
        assert_eq!(r.level, Level::Warning);
        assert_eq!(r.problems.len(), 2, "{:?}", r.problems);
        let failing = linux_report(&NVME.replace("SmartCriticalWarning:", "SmartCriticalWarning: spare"), Some(ATTRS));
        assert_eq!(failing.level, Level::Failing);
    }

    #[test]
    fn ata_failing_and_usb_without_smart() {
        let ata = "  org.freedesktop.UDisks2.Drive:\n    Model: WDC WD20\n  org.freedesktop.UDisks2.Drive.Ata:\n    \
                   SmartSupported: true\n    SmartUpdated: 1796831340\n    SmartFailing: true\n    \
                   SmartTemperature: 313.15\n    SmartPowerOnSeconds: 36000000\n    SmartNumBadSectors: 12\n";
        let r = linux_report(ata, None);
        assert_eq!(r.level, Level::Failing);
        assert!(r.details.contains(&"40 °C".to_string()));
        assert!(r.details.contains(&"12 secteurs défectueux".to_string()));
        let usb = "  org.freedesktop.UDisks2.Drive:\n    Model: Flash Disk\n    ConnectionBus: usb\n";
        let r = linux_report(usb, None);
        assert_eq!((r.level, r.model.as_deref()), (Level::Unknown, Some("Flash Disk")));
    }

    #[test]
    fn windows_and_macos_parsing() {
        let r = windows_report(r#"{"Model":"Samsung T7","Health":"Healthy","Temp":41,"Hours":120,"Wear":3,"ReadErr":0}"#);
        assert_eq!((r.level, r.details.len()), (Level::Good, 3));
        assert_eq!(windows_report(r#"{"Model":"X","Health":"Unhealthy"}"#).level, Level::Failing);
        assert_eq!(windows_report(r#"{"Model":"X","Health":""}"#).level, Level::Unknown);
        let pl = "<dict><key>MediaName</key><string>APPLE SSD</string><key>SMARTStatus</key><string>Verified</string></dict>";
        assert_eq!(macos_report(pl).level, Level::Good);
        let pl = pl.replace("Verified", "Not Supported");
        assert_eq!(macos_report(&pl).level, Level::Unknown);
    }

    /// Sur cette machine : ne doit ni planter ni bloquer.
    #[test]
    fn real_check_runs() {
        let dir = std::env::var("SANTE_DOSSIER").unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").into());
        let r = check(Path::new(&dir), false);
        eprintln!("bilan réel : {r:?}");
        assert!(matches!(r.level, Level::Good | Level::Unknown | Level::Warning | Level::Failing));
    }
}
