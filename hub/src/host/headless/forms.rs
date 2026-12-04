//! One-use non-authority responses for the local, bound OMP child.

mod data;
mod projection;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use super::approvals::PendingWrite;
use super::{Dialog, PendingDialog, Session, Snapshot, dialogs};
use crate::config::Config;
use crate::host::dialogs::{AnswerFrame, DialogKind};
use crate::sys::secrets::mask_all;

pub(crate) use projection::FormCard;
pub(super) use projection::Opening;

const TEXT_MAX: usize = 8192;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum FormAnswer {
    Cancel {},
    Confirm { confirmed: bool },
    Submit { fields: Vec<FieldAnswer> },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FieldAnswer {
    #[serde(default)]
    selected: Vec<usize>,
    #[serde(default, deserialize_with = "present_text")]
    text: Option<String>,
}

fn present_text<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

impl FieldAnswer {
    fn valid(&self) -> bool {
        self.selected.len() <= projection::OPTION_MAX
            && self.selected.iter().enumerate().all(|(i, index)| {
                *index < projection::OPTION_MAX && !self.selected.iter().take(i).any(|before| before == index)
            })
            && self.text.as_deref().is_none_or(|text| {
                text.len() <= TEXT_MAX && projection::plain(text) && mask_all(text) == text
            })
    }

    fn picks<T>(&self, choices: &[T], label: impl Fn(&T) -> &str) -> Option<Vec<Value>> {
        self.selected.iter().map(|&index| {
            choices.get(index).map(|choice| Value::String(label(choice).to_owned()))
        }).collect()
    }
}

impl FormAnswer {
    fn valid(&self) -> bool {
        match self {
            Self::Submit { fields } => (1..=projection::FIELD_MAX).contains(&fields.len())
                && fields.iter().all(FieldAnswer::valid),
            Self::Confirm { .. } | Self::Cancel {} => true,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum FormReply<'a> {
    Owner(&'a FormAnswer),
    Recommended,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum FormRefusal {
    Stale,
    Invalid,
    Busy,
    Ambiguous,
}

pub(crate) struct FormPage {
    pub(crate) cards: Vec<Arc<FormCard>>,
    pub(crate) local_only: usize,
}

impl FormReply<'_> {
    fn frame(self, opening: &Opening, dialog: &Dialog, config: &Config, now: Instant) -> Result<AnswerFrame, FormRefusal> {
        let answer = match self {
            Self::Recommended => {
                let index = opening.recommended.filter(|_| config.web.form_auto_answer
                    && now.duration_since(opening.opened) >= config.web.form_default_after)
                    .ok_or(FormRefusal::Stale)?;
                let field = FieldAnswer { selected: vec![index], text: None };
                ask_answer(dialog, &[field]).ok_or(FormRefusal::Stale)?
            }
            Self::Owner(FormAnswer::Cancel {}) => return Ok(AnswerFrame::cancel(&dialog.id)),
            Self::Owner(FormAnswer::Confirm { confirmed }) if dialog.kind == DialogKind::Confirm => {
                json!({"confirmed": confirmed})
            }
            Self::Owner(FormAnswer::Confirm { .. }) => return Err(FormRefusal::Invalid),
            Self::Owner(answer @ FormAnswer::Submit { fields }) => {
                if !answer.valid() { return Err(FormRefusal::Invalid); }
                submit(opening, dialog, fields).ok_or(FormRefusal::Invalid)?
            }
        };
        dialogs::answer_frame(dialog, &answer).ok_or(FormRefusal::Invalid)
    }
}

fn submit(opening: &Opening, dialog: &Dialog, fields: &[FieldAnswer]) -> Option<Value> {
    match dialog.kind {
        DialogKind::Ask => ask_answer(dialog, fields),
        DialogKind::Form => {
            let form = opening.data.as_ref()?;
            (form.fields.len() == fields.len()).then_some(())?;
            Some(json!({"data": data::answer(form, fields)?}))
        }
        DialogKind::Input | DialogKind::Editor => {
            let [field] = fields else { return None };
            let text = field.text.as_deref().unwrap_or_default();
            if !field.selected.is_empty() || dialog.kind == DialogKind::Input && text.contains(['\n', '\r']) {
                return None;
            }
            Some(json!({"value": text}))
        }
        DialogKind::Select => {
            let [field] = fields else { return None };
            let [index] = field.selected.as_slice() else { return None };
            if field.text.is_some() { return None; }
            Some(json!({"value": dialog.options.as_ref()?.get(*index)?}))
        }
        DialogKind::Confirm | DialogKind::Approval | DialogKind::Unsupported => None,
    }
}

fn ask_answer(dialog: &Dialog, fields: &[FieldAnswer]) -> Option<Value> {
    let questions = dialog.questions.as_ref()?;
    if questions.len() != fields.len() { return None; }
    let answers = questions.iter().zip(fields).map(|(q, f)| {
        let mut answer = json!({"id": q.id, "selectedOptions": f.picks(&q.options, String::as_str)?});
        if let Some(text) = f.text.as_deref().filter(|text| !text.trim().is_empty()) {
            answer.as_object_mut()?.insert("customInput".into(), json!(text));
        }
        Some(answer)
    }).collect::<Option<Vec<_>>>()?;
    Some(json!({"answers": answers}))
}

impl Session {
    pub(crate) fn forms(&self, expected: &Snapshot, config: &Config, limit: usize) -> FormPage {
        let mut page = FormPage { cards: Vec::new(), local_only: 0 };
        let st = self.inner.lock();
        if !self.inner.dialog_binding(&st, expected) {
            return page;
        }
        let now = Instant::now();
        for pending in &st.dialogs {
            if let Some(opening) = pending.form.as_ref().filter(|opening| opening.visible(config, now)) {
                if page.cards.len() < limit {
                    page.cards.push(Arc::clone(&opening.card));
                }
            } else if pending.dialog.kind != DialogKind::Approval {
                page.local_only += 1;
            }
        }
        page
    }

    pub(crate) fn has_form(&self, ticket: &str) -> bool {
        self.inner.lock().dialogs.iter().any(|pending| by_ticket(pending, ticket).is_some())
    }

    pub(crate) async fn respond_form<G>(
        &self,
        expected: &Snapshot,
        ticket: &str,
        reply: FormReply<'_>,
        config: &watch::Receiver<Arc<Config>>,
        current: impl FnOnce() -> Option<G> + Send,
    ) -> Result<(), FormRefusal> {
        let _busy = self.begin().map_err(|_| FormRefusal::Busy)?;
        let inner = &self.inner;
        let slot = inner.rpc.reserve_send().await.map_err(|_| FormRefusal::Stale)?;
        let frame = {
            // Owner slot then child, as for approvals. No guard survives the write await.
            let _current = current().ok_or(FormRefusal::Stale)?;
            let mut st = inner.lock();
            let policy = config.borrow();
            if !inner.dialog_binding(&st, expected) {
                return Err(FormRefusal::Stale);
            }
            let (pending, opening) = st.dialogs.iter().find_map(|pending| {
                Some((pending, by_ticket(pending, ticket)?))
            }).ok_or(FormRefusal::Stale)?;
            let now = Instant::now();
            if !opening.visible(&policy, now) {
                return Err(FormRefusal::Stale);
            }
            let frame = reply.frame(opening, &pending.dialog, &policy, now)?;
            let id = pending.dialog.id.clone();
            inner.remove_dialog(&mut st, &id);
            frame.to_map()
        };
        let write = PendingWrite::new(inner, "form response write unconfirmed; do not resend");
        slot.send(&frame).await.map_err(|_| FormRefusal::Ambiguous)?;
        write.confirm();
        Ok(())
    }
}

fn by_ticket<'a>(pending: &'a PendingDialog, ticket: &str) -> Option<&'a Opening> {
    pending.form.as_ref().filter(|opening| opening.card.ticket == ticket)
}

/// Only admitted defaults enter the bounded hub-wide timer queue. Under pressure a prompt
/// remains an ordinary manually answerable card rather than spawning unbounded tasks.
#[derive(Clone, Debug)]
pub(crate) struct FormTimers {
    config: watch::Receiver<Arc<Config>>,
    sender: mpsc::Sender<ScheduledForm>,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ScheduledForm {
    pub(crate) due: Instant,
    pub(crate) ticket: String,
}

impl FormTimers {
    pub(crate) fn new(config: watch::Receiver<Arc<Config>>, sender: mpsc::Sender<ScheduledForm>) -> Self {
        Self { config, sender }
    }

    pub(super) fn schedule(&self, opening: &Opening) {
        let policy = self.config.borrow();
        if policy.web.form_auto_answer && opening.recommended.is_some()
            && let Some(due) = opening.opened.checked_add(policy.web.form_default_after)
            && opening.visible(&policy, due)
        {
            // A closed/full scheduler never turns into a late, retried default.
            match self.sender.try_send(ScheduledForm { due, ticket: opening.card.ticket.clone() }) {
                Ok(()) | Err(mpsc::error::TrySendError::Closed(_) | mpsc::error::TrySendError::Full(_)) => {}
            }
        }
    }
}
