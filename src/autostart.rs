//! Ouverture automatique de la fenêtre quand le disque est branché.
//!
//! Aucun système n'exécute plus de programme depuis une clé ou un disque
//! (l'« autorun » est désactivé partout) : il faut une inscription, une fois
//! par ordinateur, auprès du mécanisme du système, sans droits
//! d'administrateur :
//! - Linux   : service systemd de l'utilisateur, lié au point de montage ;
//! - Windows : tâche planifiée déclenchée à la connexion d'un disque ;
//! - macOS   : agent launchd « StartOnMount ».
//!
//! Le programme est alors lancé avec `--branchement` : il s'ouvre et vérifie
//! l'état des dossiers, mais la sauvegarde attend toujours un clic.

use std::path::{Path, PathBuf};
#[cfg(any(target_os = "linux", windows, target_os = "macos"))]
use std::process::Command;

/// Argument passé au programme lancé par le système.
pub const PLUG_ARG: &str = "--branchement";
/// Inscription / retrait en ligne de commande (sans ouvrir la fenêtre).
pub const INSTALL_ARG: &str = "--installer-branchement";
pub const REMOVE_ARG: &str = "--retirer-branchement";

/// Où le logiciel est rangé, vu de l'inscription automatique.
#[derive(Clone, Debug, PartialEq)]
pub enum Support {
    /// sur un disque externe : `name` le désigne pour l'utilisateur
    Available { name: String },
    /// pas sur un disque externe (ou système non pris en charge)
    Unavailable(String),
}

const NOT_EXTERNAL: &str = "Disponible lorsque le logiciel est lancé depuis un disque externe.";

/// Petite empreinte stable d'un chemin (FNV-1a), pour nommer l'inscription.
#[allow(dead_code)]
fn short_hash(s: &str) -> String {
    let mut h: u32 = 0x811c9dc5;
    for b in s.to_lowercase().bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x01000193);
    }
    format!("{h:08x}")
}

fn exe() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("chemin du programme inconnu : {e}"))
}

/// Lance une commande système sans fenêtre de console ; renvoie sa sortie
/// d'erreur en cas d'échec.
#[cfg(any(target_os = "linux", windows, target_os = "macos"))]
fn run(cmd: &mut Command) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = cmd.output().map_err(|e| format!("{e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let msg = if err.is_empty() { String::from_utf8_lossy(&out.stdout).trim().to_string() } else { err };
        Err(if msg.is_empty() { format!("code de sortie {:?}", out.status.code()) } else { msg })
    }
}

// ==========================================================================
// Linux : service systemd --user, voulu par l'unité de montage du disque
// ==========================================================================

/// Décode les échappements octaux de /proc/self/mountinfo (« \040 » = espace).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn unescape_mount(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 3 < b.len() && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c)) {
            out.push((b[i + 1] - b'0') * 64 + (b[i + 2] - b'0') * 8 + (b[i + 3] - b'0'));
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Point de montage le plus profond contenant `path`, d'après le contenu de
/// /proc/self/mountinfo.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn mount_point(mountinfo: &str, path: &Path) -> Option<PathBuf> {
    mountinfo
        .lines()
        .filter_map(|l| l.split(' ').nth(4))
        .map(|m| PathBuf::from(unescape_mount(m)))
        .filter(|m| path.starts_with(m))
        .max_by_key(|m| m.components().count())
}

/// Nom d'unité systemd d'un chemin (comme `systemd-escape --path`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn systemd_escape_path(p: &Path) -> String {
    let s = p.to_string_lossy();
    let trimmed = s.trim_matches('/');
    if trimmed.is_empty() {
        return "-".into();
    }
    let mut out = String::new();
    for (i, b) in trimmed.bytes().enumerate() {
        match b {
            b'/' => out.push('-'),
            b'.' if i == 0 => out.push_str("\\x2e"),
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b':' | b'_' | b'.' => out.push(b as char),
            _ => out.push_str(&format!("\\x{b:02x}")),
        }
    }
    out
}

