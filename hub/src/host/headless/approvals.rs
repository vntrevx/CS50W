//! Browser approvals are projections of a local child's pending openings, never raw dialogs.

#[cfg(test)]
mod tests;

use ring::rand::{SecureRandom as _, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::watch;

use super::{Dialog, Inner, PendingDialog, Session, Snapshot, State, dialogs, spend_offer};
use crate::config::Config;
use crate::sys::secrets::mask_all;

/// Do not shorten an operation the owner needs to inspect. Leave oversized prompts to the CLI.
const TEXT_MAX: usize = 4096;

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Decision {
    ApproveOnce,
    Deny,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    Disabled,
    Stale,
    Busy,
    Ambiguous,
}

#[derive(Serialize)]
pub(crate) struct Approval {
    ticket: String,
    title: String,
    message: String,
}

/// Only stored in the headless child's state, outside all snapshot/event/native RPC types.
pub(super) struct Opening {
    ticket: String,
    allow: &'static str,
}

impl Opening {
    pub(super) fn new(frame: &Value, dialog: &Dialog) -> Option<Self> {
        let fields = frame.as_object()?;
        if dialog.kind != dialogs::DialogKind::Approval
            || dialog.id.len() > 128
            || !dialog.id.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
            || fields.keys().any(|key| {
                !matches!(key.as_str(), "type" | "id" | "method" | "title" | "message" | "options")
            })
            || fields.get("message").is_some_and(|m| !m.is_string())
        {
            return None;
        }
        let options = fields.get("options")?.as_array()?;
        if options.len() > 16 || options.iter().any(|o| o.as_str().is_none_or(|s| s.len() > 128)) {
            return None;
        }
        let once = options.iter().filter_map(Value::as_str).filter(|o| matches!(*o, "Approve Once" | "Approve")).count();
        let deny = options.iter().filter(|o| o.as_str() == Some("Deny")).count();
        if once != 1 || deny != 1 {
            return None;
        }
        let allow = if options.iter().any(|o| o.as_str() == Some("Approve Once")) {
            "Approve Once"
        } else {
            "Approve"
        };
        let title = dialog.title.as_deref()?;
        let message = dialog.message.as_deref().unwrap_or_default();
        if !inspectable(title, message) {
            return None;
        }
        Some(Self { ticket: ticket()?, allow })
    }
}

pub(super) fn ticket() -> Option<String> {
    let mut bytes = [0; 16];
    SystemRandom::new().fill(&mut bytes).ok()?;
    Some(crate::sys::hex(&bytes))
}

fn inspectable(title: &str, message: &str) -> bool {
    if title.len().saturating_add(message.len()) > TEXT_MAX
        || [title, message].iter().any(|text| {
            text.contains("[…") || text.contains("[masked]")
                || text.chars().any(|c| (c.is_control() && c != '\n' && c != '\t')
                    || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        })
    {
        return false;
    }
    let (header, rest) = title.split_once('\n').unwrap_or((title, ""));
    let details = if message.is_empty() { rest } else if rest.is_empty() { message } else { return false };
    let details = if details.starts_with("Reason: ") {
        details.split_once('\n').map_or("", |(_, body)| body)
    } else {
        details
    };
    match header {
        "Allow tool: bash" => details.strip_prefix("Command: ").is_some_and(|cmd| !cmd.trim().is_empty()),
        "Allow tool: eval" => details.split_once('\n').is_some_and(|(language, code)| {
            matches!(language, "Language: javascript" | "Language: python" | "Language: js" | "Language: py")
                && code.strip_prefix("Code:\n").is_some_and(|code| !code.trim().is_empty())
        }),
        _ => false,
    }
}

/// Project and authorize with the same policy; a redacted operation would hide part of the decision.
fn safe_text(pending: &PendingDialog, config: &Config) -> Option<(String, String)> {
    let dialog = &pending.dialog;
    if spend_offer(dialog, &config.sessions.spend_phrases) {
        return None;
    }
    let title = dialog.title.as_deref()?;
    let message = dialog.message.as_deref().unwrap_or_default();
    const SENSITIVE: &[&str] = &[
        "coupon", "credit", "purchase", "payment", "billing", "secret.show", "password",
        "passwd", "credential", "api_key", "api-key", "access_token", "private key",
        "authorization:", ".ssh/", ".env",
    ];
    for text in [title, message] {
        let lower = text.to_ascii_lowercase();
        if SENSITIVE.iter().any(|word| lower.contains(word)) {
            return None;
        }
    }
    // Stock OMP puts the whole prompt in `title`. Keep the heading a single line and place
    // every detail in the preformatted message, so code and shell line breaks remain inspectable.
    let (title, inline) = title.split_once('\n').unwrap_or((title, ""));
    let message = if message.is_empty() { inline } else { message };
    let masked = (mask_all(title), mask_all(message));
    (masked.0 == title && masked.1 == message).then_some(masked)
}

impl Session {
    pub(crate) fn approvals(&self, expected: &Snapshot, config: &Config, limit: usize) -> Vec<Approval> {
        let st = self.inner.lock();
        if !config.web.remote_approvals || !self.inner.dialog_binding(&st, expected) {
            return Vec::new();
        }
        st.dialogs.iter().filter_map(|pending| {
            let opening = pending.approval.as_ref()?;
            let (title, message) = safe_text(pending, config)?;
            Some(Approval { ticket: opening.ticket.clone(), title, message })
        }).take(limit).collect()
    }

    pub(crate) fn has_approval(&self, ticket: &str) -> bool {
        self.inner.lock().dialogs.iter().any(|p| {
            p.approval.as_ref().is_some_and(|opening| opening.ticket == ticket)
        })
    }

    pub(crate) async fn decide_approval<G>(
        &self,
        expected: &Snapshot,
        ticket: &str,
        decision: Decision,
        config: &watch::Receiver<Arc<Config>>,
        current: impl FnOnce() -> Option<G> + Send,
    ) -> Result<(), Refusal> {
        let _busy = self.begin().map_err(|_| Refusal::Busy)?;
        let inner = &self.inner;
        let slot = inner.rpc.reserve_send().await.map_err(|_| Refusal::Stale)?;
        let answer = {
            // Keep the captured owner slot current until the child consumes its exact ticket.
            // The lock order is owner slot, then child; neither guard crosses an await.
            let _current = current().ok_or(Refusal::Stale)?;
            let mut st = inner.lock();
            let policy = config.borrow();
            if !policy.web.remote_approvals {
                return Err(Refusal::Disabled);
            }
            if !inner.dialog_binding(&st, expected) {
                return Err(Refusal::Stale);
            }
            let (pending, opening) = st.dialogs.iter().find_map(|pending| {
                let opening = pending.approval.as_ref().filter(|o| o.ticket == ticket)?;
                Some((pending, opening))
            }).ok_or(Refusal::Stale)?;
            safe_text(pending, &policy).ok_or(Refusal::Stale)?;
            let label = match decision {
                Decision::ApproveOnce => opening.allow,
                Decision::Deny => "Deny",
            };
            let frame = dialogs::answer_frame(&pending.dialog, &json!({"value": label})).ok_or(Refusal::Stale)?;
            let id = pending.dialog.id.clone();
            inner.remove_dialog(&mut st, &id);
            frame.to_map()
        };
        let write = PendingWrite::new(inner, "approval write unconfirmed; do not resend");
        slot.send(&answer).await.map_err(|_| Refusal::Ambiguous)?;
        write.confirm();
        Ok(())
    }
}

impl Inner {
    pub(super) fn dialog_binding(&self, st: &State, expected: &Snapshot) -> bool {
        self.worker.is_none()
            && self.view == expected.view
            && !self.rpc.closed()
            && self.rpc.dropped_events() == 0
            && st.fault.is_none()
            && st.held.is_none()
            && st.quota_blocked.is_none()
            && !st.stopping
            && st.stop.is_none()
            && st.bound.as_ref().is_some_and(|(id, file)| {
                expected.session_id.as_ref() == Some(id)
                    && expected.session_file.as_ref() == Some(file)
                    && st.latest.as_ref().is_some_and(|s| {
                        s.session_id == *id && s.session_file == *file && !s.extra_usage
                    })
            })
    }
}

/// After consumption, neither a failed nor an abandoned write can be retried.
pub(super) struct PendingWrite<'a>(Option<(&'a Inner, &'static str)>);

impl<'a> PendingWrite<'a> {
    pub(super) const fn new(inner: &'a Inner, fault: &'static str) -> Self {
        Self(Some((inner, fault)))
    }

    pub(super) fn confirm(mut self) {
        self.0 = None;
    }
}

impl Drop for PendingWrite<'_> {
    fn drop(&mut self) {
        if let Some((inner, fault)) = self.0 {
            inner.fault(fault);
        }
    }
}
