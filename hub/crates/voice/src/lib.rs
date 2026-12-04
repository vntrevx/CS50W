//! Cataly voice calls (`DESIGN.md` 5.2): the owner's browser microphone and speaker as 24 kHz
//! mono PCM, pacing, a realtime model session over WebSocket or WebRTC behind one
//! [`link::RealtimeLink`] seam, the usage ledger with hard caps, and the playback-proof queue for
//! lead replies.
//!
//! The crate reaches the hub only through [`VoiceHost`]; the hub implements it. Everything here is
//! compiled only in builds with the `voice` feature of `cataly`.

mod audio;
// The root crate's base64 file, compiled here too: one encoder and one strict decoder.
#[path = "../../../src/sys/base64.rs"]
mod b64;
mod call;
mod host;
pub mod ledger;
pub mod link;
mod opus;
mod pace;
mod playback;
mod session;
pub mod settings;
mod text;
mod tools;

pub use call::{CallAudio, Control, Presence, VoiceStatus, run};
pub use host::{Io, LedgerError, Passed, Posted, Reply, StatusPart, StatusRead, VoiceHost};
pub use ledger::{Caps, Day, Spend};
pub use settings::{Prices, Settings, Transport};
pub use tools::REPORT_MAX;

/// Bytes of one second of provider audio.
pub const MODEL_BYTES_PER_SECOND: usize = 48_000;