/// Argument pour ExecStart : entre guillemets, avec les échappements de systemd.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn systemd_quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '%' => out.push_str("%%"),
            '$' => out.push_str("$$"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
struct LinuxPlan {
    mount: PathBuf,
    mount_unit: String,
    service: String,
    contents: String,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn linux_plan(mountinfo: &str, app_dir: &Path, exe: &Path) -> Result<LinuxPlan, String> {
    let mount = mount_point(mountinfo, app_dir).ok_or(NOT_EXTERNAL)?;
    let external = ["/media/", "/run/media/", "/mnt/"].iter().any(|p| mount.starts_with(p));
    if !external {
        return Err(NOT_EXTERNAL.into());
    }
    let esc = systemd_escape_path(&mount);
    let mount_unit = format!("{esc}.mount");
    let service = format!("external-backup-{esc}.service");
    let contents = format!(
        "# Créé par {app} : ouvre la fenêtre quand ce disque est monté.\n\
         # Pour le retirer : décocher l'option dans le logiciel, ou\n\
         #   systemctl --user disable '{service}' puis supprimer ce fichier.\n\
         [Unit]\n\
         Description={app} : ouverture au branchement de {disk}\n\
         After={mount_unit} graphical-session.target\n\
         \n\
         [Service]\n\
         Type=simple\n\
         WorkingDirectory=%h\n\
         ExecStart={exe} {arg}\n\
         \n\
         [Install]\n\
         WantedBy={mount_unit}\n",
        app = crate::paths::APP_NAME,
        disk = mount.display(),
        exe = systemd_quote(&exe.to_string_lossy()),
        arg = PLUG_ARG,
    );
    Ok(LinuxPlan { mount, mount_unit, service, contents })
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;

    fn unit_dir() -> PathBuf {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| crate::paths::home_dir().join(".config"))
            .join("systemd/user")
    }

    fn plan() -> Result<LinuxPlan, String> {
        let mi = std::fs::read_to_string("/proc/self/mountinfo").map_err(|e| e.to_string())?;
        linux_plan(&mi, crate::paths::app_dir(), &exe()?)
    }

    pub fn support() -> Support {
        match plan() {
            Ok(p) => Support::Available {
                name: match p.mount.file_name() {
                    Some(n) => format!("le disque « {} »", n.to_string_lossy()),
                    None => p.mount.display().to_string(),
                },
            },
            Err(e) => Support::Unavailable(e),
        }
    }

    pub fn is_enabled() -> bool {
        let Ok(p) = plan() else { return false };
        let dir = unit_dir();
        dir.join(&p.service).is_file() && dir.join(format!("{}.wants", p.mount_unit)).join(&p.service).exists()
    }

    pub fn set(on: bool) -> Result<(), String> {
        let p = plan()?;
        let dir = unit_dir();
        let file = dir.join(&p.service);
        let systemctl = |args: &[&str]| run(Command::new("systemctl").arg("--user").args(args));
        if on {
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            std::fs::write(&file, &p.contents).map_err(|e| e.to_string())?;
            systemctl(&["daemon-reload"])?;
            systemctl(&["enable", &p.service])
        } else {
            let r = systemctl(&["disable", &p.service]);
            let _ = std::fs::remove_file(&file);
            let _ = systemctl(&["daemon-reload"]);
            r
        }
    }
}

// ==========================================================================
// Windows : tâche planifiée sur l'événement « disque connecté »
// ==========================================================================

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Tâche déclenchée par l'événement 1006 de Microsoft-Windows-Partition/
/// Diagnostic (journal actif par défaut depuis Windows 10), émis à chaque
/// connexion de disque. Si le disque n'est pas branché, le programme est
/// introuvable et la tâche échoue sans bruit ; s'il est déjà ouvert, la
/// nouvelle instance est ignorée.
#[cfg_attr(not(windows), allow(dead_code))]
fn windows_task_xml(exe: &str) -> String {
    let query = xml_escape(
        "<QueryList><Query Id=\"0\" Path=\"Microsoft-Windows-Partition/Diagnostic\">\
         <Select Path=\"Microsoft-Windows-Partition/Diagnostic\">*[System[(EventID=1006)]]</Select>\
         </Query></QueryList>",
    );
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>{desc}</Description>
  </RegistrationInfo>
  <Triggers>
    <EventTrigger>
      <Enabled>true</Enabled>
      <Delay>PT5S</Delay>
      <Subscription>{query}</Subscription>
    </EventTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Enabled>true</Enabled>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{exe}</Command>
      <Arguments>{arg}</Arguments>
    </Exec>
  </Actions>
</Task>
"#,
        desc = xml_escape(&format!(
            "Créée par {} : ouvre la fenêtre quand le disque est branché. La sauvegarde attend un clic.",
            crate::paths::APP_NAME
        )),
        exe = xml_escape(exe),
        arg = PLUG_ARG,
    )
}

