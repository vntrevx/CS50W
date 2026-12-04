//! The workspace and new-output condition a browser lane may use. Neither accepts a client CWD,
//! Git ref, command, URL or content to read from the file.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rustix::fs::{AtFlags, FileType, Mode, OFlags, openat, statat};
use rustix::io::Errno;
use serde_json::json;

use super::git::git;
use super::record::Worktree;
use crate::config::Config;
use crate::worker::{Place, link};

const GIT_LIMIT: Duration = Duration::from_secs(10);

pub(crate) fn valid_file(path: &str) -> bool {
    path.len() <= 1024
        && !path.contains(|ch: char| ch == '\\' || ch.is_control())
        && path
            .split('/')
            .all(|part| !matches!(part, "" | "." | "..") && !part.eq_ignore_ascii_case(".git"))
}

/// Walk with directory descriptors and no following symlinks, including in the workspace root.
/// The final stat is metadata only; it cannot open a device, FIFO, symlink or private file.
fn local_file(cwd: &Path, path: &str) -> Result<bool, String> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut dir = rustix::fs::open("/", flags, Mode::empty()).map_err(|e| e.to_string())?;
    for part in cwd.iter().skip(1) {
        dir = openat(&dir, part, flags, Mode::empty())
            .map_err(|_| "the workspace is no longer its recorded directory".to_string())?;
    }
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            return match statat(&dir, part, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat) if FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile => {
                    Ok(true)
                }
                Ok(_) => Err("workspace output is not a regular file".into()),
                Err(Errno::NOENT) => Ok(false),
                Err(e) => Err(format!("workspace output metadata is unavailable: {e}")),
            };
        }
        dir = match openat(&dir, part, flags, Mode::empty()) {
            Ok(next) => next,
            Err(Errno::NOENT) => return Ok(false),
            Err(_) => return Err("workspace output parent is not a real directory".into()),
        };
    }
    Err("workspace output path is empty".into())
}

pub(super) async fn file_exists(place: &Place, cwd: &Path, path: &str) -> Result<bool, String> {
    if !cwd.is_absolute() || !valid_file(path) {
        return Err("invalid workspace output location".into());
    }
    match place {
        Place::Local => local_file(cwd, path),
        Place::Worker(name) => {
            let joined = cwd.join(path);
            let stat = link::connect(name)
                .await?
                .call(
                    crate::worker::method::STAT,
                    json!({"path": joined}),
                    GIT_LIMIT,
                )
                .await
                .map_err(|_| {
                    "workspace output metadata is unavailable on the worker".to_string()
                })?;
            match stat["exists"].as_bool() {
                Some(false) => Ok(false),
                Some(true)
                    if stat["kind"] == "file"
                        && stat["real"]
                            .as_str()
                            .is_some_and(|p| Path::new(p) == joined) =>
                {
                    Ok(true)
                }
                _ => Err("workspace output is not a regular file at its recorded path".into()),
            }
        }
    }
}

/// Resolve the configured checkout and pin a real Git commit before requesting a new worktree.
pub(crate) async fn plan(
    config: &Config,
    state: &Path,
    key: &str,
    repo: Option<&str>,
    worker: Option<&str>,
    output: &str,
) -> Result<(PathBuf, Option<Worktree>), String> {
    let worker = worker
        .map(|name| {
            config
                .workers
                .get(name)
                .ok_or("no configured worker by that name")
        })
        .transpose()?;
    let configured = match repo {
        Some(name) => config
            .lanes
            .repos
            .get(name)
            .ok_or("no configured repository by that name")?,
        None if worker.is_none() => config
            .lanes
            .cwd
            .as_ref()
            .ok_or("configure [lanes].cwd or choose a named repository")?,
        None => return Err("a worker lane needs a named repository".into()),
    };
    let cwd = configured
        .canonicalize()
        .map_err(|_| "configured workspace is unavailable")?;
    if !cwd.is_dir() || cwd.to_str().is_none() {
        return Err("configured workspace is not a UTF-8 directory".into());
    }
    let (is_checkout, root) = git(
        &Place::Local,
        &cwd,
        &["rev-parse", "--show-toplevel"],
        GIT_LIMIT,
    )
    .await?;
    if !is_checkout {
        let git_entry = cwd.join(".git").symlink_metadata();
        if repo.is_some()
            || !matches!(git_entry, Err(e) if e.kind() == std::io::ErrorKind::NotFound)
        {
            return Err("configured repository is not a usable Git checkout".into());
        }
        if file_exists(&Place::Local, &cwd, output).await? {
            return Err("the completion file already exists in the workspace".into());
        }
        return Ok((cwd, None));
    }
    if Path::new(root.trim_end_matches('\n')) != cwd {
        return Err("the configured workspace must be the root of its Git checkout".into());
    }
    let remote_origin_sha256 = if let Some(worker) = worker {
        let (ok, url) = git(
            &Place::Local,
            &cwd,
            &["remote", "get-url", "origin"],
            GIT_LIMIT,
        )
        .await?;
        let origin = ok
            .then(|| crate::config::workers::normalise_origin(&url))
            .flatten();
        let Some(origin) = origin else {
            return Err("the configured repository has no usable Git origin for the worker".into());
        };
        if !worker.repos.is_empty() && !worker.repos.contains(&origin) {
            return Err("the configured worker is not assigned this repository".into());
        }
        Some(crate::config::sha256_hex(url.trim().as_bytes()))
    } else {
        None
    };
    let (ok, commit) = git(
        &Place::Local,
        &cwd,
        &["rev-parse", "--verify", "HEAD^{commit}"],
        GIT_LIMIT,
    )
    .await?;
    let commit = commit.trim();
    if !ok || !matches!(commit.len(), 40 | 64) || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("the configured checkout has no usable HEAD commit".into());
    }
    new_at_base(&cwd, commit, output).await?;
    let path = state.join("web-lane-worktrees").join(key);
    let path = path
        .to_str()
        .ok_or("the worktree root is not UTF-8")?
        .to_string();
    Ok((
        cwd,
        Some(Worktree {
            path,
            branch: format!("cataly/web-{}", crate::config::sha256_hex(key.as_bytes())),
            base: commit.to_string(),
            remote_origin_sha256,
        }),
    ))
}

/// Git's literal tree entries expose whether the target exists or one of its parents is a tracked
/// non-directory, without accessing the worktree or trusting a filename as a pathspec expression.
async fn new_at_base(cwd: &Path, commit: &str, output: &str) -> Result<(), String> {
    let mut args = vec!["--literal-pathspecs", "ls-tree", "-z", commit, "--", output];
    args.extend(
        output
            .match_indices('/')
            .filter_map(|(i, _)| output.get(..i)),
    );
    let (ok, entries) = git(&Place::Local, cwd, &args, GIT_LIMIT).await?;
    if !ok {
        return Err("could not check the completion file at the checkout's base".into());
    }
    for row in entries.split_terminator('\0') {
        let Some((metadata, path)) = row.split_once('\t') else {
            return Err("could not read the checkout's base tree".into());
        };
        if path == output || !metadata.starts_with("040000 tree ") {
            return Err("the completion file must be new, with no non-directory parents at the checkout's base".into());
        }
    }
    Ok(())
}
