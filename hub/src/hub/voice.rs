//! The supervised voice task (`DESIGN.md` 5.2): it runs a call while the config holds valid voice
//! settings and the provider key reads, and stays off naming the field otherwise. The owner's
//! browser is the call's microphone and speaker: `voice.join` attaches it, `voice.audio` carries
//! its microphone in and the call's playback out, and `voice.leave` or silence detaches it. A paid
//! session opens only while a browser is attached, so nothing starts without the owner's join.
//! It also answers `cataly voice status`, `restart`, `reply` and the browser's `voice.notes`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use cataly_voice::{Control, VoiceHost as _, VoiceStatus};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc, watch};

use crate::config::Config;
use crate::config::voice::{VoiceConfig, VoiceOn};
use crate::host::Runtime;
use crate::host::voice::HubVoice;
use crate::log;
use crate::sys::base64;

/// A call winds down (accounting and summary) within this long after it is told to stop.
const WIND_DOWN: Duration = Duration::from_secs(90);
/// Provider audio rate of the browser's PCM both ways (24 kHz mono, 16-bit little-endian).
const SAMPLE_RATE: u32 = 24_000;
/// One 20 ms frame of browser PCM, in samples and bytes.
const FRAME_SAMPLES: usize = 480;
const FRAME_BYTES: usize = FRAME_SAMPLES * 2;
/// Most microphone PCM in one `voice.audio`: 1 s.
const AUDIO_IN_MAX: usize = 48_000;
/// Playback frames queued for the browser: 2 s. One `voice.audio` reply carries at most this.
const PLAY_FRAMES: usize = 100;
/// Microphone frames queued towards the call: 5 s.
const OWNER_FRAMES: usize = 250;
/// A browser that sends no audio for this long is detached; the call closes its session.
const IDLE: Duration = Duration::from_secs(5);
/// Longest browser call ID.
const CALL_ID_MAX: usize = 64;

/// Where voice stands, for `cataly voice status`.
#[derive(Debug, Clone)]
struct State {
    state: &'static str,
    reason: Option<String>,
}

/// The owner's attached browser.
struct Browser {
    id: String,
    /// When its last audio arrived.
    last: Instant,
    /// The newest sequence number taken; an older or repeated one is not fed again.
    seq: Option<u64>,
    /// The playback clear count it was last told; a change tells it to flush.
    cleared: u64,
}

/// The running call's audio side as the browser methods reach it.
struct Line {
    owner: mpsc::Sender<Vec<i16>>,
    play: mpsc::Receiver<Vec<i16>>,
    presence: watch::Sender<bool>,
    status: watch::Receiver<VoiceStatus>,
    browser: Option<Browser>,
}

impl Line {
    /// Detaches the browser; the call closes its session.
    fn detach(&mut self) {
        self.browser = None;
        self.presence.send_replace(false);
        while self.play.try_recv().is_ok() {}
    }
}

/// The voice task's shared state.
pub(crate) struct Voice<R: Runtime> {
    config: watch::Receiver<Arc<Config>>,
    config_file: PathBuf,
    host: Arc<HubVoice<R>>,
    line: Mutex<Option<Line>>,
    control: Mutex<Option<mpsc::Sender<Control>>>,
    state: Mutex<State>,
    wake: Notify,
    /// A call runs: the hub's stop waits for it to wind down.
    calling: watch::Sender<bool>,
}

/// Marks a call running until dropped, also when its task ends by a panic.
struct Calling<'a>(&'a watch::Sender<bool>);

impl<'a> Calling<'a> {
    fn begin(flag: &'a watch::Sender<bool>) -> Self {
        flag.send_replace(true);
        Self(flag)
    }
}

