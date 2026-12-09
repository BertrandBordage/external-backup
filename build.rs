// Incorpore l'icône dans l'exécutable Windows.
// La ressource est compilée par `zig rc` (fourni avec cargo-zigbuild) ou,
// à défaut, par windres ; sans l'un ni l'autre, l'exe est produit sans icône.
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/icon/icon.rc");
    println!("cargo:rerun-if-changed=assets/icon/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let rc = manifest.join("assets/icon/icon.rc");
    let res = out.join("icon.res");
    let obj = out.join("icon.o");

    // 1) zig rc -> .res ; zig peut être un exécutable ou le paquet Python « ziglang »
    let mut candidates: Vec<Vec<String>> = Vec::new();
    for var in ["CARGO_ZIGBUILD_ZIG_PATH", "ZIG"] {
        if let Ok(z) = std::env::var(var)
            && !z.trim().is_empty()
        {
            candidates.push(z.split_whitespace().map(String::from).collect());
        }
    }
    candidates.push(vec!["zig".into()]);
    candidates.push(vec!["python-zig".into()]);
    candidates.push(vec!["python3".into(), "-m".into(), "ziglang".into()]);
    let zig_ok = candidates.iter().any(|c| {
        Command::new(&c[0])
            .args(&c[1..])
            .args(["rc", "/:no-preprocess", "--"])
            .arg(&rc)
            .arg(&res)
            .current_dir(manifest.join("assets/icon"))
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    });
    if zig_ok {
        // un .res est accepté tel quel par lld (zig) comme entrée d'édition de liens
        println!("cargo:rustc-link-arg-bins={}", res.display());
        return;
    }
    // 2) windres (mingw)
    let windres_ok = Command::new("x86_64-w64-mingw32-windres")
        .arg(&rc)
        .arg("-O")
        .arg("coff")
        .arg("-o")
        .arg(&obj)
        .current_dir(manifest.join("assets/icon"))
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if windres_ok {
        println!("cargo:rustc-link-arg-bins={}", obj.display());
    } else {
        println!("cargo:warning=icône Windows non incorporée (ni zig rc ni windres disponibles)");
    }
}
