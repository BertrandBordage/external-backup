//! Icône dans la barre des tâches sous Linux.
//!
//! Sous Wayland (GNOME notamment), l'icône qu'une fenêtre fournit elle-même
//! est ignorée : le dock et la barre des tâches cherchent un lanceur
//! `.desktop` portant l'identifiant de l'application (« external-backup »).
//! On installe donc, pour l'utilisateur seulement (~/.local/share), l'icône et
//! un lanceur masqué (il n'apparaît pas dans la liste des applications, car il
//! ne fonctionne que disque branché). Les fichiers ne sont réécrits que s'ils
//! ont changé.

use std::path::{Path, PathBuf};

pub const APP_ID: &str = "external-backup";

/// Identifiant des versions précédentes (« Sauvegarde portable ») : leurs
/// fichiers sont retirés.
const OLD_ID: &str = "sauvegarde-portable";

const ICONS: [(u32, &[u8]); 4] = [
    (32, include_bytes!("../assets/icon/icon-32.png")),
    (48, include_bytes!("../assets/icon/icon-48.png")),
    (128, include_bytes!("../assets/icon/icon-128.png")),
    (256, include_bytes!("../assets/icon/icon-256.png")),
];

/// Argument de la ligne Exec= : guillemets et échappements de la
/// spécification Desktop Entry (deux niveaux : argument, puis chaîne).
fn exec_quote(s: &str) -> String {
    let mut arg = String::from("\"");
    for c in s.chars() {
        match c {
            '"' | '`' | '$' | '\\' => {
                arg.push('\\');
                arg.push(c);
            }
            '%' => arg.push_str("%%"),
            c => arg.push(c),
        }
    }
    arg.push('"');
    arg.replace('\\', "\\\\")
}

/// Le lanceur ne dépend pas de l'emplacement du programme : GNOME relit ses
/// lanceurs quelques secondes après chaque modification, et une fenêtre
/// ouverte entre-temps reste sans icône. Il appelle donc, via `sh` (toujours
/// présent : GLib écarte un lanceur dont le programme est introuvable, or
/// GNOME les lit à l'ouverture de session, souvent disque débranché), un
/// petit script qui, lui, suit l'emplacement du disque.
fn entry(script: &Path, icon: &Path) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name={name}\n\
         Comment=Copie vos dossiers sur le disque externe\n\
         Exec=sh {exec}\n\
         Icon={icon}\n\
         Terminal=false\n\
         Categories=Utility;Archiving;\n\
         StartupWMClass={id}\n\
         # Masqué : ce lanceur sert à afficher l'icône de la fenêtre ;\n\
         # le programme lui-même est sur le disque externe.\n\
         NoDisplay=true\n",
        name = crate::paths::APP_NAME,
        exec = exec_quote(&script.to_string_lossy()),
        icon = icon.display(),
        id = APP_ID,
    )
}

/// Script lancé par le lanceur : dernier emplacement connu du programme.
fn script(exe: &Path) -> String {
    let quoted = format!("'{}'", exe.to_string_lossy().replace('\'', "'\\''"));
    format!(
        "#!/bin/sh\n\
         # Créé par {name} : dernier emplacement connu du programme.\n\
         exec {quoted} \"$@\"\n",
        name = crate::paths::APP_NAME,
    )
}

fn write_if_changed(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if std::fs::read(path).is_ok_and(|old| old == data) {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, data)
}

fn install_into(data_home: &Path, exe: &Path) -> std::io::Result<()> {
    let mut main_icon = PathBuf::new();
    for (size, png) in ICONS {
        let p = data_home.join(format!("icons/hicolor/{size}x{size}/apps/{APP_ID}.png"));
        write_if_changed(&p, png)?;
        main_icon = p; // la plus grande, en dernier
    }
    let launcher = data_home.join(format!("{APP_ID}/lancer.sh"));
    write_if_changed(&launcher, script(exe).as_bytes())?;
    let desktop = data_home.join(format!("applications/{APP_ID}.desktop"));
    write_if_changed(&desktop, entry(&launcher, &main_icon).as_bytes())?;
    // anciens fichiers, sous le nom précédent du logiciel
    for (size, _) in ICONS {
        let _ = std::fs::remove_file(data_home.join(format!("icons/hicolor/{size}x{size}/apps/{OLD_ID}.png")));
    }
    let _ = std::fs::remove_file(data_home.join(format!("applications/{OLD_ID}.desktop")));
    let _ = std::fs::remove_file(data_home.join(format!("{OLD_ID}/lancer.sh")));
    let _ = std::fs::remove_dir(data_home.join(OLD_ID));
    Ok(())
}

/// Installe (ou met à jour) l'icône et le lanceur ; les erreurs sont sans
/// conséquence (l'icône manquera, rien de plus).
pub fn install() {
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| crate::paths::home_dir().join(".local/share"));
    if let Ok(exe) = std::env::current_exe() {
        let _ = install_into(&data_home, &exe);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_entry_is_valid_and_stable() {
        assert_eq!(exec_quote("/media/a b/x$\"%"), r#""/media/a b/x\\$\\"%%""#);
        let dir = std::env::temp_dir().join(format!("sauvegarde-desktop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let exe = Path::new("/media/alice/MON DISQUE/sauvegarde-linux");
        // fichiers laissés par l'ancien nom du logiciel
        let old = [
            dir.join("applications/sauvegarde-portable.desktop"),
            dir.join("sauvegarde-portable/lancer.sh"),
            dir.join("icons/hicolor/48x48/apps/sauvegarde-portable.png"),
        ];
        for f in &old {
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, "ancien").unwrap();
        }
        install_into(&dir, exe).unwrap();
        assert!(old.iter().all(|f| !f.exists()) && !dir.join("sauvegarde-portable").exists());
        let file = dir.join("applications/external-backup.desktop");
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("StartupWMClass=external-backup"));
        assert!(text.contains(&format!("Exec=sh \"{}\"", dir.join("external-backup/lancer.sh").display())));
        let sh = std::fs::read_to_string(dir.join("external-backup/lancer.sh")).unwrap();
        assert!(sh.contains("exec '/media/alice/MON DISQUE/sauvegarde-linux' \"$@\""));
        // le programme ailleurs : seul le script change, pas le lanceur
        let before = std::fs::read(&file).unwrap();
        install_into(&dir, Path::new("/home/moi/l'essai/sauvegarde-linux")).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), before);
        let sh = std::fs::read_to_string(dir.join("external-backup/lancer.sh")).unwrap();
        assert!(sh.contains("exec '/home/moi/l'\\''essai/sauvegarde-linux'"));
        install_into(&dir, exe).unwrap();
        assert!(dir.join("icons/hicolor/256x256/apps/external-backup.png").is_file());
        // validation officielle, si l'outil est installé
        if let Ok(out) = std::process::Command::new("desktop-file-validate").arg(&file).output() {
            let msg = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && !msg.contains("error"), "{msg}");
        }
        // second passage : rien n'est réécrit
        let t = std::fs::metadata(&file).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        install_into(&dir, exe).unwrap();
        assert_eq!(std::fs::metadata(&file).unwrap().modified().unwrap(), t);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
