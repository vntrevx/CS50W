//! A new, empty OMP v3 journal. OMP's ordinary fresh launch delays persistence until a turn;
//! creating only its session header lets the protected runtime bind and reopen a zero-turn session.
//! No entries, model metadata or prompts are manufactured. The normal resume handshake must
//! verify the exact identity and accept the configured Lead model before selecting this journal.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use ring::rand::SecureRandom as _;
use serde_json::json;

use crate::omp::transcript::{self, Folder};
use crate::sys::fs;

pub(super) struct Seed {
    pub(super) id: String,
    pub(super) path: PathBuf,
    pub(super) identity: (u64, u64),
    pub(super) header: String,
}

pub(super) async fn create(root: PathBuf, cwd: PathBuf) -> Result<Seed, String> {
    tokio::task::spawn_blocking(move || materialize(&root, &cwd)).await
        .map_err(|e| format!("empty OMP session creation task: {e}"))?
}

fn materialize(root: &Path, cwd: &Path) -> Result<Seed, String> {
    let cwd = cwd.to_str().ok_or("the Lead working directory is not UTF-8")?;
    let mut bytes = [0; 16];
    ring::rand::SystemRandom::new().fill(&mut bytes)
        .map_err(|_| "could not generate an OMP session identity")?;
    let bits = u128::from_be_bytes(bytes);
    // OMP accepts an explicit lowercase UUID; use random RFC 9562 version 4.
    let id = format!("{:08x}-{:04x}-4{:03x}-{:04x}-{:012x}",
        bits >> 96, (bits >> 80) & 0xffff, (bits >> 64) & 0xfff,
        ((bits >> 48) & 0x3fff) | 0x8000, bits & 0xffff_ffff_ffff);
    let timestamp = format!("{:.3}", jiff::Timestamp::now());
    // OMP replaces the colons and decimal point in the ISO timestamp for the file name.
    let stamp = timestamp.replace([':', '.'], "-");
    let name = format!("{stamp}_{id}.jsonl");
    // The dependency's timestamp formatting is a contract with OMP's file naming; refuse to
    // write a journal the catalog and exact resume could not identify.
    if transcript::session_file_id(&name) != Some(id.as_str()) {
        return Err("the generated OMP session file name is not a native identity".into());
    }
    let path = root.join(name);
    let header = json!({"type":"session", "version":3, "id":id, "timestamp":timestamp, "cwd":cwd});
    let header = format!("{header}\n");
    fs::create_atomic(&path, header.as_bytes()).map_err(|e| e.to_string())?;
    // A journal OMP could not open exactly must fail before the running Lead is stopped for it.
    transcript::exact(&path, root, &id, &Folder::Exactly(cwd.into()))
        .map_err(|e| format!("the empty OMP journal could not be verified: {e}"))?
        .ok_or("the empty OMP journal did not verify for an exact resume")?;
    let file = path.symlink_metadata().map_err(|e| e.to_string())?;
    Ok(Seed { id, path, identity: (file.dev(), file.ino()), header })
}
