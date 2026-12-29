//! File system helpers: safe names, disk re-read hashing, no-overwrite moves.
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub use crate::sys::{free_space, open_source};
use crate::sys;

const ALIGN: usize = 4096;
const BLOCK: usize = 1 << 20;

/// Turns a relative path received from the network into a local path below `base`.
/// Anything that could escape `base` or address a device or hidden stream is refused.
pub fn safe_join(base: &Path, rel: &str) -> Result<PathBuf, String> {
    let bad = |why: &str| Err(format!("unsafe path \"{}\": {why}", rel.escape_debug()));
    if rel.is_empty() || rel.len() > 32_000 {
        return bad("bad length");
    }
    let mut out = base.to_path_buf();
    for part in rel.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return bad("bad component");
        }
        if part.encode_utf16().count() > 255 {
            return bad("name too long");
        }
        if part.chars().any(|c| c.is_control() || "<>:\"/\\|?*".contains(c)) {
            return bad("forbidden character");
        }
        if part.ends_with('.') || part.ends_with(' ') {
            return bad("trailing dot or space");
        }
        if is_reserved(part) {
            return bad("reserved Windows name");
        }
        out.push(part);
    }
    Ok(out)
}

/// Makes a name from another system valid everywhere, e.g. "12:30?.jpg" -> "12_30_.jpg".
pub fn portable_name(name: &str) -> String {
    let mut s: String =
        name.chars().map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c }).collect();
    while s.encode_utf16().count() > 240 {
        // Shorten the stem, not the extension.
        let dot = s.rfind('.').filter(|d| *d > 0 && s.len() - d < 20).unwrap_or(s.len());
        let last = s[..dot].char_indices().next_back().map_or(0, |c| c.0);
        s.replace_range(last..dot, "");
    }
    if s.ends_with('.') || s.ends_with(' ') {
        s.pop();
        s.push('_');
    }
    if s.is_empty() || is_reserved(&s) {
        s.insert(0, '_');
    }
    s
}

fn is_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end().to_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") {
        return true;
    }
    let mut chars = stem.chars();
    let prefix: String = chars.by_ref().take(3).collect();
    let rest: Vec<char> = chars.collect();
    (prefix == "COM" || prefix == "LPT") && rest.len() == 1 && "0123456789¹²³".contains(rest[0])
}

/// "photo.jpg", 2 -> "photo (2).jpg"
pub fn numbered(path: &Path, n: u32) -> PathBuf {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let name = match path.extension() {
        Some(ext) => format!("{stem} ({n}).{}", ext.to_string_lossy()),
        None => format!("{stem} ({n})"),
    };
    path.with_file_name(name)
}

/// Moves `from` to `to`. If `to` exists it is left alone and a numbered name is used.
/// Returns the name that was used.
pub fn move_no_overwrite(from: &Path, to: &Path) -> io::Result<PathBuf> {
    let mut target = to.to_path_buf();
    let mut n = 0;
    while !sys::rename_if_free(from, &target)? {
        n += 1;
        target = numbered(to, n);
    }
    Ok(target)
}

/// Hashes a whole file as stored on the disk, bypassing the file cache where the system allows it.
pub fn hash_from_disk(path: &Path) -> io::Result<blake3::Hash> {
    // Some file systems (network shares) refuse unbuffered access.
    hash_unbuffered(path).or_else(|_| {
        let mut f = File::open(path)?;
        let mut h = blake3::Hasher::new();
        hash_prefix(&mut f, u64::MAX, &mut h, &|| false)?;
        Ok(h.finalize())
    })
}

fn hash_unbuffered(path: &Path) -> io::Result<blake3::Hash> {
    let mut f = sys::open_uncached(path)?;
    let size = f.metadata()?.len();
    let mut raw = vec![0u8; (size.min(BLOCK as u64) as usize).next_multiple_of(ALIGN) + ALIGN];
    let start = raw.as_ptr().align_offset(ALIGN);
    let end = raw.len() - ALIGN;
    let buf = &mut raw[start..start + end];
    let mut hasher = blake3::Hasher::new();
    let mut total = 0u64;
    while total < size {
        let n = f.read(buf)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok(hasher.finalize())
}

/// Feeds up to `limit` bytes of `f` into `hasher`; returns how many were read.
pub fn hash_prefix(
    f: &mut File,
    limit: u64,
    hasher: &mut blake3::Hasher,
    stop: &dyn Fn() -> bool,
) -> io::Result<u64> {
    let mut buf = vec![0u8; limit.min(BLOCK as u64) as usize];
    let mut total = 0u64;
    while total < limit {
        if stop() {
            return Err(io::Error::other("cancelled"));
        }
        let want = (limit - total).min(buf.len() as u64) as usize;
        let n = f.read(&mut buf[..want])?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok(total)
}

/// Modification time as nanoseconds relative to 1970.
pub fn mtime_ns(m: &std::fs::Metadata) -> Option<i64> {
    let t = m.modified().ok()?;
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_nanos()).ok(),
        Err(e) => i64::try_from(e.duration().as_nanos()).ok().map(|n| -n),
    }
}

pub fn system_time(ns: i64) -> Option<SystemTime> {
    let d = Duration::from_nanos(ns.unsigned_abs());
    if ns >= 0 { UNIX_EPOCH.checked_add(d) } else { UNIX_EPOCH.checked_sub(d) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_dangerous_paths() {
        let base = Path::new("C:\\dl");
        for p in [
            "", "..", "../x", "a/../../x", "/abs", "C:/x", "a\\b", "a//b", "x:stream", "NUL", "nul.txt",
            "a/COM1", "com1.tar.gz", "LPT¹", "x.", "x ", "a\0b", "a/", "CON .txt",
        ] {
            assert!(safe_join(base, p).is_err(), "{p:?} was accepted");
        }
        for p in ["a.txt", "dir/ünï 文件.txt", "COM", "company.txt", ".gitignore", "a..b"] {
            assert!(safe_join(base, p).is_ok(), "{p:?} was refused");
        }
    }

    #[test]
    fn foreign_names_become_valid() {
        let long = format!("{}.jpg", "ü".repeat(400));
        for n in ["12:30?.jpg", "a.", "b ", "..", "NUL", "con.txt", "", "a/b", &long] {
            let p = portable_name(n);
            assert!(safe_join(Path::new("x"), &p).is_ok(), "{n:?} became {p:?}");
        }
        assert_eq!(portable_name("Foto 1.jpg"), "Foto 1.jpg");
        assert!(portable_name(&long).ends_with(".jpg"));
    }

    #[test]
    fn move_never_overwrites() {
        let d = std::env::temp_dir().join(format!("ft-move-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a.txt"), "old").unwrap();
        std::fs::write(d.join("part"), "new").unwrap();
        let used = move_no_overwrite(&d.join("part"), &d.join("a.txt")).unwrap();
        assert_eq!(used, d.join("a (1).txt"));
        assert_eq!(std::fs::read(d.join("a.txt")).unwrap(), b"old");
        assert_eq!(std::fs::read(used).unwrap(), b"new");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn disk_hash_matches_for_odd_sizes() {
        let p = std::env::temp_dir().join(format!("ft-hash-{}", std::process::id()));
        for size in [0usize, 1, 4095, 4096, 4097, BLOCK, BLOCK + 1, 3 * BLOCK + 777] {
            let data: Vec<u8> = (0..size).map(|i| (i * 31 % 251) as u8).collect();
            std::fs::write(&p, &data).unwrap();
            assert_eq!(hash_unbuffered(&p).unwrap(), blake3::hash(&data), "size {size}");
        }
        std::fs::remove_file(p).unwrap();
    }
}
