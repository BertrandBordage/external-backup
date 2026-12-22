//! Empreintes de contenu (XXH3, 128 bits) pour vérifier les copies.
//!
//! Relire une copie juste après l'avoir écrite ne prouve rien si la lecture
//! est servie par le cache du système : on relirait la mémoire, pas le disque.
//! `hash_from_disk` contourne donc ce cache :
//! - Linux   : lecture directe (O_DIRECT) ; le noyau écrit d'abord sur le
//!   disque ce qui est encore en attente, puis lit le support. Si le système
//!   de fichiers la refuse : synchronisation, cache vidé pour ce fichier
//!   (posix_fadvise DONTNEED), puis lecture ;
//! - Windows : lecture sans tampon (FILE_FLAG_NO_BUFFERING), qui provoque la
//!   même écriture préalable puis une lecture du disque ;
//! - macOS   : synchronisation puis lecture hors cache (F_NOCACHE).

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;

use xxhash_rust::xxh3::Xxh3;

pub type Digest = u128;

const BUF: usize = 1 << 20;
const ALIGN: usize = 4096;

/// Tampon aligné sur 4 Kio (exigé par les lectures directes).
struct Aligned {
    raw: Vec<u8>,
    off: usize,
}

impl Aligned {
    fn new() -> Self {
        let raw = vec![0u8; BUF + ALIGN];
        let off = raw.as_ptr().align_offset(ALIGN);
        Aligned { raw, off }
    }
    fn buf(&mut self) -> &mut [u8] {
        &mut self.raw[self.off..self.off + BUF]
    }
}

fn hash_reader(r: &mut impl Read, buf: &mut [u8]) -> io::Result<Digest> {
    let mut h = Xxh3::new();
    loop {
        let n = match r.read(buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        h.update(&buf[..n]);
    }
    Ok(h.digest128())
}

/// Copie `src` dans `out` en calculant l'empreinte de ce qui a été lu.
pub fn copy_hashing(src: &mut impl Read, out: &mut File) -> io::Result<Digest> {
    let mut buf = vec![0u8; BUF];
    let mut h = Xxh3::new();
    loop {
        let n = match src.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        h.update(&buf[..n]);
        out.write_all(&buf[..n])?;
    }
    out.flush()?;
    Ok(h.digest128())
}

/// Empreinte d'un original (fichier de l'ordinateur ou du téléphone).
pub fn hash_original(src: &mut impl Read) -> io::Result<Digest> {
    let mut buf = vec![0u8; BUF];
    hash_reader(src, &mut buf)
}

/// Empreinte d'un fichier telle qu'elle est réellement sur le disque.
pub fn hash_from_disk(path: &Path) -> io::Result<Digest> {
    let mut a = Aligned::new();
    if let Some(r) = direct(path, &mut a) {
        return r;
    }
    fallback(path, &mut a)
}

/// Lecture directe ; `None` si le système de fichiers ne la permet pas.
#[cfg(target_os = "linux")]
fn direct(path: &Path, a: &mut Aligned) -> Option<io::Result<Digest>> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_DIRECT).open(path).ok()?;
    match hash_reader(&mut f, a.buf()) {
        // EINVAL : alignement ou mode refusé par ce système de fichiers
        Err(e) if e.raw_os_error() == Some(libc::EINVAL) => None,
        r => Some(r),
    }
}

#[cfg(windows)]
fn direct(path: &Path, a: &mut Aligned) -> Option<io::Result<Digest>> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
    let mut f = std::fs::OpenOptions::new().read(true).custom_flags(FILE_FLAG_NO_BUFFERING).open(path).ok()?;
    match hash_reader(&mut f, a.buf()) {
        // ERROR_INVALID_PARAMETER : taille de secteur incompatible
        Err(e) if e.raw_os_error() == Some(87) => None,
        r => Some(r),
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
fn direct(_: &Path, _: &mut Aligned) -> Option<io::Result<Digest>> {
    None
}

fn fallback(path: &Path, a: &mut Aligned) -> io::Result<Digest> {
    let mut f = File::open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let _ = f.sync_all();
        // SAFETY: descripteur valide pendant toute la durée de `f`.
        unsafe {
            #[cfg(target_os = "linux")]
            libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED);
            #[cfg(target_os = "macos")]
            libc::fcntl(f.as_raw_fd(), libc::F_NOCACHE, 1);
        }
    }
    hash_reader(&mut f, a.buf())
}

