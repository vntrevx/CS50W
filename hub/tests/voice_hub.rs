//! Browser voice through the real hub: the owner's `voice.*` calls over the control socket (as the
//! gate makes them), the fake realtime server on both transports and the fake OMP lead. No real
//! provider is reached; every URL is loopback.
//!
//! Covered: settings name the missing field; reading status or opening the view starts nothing
//! paid; only `voice.join` opens a session; microphone audio reaches the provider and its audio
//! comes back in `voice.audio`; leaving or going silent closes the session; a provider failure
//! holds voice across a hub restart until `voice.restart`, refusing joins meanwhile; caps refuse a
//! session and leave a note.

#![cfg(feature = "voice")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::cast_precision_loss,
    clippy::too_many_lines
)]

#[path = "../src/sys/base64.rs"]
mod b64;
#[path = "support/realtime.rs"]
mod realtime;
mod support;
#[path = "support/voice_host.rs"]
mod voice_host;

use std::time::{Duration, Instant};

use realtime::Script;
use serde_json::{Value, json};
use support::TestHub;
use support::web::Web;
use voice_host::frame;

const WAIT: Duration = Duration::from_secs(30);

/// One hub with voice on the fake provider.
struct Call {
    hub: TestHub,
    server: realtime::Server,
    _rt: tokio::runtime::Runtime,
    /// The browser call ID once joined.
    call: Option<String>,
    seq: u64,
    /// Frames of the recording sent so far (so each frame differs).
    n: usize,
    /// Provider audio bytes the browser got back.
    played: usize,
}

fn voice_config(base: &str, transport: &str, key: &str, extra: &str) -> String {
    format!(
        r#"[voice]
enabled = true
speech_model = "gpt-live-1"
backend_model = "gpt-5.6-luna"
summary_model = "gpt-6-luna"
voice = "marin"
search_price = 0.01
backend_prices = {{ input = 0.2, cached_input = 0.02, cache_write = 0.25, output = 1.2 }}
summary_prices = {{ input = 0.1, cached_input = 0.01, cache_write = 0.125, output = 0.5 }}
speech_price_per_minute = 0.05
transport = "{transport}"
api_base = "{base}"
key_file = "{key}"
{extra}"#
    )
}

/// The hub's config: the fake OMP lead and voice.
fn config(hub: &TestHub, voice: &str) -> String {
    let omp = hub.root.join("bin/omp");
    let work = hub.root.join("work");
    format!(
        "[omp]\npath = \"{}\"\n[lead]\nmodel = \"fake/primary\"\ncwd = \"{}\"\n{voice}",
        omp.display(),
        work.display(),
    )
}

fn new_hub() -> TestHub {
    let hub = TestHub::new("");
    hub.install_fake("omp");
    for f in ["rpc", "turns"] {
        hub.fixture("omp", f, Some(""));
    }
    std::fs::create_dir_all(hub.root.join("work")).unwrap();
    hub
}

