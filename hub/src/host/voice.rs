//! The hub's side of voice (`DESIGN.md` 5.2, 10.1): [`HubVoice`] implements the voice crate's
//! `VoiceHost`. Network goes through `relay::http`; pass-to-lead is the lead's inbox with its
//! receipt (VOICE-15); status reads come from the lanes; the owner's notes (summaries, notices,
//! `leave_note`), the ledger, the hold and the reply queue are records in the `coord` table, and
//! the web workspace reads the notes with `voice.notes`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use cataly_voice::{
    Day, Io, LedgerError, Passed, Posted, Reply, StatusPart, StatusRead, VoiceHost,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::watch;

use super::Runtime;
use super::inbox::{Message, ReceiptState};
use super::lead::{Lead, Phase};
use crate::config::Config;
use crate::log;
use crate::relay::http::{self, Base, Kind, Outcome, Policy, Request};
use crate::store::Store;
use crate::store::coord::{CoordDone, CoordWrite};
use crate::sys::now_ms;
use hyper::Method;
use hyper::header::{AUTHORIZATION, HeaderValue};

/// Ledger rows, one per day in the configured zone (VOICE req. 81).
const DAY: &str = "voice_day";
/// The hold (VOICE req. 83), one record.
const HOLD: &str = "voice_hold";
/// Lead replies waiting to be spoken (VOICE-17), ids in arrival order.
const REPLY: &str = "voice_reply";
/// Proof of receipt must arrive within this long (VOICE req. 75).
const RECEIPT_WITHIN: Duration = Duration::from_secs(10);
/// How often the receipt is looked at while waiting.
const RECEIPT_POLL: Duration = Duration::from_millis(100);
/// Replies waiting at most; more are refused so the queue stays bounded.
const REPLIES_MAX: usize = 64;
/// Longest reply text and subject.
const REPLY_TEXT_MAX: usize = 8 * 1024;
const SUBJECT_MAX: usize = 120;
/// Owner notes (summaries, notices, `leave_note`); beyond `NOTES_MAX` the oldest go.
const NOTE: &str = "voice_note";
const NOTES_MAX: usize = 64;
/// Longest note text, in characters.
pub(crate) const NOTE_TEXT_MAX: usize = 2000;

/// Browser voice text is plain text and may contain provider diagnostics or old retained notes.
pub(crate) fn display(text: &str) -> String {
    use crate::sys::secrets::{MASK, mask_all};
    static URL: std::sync::LazyLock<Option<regex::Regex>> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?i)\b(?:https?|wss?)://[^\s<>"'`]+"#).ok()
    });
    let Some(url) = URL.as_ref() else {
        return MASK.into();
    };
    let clean: String = text
        .trim()
        .chars()
        .filter(|&c| {
            matches!(c, '\n' | '\t')
                || !(c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        })
        .collect();
    let urls = url.replace_all(&clean, |c: &regex::Captures<'_>| {
        let found = c.get(0).map_or("", |m| m.as_str());
        let authority = found
            .split_once("://")
            .and_then(|(_, rest)| rest.split('/').next())
            .unwrap_or_default();
        if found.contains(['?', '#', '\\']) || authority.contains('@') {
            MASK.to_string()
        } else {
            found.to_string()
        }
    });
    mask_all(&urls).chars().take(NOTE_TEXT_MAX).collect()
}

/// The stored form of a ledger row.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DayDoc {
    speech_seconds: f64,
    sessions: u32,
    spend_usd: f64,
    /// Today's cap notice went out (VOICE req. 82).
    #[serde(default)]
    notice: bool,
}

