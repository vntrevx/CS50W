//! Descriptor-relative access to owner-controlled catalog data. Only a verified, explicitly
//! confirmed journal can be unlinked; its OMP artifacts and lock sidecars are never removed.

use std::ffi::OsStr;
use std::fs::{File, Metadata};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use rustix::fs::{self, AtFlags, Dir, FlockOperation, Mode, OFlags, RenameFlags};
use rustix::io::Errno;

use super::{CatalogError, Result, roots};

const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
const NOFOLLOW: OFlags = OFlags::NOFOLLOW.union(OFlags::NONBLOCK).union(OFlags::CLOEXEC);
const PRIVATE_DIR: Mode = Mode::RUSR.union(Mode::WUSR).union(Mode::XUSR);
const PRIVATE_FILE: Mode = Mode::RUSR.union(Mode::WUSR);
const HIDDEN: &str = "hidden-omp-sessions";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Identity {
    dev: u64,
    ino: u64,
    size: u64,
    modified: SystemTime,
    changed: (i64, i64),
}

impl Identity {
    pub(super) fn of(file: &File) -> Result<Self> {
        Self::from_meta(&file.metadata().map_err(unavailable)?)
    }

    fn from_meta(meta: &Metadata) -> Result<Self> {
        Ok(Self {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.len(),
            modified: meta.modified().map_err(unavailable)?,
            changed: (meta.ctime(), meta.ctime_nsec()),
        })
    }

    pub(super) const fn same_file(self, other: Self) -> bool {
        self.dev == other.dev && self.ino == other.ino
    }

    pub(super) const fn inode(self) -> (u64, u64) {
        (self.dev, self.ino)
    }

    fn same_payload(self, other: Self) -> bool {
        self.same_file(other) && self.size == other.size && self.modified == other.modified
    }
}

pub(super) struct Directory {
    fd: File,
    write_mask: u32,
}
impl Directory {
    pub(super) fn open(root: &Path, anchor: &Path) -> Result<Option<Self>> {
        if !roots::clean(root) || !roots::clean(anchor) || !root.starts_with(anchor) {
            return Err(CatalogError::Unsafe);
        }
        let Some(anchor_dir) = walk(anchor, false, 0o022)? else {
            return Ok(None);
        };
        let meta = anchor_dir.metadata().map_err(unavailable)?;
        if meta.uid() != uid() || meta.mode() & 0o022 != 0 {
            return Ok(None);
        }
        // OMP can publish a group-writable journal under an owner-only agent/state directory.
        let write_mask = if meta.mode() & 0o077 == 0 { 0o002 } else { 0o022 };
        let mut fd = anchor_dir;
        let relative = root.strip_prefix(anchor).map_err(|_| CatalogError::Unsafe)?;
        for part in relative {
            let Some(next) = open_dir(&fd, part)? else {
                return Ok(None);
            };
            let meta = next.metadata().map_err(unavailable)?;
            if meta.uid() != uid() || meta.mode() & write_mask != 0 {
                return Ok(None);
            }
            fd = next;
        }
        Ok(Some(Self { fd, write_mask }))
    }

    pub(super) fn entries(&self) -> Result<impl Iterator<Item = Result<String>>> {
        let entries = Dir::read_from(&self.fd).map_err(unavailable)?;
        Ok(entries.map(|entry| {
            entry
                .map(|row| row.file_name().to_string_lossy().into_owned())
                .map_err(unavailable)
        }))
    }

    pub(super) fn identity(&self) -> Result<(u64, u64)> {
        let meta = self.fd.metadata().map_err(unavailable)?;
        Ok((meta.dev(), meta.ino()))
    }

    pub(super) fn open_journal(&self, name: &str) -> Result<Option<(File, Identity)>> {
        if !is_safe_regular(&self.fd, name, self.write_mask)? {
            return Ok(None);
        }
        let Some(file) = open_read(&self.fd, name)? else {
            return Ok(None);
        };
        let meta = file.metadata().map_err(unavailable)?;
        if !is_owned_regular(&meta, self.write_mask) {
            return Ok(None);
        }
        Ok(Some((file, Identity::from_meta(&meta)?)))
    }
}

fn uid() -> u32 {
    rustix::process::getuid().as_raw()
}

fn unavailable<E>(_: E) -> CatalogError {
    CatalogError::Unavailable
}

fn is_owned_regular(meta: &Metadata, write_mask: u32) -> bool {
    meta.is_file() && meta.uid() == uid() && meta.nlink() == 1 && meta.mode() & write_mask == 0
}

fn is_safe_regular(dir: &File, name: &str, write_mask: u32) -> Result<bool> {
    match fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => Ok(fs::FileType::from_raw_mode(stat.st_mode) == fs::FileType::RegularFile
            && stat.st_uid == uid()
            && stat.st_nlink == 1
            && u64::from(stat.st_mode) & u64::from(write_mask) == 0),
        Err(Errno::NOENT) => Ok(false),
        Err(error) => Err(unavailable(error)),
    }
}

