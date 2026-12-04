//! A release's browser assets: the web app's `public` folder as a ustar archive (one signed asset
//! for every target), unpacked into a version folder beside the binary that serves it, and the
//! digest of the unpacked tree its record keeps. Only regular files and folders are read; links,
//! devices, extended headers, absolute names and `..` are refused, and the archive is bounded.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

/// The archive: at most 64 MiB.
pub(crate) const PUBLIC_MAX: u64 = 64 * 1024 * 1024;
/// At most this many entries.
const ENTRIES_MAX: usize = 10_000;
/// The one file the folder must hold.
const INDEX: &str = "index.html";
const BLOCK: usize = 512;

/// One header's name: `prefix/name` of a ustar header, `./` and a trailing `/` dropped. Every
/// component must be a plain name.
fn entry_path(header: &[u8; BLOCK]) -> Result<Option<PathBuf>, String> {
    let field = |range: std::ops::Range<usize>| {
        let bytes = header.get(range).unwrap_or_default();
        let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
        std::str::from_utf8(bytes.get(..end).unwrap_or_default())
            .map_err(|_| "the public archive holds a name that is not UTF-8".to_string())
    };
    let name = field(0..100)?;
    let prefix = if header.get(257..262) == Some(b"ustar".as_slice()) {
        field(345..500)?
    } else {
        ""
    };
    let full = if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}/{name}")
    };
    let mut path = PathBuf::new();
    for component in Path::new(&full).components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => path.push(part),
            _ => return Err(format!("the public archive holds the unsafe name '{full}'")),
        }
    }
    Ok((!path.as_os_str().is_empty()).then_some(path))
}

/// An octal header field.
fn octal(header: &[u8; BLOCK], range: std::ops::Range<usize>) -> Result<u64, String> {
    let malformed = || "the public archive has a malformed header".to_string();
    let bytes = header.get(range).ok_or_else(malformed)?;
    let text = std::str::from_utf8(bytes)
        .map_err(|_| malformed())?
        .trim_matches(['\0', ' ']);
    if text.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(text, 8).map_err(|_| malformed())
}

/// The header checksum: the unsigned sum of its bytes with the checksum field read as spaces.
fn checksum_ok(header: &[u8; BLOCK]) -> Result<bool, String> {
    let want = octal(header, 148..156)?;
    let sum: u64 = header
        .iter()
        .enumerate()
        .map(|(i, b)| if (148..156).contains(&i) { 32 } else { u64::from(*b) })
        .sum();
    Ok(sum == want)
}

fn read_block(input: &mut impl Read, block: &mut [u8; BLOCK]) -> Result<(), String> {
    input
        .read_exact(block)
        .map_err(|_| "the public archive ends inside an entry".to_string())
}