#[cfg(windows)]
mod imp {
    use super::*;

    /// Lettre du lecteur (« E: ») si ce n'est pas le disque de Windows.
    fn drive() -> Result<String, String> {
        let exe = exe()?;
        let s = exe.to_string_lossy();
        let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
        let letter = s.get(..2).filter(|d| d.ends_with(':')).ok_or(NOT_EXTERNAL)?.to_uppercase();
        let sys = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into()).to_uppercase();
        if letter == sys { Err(NOT_EXTERNAL.into()) } else { Ok(letter) }
    }

    fn task_name() -> Result<String, String> {
        Ok(format!(r"Sauvegarde externe\Branchement {}", short_hash(&exe()?.to_string_lossy())))
    }

    pub fn support() -> Support {
        match drive() {
            Ok(d) => Support::Available { name: format!("le disque {d}") },
            Err(e) => Support::Unavailable(e),
        }
    }

    pub fn is_enabled() -> bool {
        // Le nom doit figurer dans la réponse : sous Wine, schtasks répond
        // « succès » à toute question.
        let Ok(name) = task_name() else { return false };
        use std::os::windows::process::CommandExt;
        let out = Command::new("schtasks")
            .args(["/Query", "/TN", &name])
            .creation_flags(0x0800_0000)
            .output();
        let leaf = name.rsplit('\\').next().unwrap_or(&name).to_string();
        out.is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).contains(&leaf))
    }

    pub fn set(on: bool) -> Result<(), String> {
        drive()?;
        let name = task_name()?;
        if !on {
            return run(Command::new("schtasks").args(["/Delete", "/TN", &name, "/F"]));
        }
        let xml = windows_task_xml(&exe()?.to_string_lossy());
        // UTF-16 avec BOM, comme l'annonce l'en-tête XML
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(xml.encode_utf16().flat_map(|u| u.to_le_bytes()));
        let tmp = std::env::temp_dir().join(format!("sauvegarde-tache-{}.xml", std::process::id()));
        std::fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
        let r = run(Command::new("schtasks").args(["/Create", "/TN", &name, "/F", "/XML"]).arg(&tmp));
        let _ = std::fs::remove_file(&tmp);
        r
    }
}

