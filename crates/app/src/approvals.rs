//! Owner-wide approval requests: browser tickets are never OMP dialog IDs or room scoped.

#[path = "approvals_forms.rs"]
mod forms;
pub(crate) use forms::{
    FieldAnswer, FieldKind, FormAnswer, FormCard, FormField, FormKind, FormList,
};

use proto::{ErrorBody, web};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Decision {
    ApproveOnce,
    Deny,
}

#[derive(Debug)]
pub(crate) enum Request {
    List,
    ListForms,
    Decide { ticket: String, decision: Decision },
    RespondForm { ticket: String, answer: FormAnswer },
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Owner {
    Lead,
    Lane,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct Approval {
    pub(crate) ticket: String,
    pub(crate) owner: Owner,
    pub(crate) lane: Option<String>,
    pub(crate) room: Option<String>,
    pub(crate) title: String,
    pub(crate) message: String,
}

#[derive(Deserialize)]
struct Listing {
    enabled: bool,
    approvals: Vec<Approval>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) enum List {
    #[default]
    Unread,
    Loading,
    Off,
    Ready(Vec<Approval>),
    Failed,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Sent(Decision),
    Answered,
    Cancelled,
    InvalidForm,
    Refused,
    Uncertain,
}

enum Pending {
    Approval(String),
    Form(String),
}

impl Pending {
    fn ticket(&self) -> &str {
        match self {
            Self::Approval(ticket) | Self::Form(ticket) => ticket,
        }
    }
}

#[derive(Default)]
pub(crate) struct Inbox {
    list: List,
    forms: FormList,
    forms_refreshing: bool,
    pending: Option<Pending>,
    outcome: Option<Outcome>,
    // An uncertain send can leave the same ticket listed. Do not offer it again, even
    // when the socket reconnects; forget it when a fresh enabled listing omits it.
    submitted: BTreeSet<String>,
    submitted_forms: BTreeSet<String>,
    revision: u64,
}

impl Inbox {
    pub(crate) const fn list(&self) -> &List {
        &self.list
    }

    pub(crate) const fn forms(&self) -> &FormList {
        &self.forms
    }

    pub(crate) const fn forms_refreshing(&self) -> bool {
        self.forms_refreshing
    }

    pub(crate) fn pending(&self) -> Option<&str> {
        self.pending.as_ref().map(Pending::ticket)
    }

    pub(crate) fn pending_form(&self) -> Option<&str> {
        match &self.pending {
            Some(Pending::Form(ticket)) => Some(ticket),
            Some(Pending::Approval(_)) | None => None,
        }
    }

    pub(crate) const fn outcome(&self) -> Option<&Outcome> {
        self.outcome.as_ref()
    }

    pub(crate) const fn revision(&self) -> u64 {
        self.revision
    }

    pub(crate) fn loading(&mut self, explicit: bool) {
        if explicit || self.list == List::Unread {
            self.set_list(List::Loading);
        }
        if explicit {
            self.set_forms_refreshing(true);
        }
    }

    /// A stale, repeated or synthetic browser action never reaches the transport.
    pub(crate) fn begin(&mut self, request: &Request) -> bool {
        let pending = match request {
            Request::Decide { ticket, .. } if matches!(&self.list, List::Ready(cards)
                if cards.iter().any(|card| card.ticket == *ticket)) => Pending::Approval(ticket.clone()),
            Request::RespondForm { ticket, answer } if !self.forms_refreshing
                && matches!(&self.forms, FormList::Ready(list)
                    if list.forms.iter().any(|card| card.ticket == *ticket && card.accepts(answer))) =>
            {
                Pending::Form(ticket.clone())
            }
            Request::List | Request::ListForms | Request::Decide { .. } | Request::RespondForm { .. } =>
                return false,
        };
        if self.pending.is_some() {
            return false;
        }
        self.pending = Some(pending);
        self.outcome = None;
        self.changed();
        true
    }

    pub(crate) fn reply(&mut self, request: &Request, reply: Result<Value, ErrorBody>) {
        match request {
            Request::List => {
                let list = match reply.ok().and_then(|value| serde_json::from_value::<Listing>(value).ok()) {
                    Some(Listing { enabled: true, mut approvals }) => {
                        self.submitted.retain(|ticket| approvals.iter().any(|card| &card.ticket == ticket));
                        approvals.retain(|card| !self.submitted.contains(&card.ticket));
                        List::Ready(approvals)
                    }
                    Some(Listing { enabled: false, .. }) => List::Off,
                    None => List::Failed,
                };
                self.set_list(list);
            }
            Request::ListForms => {
                let forms = FormList::received(reply, &mut self.submitted_forms);
                self.set_forms(forms);
                self.set_forms_refreshing(false);
            }
            Request::Decide { decision, .. } => {
                let outcome = match reply {
                    Ok(Value::Object(fields)) if fields.is_empty() => Outcome::Sent(*decision),
                    Err(error) if !matches!(error.code.as_str(), "gate" | "internal") => Outcome::Refused,
                    Ok(_) | Err(_) => Outcome::Uncertain,
                };
                self.finish(outcome);
            }
            Request::RespondForm { answer, .. } => {
                let outcome = match reply {
                    Ok(Value::Object(fields)) if fields.is_empty() => match answer {
                        FormAnswer::Cancel => Outcome::Cancelled,
                        FormAnswer::Confirm { .. } | FormAnswer::Submit { .. } => Outcome::Answered,
                    },
                    Err(error) if error.code == web::BAD_REQUEST => Outcome::InvalidForm,
                    Err(error) if !matches!(error.code.as_str(), "gate" | "internal") => Outcome::Refused,
                    Ok(_) | Err(_) => Outcome::Uncertain,
                };
                self.finish(outcome);
            }
        }
    }

    pub(crate) fn expire(&mut self, request: &Request) {
        match request {
            Request::List => self.set_list(List::Failed),
            Request::ListForms => {
                self.set_forms(FormList::Failed);
                self.set_forms_refreshing(false);
            }
            Request::Decide { .. } | Request::RespondForm { .. } => self.finish(Outcome::Uncertain),
        }
    }

    pub(crate) fn disconnect(&mut self) {
        self.finish(Outcome::Uncertain);
        self.set_list(List::Unread);
        self.set_forms(FormList::Unread);
        self.set_forms_refreshing(false);
    }

    fn finish(&mut self, outcome: Outcome) {
        let Some(ticket) = self.pending.take() else {
            return;
        };
        match ticket {
            Pending::Approval(ticket) => {
                if let List::Ready(cards) = &mut self.list {
                    cards.retain(|card| card.ticket != ticket);
                }
                self.submitted.insert(ticket);
            }
            Pending::Form(ticket) if outcome != Outcome::InvalidForm => {
                if let FormList::Ready(list) = &mut self.forms {
                    list.forms.retain(|card| card.ticket != ticket);
                }
                self.submitted_forms.insert(ticket);
            }
            Pending::Form(_) => {}
        }
        self.outcome = Some(outcome);
        self.changed();
    }

    fn set_list(&mut self, list: List) {
        if self.list != list {
            self.list = list;
            self.changed();
        }
    }

    fn set_forms(&mut self, forms: FormList) {
        if self.forms != forms {
            self.forms = forms;
            self.changed();
        }
    }

    fn set_forms_refreshing(&mut self, refreshing: bool) {
        if self.forms_refreshing != refreshing {
            self.forms_refreshing = refreshing;
            self.changed();
        }
    }

    fn changed(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }
}

#[cfg(test)]
#[path = "approvals_tests.rs"]
mod tests;
