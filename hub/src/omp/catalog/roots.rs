//! Native OMP stores a project's top-level journals in a single encoded cwd bucket. Read the
//! active location and its known migration aliases without asking OMP to migrate any of them.

use std::ffi::OsString;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::Instant;

use ring::digest::{SHA256, digest};

use super::{CatalogError, Directory, Result};

const PROJECT_ENTRIES: usize = 512;

#[derive(Clone)]
pub(super) struct Profile {
    pub(super) data: Option<PathBuf>,
    pub(super) owners: Option<PathBuf>,
    pub(super) legacy_owners: Option<PathBuf>,
    pub(super) native_lease_scope: bool,
    pub(super) home: Option<PathBuf>,
    pub(super) temp: PathBuf,
}

impl Profile {
    pub(super) fn from_env() -> Self {
        Self::with_env(|key| std::env::var_os(key), std::env::temp_dir())
    }

    pub(super) fn with_env(lookup: impl Fn(&str) -> Option<OsString>, temp: PathBuf) -> Self {
        let home = lookup("HOME").map(PathBuf::from).filter(|p| clean(p));
        let config = lookup("PI_CONFIG_DIR")
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| ".omp".into());
        let config = Path::new(&config);
        let base = home.as_ref().map(|p| p.join(config)).filter(|p| {
            !config.is_absolute()
                && config.components().all(|c| matches!(c, Component::Normal(_)))
                && clean(p)
        });
        let xdg_state = xdg_root(&lookup, "XDG_STATE_HOME", None);
        let legacy = base.as_ref().map(|p| p.join("run/session-owners"));
        let owners = xdg_state
            .as_ref()
            .map(|p| p.join("run/session-owners"))
            .or_else(|| legacy.clone());
        let legacy_owners = legacy.filter(|p| Some(p) != owners.as_ref());
        let profile = lookup("OMP_PROFILE").or_else(|| lookup("PI_PROFILE"));
        let data = match checked_profile(profile.as_ref()) {
            Ok(profile) => {
                let default = base.as_ref().map(|p| agent(p, profile));
                let inherited = lookup("PI_PROFILE");
                let inherited_dir = checked_profile(inherited.as_ref())
                    .ok()
                    .flatten()
                    .zip(base.as_ref())
                    .map(|(name, p)| agent(p, Some(name)));
                let override_dir = if profile.is_none() {
                    lookup("PI_CODING_AGENT_DIR")
                        .filter(|p| !p.is_empty())
                        .map(PathBuf::from)
                        .filter(|p| Some(p) != inherited_dir.as_ref())
                } else {
                    None
                };
                match override_dir {
                    Some(path) if Some(&path) != default.as_ref() => Some(path),
                    _ => xdg_root(&lookup, "XDG_DATA_HOME", profile).or(default),
                }
                .filter(|p| clean(p))
            }
            Err(()) => None,
        };
        // A profile directory external to HOME can be shared with a process whose HOME fallback
        // selects a different lease directory. A previously initialized shared XDG app root is
        // the explicit common authority for that deployment; merely setting XDG_STATE_HOME is not.
        let native_lease_scope = xdg_state.is_some()
            || data.as_ref().zip(home.as_ref()).is_some_and(|(data, home)| data.starts_with(home));
        Self { data, owners, legacy_owners, native_lease_scope, home, temp }
    }

    pub(super) fn roots(&self, state: &Path, due: Instant) -> Result<Vec<Root>> {
        if !clean(state) {
            return Err(CatalogError::Unsafe);
        }
        let mut roots = vec![Root {
            path: state.join("sessions/lead"),
            anchor: state.to_path_buf(),
            hosted: true,
        }];
        let Some(data) = &self.data else { return Ok(roots) };
        let Some((sessions, anchor)) = super::files::sessions_root(data)? else { return Ok(roots) };
        let Some(dir) = Directory::open(&sessions, &anchor)? else { return Ok(roots) };
        for (index, entry) in dir.entries()?.enumerate() {
            if index == PROJECT_ENTRIES || Instant::now() >= due {
                return Err(CatalogError::Limit);
            }
            let bucket = entry?;
            if !bucket.starts_with('-')
                && !["home-", "tmp-", "abs-"].iter().any(|prefix| bucket.starts_with(prefix))
            {
                continue;
            }
            let path = sessions.join(&bucket);
            if !path.starts_with(state) {
                roots.push(Root { path, anchor: anchor.clone(), hosted: false });
            }
        }
        Ok(roots)
    }

    pub(super) fn buckets(&self, cwd: &Path, configured: &Path) -> Vec<String> {
        let Some(cwd_text) = cwd.to_str() else {
            return Vec::new();
        };
        let full = |p: &str| format!("--{}--", encode(p.strip_prefix('/').unwrap_or(p)));
        let home = self.home.as_deref().and_then(|p| relative(p, cwd));
        let temp = relative(&self.temp, cwd);
        let mut keys = Vec::from([full(cwd_text)]);
        if let Some(configured) = configured.to_str() {
            keys.push(full(configured));
        }
        if let Some(home) = home {
            keys.push(format!("-{}", encode(home)));
            keys.push(hashed(cwd_text, "home"));
        }
        if let Some(temp) = temp {
            keys.push(if temp.is_empty() {
                "-tmp".into()
            } else {
                format!("-tmp-{}", encode(temp))
            });
            keys.push(hashed(cwd_text, "tmp"));
        }
        if home.is_none() && temp.is_none() {
            keys.push(hashed(cwd_text, "abs"));
        }
        keys.sort_unstable();
        keys.dedup();
        keys
    }
}

