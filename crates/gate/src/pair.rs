//! Pairing tokens. `gate pair` issues a token once; the gate keeps only its SHA-256, one hex
//! digest per line in a 0600 file, and re-reads that file on every connection so deleting a line
//! revokes that phone.

use std::ffi::OsString;
use std::fs::{DirBuilder, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// `$XDG_STATE_HOME/cs50w/tokens`, else `~/.local/state/cs50w/tokens`.
pub fn tokens_path(get: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let absolute = |key: &str| get(key).map(PathBuf::from).filter(|p| p.is_absolute());
    let state = absolute("XDG_STATE_HOME")
        .or_else(|| absolute("HOME").map(|home| home.join(".local").join("state")))?;
    Some(state.join("cs50w").join("tokens"))
}

/// Creates a token, records its digest in `path`, and returns the token.
pub fn issue(path: &Path) -> io::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    let token = hex::encode(bytes);
    if let Some(dir) = path.parent() {
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)?;
    writeln!(file, "{}", digest(&token))?;
    Ok(token)
}

/// Whether `token` was issued and not revoked. A missing file means no phone is paired.
pub fn verify(path: &Path, token: &str) -> io::Result<bool> {
    let recorded = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    let wanted = digest(token);
    Ok(recorded.lines().any(|line| line.trim() == wanted))
}

fn digest(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issued_tokens_verify_and_others_do_not() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("state").join("tokens");
        assert!(!verify(&path, "nothing issued")?);
        let first = issue(&path)?;
        let second = issue(&path)?;
        assert_ne!(first, second);
        assert!(verify(&path, &first)? && verify(&path, &second)?);
        assert!(!verify(&path, "deadbeef")?);
        let text = std::fs::read_to_string(&path)?;
        assert!(!text.contains(&first), "only digests are stored");
        assert_eq!(
            std::fs::metadata(&path)?.permissions().mode() & 0o777,
            0o600
        );
        Ok(())
    }

    #[test]
    fn tokens_path_prefers_xdg_state() {
        let env = |pairs: &'static [(&str, &str)]| {
            move |key: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| OsString::from(v))
            }
        };
        assert_eq!(
            tokens_path(env(&[("XDG_STATE_HOME", "/s"), ("HOME", "/h")])),
            Some(PathBuf::from("/s/cs50w/tokens"))
        );
        assert_eq!(
            tokens_path(env(&[("HOME", "/h")])),
            Some(PathBuf::from("/h/.local/state/cs50w/tokens"))
        );
        assert_eq!(tokens_path(env(&[])), None);
    }

    use std::os::unix::fs::PermissionsExt;
}