impl Drop for Calling<'_> {
    fn drop(&mut self) {
        self.0.send_replace(false);
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How one call ended.
enum Ended {
    Shutdown,
    /// The voice settings changed: start again with the new ones.
    Changed,
    Failed(String),
}

#[derive(Deserialize)]
struct ReplyParams {
    request: Option<String>,
    subject: Option<String>,
    reply: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AudioParams {
    call: String,
    seq: u64,
    pcm: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LeaveParams {
    call: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NotesParams {
    after: Option<i64>,
}

fn params<T: serde::de::DeserializeOwned>(raw: Value) -> Result<T, String> {
    // A missing `params` is the empty object.
    let raw = if raw.is_null() { json!({}) } else { raw };
    serde_json::from_value(raw).map_err(|e| e.to_string())
}

/// Browser PCM bytes to 20 ms frames.
fn frames(pcm: &[u8]) -> Vec<Vec<i16>> {
    let (pairs, _) = pcm.as_chunks::<2>();
    let samples: Vec<i16> = pairs.iter().map(|&b| i16::from_le_bytes(b)).collect();
    samples.chunks(FRAME_SAMPLES).map(<[i16]>::to_vec).collect()
}

/// The configured provider, model and caps: what the owner sees before a paid call starts.
fn offer(on: &VoiceOn) -> Value {
    let s = &on.settings;
    json!({
        "provider": s.api_base,
        "transport": s.transport.name(),
        "speech_model": s.speech_model,
        "caps": {
            "daily_minutes": s.daily_cap.as_secs() / 60,
            "total_minutes": s.total_cap.as_secs() / 60,
            "spending_cap_usd": s.spending_cap_usd,
        },
    })
}

impl<R: Runtime> Voice<R> {
    pub(crate) fn new(
        config: watch::Receiver<Arc<Config>>,
        config_file: PathBuf,
        host: HubVoice<R>,
    ) -> Arc<Self> {
        Arc::new(Self {
            config,
            config_file,
            host: Arc::new(host),
            line: Mutex::default(),
            control: Mutex::default(),
            state: Mutex::new(State {
                state: "off",
                reason: None,
            }),
            wake: Notify::new(),
            calling: watch::channel(false).0,
        })
    }

    fn set(&self, state: &'static str, reason: Option<String>) {
        *lock(&self.state) = State { state, reason };
    }

    /// The valid settings and the provider key, or why voice stays off, naming the field.
    fn prepare(&self, config: &Config) -> Result<(VoiceOn, String), String> {
        let on = match &config.voice {
            VoiceConfig::Off => return Err("voice.enabled is not true".into()),
            VoiceConfig::Refused(errors) => return Err(crate::config::describe(errors)),
            VoiceConfig::On(on) => (**on).clone(),
        };
        let path =
            crate::relay::intake::secret_path(on.key_file.as_ref(), &self.config_file, "voice-key");
        let key =
            crate::relay::intake::read_secret(&path).map_err(|e| format!("voice.key_file: {e}"))?;
        Ok((on, key))
    }

    /// Waits until no call runs. Told to stop, a call winds down (its accounting and summary)
    /// within [`WIND_DOWN`]; the hub waits for it so the store is still open for its writes. A
    /// ledger write cut off by the hub's exit would hold voice across the restart.
    pub(crate) async fn wound_down(&self) {
        let _ = self.calling.subscribe().wait_for(|calling| !*calling).await;
    }

    /// How long a running call may take to wind down once told to stop; `None` without a call.
    pub(crate) fn wind_down(&self) -> Option<Duration> {
        (*self.calling.borrow()).then_some(WIND_DOWN)
    }

    /// The supervised task: one call at a time while the settings allow it.
    pub(crate) async fn run(
        self: Arc<Self>,
        mut shutdown: watch::Receiver<bool>,
    ) -> Result<(), String> {
        let mut config = self.config.clone();
        loop {
            if *shutdown.borrow() {
                return Ok(());
            }
            let current = Arc::clone(&config.borrow_and_update());
            match self.prepare(&current) {
                Err(reason) => {
                    if matches!(current.voice, VoiceConfig::On(_) | VoiceConfig::Refused(_)) {
                        log::warn("voice is off", &[("reason", &reason)]);
                    }
                    self.set("off", Some(reason));
                }
                Ok((on, key)) => {
                    match Box::pin(self.call(on, key, &mut config, &mut shutdown)).await {
                        Ended::Shutdown => return Ok(()),
                        Ended::Changed => continue,
                        Ended::Failed(why) => {
                            log::warn("voice stopped", &[("reason", &why)]);
                            self.set("stopped", Some(why));
                        }
                    }
                }
            }
            tokio::select! {
                _ = config.changed() => {}
                () = self.wake.notified() => {}
                _ = shutdown.changed() => {}
            }
        }
    }

    async fn call(
        &self,
        on: VoiceOn,
        key: String,
        config: &mut watch::Receiver<Arc<Config>>,
        shutdown: &mut watch::Receiver<bool>,
    ) -> Ended {
        let _calling = Calling::begin(&self.calling);
        let (owner_tx, owner) = mpsc::channel(OWNER_FRAMES);
        let (play, play_rx) = mpsc::channel(PLAY_FRAMES);
        let (presence_tx, presence) = watch::channel(false);
        // Wakes this loop when a browser attaches or detaches, so the idle check runs only then.
        let mut attached = presence_tx.subscribe();
        let (status_tx, status) = watch::channel(VoiceStatus::default());
        *lock(&self.line) = Some(Line {
            owner: owner_tx,
            play: play_rx,
            presence: presence_tx,
            status,
            browser: None,
        });
        let (control_tx, control) = mpsc::channel(16);
        *lock(&self.control) = Some(control_tx);
        let (stop_tx, stop) = watch::channel(false);
        self.set("running", None);
        log::info(
            "voice started",
            &[("transport", &on.settings.transport.name())],
        );
        let run = cataly_voice::run(
            Arc::new(on.settings.clone()),
            key,
            Arc::clone(&self.host),
            cataly_voice::CallAudio {
                owner,
                play,
                status: status_tx,
            },
            presence,
            control,
            stop,
        );
        tokio::pin!(run);
        let mut idle = tokio::time::interval(Duration::from_secs(1));
        idle.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let ended = loop {
            tokio::select! {
                r = &mut run => break Ended::Failed(match r {
                    Ok(()) => "the call ended".into(),
                    Err(e) => e,
                }),
                _ = attached.changed() => {}
                _ = idle.tick(), if *attached.borrow() => {
                    if let Some(line) = lock(&self.line).as_mut()
                        && line.browser.as_ref().is_some_and(|b| b.last.elapsed() >= IDLE)
                    {
                        line.detach();
                    }
                }
                _ = config.changed() => {
                    let now = Arc::clone(&config.borrow_and_update());
                    if !matches!(&now.voice, VoiceConfig::On(n) if **n == on) {
                        let _ = stop_tx.send(true);
                        let _ = tokio::time::timeout(WIND_DOWN, &mut run).await;
                        break Ended::Changed;
                    }
                }
                _ = shutdown.changed() => {
                    let _ = stop_tx.send(true);
                    let _ = tokio::time::timeout(WIND_DOWN, &mut run).await;
                    break Ended::Shutdown;
                }
            }
        };
        *lock(&self.control) = None;
        *lock(&self.line) = None;
        ended
    }

    fn attached(&self) -> bool {
        lock(&self.line)
            .as_ref()
            .is_some_and(|l| l.browser.is_some())
    }

    fn control(&self) -> Option<mpsc::Sender<Control>> {
        lock(&self.control).clone()
    }

    /// The valid settings, or why voice is off.
    fn on(&self) -> Result<VoiceOn, String> {
        match &self.config.borrow().voice {
            VoiceConfig::On(on) => Ok((**on).clone()),
            _ => Err(lock(&self.state)
                .reason
                .clone()
                .unwrap_or_else(|| "voice is off".into())),
        }
    }

    /// `voice.status`, `voice.join`, `voice.audio`, `voice.leave`, `voice.notes`,
    /// `voice.restart` and `voice.reply`.
    pub(crate) async fn call_method(&self, name: &str, raw: Value) -> Result<Value, String> {
        use crate::proto::method;
        match name {
            method::VOICE_STATUS => {
                params::<Empty>(raw)?;
                Ok(self.status().await)
            }
            method::VOICE_JOIN => {
                params::<Empty>(raw)?;
                self.join().await
            }
            method::VOICE_AUDIO => self.audio(params(raw)?),
            method::VOICE_LEAVE => {
                let p: LeaveParams = params(raw)?;
                let mut line = lock(&self.line);
                let left = match line.as_mut() {
                    Some(l) if l.browser.as_ref().is_some_and(|b| b.id == p.call) => {
                        l.detach();
                        true
                    }
                    _ => false,
                };
                Ok(json!({ "left": left }))
            }
            method::VOICE_NOTES => {
                let p: NotesParams = params(raw)?;
                let notes = self.host.notes(p.after.unwrap_or(0)).await?;
                Ok(json!({ "notes": notes }))
            }
            method::VOICE_RESTART => {
                params::<Empty>(raw)?;
                let lifted = self.host.lift().await?;
                match self.control() {
                    Some(c) => {
                        c.send(Control::Restart)
                            .await
                            .map_err(|_| "voice is not running".to_string())?;
                    }
                    None => self.wake.notify_one(),
                }
                Ok(json!({ "lifted": lifted }))
            }
            method::VOICE_REPLY => {
                let p: ReplyParams = params(raw)?;
                let (Some(request), Some(reply)) = (p.request, p.reply) else {
                    return Err("a reply needs the request ID and the text".into());
                };
                let subject = p.subject.unwrap_or_default();
                let id = self.host.queue_reply(&request, &subject, &reply).await?;
                if let Some(c) = self.control() {
                    let _ = c.send(Control::Replies).await;
                }
                Ok(json!({ "queued": id, "request": request }))
            }
            other => Err(format!("unknown voice method {other}")),
        }
    }

    /// Attaches the owner's browser. This is the only way a paid session starts: the call opens
    /// one when a browser is attached and the caps and hold allow it. A later join replaces the
    /// earlier browser, whose call ID then ends.
    async fn join(&self) -> Result<Value, String> {
        let on = self.on().map_err(|why| format!("voice is off: {why}"))?;
        if let Some(reason) = self.host.held().await.map_err(|e| e.0)? {
            return Err(format!(
                "voice is held: {reason}; restart voice before starting a call"
            ));
        }
        let id = crate::host::random_hex(16);
        let mut line = lock(&self.line);
        let Some(l) = line.as_mut() else {
            return Err("voice is not running".into());
        };
        while l.play.try_recv().is_ok() {}
        l.browser = Some(Browser {
            id: id.clone(),
            last: Instant::now(),
            seq: None,
            cleared: l.status.borrow().cleared,
        });
        l.presence.send_replace(true);
        let mut out = offer(&on);
        if let Some(o) = out.as_object_mut() {
            o.insert("call".into(), json!(id));
            o.insert("sample_rate".into(), json!(SAMPLE_RATE));
            o.insert("frame_bytes".into(), json!(FRAME_BYTES));
            o.insert("max_bytes".into(), json!(AUDIO_IN_MAX));
            o.insert(
                "idle_ms".into(),
                json!(u64::try_from(IDLE.as_millis()).unwrap_or(u64::MAX)),
            );
        }
        Ok(out)
    }

    /// One exchange with the attached browser: its microphone PCM in, queued playback out.
    fn audio(&self, p: AudioParams) -> Result<Value, String> {
        if p.call.is_empty() || p.call.len() > CALL_ID_MAX {
            return Err("voice call ended".into());
        }
        let pcm = base64::decode(&p.pcm).ok_or("pcm is not base64")?;
        if pcm.len() > AUDIO_IN_MAX || !pcm.len().is_multiple_of(FRAME_BYTES) {
            return Err(format!(
                "pcm holds whole {FRAME_BYTES}-byte frames, at most {AUDIO_IN_MAX} bytes"
            ));
        }
        let mut line = lock(&self.line);
        let Some(l) = line.as_mut() else {
            return Err("voice call ended".into());
        };
        let status = l.status.borrow().clone();
        let Some(b) = l.browser.as_mut().filter(|b| b.id == p.call) else {
            return Err("voice call ended".into());
        };
        b.last = Instant::now();
        if b.seq.is_none_or(|s| p.seq > s) {
            b.seq = Some(p.seq);
            for frame in frames(&pcm) {
                // A full queue drops the frame: the call is behind, and old speech is useless.
                let _ = l.owner.try_send(frame);
            }
        }
        let flush = b.cleared != status.cleared;
        b.cleared = status.cleared;
        let mut out = Vec::with_capacity(PLAY_FRAMES * FRAME_BYTES);
        for _ in 0..PLAY_FRAMES {
            let Ok(frame) = l.play.try_recv() else { break };
            for s in frame {
                out.extend_from_slice(&s.to_le_bytes());
            }
        }
        Ok(json!({
            "pcm": base64::encode(&out),
            "flush": flush,
            "present": status.present,
            "state": status.state,
            "held": status.held,
        }))
    }

    /// Voice's state for the ops panel, independent of whether a paid session is open.
    pub(crate) async fn summary(&self) -> Option<crate::jobs::ops::voice::Voice> {
        use crate::jobs::ops::voice::Voice as Summary;
        if !matches!(self.config.borrow().voice, VoiceConfig::On(_)) {
            return None;
        }
        match self.host.held().await {
            Ok(Some(reason)) => return Some(Summary::Held(reason)),
            Err(e) => return Some(Summary::Held(format!("unreadable: {}", e.0))),
            Ok(None) => {}
        }
        let state = lock(&self.state).clone();
        if state.state != "running" {
            return Some(Summary::Stopped(
                state.reason.unwrap_or_else(|| state.state.into()),
            ));
        }
        Some(if self.attached() {
            Summary::InCall
        } else {
            Summary::Ready
        })
    }

    async fn status(&self) -> Value {
        let state = lock(&self.state).clone();
        let mut out = serde_json::Map::new();
        let mut put = |k: &str, v: Value| {
            out.insert(k.to_string(), v);
        };
        put("state", json!(state.state));
        put("reason", json!(state.reason));
        if let Some(summary) = self.summary().await {
            put(
                "activity",
                json!(summary.text(crate::config::Language::English)),
            );
        }
        let on = self.on().ok();
        if let Some(on) = &on {
            if let Value::Object(o) = offer(on) {
                for (k, v) in o {
                    put(&k, v);
                }
            }
            match self.host.held().await {
                Ok(h) => put("held", json!(h)),
                Err(e) => put("held", json!(format!("unreadable: {}", e.0))),
            }
            match self.host.ledger(&on.settings.zone).await {
                Ok((day, total)) => {
                    put(
                        "today",
                        json!({
                            "day": day.day,
                            "speech_seconds": day.speech_seconds,
                            "sessions": day.sessions,
                            "spend_usd": day.spend_usd,
                        }),
                    );
                    put("total_speech_seconds", json!(total));
                }
                Err(e) => put("ledger_error", json!(e.0)),
            }
            let waiting = self.host.replies().await.map_or(0, |r| r.len());
            put("replies_waiting", json!(waiting));
        }
        if let Some(l) = lock(&self.line).as_ref() {
            let s = l.status.borrow();
            put("browser", json!(l.browser.is_some()));
            put("call", json!(s.state));
            put("present", json!(s.present));
        } else {
            put("browser", json!(false));
        }
        Value::Object(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_pcm_splits_into_whole_frames() {
        let samples: Vec<i16> = (0..960)
            .map(|i| i16::try_from(i).unwrap_or(0) - 480)
            .collect();
        let pcm: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        let f = frames(&pcm);
        assert_eq!(f.len(), 2);
        assert_eq!(f.concat(), samples);
    }
}
