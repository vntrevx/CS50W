//! Local OMP sessions admitted by an opaque journal identity, never by a client path.

mod files;
mod history;
mod projection;
mod roots;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::File;
use std::os::unix::fs::FileExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::sync::Semaphore;

use self::files::{Directory, Identity};
pub(crate) use self::history::History;
use super::transcript::session_file_id;

const SCAN_ENTRIES: usize = 4096;
const SCAN_HEADER_BYTES: u64 = 8 * 1024 * 1024;
const PAGE_ENTRIES: usize = 40;
const SCAN_TIME: Duration = Duration::from_secs(2);
static READERS: Semaphore = Semaphore::const_new(4);
// POSIX locks are process-associated. This also serializes catalog mutations after request cancellation.
static WRITERS: Semaphore = Semaphore::const_new(1);

type Result<T, E = CatalogError> = std::result::Result<T, E>;

/// Client-safe catalog failures: filesystem paths, text and other journal data stay on the server.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CatalogError {
    NotFound,
    Confirmation,
    Changed,
    WorkingDirectory,
    Unsafe,
    Held,
    LeaseScope,
    Limit,
    Busy,
    Unavailable,
}

impl fmt::Display for CatalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotFound => "OMP session not found",
            Self::Confirmation => "permanent removal requires the exact OMP session ID",
            Self::Changed => "OMP session changed; permanent removal refused",
            Self::WorkingDirectory => "the recorded OMP working directory is not safe to open",
            Self::Unsafe => "OMP session is not safe to use",
            Self::Held => "OMP session ownership lease is held or unavailable",
            Self::LeaseScope => "OMP session ownership cannot be verified for this shared profile; hide it instead",
            Self::Limit => "OMP session catalog exceeds its bounded scan or list limit",
            Self::Busy => "OMP session catalog is busy",
            Self::Unavailable => "OMP session catalog is unavailable",
        })
    }
}

impl std::error::Error for CatalogError {}

/// The only session facts included in a browser listing.
#[derive(Debug, Serialize)]
pub(crate) struct SessionSummary {
    pub(crate) id: String,
    pub(crate) title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) project: Option<String>,
}

/// A bounded recent-first page; `next` is the opaque ID to pass as the next `before`.
#[derive(Debug, Serialize)]
pub(crate) struct SessionPage {
    pub(crate) sessions: Vec<SessionSummary>,
    pub(crate) next: Option<String>,
}

/// Exact resume coordinates obtained from a verified local journal.
#[derive(Debug)]
pub(crate) struct SessionTarget {
    pub(crate) id: String,
    pub(crate) path: PathBuf,
    pub(crate) root: PathBuf,
    recorded_cwd: PathBuf,
    pub(crate) cwd: PathBuf,
    hosted: bool,
    directory: (u64, u64),
    identity: Identity,
}

impl SessionTarget {
    pub(crate) const fn is_hosted(&self) -> bool {
        self.hosted
    }

    /// Revalidate a browser selection without treating filesystem-path equality as identity.
    pub(crate) fn same_journal(&self, other: &Self) -> bool {
        self.id == other.id
            && self.path == other.path
            && self.root == other.root
            && self.cwd == other.cwd
            && self.directory == other.directory
            && self.identity.same_file(other.identity)
    }

    /// A saved-model preflight remains valid only for the exact journal revision it inspected.
    pub(crate) fn same_revision(&self, other: &Self) -> bool {
        self.same_journal(other) && self.identity == other.identity
    }
}

/// A single-use deletion ticket sealed to the opened file and directory, not just its name.
#[derive(Debug)]
pub(crate) struct DeleteTarget {
    candidate: Candidate,
    file: File,
}

impl DeleteTarget {
    /// A failed launch may discard only the exact empty seed it wrote, never a journal OMP has
    /// already changed. Compare the receipt to the ticket's open file instead of reopening a path.
    pub(crate) fn matches_seed(&self, path: &Path, identity: (u64, u64), bytes: &[u8]) -> bool {
        let expected = self.candidate.target.identity;
        if bytes.is_empty()
            || bytes.len() > 64 * 1024
            || self.candidate.target.path != path
            || expected.inode() != identity
            || Identity::of(&self.file) != Ok(expected)
        {
            return false;
        }
        let Ok(end) = u64::try_from(bytes.len()) else { return false };
        let mut actual = vec![0; bytes.len()];
        self.file.read_exact_at(&mut actual, 0).is_ok()
            && actual == bytes
            && matches!(self.file.read_at(&mut [0], end), Ok(0))
            && Identity::of(&self.file) == Ok(expected)
    }
}