pub(super) struct Root {
    pub(super) path: PathBuf,
    pub(super) anchor: PathBuf,
    pub(super) hosted: bool,
}

impl Root {
    pub(super) fn verified_cwd(&self, profile: &Profile, recorded: &Path) -> Result<Option<PathBuf>> {
        let Some(cwd) = directory_cwd(recorded)? else { return Ok(None) };
        if self.hosted
            || self.path.file_name().is_some_and(|name| {
                profile.buckets(&cwd, recorded).iter().any(|key| std::ffi::OsStr::new(key) == name)
            })
        {
            Ok(Some(cwd))
        } else {
            Ok(None)
        }
    }
}

fn directory_cwd(path: &Path) -> Result<Option<PathBuf>> {
    if !clean(path) {
        return Ok(None);
    }
    match fs::canonicalize(path) {
        Ok(path) => Ok(Some(path)),
        Err(error) if matches!(error.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory | std::io::ErrorKind::PermissionDenied) => {
            // The journal remains inspectable if a checkout was moved, deleted or lost access.
            Ok(Some(path.components().collect()))
        }
        Err(_) => Err(CatalogError::Unavailable),
    }
}

pub(super) fn clean(path: &Path) -> bool {
    path.is_absolute()
        && path.to_str().is_some_and(|text| {
            !text.chars().any(char::is_control)
                && !text.split('/').any(|part| matches!(part, "." | ".."))
        })
}

fn relative<'a>(from: &Path, cwd: &'a Path) -> Option<&'a str> {
    let from = fs::canonicalize(from).ok()?;
    let relative = cwd.strip_prefix(from).ok()?.to_str()?;
    (!relative.starts_with("..")).then_some(relative)
}

fn encode(path: &str) -> String {
    path.replace(['/', '\\', ':'], "-")
}

fn hashed(cwd: &str, scope: &str) -> String {
    use std::fmt::Write as _;

    let basename = cwd.rsplit('/').next().unwrap_or_default();
    let mut readable = String::new();
    let mut separator = false;
    for ch in basename.chars() {
        let plain = ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-');
        if plain {
            readable.push(ch);
        } else if !separator {
            readable.push('-');
        }
        separator = !plain;
    }
    let readable = readable.trim_matches('-');
    let suffix = readable.get(readable.len().saturating_sub(80)..).unwrap_or_default();
    let label = if suffix.is_empty() { "project" } else { suffix };
    let mut key = format!("{scope}-{label}-");
    for b in digest(&SHA256, cwd.replace('\\', "/").as_bytes()).as_ref() {
        // Formatting into a String cannot fail.
        if write!(key, "{b:02x}").is_err() {
            return String::new();
        }
    }
    key
}

fn checked_profile(input: Option<&OsString>) -> std::result::Result<Option<&str>, ()> {
    let Some(input) = input else { return Ok(None) };
    let value = input.to_str().ok_or(())?.trim();
    if value.is_empty() || value == "default" {
        return Ok(None);
    }
    let lower_alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let reserved = value.split('.').next().unwrap_or_default();
    let device = matches!(reserved, "con" | "prn" | "aux" | "nul")
        || reserved.len() == 4
            && reserved.as_bytes().last().is_some_and(u8::is_ascii_digit)
            && (reserved.starts_with("com") || reserved.starts_with("lpt"));
    if device
        || value.ends_with('.')
        || value.len() > 64
        || !value.bytes().next().is_some_and(lower_alnum)
        || !value.bytes().all(|b| lower_alnum(b) || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(());
    }
    Ok(Some(value))
}

fn agent(base: &Path, profile: Option<&str>) -> PathBuf {
    match profile {
        Some(name) => base.join("profiles").join(name).join("agent"),
        None => base.join("agent"),
    }
}

fn xdg_root(
    lookup: &impl Fn(&str) -> Option<OsString>,
    key: &str,
    profile: Option<&str>,
) -> Option<PathBuf> {
    let path = PathBuf::from(lookup(key)?);
    if !clean(&path) {
        return None;
    }
    let root = path.join("omp");
    let root = match profile {
        Some(name) => root.join("profiles").join(name),
        None => root,
    };
    // OMP switches to XDG once the app/profile root exists (independent per category).
    // Use the existence only to select the root; actual traversal rejects unsafe components.
    root.exists().then_some(root)
}