impl Call {
    /// Starts the fake provider and the hub; voice runs and no browser is attached.
    fn start(transport: &str, script: Script, extra: &str) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let server = rt.block_on(realtime::start(script));
        let mut hub = new_hub();
        let key = hub.private_file("voice-key", "sk-test");
        hub.write_config(&config(
            &hub,
            &voice_config(&server.base, transport, &key.display().to_string(), extra),
        ));
        hub.start();
        let call = Self {
            hub,
            server,
            _rt: rt,
            call: None,
            seq: 0,
            n: 0,
            played: 0,
        };
        call.hub
            .until(WAIT, || (call.status()["state"] == "running").then_some(()));
        call
    }

    fn web(&self) -> Web<'_> {
        Web::new(&self.hub)
    }

    fn status(&self) -> Value {
        self.web().ok("voice.status", &json!({}))
    }

    fn sessions(&self) -> usize {
        self.server.log.lock().unwrap().sessions.len()
    }

    fn events(&self, kind: &str) -> Vec<Value> {
        self.server.log.lock().unwrap().events_of(kind)
    }

    fn join(&mut self) -> Value {
        let joined = self.web().ok("voice.join", &json!({}));
        self.call = Some(joined["call"].as_str().unwrap().to_string());
        self.seq = 0;
        joined
    }

    /// One browser exchange: `frames` of the recording in, the reply out.
    fn exchange(&mut self, frames: usize, loud: bool) -> Result<Value, Value> {
        let mut pcm = Vec::new();
        for _ in 0..frames {
            pcm.extend(frame(loud, self.n).iter().flat_map(|s| s.to_le_bytes()));
            self.n += 1;
        }
        self.seq += 1;
        let reply = self.web().call(
            "voice.audio",
            &json!({"call": self.call, "seq": self.seq, "pcm": b64::encode(&pcm)}),
        )?;
        self.played += b64::decode(reply["pcm"].as_str().unwrap()).unwrap().len();
        Ok(reply)
    }

    /// `ms` of the recording in real time, 100 ms per exchange, as the browser sends it.
    fn say(&mut self, ms: u32, loud: bool) {
        for _ in 0..ms / 100 {
            let sent = Instant::now();
            self.exchange(5, loud).unwrap();
            std::thread::sleep(Duration::from_millis(100).saturating_sub(sent.elapsed()));
        }
    }

    /// Feeds quiet audio until `f` holds or `limit` passes.
    fn until(&mut self, limit: Duration, f: impl Fn(&Self) -> bool) -> bool {
        let end = Instant::now() + limit;
        while Instant::now() < end {
            if f(self) {
                return true;
            }
            if self.call.is_some() {
                self.say(100, false);
            } else {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        f(self)
    }

    fn notes(&self) -> Vec<String> {
        self.web().ok("voice.notes", &json!({}))["notes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["text"].as_str().unwrap().to_string())
            .collect()
    }
}

macro_rules! both {
    ($name:ident, $body:ident) => {
        mod $name {
            #[test]
            fn websocket() {
                super::$body("websocket");
            }
            #[test]
            fn webrtc() {
                super::$body("webrtc");
            }
        }
    };
}

/// With a setting missing voice stays off and names it; a missing key file is named; valid
/// settings run voice without starting a session, and status shows the provider and caps.
#[test]
fn settings_name_the_field_and_valid_ones_wait_for_the_owner() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = rt.block_on(realtime::start(Script::default()));
    let mut hub = new_hub();
    let missing = voice_config(&server.base, "websocket", "/nonexistent/voice-key", "")
        .replace("speech_model = \"gpt-live-1\"\n", "");
    hub.write_config(&config(&hub, &missing));
    hub.start();
    let web = Web::new(&hub);
    let off = hub.until(WAIT, || {
        let s = web.ok("voice.status", &json!({}));
        (s["state"] == "off").then_some(s)
    });
    assert!(
        off["reason"]
            .as_str()
            .unwrap()
            .contains("voice.speech_model"),
        "{off}"
    );
    let refused = web.call("voice.join", &json!({})).unwrap_err();
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("voice is off"),
        "{refused}"
    );
    let no_key = voice_config(&server.base, "websocket", "/nonexistent/voice-key", "");
    hub.write_config(&config(&hub, &no_key));
    assert!(hub.cli(&["config", "reload"]).status.success());
    let off = hub.until(WAIT, || {
        let s = web.ok("voice.status", &json!({}));
        s["reason"]
            .as_str()
            .is_some_and(|r| r.contains("voice.key_file"))
            .then_some(s)
    });
    assert_eq!(off["state"], "off");
    let key = hub.private_file("voice-key", "sk-test");
    let valid = voice_config(
        &server.base,
        "websocket",
        &key.display().to_string(),
        "daily_minutes = 7\nspending_cap_usd = 1.5\n",
    );
    hub.write_config(&config(&hub, &valid));
    assert!(hub.cli(&["config", "reload"]).status.success());
    let on = hub.until(WAIT, || {
        let s = web.ok("voice.status", &json!({}));
        (s["state"] == "running").then_some(s)
    });
    assert_eq!(on["provider"], server.base.as_str());
    assert_eq!(on["speech_model"], "gpt-live-1");
    assert_eq!(on["caps"]["daily_minutes"], 7);
    assert_eq!(on["caps"]["spending_cap_usd"], 1.5);
    assert_eq!(on["browser"], false);
    // Reading status again and again, or a voice-off build of the view, never opens a session.
    for _ in 0..10 {
        web.ok("voice.status", &json!({}));
    }
    std::thread::sleep(Duration::from_secs(1));
    assert!(
        server.log.lock().unwrap().sessions.is_empty(),
        "nothing paid without a join"
    );
    assert!(
        web.call("voice.status", &json!({"x": 1})).is_err(),
        "unknown params are refused"
    );
    hub.stop();
}