#[derive(Debug)]
struct Candidate {
    target: SessionTarget,
    anchor: PathBuf,
    title: Option<String>,
}

/// A view rooted at the hub's configured Lead cwd and current OMP profile.
#[derive(Clone)]
pub(crate) struct Catalog {
    state: PathBuf,
    lead: PathBuf,
    profile: roots::Profile,
}

impl Catalog {
    pub(crate) fn new(state_dir: &Path, lead_cwd: &Path) -> Self {
        Self {
            state: state_dir.to_path_buf(),
            lead: lead_cwd.to_path_buf(),
            profile: roots::Profile::from_env(),
        }
    }

    pub(crate) async fn list(&self, before: Option<&str>) -> Result<SessionPage> {
        let before = before.map(checked_id).transpose()?;
        self.run(false, move |this| {
            let hidden = files::visibility(&this.state, false)?;
            let mut listed = this.scan(None)?;
            listed.sort_unstable_by(|a, b| b.target.path.file_name().cmp(&a.target.path.file_name()));
            let mut after_cursor = before.is_none();
            let mut sessions: Vec<SessionSummary> = Vec::new();
            let mut next = None;
            for candidate in listed {
                let target = candidate.target;
                if !after_cursor {
                    after_cursor = before.as_deref() == Some(target.id.as_str());
                    continue;
                }
                if files::is_hidden(hidden.as_ref(), &target.id)? {
                    continue;
                }
                if sessions.len() == PAGE_ENTRIES {
                    next = sessions.last().map(|row| row.id.clone());
                    break;
                }
                let project = if target.is_hosted() && target.cwd == this.lead {
                    None
                } else {
                    target.cwd.file_name().and_then(std::ffi::OsStr::to_str)
                        .and_then(projection::label)
                };
                let title = candidate.title.unwrap_or_else(|| fallback_title(&target));
                sessions.push(SessionSummary {
                    id: target.id,
                    title,
                    project,
                });
            }
            if !after_cursor {
                return Err(CatalogError::NotFound);
            }
            Ok(SessionPage { sessions, next })
        })
        .await
    }

    pub(crate) async fn resolve(&self, id: &str) -> Result<SessionTarget> {
        let id = checked_id(id)?;
        self.run(false, move |this| {
            let target = this.lookup(&id, false)?.target;
            if !files::working_directory(&target.recorded_cwd, &target.cwd)? {
                return Err(CatalogError::WorkingDirectory);
            }
            Ok(target)
        })
        .await
    }

    pub(crate) async fn history(&self, id: &str) -> Result<History> {
        let id = checked_id(id)?;
        self.run(false, move |this| {
            let candidate = this.lookup(&id, false)?;
            let (_, _, mut file) = this.reopen(&candidate, false)?;
            history::read(&mut file, &id)
        })
        .await
    }

    pub(crate) async fn hide(&self, id: &str) -> Result<()> {
        let id = checked_id(id)?;
        self.run(true, move |this| {
            this.lookup(&id, true)?;
            files::hide(&this.state, &id)
        })
        .await
    }

    /// Exact ID confirmation comes from the caller; hidden journals remain eligible for removal.
    pub(crate) async fn delete_target(&self, id: &str, confirm: &str) -> Result<DeleteTarget> {
        if id != confirm {
            return Err(CatalogError::Confirmation);
        }
        let id = checked_id(id)?;
        self.run(false, move |this| {
            let candidate = this.lookup(&id, true)?;
            if !candidate.target.is_hosted() && !this.profile.native_lease_scope {
                return Err(CatalogError::LeaseScope);
            }
            let (_, _, file) = this.reopen(&candidate, true)?;
            Ok(DeleteTarget { candidate, file })
        })
        .await
    }

    /// Must be called under the Lead mutation fence after checking active state and OMP's lease
    /// probe. The native owner lock also fences OMP claims across the final check and unlink.
    pub(crate) async fn delete(&self, target: DeleteTarget) -> Result<()> {
        self.run(true, move |this| {
            let DeleteTarget { candidate, file } = target;
            let id = &candidate.target.id;
            if !candidate.target.is_hosted() && !this.profile.native_lease_scope {
                return Err(CatalogError::LeaseScope);
            }
            let _lease = files::owner_lease(this.profile.owners.as_deref(), id)?;
            // A process started before XDG migration can still hold the known HOME lease.
            let _legacy_lease = this.profile.legacy_owners.as_deref()
                .map(|dir| files::owner_lease(Some(dir), id))
                .transpose()?;
            let current = this.lookup(id, true)?;
            if !current.target.same_journal(&candidate.target)
                || current.target.identity != candidate.target.identity
                || Identity::of(&file)? != current.target.identity
            {
                return Err(CatalogError::Changed);
            }
            let (dir, name, opened) = this.reopen(&candidate, true)?;
            files::delete(&dir, &name, &opened, candidate.target.identity)
        })
        .await
    }