fn open_read(parent: &File, name: &str) -> Result<Option<File>> {
    match fs::openat(parent, name, OFlags::RDONLY | NOFOLLOW, Mode::empty()) {
        Ok(fd) => Ok(Some(File::from(fd))),
        Err(Errno::NOENT | Errno::LOOP) => Ok(None),
        Err(error) => Err(unavailable(error)),
    }
}

fn open_dir(parent: &File, name: &OsStr) -> Result<Option<File>> {
    match fs::openat(parent, name, DIRECTORY, Mode::empty()) {
        Ok(fd) => Ok(Some(File::from(fd))),
        Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => Ok(None),
        Err(error) => Err(unavailable(error)),
    }
}

/// Walk from a descriptor for `/`: no path component can redirect through a symlink. System
/// ancestors may be root-owned, but forbidden write access is allowed only on sticky directories.
fn walk(path: &Path, create: bool, write_mask: u32) -> Result<Option<File>> {
    if !roots::clean(path) {
        return Err(CatalogError::Unsafe);
    }
    let mut dir = File::from(fs::open("/", DIRECTORY, Mode::empty()).map_err(unavailable)?);
    for part in path.iter().skip(1) {
        let next = match open_dir(&dir, part)? {
            Some(next) => next,
            None if create => {
                mkdir(&dir, part)?;
                open_dir(&dir, part)?.ok_or(CatalogError::Unsafe)?
            }
            None => return Ok(None),
        };
        let meta = next.metadata().map_err(unavailable)?;
        let trusted_owner = meta.uid() == 0 || meta.uid() == uid();
        if !trusted_owner || (meta.mode() & write_mask != 0 && meta.mode() & 0o1000 == 0) {
            return Ok(None);
        }
        dir = next;
    }
    Ok(Some(dir))
}

/// A recorded working tree is not transcript storage. Explicit owner resumption may use a
/// collaborative owner-controlled checkout, but not an alien/world-writable directory or alias.
pub(super) fn working_directory(recorded: &Path, canonical: &Path) -> Result<bool> {
    let recorded = recorded.components().collect::<std::path::PathBuf>();
    #[cfg(target_os = "macos")]
    let recorded = match recorded.strip_prefix("/var").or_else(|_| recorded.strip_prefix("/tmp")) {
        Ok(suffix) if recorded.starts_with("/var") => Path::new("/private/var").join(suffix),
        Ok(suffix) => Path::new("/private/tmp").join(suffix),
        Err(_) => recorded,
    };
    if recorded != canonical {
        return Ok(false);
    }
    let Some(file) = walk(canonical, false, 0o002)? else { return Ok(false) };
    let meta = file.metadata().map_err(unavailable)?;
    Ok(meta.uid() == uid() && meta.mode() & 0o002 == 0)
}

fn mkdir(parent: &File, name: &OsStr) -> Result<()> {
    match fs::mkdirat(parent, name, PRIVATE_DIR) {
        Ok(()) | Err(Errno::EXIST) => Ok(()),
        Err(error) => Err(unavailable(error)),
    }
}

fn private_dir(file: &File) -> Result<()> {
    let meta = file.metadata().map_err(unavailable)?;
    if meta.uid() != uid() || meta.mode() & 0o077 != 0 {
        return Err(CatalogError::Unsafe);
    }
    Ok(())
}

/// The agent folder's `sessions` directory and the anchor its journals are checked under. OMP
/// follows a `sessions` link (a development profile shares the owner's real one this way), so
/// resolve only that link, owned by this user, once; every open then walks the resolved path
/// without following links and checks it under its own parent like any other root.
pub(super) fn sessions_root(data: &Path) -> Result<Option<(PathBuf, PathBuf)>> {
    let Some(dir) = walk(data, false, 0o022)? else { return Ok(None) };
    let name = OsStr::new("sessions");
    let stat = match fs::statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => stat,
        Err(Errno::NOENT) => return Ok(None),
        Err(error) => return Err(unavailable(error)),
    };
    match fs::FileType::from_raw_mode(stat.st_mode) {
        fs::FileType::Directory => Ok(Some((data.join(name), data.to_path_buf()))),
        fs::FileType::Symlink if stat.st_uid == uid() => {
            let link = fs::readlinkat(&dir, name, Vec::new()).map_err(unavailable)?;
            let target = data.join(OsStr::from_bytes(link.as_bytes()));
            let anchor = target.parent().filter(|_| roots::clean(&target)).map(Path::to_path_buf);
            Ok(anchor.map(|anchor| (target, anchor)))
        }
        _ => Ok(None),
    }
}

pub(super) fn visibility(state: &Path, create: bool) -> Result<Option<File>> {
    let Some(base) = walk(state, false, 0o022)? else {
        if create || state.symlink_metadata().is_ok() {
            return Err(CatalogError::Unsafe);
        }
        return Ok(None);
    };
    private_dir(&base)?;
    let name = OsStr::new(HIDDEN);
    match fs::statat(&base, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => {}
        Err(Errno::NOENT) if create => {
            mkdir(&base, name)?;
            fs::fsync(&base).map_err(unavailable)?;
        }
        Err(Errno::NOENT) => return Ok(None),
        Err(error) => return Err(unavailable(error)),
    }
    let markers = open_dir(&base, name)?.ok_or(CatalogError::Unsafe)?;
    private_dir(&markers)?;
    Ok(Some(markers))
}