/// The owner's join opens one greeted session; microphone audio reaches the provider and its
/// audio comes back; leaving closes the session and the old call ID ends.
fn join_talk_leave(t: &str) {
    let script = Script {
        greet_ms: 300,
        reply_ms: 400,
        ..Script::default()
    };
    let mut call = Call::start(t, script, "");
    assert_eq!(call.sessions(), 0, "running voice waits for the owner");
    let joined = call.join();
    assert_eq!(joined["sample_rate"], 24_000);
    assert_eq!(joined["frame_bytes"], 960);
    assert_eq!(joined["caps"]["daily_minutes"], 30);
    assert!(
        call.until(WAIT, |c| c.sessions() == 1),
        "the join opens a session"
    );
    assert!(
        call.server.log.lock().unwrap().sessions[0]
            .get("input")
            .is_some(),
        "greeted"
    );
    assert!(
        call.until(WAIT, |c| c.played > 0),
        "the greeting plays in the browser"
    );
    let before = call.played;
    call.say(800, true);
    call.say(600, false);
    assert!(
        call.until(Duration::from_secs(10), |c| c.played > before),
        "the reply plays in the browser"
    );
    let heard: usize = call.server.log.lock().unwrap().input_bytes[0].len();
    assert!(
        heard >= 48_000,
        "microphone audio reached the provider: {heard} bytes"
    );
    let s = call.status();
    assert_eq!(s["browser"], true);
    assert_eq!(s["present"], true);
    let id = call.call.clone().unwrap();
    let left = call.web().ok("voice.leave", &json!({"call": id}));
    assert_eq!(left["left"], true);
    assert!(
        call.until(WAIT, |c| !c.events("session.close").is_empty()),
        "leaving closes the session"
    );
    let ended = call.exchange(5, false).unwrap_err();
    assert!(
        ended["message"]
            .as_str()
            .unwrap()
            .contains("voice call ended")
    );
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(call.sessions(), 1, "no session without a browser");
    assert_eq!(call.status()["browser"], false);
    call.hub.stop();
}
both!(join_talk_leave_opens_one_session, join_talk_leave);

/// A browser that stops sending is detached: its session closes and nothing reopens it.
#[test]
fn a_silent_browser_is_detached() {
    let mut call = Call::start("websocket", Script::default(), "");
    call.join();
    assert!(call.until(WAIT, |c| c.sessions() == 1));
    call.call = None;
    assert!(
        call.until(Duration::from_secs(15), |c| !c
            .events("session.close")
            .is_empty()),
        "silence closes the session"
    );
    assert_eq!(call.status()["browser"], false);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(call.sessions(), 1, "nothing reconnects by itself");
    call.hub.stop();
}