/// Compare un original et sa copie octet par octet (la copie lue sur le disque) :
/// position du premier octet différent et nombre d'octets différents (une
/// différence de taille compte pour les octets en trop).
pub fn compare(original: impl Read, copy: &Path) -> io::Result<(u64, u64)> {
    let mut a = io::BufReader::with_capacity(BUF, original);
    let mut b = io::BufReader::with_capacity(BUF, File::open(copy)?);
    let (mut first, mut count, mut pos) = (None, 0u64, 0u64);
    let mut ba = vec![0u8; 64 * 1024];
    let mut bb = vec![0u8; 64 * 1024];
    loop {
        let na = read_full(&mut a, &mut ba)?;
        let nb = read_full(&mut b, &mut bb)?;
        let n = na.min(nb);
        for i in 0..n {
            if ba[i] != bb[i] {
                first.get_or_insert(pos + i as u64);
                count += 1;
            }
        }
        if na != nb {
            first.get_or_insert(pos + n as u64);
            count += (na.max(nb) - n) as u64;
        }
        pos += n as u64;
        if na == 0 || nb == 0 {
            // reste de l'un des deux, au-delà de la fin de l'autre
            let rest = if na == 0 { b.bytes().count() } else { a.bytes().count() };
            count += rest as u64;
            break;
        }
    }
    Ok((first.unwrap_or(pos), count))
}

fn read_full(r: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_in(dir: &Path, expect_direct: bool) {
        std::fs::create_dir_all(dir).unwrap();
        let probe = dir.join("sonde");
        std::fs::write(&probe, b"x").unwrap();
        let used_direct = direct(&probe, &mut Aligned::new()).is_some();
        if cfg!(target_os = "linux") {
            assert_eq!(used_direct, expect_direct, "mode de lecture inattendu dans {}", dir.display());
        }
        // tailles non alignées, vide, et plus grand que le tampon
        for size in [0usize, 1, 4095, 4097, BUF + 12345] {
            let data: Vec<u8> = (0..size).map(|i| (i * 31 % 251) as u8).collect();
            let src = dir.join(format!("src-{size}"));
            let dst = dir.join(format!("dst-{size}"));
            std::fs::write(&src, &data).unwrap();
            let h = copy_hashing(&mut File::open(&src).unwrap(), &mut File::create(&dst).unwrap()).unwrap();
            assert_eq!(h, xxhash_rust::xxh3::xxh3_128(&data));
            assert_eq!(hash_from_disk(&dst).unwrap(), h, "taille {size}");
            assert_eq!(fallback(&dst, &mut Aligned::new()).unwrap(), h, "repli, taille {size}");
            assert_eq!(hash_original(&mut File::open(&dst).unwrap()).unwrap(), h);
        }
        // un octet de différence se voit
        let p = dir.join("dst-4097");
        let mut d = std::fs::read(&p).unwrap();
        d[4096] ^= 1;
        std::fs::write(&p, d).unwrap();
        assert_ne!(hash_from_disk(&p).unwrap(), hash_original(&mut File::open(dir.join("src-4097")).unwrap()).unwrap());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn compare_counts_differences() {
        let dir = std::env::temp_dir().join(format!("sauvegarde-compare-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a");
        let b = dir.join("b");
        let mut data = vec![5u8; 200_000];
        std::fs::write(&a, &data).unwrap();
        data[70_000] = 6;
        data[150_000] = 7;
        std::fs::write(&b, &data).unwrap();
        assert_eq!(compare(File::open(&a).unwrap(), &b).unwrap(), (70_000, 2));
        std::fs::write(&b, &data[..100_000]).unwrap(); // copie tronquée
        assert_eq!(compare(File::open(&a).unwrap(), &b).unwrap(), (70_000, 1 + 100_000));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Dossier temporaire (lecture directe ou de repli selon le système) …
    #[test]
    fn hashes_match_in_temp_dir() {
        let dir = std::env::temp_dir().join(format!("sauvegarde-empreintes-{}", std::process::id()));
        // selon le système de fichiers (tmpfs l'accepte depuis Linux 6.6)
        check_in(&dir, direct_supported_here(&std::env::temp_dir()));
    }

    /// … et lecture directe sur un vrai système de fichiers (dossier target/).
    #[test]
    fn hashes_match_on_real_filesystem() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("target/test-empreintes-{}", std::process::id()));
        check_in(&dir, true);
    }

    fn direct_supported_here(dir: &Path) -> bool {
        let p = dir.join(format!("sonde-directe-{}", std::process::id()));
        std::fs::write(&p, b"x").unwrap();
        let ok = direct(&p, &mut Aligned::new()).is_some();
        let _ = std::fs::remove_file(&p);
        ok
    }
}