pub(super) fn is_hidden(markers: Option<&File>, id: &str) -> Result<bool> {
    let Some(markers) = markers else { return Ok(false) };
    match fs::statat(markers, id, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) if fs::FileType::from_raw_mode(stat.st_mode) == fs::FileType::RegularFile
            && stat.st_uid == uid()
            && stat.st_nlink == 1
            && stat.st_mode & 0o077 == 0
            && stat.st_size == 0 => Ok(true),
        Ok(_) => Err(CatalogError::Unsafe),
        Err(Errno::NOENT) => Ok(false),
        Err(error) => Err(unavailable(error)),
    }
}

pub(super) fn hide(state: &Path, id: &str) -> Result<()> {
    let markers = visibility(state, true)?.ok_or(CatalogError::Unsafe)?;
    match fs::openat(
        &markers,
        id,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | NOFOLLOW,
        PRIVATE_FILE,
    ) {
        Ok(_) => {}
        Err(Errno::EXIST) if is_hidden(Some(&markers), id)? => {}
        Err(error) => return Err(unavailable(error)),
    }
    fs::fsync(&markers).map_err(unavailable)
}

/// v19.1.1+ uses a global sidecar named by session ID, not the transcript's publication lock.
/// Linux POSIX record locks contend with OMP's OFD locks. macOS OMP uses flock.
pub(super) fn owner_lease(owners: Option<&Path>, id: &str) -> Result<File> {
    let owners = owners.ok_or(CatalogError::Held)?;
    let dir = walk(owners, true, 0o022)?.ok_or(CatalogError::Held)?;
    private_dir(&dir)?;
    let name = format!("{id}.lock");
    let file = match fs::openat(
        &dir,
        name.as_str(),
        OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | NOFOLLOW,
        PRIVATE_FILE,
    ) {
        Ok(fd) => File::from(fd),
        Err(Errno::EXIST) if is_safe_regular(&dir, &name, 0o077)? => File::from(
            fs::openat(&dir, name.as_str(), OFlags::RDWR | NOFOLLOW, Mode::empty())
                .map_err(|_| CatalogError::Held)?,
        ),
        Err(_) => return Err(CatalogError::Held),
    };
    if !is_owned_regular(&file.metadata().map_err(unavailable)?, 0o077) {
        return Err(CatalogError::Held);
    }
    #[cfg(target_os = "linux")]
    fs::fcntl_lock(&file, FlockOperation::NonBlockingLockExclusive).map_err(|_| CatalogError::Held)?;
    #[cfg(not(target_os = "linux"))]
    fs::flock(&file, FlockOperation::NonBlockingLockExclusive).map_err(|_| CatalogError::Held)?;
    Ok(file)
}

/// Move the directory entry into a fresh owner-only slot, then compare the moved entry with the
/// retained descriptor before unlinking. An entry substituted between lookup and rename can only
/// be restored, never unlinked. The no-replace rollback cannot overwrite another newly saved file.
pub(super) fn delete(dir: &Directory, name: &str, file: &File, identity: Identity) -> Result<()> {
    if Identity::of(file)? != identity {
        return Err(CatalogError::Changed);
    }
    let token = crate::sys::unique_stem();
    let staging = format!(".cataly-delete-{token}");
    fs::mkdirat(&dir.fd, staging.as_str(), PRIVATE_DIR).map_err(unavailable)?;
    let result = remove_staged(dir, name, &staging, identity);
    if let Err(error) = fs::unlinkat(&dir.fd, staging.as_str(), AtFlags::REMOVEDIR) {
        // A failed rollback can leave the original bytes preserved in the private staging folder.
        crate::log::warn("session removal staging directory retained", &[("error", &error)]);
    }
    result
}

fn remove_staged(dir: &Directory, name: &str, staging: &str, identity: Identity) -> Result<()> {
    let fd = open_dir(&dir.fd, OsStr::new(staging))?.ok_or(CatalogError::Changed)?;
    private_dir(&fd)?;
    let quarantine = Directory { fd, write_mask: dir.write_mask };
    fs::renameat_with(&dir.fd, name, &quarantine.fd, name, RenameFlags::NOREPLACE)
        .map_err(|_| CatalogError::Changed)?;
    let removed = match quarantine.open_journal(name) {
        Ok(Some((file, moved))) if moved.same_payload(identity) => {
            fs::unlinkat(&quarantine.fd, name, AtFlags::empty()).map_err(unavailable)
                .map(|()| drop(file))
        }
        Ok(_) => Err(CatalogError::Changed),
        Err(error) => Err(error),
    };
    if let Err(error) = removed {
        fs::renameat_with(&quarantine.fd, name, &dir.fd, name, RenameFlags::NOREPLACE)
            .map_err(|_| CatalogError::Unavailable)?;
        return Err(error);
    }
    Ok(())
}