/// Unpacks the archive at `archive` into the new folder `dest` (0700, files 0600): every regular
/// file and folder, refusing anything else. `dest` must hold `index.html` afterwards.
pub(crate) fn unpack(archive: &Path, dest: &Path) -> Result<(), String> {
    let file = File::open(archive).map_err(|e| format!("{}: {e}", archive.display()))?;
    let length = file
        .metadata()
        .map_err(|e| format!("{}: {e}", archive.display()))?
        .len();
    if length > PUBLIC_MAX || !length.is_multiple_of(BLOCK as u64) {
        return Err("the public archive is too large or is not block-aligned".into());
    }
    let mut input = BufReader::new(file.take(length));
    DirBuilder::new()
        .mode(0o700)
        .create(dest)
        .map_err(|e| format!("{}: {e}", dest.display()))?;
    let mut header = [0u8; BLOCK];
    let mut entries = 0;
    loop {
        read_block(&mut input, &mut header)?;
        if header.iter().all(|b| *b == 0) {
            // Ustar ends with two zero blocks; any record padding after that must also be zero.
            read_block(&mut input, &mut header)?;
            if header.iter().any(|b| *b != 0) {
                return Err("the public archive has an invalid end marker".into());
            }
            loop {
                let n = input
                    .read(&mut header)
                    .map_err(|e| format!("{}: {e}", archive.display()))?;
                if n == 0 {
                    break;
                }
                if header.iter().take(n).any(|b| *b != 0) {
                    return Err("the public archive has data after its end marker".into());
                }
            }
            break;
        }
        entries += 1;
        if entries > ENTRIES_MAX {
            return Err(format!("the public archive has more than {ENTRIES_MAX} entries"));
        }
        if !checksum_ok(&header)? {
            return Err("the public archive has a header with a wrong checksum".into());
        }
        let size = octal(&header, 124..136)?;
        let kind = header.get(156).copied().unwrap_or_default();
        let path = entry_path(&header)?;
        match (kind, path) {
            (b'5', None) if size == 0 => {}
            (b'5', Some(path)) if size == 0 => {
                let dir = dest.join(path);
                DirBuilder::new()
                    .mode(0o700)
                    .create(&dir)
                    .map_err(|e| format!("{}: {e}", dir.display()))?;
            }
            (b'0' | 0, Some(path)) => {
                let file = dest.join(&path);
                let mut out = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&file)
                    .map_err(|e| format!("{}: {e}", file.display()))?;
                let mut left = size;
                let mut block = [0u8; BLOCK];
                while left > 0 {
                    read_block(&mut input, &mut block)?;
                    let n = usize::try_from(left.min(BLOCK as u64)).unwrap_or(BLOCK);
                    out.write_all(block.get(..n).unwrap_or_default())
                        .map_err(|e| format!("{}: {e}", file.display()))?;
                    left -= n as u64;
                }
                out.sync_all()
                    .map_err(|e| format!("{}: {e}", file.display()))?;
            }
            _ => {
                return Err(format!(
                    "the public archive holds an entry of type '{}', not a file or folder",
                    char::from(kind)
                ));
            }
        }
    }
    let index = dest.join(INDEX);
    if !fs::metadata(index).is_ok_and(|meta| meta.is_file() && meta.len() > 0) {
        return Err(format!("the public archive has no {INDEX} or it is empty"));
    }
    Ok(())
}