// ==========================================================================
// macOS : agent launchd réveillé à chaque montage de volume
// ==========================================================================

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn macos_plist(label: &str, target: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{label}</string>
  <key>ProgramArguments</key>
  <array>
    <string>/bin/sh</string>
    <string>-c</string>
    <string>[ -e "$0" ] &amp;&amp; exec /usr/bin/open "$0" --args {arg}</string>
    <string>{target}</string>
  </array>
  <key>StartOnMount</key><true/>
</dict>
</plist>
"#,
        label = xml_escape(label),
        target = xml_escape(target),
        arg = PLUG_ARG,
    )
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;

    /// Le paquet .app (ou l'exécutable seul) et le volume qui le contient.
    fn target() -> Result<(PathBuf, String), String> {
        let exe = exe()?;
        let bundle = exe
            .ancestors()
            .find(|a| a.extension().is_some_and(|e| e == "app"))
            .map(Path::to_path_buf)
            .unwrap_or(exe);
        let mut comps = bundle.components();
        let volume = match (comps.next(), comps.next(), comps.next()) {
            (Some(_), Some(v), Some(name)) if v.as_os_str() == "Volumes" => {
                name.as_os_str().to_string_lossy().into_owned()
            }
            _ => return Err(NOT_EXTERNAL.into()),
        };
        Ok((bundle, volume))
    }

    fn label() -> Result<String, String> {
        Ok(format!("local.external-backup.{}", short_hash(&target()?.0.to_string_lossy())))
    }

    fn plist_path() -> Result<PathBuf, String> {
        Ok(crate::paths::home_dir().join("Library/LaunchAgents").join(format!("{}.plist", label()?)))
    }

    fn domain() -> String {
        // SAFETY: getuid ne peut pas échouer.
        format!("gui/{}", unsafe { libc::getuid() })
    }

    pub fn support() -> Support {
        match target() {
            Ok((_, v)) => Support::Available { name: format!("le volume « {v} »") },
            Err(e) => Support::Unavailable(e),
        }
    }

    pub fn is_enabled() -> bool {
        plist_path().is_ok_and(|p| p.is_file())
    }

    pub fn set(on: bool) -> Result<(), String> {
        let (bundle, _) = target()?;
        let label = label()?;
        let plist = plist_path()?;
        if on {
            std::fs::create_dir_all(plist.parent().unwrap()).map_err(|e| e.to_string())?;
            std::fs::write(&plist, macos_plist(&label, &bundle.to_string_lossy())).map_err(|e| e.to_string())?;
            run(Command::new("launchctl").arg("bootstrap").arg(domain()).arg(&plist))
        } else {
            let _ = run(Command::new("launchctl").arg("bootout").arg(format!("{}/{label}", domain())));
            std::fs::remove_file(&plist).map_err(|e| e.to_string())
        }
    }
}

#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
mod imp {
    use super::*;
    pub fn support() -> Support {
        Support::Unavailable("Non disponible sur ce système.".into())
    }
    pub fn is_enabled() -> bool {
        false
    }
    pub fn set(_: bool) -> Result<(), String> {
        Err("Non disponible sur ce système.".into())
    }
}

pub use imp::{is_enabled, set, support};

#[cfg(test)]
mod tests {
    use super::*;

    const MOUNTINFO: &str = "\
22 1 259:2 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw
30 22 259:3 / /home rw,relatime shared:2 - ext4 /dev/nvme0n1p3 rw
91 22 8:1 / /media/alice/MON\\040DISQUE-1 rw,nosuid,nodev shared:50 - exfat /dev/sda1 rw
";

    #[test]
    fn finds_the_external_mount() {
        let app = Path::new("/media/alice/MON DISQUE-1");
        assert_eq!(mount_point(MOUNTINFO, &app.join("x")), Some(app.to_path_buf()));
        let plan = linux_plan(MOUNTINFO, app, &app.join("sauvegarde-linux")).unwrap();
        // même résultat que `systemd-escape --path --suffix=mount`
        assert_eq!(plan.mount_unit, "media-alice-MON\\x20DISQUE\\x2d1.mount");
        assert!(plan.contents.contains("WantedBy=media-alice-MON\\x20DISQUE\\x2d1.mount"));
        assert!(plan.contents.contains("ExecStart=\"/media/alice/MON DISQUE-1/sauvegarde-linux\" --branchement"));
        // sur le disque interne : pas proposé
        let home = Path::new("/home/alice/Téléchargements/external-backup");
        assert!(linux_plan(MOUNTINFO, home, &home.join("sauvegarde-linux")).is_err());
    }

    #[test]
    fn generated_files_escape_paths() {
        let xml = windows_task_xml(r"E:\A & B\sauvegarde-windows.exe");
        assert!(xml.contains(r"<Command>E:\A &amp; B\sauvegarde-windows.exe</Command>"));
        assert!(xml.contains("EventID=1006"));
        let pl = macos_plist("local.x", "/Volumes/Disque <1>/sauvegarde-macos.app");
        assert!(pl.contains("<string>/Volumes/Disque &lt;1&gt;/sauvegarde-macos.app</string>"));
        assert!(pl.contains("<key>StartOnMount</key><true/>"));
        assert_eq!(systemd_quote("/a b/%x$\"q"), "\"/a b/%%x$$\\\"q\"");
    }
}