/// Bad audio is refused before it reaches the call: not base64, not whole frames, too long.
#[test]
fn malformed_audio_is_refused() {
    let mut call = Call::start("websocket", Script::default(), "");
    call.join();
    let id = call.call.clone().unwrap();
    for pcm in [
        "not base64!".to_string(),
        b64::encode(&[0u8; 961]),
        b64::encode(&vec![0u8; 48_960]),
    ] {
        let err = call
            .web()
            .call("voice.audio", &json!({"call": id, "seq": 1, "pcm": pcm}))
            .unwrap_err();
        assert!(err["message"].is_string(), "{err}");
    }
    let err = call
        .web()
        .call(
            "voice.audio",
            &json!({"call": "other", "seq": 1, "pcm": ""}),
        )
        .unwrap_err();
    assert!(
        err["message"]
            .as_str()
            .unwrap()
            .contains("voice call ended")
    );
    call.hub.stop();
}

/// A provider failure holds voice across a hub restart until `voice.restart`: joins are refused,
/// no paid retry happens, and the hold and summary notes are kept for the web workspace.
fn failure_holds(t: &str) {
    let script = Script {
        fail_after_start: Some("server_error".into()),
        ..Script::default()
    };
    let mut call = Call::start(t, script, "");
    call.join();
    call.say(600, true);
    let s = call.hub.until(WAIT, || {
        let s = call.status();
        s["held"].is_string().then_some(s)
    });
    assert!(s["held"].as_str().unwrap().contains("server_error"));
    assert!(call.until(WAIT, |c| {
        let notes = c.notes();
        notes.iter().any(|p| p.contains("Voice is held"))
            && notes
                .iter()
                .any(|p| p.contains("no model summary: the session failed"))
    }));
    let refused = call.web().call("voice.join", &json!({})).unwrap_err();
    assert!(
        refused["message"].as_str().unwrap().contains("held"),
        "{refused}"
    );
    assert_eq!(call.sessions(), 1, "no automatic retry");
    assert!(call.server.log.lock().unwrap().summaries.is_empty());
    call.call = None;
    call.hub.stop();
    call.hub.start();
    let s = call.hub.until(WAIT, || {
        let s = call.status();
        (s["state"] == "running").then_some(s)
    });
    assert!(s["held"].as_str().unwrap().contains("server_error"), "{s}");
    assert!(
        call.web().call("voice.join", &json!({})).is_err(),
        "held after restart"
    );
    let lifted = call.web().ok("voice.restart", &json!({}));
    assert!(lifted["lifted"].as_str().unwrap().contains("server_error"));
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(call.sessions(), 1, "restart alone starts nothing paid");
    call.join();
    assert!(
        call.until(WAIT, |c| c.sessions() == 2),
        "the owner's join after restart"
    );
    call.hub.stop();
}
both!(failure_holds_until_restart, failure_holds);

/// A reached cap refuses the owner's call with one note; the ledger is read, never reset.
#[test]
fn a_reached_cap_refuses_the_session_with_a_note() {
    let mut call = Call::start("websocket", Script::default(), "spending_cap_usd = 0.5\n");
    let db = call.hub.state().join("cataly.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    let day = jiff::Zoned::now()
        .with_time_zone(jiff::tz::TimeZone::UTC)
        .date()
        .to_string();
    conn.execute(
        "INSERT INTO coord (kind, id, version, at_ms, doc) VALUES ('voice_day', ?1, 1, 0,
         '{\"speech_seconds\":1.0,\"sessions\":1,\"spend_usd\":1.0}')",
        [&day],
    )
    .unwrap();
    drop(conn);
    call.join();
    call.say(1000, true);
    assert!(call.until(WAIT, |c| {
        c.notes().iter().any(|n| n.contains("spending cap"))
    }));
    assert_eq!(call.sessions(), 0, "no session over the cap");
    let s = call.status();
    assert_eq!(s["today"]["spend_usd"], 1.0, "{s}");
    call.hub.stop();
}