/// SHA-256 over every file under `dir` in name order: its relative path, a NUL, its length and its
/// bytes. Folders count only through the files they hold; anything else fails.
pub(crate) fn tree_digest(dir: &Path) -> Result<String, String> {
    let meta = fs::symlink_metadata(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    if !meta.is_dir() {
        return Err(format!("{} is not a public directory", dir.display()));
    }
    fn walk(dir: &Path, base: &Path, ctx: &mut ring::digest::Context) -> Result<(), String> {
        let fail = |e: std::io::Error| format!("{}: {e}", dir.display());
        let mut entries: Vec<_> = fs::read_dir(dir)
            .map_err(fail)?
            .collect::<Result<_, _>>()
            .map_err(fail)?;
        entries.sort_by_key(fs::DirEntry::file_name);
        for entry in entries {
            let path = entry.path();
            let kind = entry.file_type().map_err(fail)?;
            if kind.is_dir() {
                walk(&path, base, ctx)?;
                continue;
            }
            if !kind.is_file() {
                return Err(format!("{} is not a file or folder", path.display()));
            }
            let bytes = fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let rel = path.strip_prefix(base).unwrap_or(&path);
            ctx.update(rel.as_os_str().as_encoded_bytes());
            ctx.update(&[0]);
            ctx.update(&(bytes.len() as u64).to_le_bytes());
            ctx.update(&bytes);
        }
        Ok(())
    }
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    walk(dir, dir, &mut ctx)?;
    Ok(crate::sys::hex(ctx.finish().as_ref()))
}

/// Makes the unpacked folder read-only: folders 0555, files 0444.
pub(crate) fn seal(dir: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let fail = |e: std::io::Error| format!("{}: {e}", dir.display());
    for entry in fs::read_dir(dir).map_err(fail)? {
        let entry = entry.map_err(fail)?;
        let path = entry.path();
        if entry.file_type().map_err(fail)?.is_dir() {
            seal(&path)?;
        } else {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o444))
                .map_err(|e| format!("{}: {e}", path.display()))?;
        }
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(0o555)).map_err(fail)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::fs::tests::scratch;

    /// A ustar header for `name` of `kind` and `size`, its checksum filled in.
    fn header(name: &str, kind: u8, size: usize) -> [u8; BLOCK] {
        let mut h = [0u8; BLOCK];
        h[..name.len()].copy_from_slice(name.as_bytes());
        h[100..107].copy_from_slice(b"0000644");
        h[124..135].copy_from_slice(format!("{size:011o}").as_bytes());
        h[156] = kind;
        h[257..263].copy_from_slice(b"ustar\0");
        h[263..265].copy_from_slice(b"00");
        h[148..156].copy_from_slice(b"        ");
        let sum: u32 = h.iter().map(|b| u32::from(*b)).sum();
        h[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
        h
    }

    fn archive(entries: &[(&str, u8, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        for (name, kind, body) in entries {
            out.extend(header(name, *kind, body.len()));
            out.extend(*body);
            out.resize(out.len().div_ceil(BLOCK) * BLOCK, 0);
        }
        out.resize(out.len() + 2 * BLOCK, 0);
        out
    }

    #[test]
    fn unpacks_files_and_folders_and_digests_the_tree() {
        let dir = scratch("public-unpack");
        let tar = dir.join("p.tar");
        std::fs::write(
            &tar,
            archive(&[
                ("./", b'5', b""),
                ("./index.html", b'0', b"<html>"),
                ("./assets/", b'5', b""),
                ("./assets/app.js", b'0', &[7u8; 700]),
            ]),
        )
        .unwrap();
        let out = dir.join("public");
        unpack(&tar, &out).unwrap();
        assert_eq!(std::fs::read(out.join("index.html")).unwrap(), b"<html>");
        assert_eq!(std::fs::read(out.join("assets/app.js")).unwrap(), [7u8; 700]);
        let digest = tree_digest(&out).unwrap();
        seal(&out).unwrap();
        assert_eq!(tree_digest(&out).unwrap(), digest);
        crate::sys::tree::make_writable_and_remove(&out).unwrap();
        unpack(&tar, &out).unwrap();
        std::fs::write(out.join("assets/app.js"), "changed").unwrap();
        assert_ne!(tree_digest(&out).unwrap(), digest, "a changed file changes the digest");
    }

    #[test]
    fn unsafe_or_foreign_entries_are_refused() {
        let dir = scratch("public-refuse");
        for (n, (entries, why)) in [
            (vec![("../evil", b'0', b"x".as_slice())], "unsafe name"),
            (vec![("/etc/evil", b'0', b"x".as_slice())], "unsafe name"),
            (vec![("index.html", b'2', b"".as_slice())], "type '2'"),
            (vec![("other.html", b'0', b"x".as_slice())], "no index.html"),
        ]
        .into_iter()
        .enumerate()
        {
            let tar = dir.join(format!("{n}.tar"));
            std::fs::write(&tar, archive(&entries)).unwrap();
            let err = unpack(&tar, &dir.join(format!("out-{n}"))).unwrap_err();
            assert!(err.contains(why), "{err}");
        }
        let tar = dir.join("bad-sum.tar");
        let mut bytes = archive(&[("index.html", b'0', b"x")]);
        bytes[0] = b'j';
        std::fs::write(&tar, bytes).unwrap();
        assert!(unpack(&tar, &dir.join("out-sum")).unwrap_err().contains("checksum"));
    }

    #[test]
    fn archive_requires_a_complete_end_marker_and_refuses_trailing_entries() {
        let dir = scratch("public-end");
        let complete = archive(&[("index.html", b'0', b"<html>")]);
        let mut truncated = complete.clone();
        truncated.truncate(truncated.len() - BLOCK);
        let mut followed_by_more = complete;
        followed_by_more.extend(archive(&[("later.js", b'0', b"run()")]));

        for (name, bytes, why) in [
            ("truncated", truncated, "ends inside"),
            ("trailing", followed_by_more, "data after its end marker"),
        ] {
            let tar = dir.join(format!("{name}.tar"));
            std::fs::write(&tar, bytes).unwrap();
            let err = unpack(&tar, &dir.join(name)).unwrap_err();
            assert!(err.contains(why), "{err}");
        }
    }
}