    async fn run<T: Send + 'static>(
        &self,
        mutation: bool,
        operation: impl FnOnce(Self) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let slots = if mutation { &WRITERS } else { &READERS };
        let permit = slots.try_acquire().map_err(|_| CatalogError::Busy)?;
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            operation(this)
        })
        .await
        .map_err(|_| CatalogError::Unavailable)?
    }

    fn lookup(&self, id: &str, hidden: bool) -> Result<Candidate> {
        if !hidden && files::is_hidden(files::visibility(&self.state, false)?.as_ref(), id)? {
            return Err(CatalogError::NotFound);
        }
        self.scan(Some(id))?
            .pop()
            .ok_or(CatalogError::NotFound)
    }

    fn scan(&self, requested: Option<&str>) -> Result<Vec<Candidate>> {
        let due = Instant::now() + SCAN_TIME;
        let mut remaining = SCAN_ENTRIES;
        let mut header_budget = SCAN_HEADER_BYTES;
        let mut found = HashMap::new();
        let mut duplicates = HashSet::new();
        for root in self.profile.roots(&self.state, due)? {
            let Some(dir) = Directory::open(&root.path, &root.anchor)? else {
                continue;
            };
            for name in dir.entries()? {
                if remaining == 0 || Instant::now() >= due {
                    return Err(CatalogError::Limit);
                }
                remaining -= 1;
                let name = name?;
                let Some(id) = session_file_id(&name).filter(|id| valid_id(id)) else {
                    continue;
                };
                if requested.is_some_and(|only| only != id) {
                    continue;
                }
                // Count matching names even when that entry turns out to be unsafe or malformed.
                if !duplicates.insert(id.to_owned()) {
                    found.insert(id.to_owned(), None);
                    continue;
                }
                let Some((file, identity)) = dir.open_journal(&name)? else {
                    continue;
                };
                let Some(header) = history::header(&file, id, &mut header_budget)? else {
                    continue;
                };
                let Some(cwd) = root.verified_cwd(&self.profile, &header.cwd)? else {
                    continue;
                };
                if !root.hosted && cwd.starts_with(&self.state) {
                    continue;
                }
                if header.has_parent {
                    continue;
                }
                let candidate = Candidate {
                    target: SessionTarget {
                        id: id.to_owned(),
                        path: root.path.join(&name),
                        root: root.path.clone(),
                        cwd,
                        recorded_cwd: header.cwd,
                        hosted: root.hosted,
                        identity,
                        directory: dir.identity()?,
                    },
                    anchor: root.anchor.clone(),
                    title: header.title,
                };
                found.insert(id.to_owned(), Some(candidate));
            }
        }
        Ok(found.into_values().flatten().collect())
    }

    fn reopen(&self, candidate: &Candidate, unchanged: bool) -> Result<(Directory, String, File)> {
        let dir = Directory::open(&candidate.target.root, &candidate.anchor)?
            .ok_or(CatalogError::Changed)?;
        let name = candidate
            .target
            .path
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .ok_or(CatalogError::Unsafe)?;
        let (file, info) = dir.open_journal(name)?.ok_or(CatalogError::Changed)?;
        if candidate.target.directory != dir.identity()?
            || !info.same_file(candidate.target.identity)
            || (unchanged && info != candidate.target.identity)
        {
            return Err(CatalogError::Changed);
        }
        Ok((dir, name.to_owned(), file))
    }
}

fn fallback_title(target: &SessionTarget) -> String {
    let stamp = target.path.file_name().and_then(std::ffi::OsStr::to_str).unwrap_or_default();
    let date = stamp.get(..10).unwrap_or_default();
    let hour = stamp.get(11..13).unwrap_or_default();
    let minute = stamp.get(14..16).unwrap_or_default();
    let suffix = target.id.get(30..).unwrap_or_default();
    format!("{date} {hour}:{minute} UTC · {suffix}")
}

/// OMP's lowercase UUID identity, not a generated path, URL, or abbreviated file selector.
pub(crate) fn valid_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte),
        })
}

fn checked_id(id: &str) -> Result<String> {
    valid_id(id)
        .then(|| id.to_owned())
        .ok_or(CatalogError::NotFound)
}