impl DayDoc {
    fn sound(&self) -> bool {
        self.speech_seconds.is_finite()
            && self.speech_seconds >= 0.0
            && self.spend_usd.is_finite()
            && self.spend_usd >= 0.0
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplyDoc {
    request_id: String,
    subject: String,
    text: String,
    spoken: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HoldDoc {
    reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NoteDoc {
    text: String,
}

/// What `VoiceHost` needs from the hub.
pub(crate) struct HubVoice<R: Runtime> {
    pub(crate) store: Store,
    pub(crate) lead: Arc<Lead<R>>,
    pub(crate) lanes: Arc<crate::lanes::Lanes<R>>,
    /// The outgoing text checks apply to every note, as to any text the owner is shown.
    pub(crate) config: watch::Receiver<Arc<Config>>,
}

/// Today's date in `zone`, `YYYY-MM-DD`.
fn today(zone: &str) -> Result<String, LedgerError> {
    let tz =
        jiff::tz::TimeZone::get(zone).map_err(|e| LedgerError(format!("time zone {zone}: {e}")))?;
    Ok(jiff::Timestamp::now()
        .to_zoned(tz)
        .date()
        .strftime("%Y-%m-%d")
        .to_string())
}

fn ledger_error(e: impl std::fmt::Display) -> LedgerError {
    LedgerError(e.to_string())
}

impl<R: Runtime> HubVoice<R> {
    /// Every stored day: (day, version, row). A row that does not read is corruption.
    async fn days(&self) -> Result<Vec<(String, i64, DayDoc)>, LedgerError> {
        let docs = self
            .store
            .read(|r| r.coord_all(DAY))
            .await
            .map_err(ledger_error)?;
        docs.into_iter()
            .map(|d| {
                let row = serde_json::from_str::<DayDoc>(&d.body)
                    .map_err(|e| LedgerError(format!("ledger row {} is damaged: {e}", d.id)))?;
                if !row.sound() {
                    return Err(LedgerError(format!("ledger row {} is damaged", d.id)));
                }
                Ok((d.id, d.version, row))
            })
            .collect()
    }

    /// Changes today's row with compare-and-swap; a damaged row is never rewritten.
    async fn change_day(
        &self,
        zone: &str,
        change: impl FnOnce(&mut DayDoc) -> bool,
    ) -> Result<bool, LedgerError> {
        let day = today(zone)?;
        let id = day.clone();
        let stored = self
            .store
            .read(move |r| r.coord(DAY, &id))
            .await
            .map_err(ledger_error)?;
        let (mut row, version) = match stored {
            Some(d) => (
                serde_json::from_str::<DayDoc>(&d.body)
                    .map_err(|e| LedgerError(format!("ledger row {day} is damaged: {e}")))?,
                d.version,
            ),
            None => (DayDoc::default(), 0),
        };
        if !row.sound() {
            return Err(LedgerError(format!("ledger row {day} is damaged")));
        }
        if !change(&mut row) {
            return Ok(false);
        }
        if !row.sound() {
            return Err(LedgerError(
                "refused a ledger write that is not sound".into(),
            ));
        }
        let doc = serde_json::to_string(&row).map_err(ledger_error)?;
        match self
            .store
            .coord(CoordWrite::Put {
                kind: DAY.into(),
                id: day,
                doc,
                expect: Some(version),
            })
            .await
            .map_err(ledger_error)?
        {
            CoordDone::Saved(_) => Ok(true),
            _ => Err(LedgerError("the ledger row changed underneath".into())),
        }
    }

    /// Queues a lead reply (VOICE-17); returns its queue id.
    pub(crate) async fn queue_reply(
        &self,
        request_id: &str,
        subject: &str,
        text: &str,
    ) -> Result<i64, String> {
        let text = text.trim();
        let subject = subject.trim();
        if !request_id.starts_with('v') || !super::inbox::valid_request_id(request_id) {
            return Err(format!("'{request_id}' is not a voice request ID"));
        }
        if text.is_empty() {
            return Err("an empty reply is refused".into());
        }
        if text.len() > REPLY_TEXT_MAX || subject.chars().count() > SUBJECT_MAX {
            return Err(format!(
                "a reply holds at most {REPLY_TEXT_MAX} bytes and a subject {SUBJECT_MAX} characters"
            ));
        }
        let waiting = self
            .store
            .read(|r| r.coord_all(REPLY))
            .await
            .map_err(|e| e.to_string())?;
        if waiting.len() >= REPLIES_MAX {
            return Err(format!("{REPLIES_MAX} replies already wait to be spoken"));
        }
        let last = waiting
            .iter()
            .filter_map(|d| d.id.parse::<i64>().ok())
            .max()
            .unwrap_or(0);
        let id = (now_ms() * 1000).max(last + 1);
        let doc = serde_json::to_string(&ReplyDoc {
            request_id: request_id.into(),
            subject: subject.into(),
            text: text.into(),
            spoken: 0,
        })
        .map_err(|e| e.to_string())?;
        match self
            .store
            .coord(CoordWrite::Put {
                kind: REPLY.into(),
                id: format!("{id:020}"),
                doc,
                expect: Some(0),
            })
            .await
            .map_err(|e| e.to_string())?
        {
            CoordDone::Saved(_) => Ok(id),
            _ => Err("a reply with that id exists; try again".into()),
        }
    }

    /// The owner notes after `after` (a note ID), oldest first.
    pub(crate) async fn notes(&self, after: i64) -> Result<Vec<Value>, String> {
        let docs = self
            .store
            .read(|r| r.coord_all(NOTE))
            .await
            .map_err(|e| e.to_string())?;
        let checks = self.config.borrow().outgoing.clone();
        docs.into_iter()
            .filter_map(|d| {
                let id = d.id.parse::<i64>().ok()?;
                (id > after).then_some((id, d))
            })
            .take(NOTES_MAX)
            .map(|(id, d)| {
                let note: NoteDoc = serde_json::from_str(&d.body)
                    .map_err(|_| format!("voice note {id} is damaged"))?;
                let text = display(&note.text);
                let text = if text.trim().is_empty()
                    || crate::relay::text::check(&text, &checks).is_err()
                {
                    "[voice note withheld by outgoing text policy]".into()
                } else {
                    text
                };
                Ok(json!({"id": id, "at_ms": d.at_ms, "text": text}))
            })
            .collect()
    }

    /// Lifts the hold (`cataly voice restart`).
    pub(crate) async fn lift(&self) -> Result<Option<String>, String> {
        let held = self.held().await.map_err(|e| e.0)?;
        self.store
            .coord(CoordWrite::Delete {
                kind: HOLD.into(),
                id: HOLD.into(),
            })
            .await
            .map_err(|e| e.to_string())?;
        Ok(held)
    }

    /// The lead's live session ID when it can take a voice request now (VOICE req. 73). A sleeping
    /// lead can: the request waits in its inbox and wakes it on the same session.
    async fn lead_ready(&self) -> Result<Option<String>, String> {
        let view = self.lead.view().await;
        if let Some(asleep) = view.asleep {
            return Ok(Some(asleep.session_id));
        }
        if view.phase != Phase::Live {
            return Err("the lead is not running".into());
        }
        let Some(s) = view.session else {
            return Err("the lead has no session".into());
        };
        if !s.dialogs.is_empty() {
            return Err("the lead has a pending approval or question".into());
        }
        if s.input_blocked || s.quota_blocked.is_some() || s.reason.is_some() {
            return Err("the lead cannot take input now".into());
        }
        Ok(s.session_id)
    }

    /// Waits up to 10 s from `sent` for the request to show in the same lead session.
    async fn proven(&self, request_id: &str, session: Option<&str>, sent: Instant) -> bool {
        loop {
            if let Ok(Some(r)) = self.lead.receipt(request_id).await
                && r.state == ReceiptState::Delivered
            {
                let now = self.lead.snapshot().and_then(|s| s.session_id.clone());
                return session.is_some() && now.as_deref() == session;
            }
            if sent.elapsed() >= RECEIPT_WITHIN {
                return false;
            }
            tokio::time::sleep(RECEIPT_POLL).await;
        }
    }
}

impl<R: Runtime> VoiceHost for HubVoice<R> {
    async fn connect(&self, tls: bool, host: &str, port: u16) -> Result<Box<dyn Io>, String> {
        let io = http::connect(tls, host, port).await?;
        Ok(Box::new(io))
    }

    async fn post_json(&self, url: &str, key: &str, body: Vec<u8>, deadline: Duration) -> Posted {
        let split = url
            .find("://")
            .map(|i| i + 3)
            .and_then(|start| url.get(start..).map(|rest| (start, rest)))
            .map(|(start, rest)| start + rest.find('/').unwrap_or(rest.len()));
        let (Some(origin), Some(path)) = (
            split.and_then(|i| url.get(..i)),
            split.and_then(|i| url.get(i..)),
        ) else {
            return Posted::Failed("bad URL".into());
        };
        let base = match Base::parse(origin) {
            Ok(b) => b,
            Err(e) => return Posted::Failed(e),
        };
        let Ok(auth) = HeaderValue::from_str(&format!("Bearer {key}")) else {
            return Posted::Failed("the key is not a valid header value".into());
        };
        let req = Request {
            method: Method::POST,
            path,
            headers: vec![(AUTHORIZATION, auth)],
            json: Some(body.into()),
            kind: Kind::Once,
        };
        let policy = Policy {
            attempt: deadline,
            attempts: 1,
            budget: Duration::ZERO,
        };
        match http::call(&base, &req, policy, |_| {}).await {
            Outcome::Done(r) => Posted::Done(r.body.to_vec()),
            Outcome::Rejected(r) => Posted::Rejected(r.status, r.body.to_vec()),
            Outcome::RateLimited(_) => Posted::Rejected(429, Vec::new()),
            Outcome::Uncertain(why) => Posted::Uncertain(why),
            Outcome::Failed(why) => Posted::Failed(why),
        }
    }

    async fn pass_to_lead(&self, request_id: &str, text: &str) -> Passed {
        let session = match self.lead_ready().await {
            Ok(s) => s,
            Err(why) => return Passed::Refused(why),
        };
        let sent = Instant::now();
        // Spoken live in this hub run and never resent, so it takes the early wake (decision 15).
        let receipt = self
            .lead
            .deliver_live(Message {
                sender: "voice".into(),
                text: text.into(),
                urgent: true,
                owner: true,
                identity: None,
                request_id: Some(request_id.into()),
            })
            .await;
        match receipt {
            // The inbox may have written it before failing: never resent, never claimed.
            Err(e) => {
                log::warn("voice request not confirmed", &[("error", &e)]);
                Passed::Unproven
            }
            Ok(r) if r.state == ReceiptState::Failed => Passed::Refused(
                r.reason
                    .unwrap_or_else(|| "the lead's inbox refused it".into()),
            ),
            Ok(r) if r.state == ReceiptState::Duplicate => {
                Passed::Refused("the same request is already with the lead".into())
            }
            Ok(_) => {
                if self.proven(request_id, session.as_deref(), sent).await {
                    Passed::Received
                } else {
                    Passed::Unproven
                }
            }
        }
    }

    async fn status(&self, part: StatusPart) -> StatusRead {
        let text = match part {
            StatusPart::Lanes => {
                let view = self.lead.view().await;
                let lead = match &view.session {
                    Some(s) => format!(
                        "lead: {}, since {}",
                        format!("{:?}", s.status).to_lowercase(),
                        crate::jobs::instant_text(s.updated_ms)
                    ),
                    None => format!("lead: {:?}", view.phase).to_lowercase(),
                };
                self.lanes.status_lines(&[lead]).await
            }
            StatusPart::Reports => self.lanes.newest_reports(8, cataly_voice::REPORT_MAX).await,
        };
        StatusRead {
            part,
            read_ms: now_ms(),
            text,
        }
    }

    async fn post(&self, text: &str) -> Result<(), String> {
        let text = display(text);
        if text.is_empty() {
            return Err("an empty note is refused".into());
        }
        let checks = self.config.borrow().outgoing.clone();
        crate::relay::text::check(&text, &checks)
            .map_err(|_| "refused by the outgoing text checks".to_string())?;
        let kept = self
            .store
            .read(|r| r.coord_all(NOTE))
            .await
            .map_err(|e| e.to_string())?;
        // The oldest notes make room, so the store keeps at most `NOTES_MAX`.
        for old in kept.iter().take((kept.len() + 1).saturating_sub(NOTES_MAX)) {
            self.store
                .coord(CoordWrite::Delete {
                    kind: NOTE.into(),
                    id: old.id.clone(),
                })
                .await
                .map_err(|e| e.to_string())?;
        }
        let last = kept
            .iter()
            .filter_map(|d| d.id.parse::<i64>().ok())
            .max()
            .unwrap_or(0);
        let id = (now_ms() * 1000).max(last + 1);
        let doc = serde_json::to_string(&NoteDoc { text }).map_err(|e| e.to_string())?;
        match self
            .store
            .coord(CoordWrite::Put {
                kind: NOTE.into(),
                id: format!("{id:020}"),
                doc,
                expect: Some(0),
            })
            .await
            .map_err(|e| e.to_string())?
        {
            CoordDone::Saved(_) => Ok(()),
            _ => Err("a note with that id exists".into()),
        }
    }

    async fn ledger(&self, zone: &str) -> Result<(Day, f64), LedgerError> {
        let day = today(zone)?;
        let days = self.days().await?;
        let total = days.iter().map(|(_, _, r)| r.speech_seconds).sum();
        let row = days
            .into_iter()
            .find(|(d, _, _)| *d == day)
            .map_or_else(DayDoc::default, |(_, _, r)| r);
        Ok((
            Day {
                day,
                speech_seconds: row.speech_seconds,
                sessions: row.sessions,
                spend_usd: row.spend_usd,
            },
            total,
        ))
    }

    async fn record(
        &self,
        zone: &str,
        speech_seconds: f64,
        sessions: u32,
        spend_usd: f64,
    ) -> Result<(), LedgerError> {
        self.change_day(zone, |r| {
            r.speech_seconds += speech_seconds;
            r.sessions = r.sessions.saturating_add(sessions);
            r.spend_usd += spend_usd;
            true
        })
        .await
        .map(drop)
    }

    async fn held(&self) -> Result<Option<String>, LedgerError> {
        let doc = self
            .store
            .read(|r| r.coord(HOLD, HOLD))
            .await
            .map_err(ledger_error)?;
        match doc {
            None => Ok(None),
            Some(d) => serde_json::from_str::<HoldDoc>(&d.body)
                .map(|h| Some(display(&h.reason)))
                .map_err(|_| LedgerError("the voice hold record is damaged".into())),
        }
    }

    async fn hold(&self, reason: &str) -> Result<(), LedgerError> {
        let reason = display(reason);
        let doc = serde_json::to_string(&HoldDoc {
            reason: reason.clone(),
        })
        .map_err(ledger_error)?;
        log::warn("voice held", &[("reason", &reason)]);
        self.store
            .coord(CoordWrite::Put {
                kind: HOLD.into(),
                id: HOLD.into(),
                doc,
                expect: None,
            })
            .await
            .map(drop)
            .map_err(ledger_error)
    }

    async fn replies(&self) -> Result<Vec<Reply>, LedgerError> {
        let docs = self
            .store
            .read(|r| r.coord_all(REPLY))
            .await
            .map_err(ledger_error)?;
        docs.into_iter()
            .map(|d| {
                let id = d.id.parse::<i64>().map_err(ledger_error)?;
                let r: ReplyDoc = serde_json::from_str(&d.body).map_err(ledger_error)?;
                Ok(Reply {
                    id,
                    request_id: r.request_id,
                    subject: r.subject,
                    text: r.text,
                    spoken: r.spoken,
                })
            })
            .collect()
    }

    async fn spoken(&self, id: i64, spoken: usize) -> Result<(), LedgerError> {
        let key = format!("{id:020}");
        let k = key.clone();
        let Some(d) = self
            .store
            .read(move |r| r.coord(REPLY, &k))
            .await
            .map_err(ledger_error)?
        else {
            return Ok(());
        };
        let mut r: ReplyDoc = serde_json::from_str(&d.body).map_err(ledger_error)?;
        let write = if spoken >= r.text.len() {
            CoordWrite::Delete {
                kind: REPLY.into(),
                id: key,
            }
        } else {
            r.spoken = spoken;
            CoordWrite::Put {
                kind: REPLY.into(),
                id: key,
                doc: serde_json::to_string(&r).map_err(ledger_error)?,
                expect: Some(d.version),
            }
        };
        self.store
            .coord(write)
            .await
            .map(drop)
            .map_err(ledger_error)
    }

    fn log(&self, message: &str) {
        log::info("voice", &[("note", &message)]);
    }

    async fn cap_notice_due(&self, zone: &str) -> bool {
        self.change_day(zone, |r| !std::mem::replace(&mut r.notice, true))
            .await
            .unwrap_or(false)
    }
}
