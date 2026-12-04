//! Interpret only a checked subset of the OMP wire, retaining no raw HTML in browser cards.

mod choices;

use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use serde_json::{Map, Value};
use tokio::time::Instant;

use choices::{ask_fields, select_field};

use super::super::approvals::ticket;
use super::data;
use crate::config::Config;
use crate::host::dialogs::{Dialog, DialogKind};
use crate::relay::web::form::Form;
use crate::sys::secrets::mask_all;

const CARD_BYTES: usize = 4096;
pub(super) const FIELD_MAX: usize = 16;
pub(super) const OPTION_MAX: usize = 32;

#[derive(Serialize)]
pub(crate) struct FormCard {
    pub(super) ticket: String,
    kind: DialogKind,
    title: String,
    message: String,
    fields: Vec<Field>,
}

#[derive(Serialize)]
pub(super) struct Field {
    pub(super) label: String,
    pub(super) kind: FieldKind,
    pub(super) required: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) options: Vec<Choice>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) text: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(super) custom: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) recommended: Option<usize>,
    #[serde(flatten)]
    pub(super) limits: TextLimits,
}

#[derive(Default, Serialize)]
pub(super) struct TextLimits {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) min: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) max: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) min_len: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) max_len: Option<usize>,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum FieldKind {
    One,
    Many,
    Text,
    Textarea,
    Number,
}

#[derive(Serialize)]
pub(super) struct Choice {
    pub(super) label: String,
    pub(super) selected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) detail: Option<String>,
}

pub(in super::super) struct Opening {
    pub(super) card: Arc<FormCard>,
    pub(super) data: Option<Form>,
    pub(super) recommended: Option<usize>,
    pub(super) opened: Instant,
    expires: Option<Instant>,
    searchable: String,
}

impl Opening {
    pub(in super::super) fn new(frame: &Value, dialog: &Dialog) -> Option<Self> {
        let wire = frame.as_object()?;
        if wire.get("type")?.as_str()? != "extension_ui_request" || !safe_id(&dialog.id) {
            return None;
        }
        let allowed = match dialog.kind {
            DialogKind::Ask => &["questions"][..],
            DialogKind::Select => &["options", "optionDetails", "initialIndex"],
            DialogKind::Confirm => &[],
            DialogKind::Input => &["placeholder", "secret"],
            DialogKind::Editor => &["prefill", "promptStyle"],
            DialogKind::Form => &["html"],
            DialogKind::Approval | DialogKind::Unsupported => return None,
        };
        if !only(wire, &["type", "method", "id", "title", "message", "timeout"], allowed)
            || dialog.secret
            || !matches!(wire.get("secret"), None | Some(Value::Bool(false)))
            || !matches!(wire.get("promptStyle"), None | Some(Value::Bool(_)))
        {
            return None;
        }

        let opened = Instant::now();
        let expires = match wire.get("timeout") {
            Some(timeout) => Some(opened.checked_add(Duration::from_millis(timeout.as_u64()?))?),
            None => None,
        };
        let mut check = Inspect::default();
        let title = check.optional(wire, "title")?.unwrap_or_default();
        let mut message = check.optional(wire, "message")?.unwrap_or_default();
        let mut data = None;
        let fields = match dialog.kind {
            DialogKind::Ask => ask_fields(wire.get("questions")?.as_array()?, &mut check)?,
            DialogKind::Select => vec![select_field(wire, &mut check)?],
            DialogKind::Input | DialogKind::Editor => {
                let editor = dialog.kind == DialogKind::Editor;
                if let Some(placeholder) = check.optional(wire, "placeholder")? {
                    append(&mut message, &placeholder);
                }
                vec![Field::free_text(editor, check.optional(wire, "prefill")?)]
            }
            DialogKind::Form => {
                let (form, fields) = data::project(dialog.html.as_deref()?, &mut check)?;
                append(&mut message, &form.text);
                data = Some(form);
                fields
            }
            DialogKind::Confirm => Vec::new(),
            DialogKind::Approval | DialogKind::Unsupported => return None,
        };
        // A confirm or text/select prompt with no context is not an inspectable browser decision.
        if title.trim().is_empty() && message.trim().is_empty()
            && !matches!(dialog.kind, DialogKind::Ask | DialogKind::Form)
        {
            return None;
        }
        let searchable = check.finish()?;
        let recommended = if dialog.kind == DialogKind::Ask && title.is_empty() && message.is_empty() {
            match fields.as_slice() {
                [field] => recommendation(field),
                _ => None,
            }
        } else {
            None
        };
        let card = FormCard { ticket: ticket()?, kind: dialog.kind, title, message, fields };
        Some(Self { card: Arc::new(card), data, recommended, opened, expires, searchable })
    }

    pub(super) fn visible(&self, config: &Config, now: Instant) -> bool {
        self.expires.is_none_or(|deadline| now < deadline)
            && !config.sessions.spend_phrases.iter().any(|phrase| {
                let folded = phrase.split_whitespace().collect::<Vec<_>>().join(" ");
                !folded.is_empty() && self.searchable.contains(folded.as_str())
            })
    }
}

impl Field {
    fn choice(label: String, options: Vec<Choice>, multi: bool) -> Self {
        Self {
            label, options,
            kind: if multi { FieldKind::Many } else { FieldKind::One },
            required: true, text: None, custom: false, recommended: None, limits: TextLimits::default(),
        }
    }

    fn free_text(editor: bool, text: Option<String>) -> Self {
        Self {
            label: "Answer".into(),
            kind: if editor { FieldKind::Textarea } else { FieldKind::Text },
            required: false, options: Vec::new(), text, custom: false, recommended: None,
            limits: TextLimits::default(),
        }
    }
}

// Automatic responses have a stricter admission rule than manual forms: exact question wording
// and a finite disjoint set of presentation values, no descriptions or other surrounding context.
fn recommendation(field: &Field) -> Option<usize> {
    let vocabulary: &[&str] = match field.label.as_str() {
        "Which color?" | "Which color should I use?" | "Pick a color." => &[
            "Red", "Blue", "Green", "Yellow", "Black", "White", "Purple", "Orange", "Gray",
        ],
        "Which theme?" | "Which theme should I use?" => &["Light", "Dark", "System"],
        _ => return None,
    };
    (matches!(field.kind, FieldKind::One) && field.options.len() >= 2
        && field.options.iter().all(|choice| choice.detail.is_none() && vocabulary.contains(&choice.label.as_str())))
        .then_some(field.recommended).flatten()
}

fn safe_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_.:".contains(&c))
}

fn only(map: &Map<String, Value>, base: &[&str], extra: &[&str]) -> bool {
    map.keys().all(|key| base.contains(&key.as_str()) || extra.contains(&key.as_str()))
}

fn append(text: &mut String, line: &str) {
    if !line.is_empty() {
        if !text.is_empty() { text.push('\n'); }
        text.push_str(line);
    }
}

#[derive(Default)]
pub(super) struct Inspect(String);

impl Inspect {
    fn optional(&mut self, map: &Map<String, Value>, key: &str) -> Option<Option<String>> {
        match map.get(key) {
            Some(value) => self.text(value.as_str()?).map(Some),
            None => Some(None),
        }
    }

    pub(super) fn text(&mut self, text: &str) -> Option<String> {
        if self.0.len().saturating_add(text.len()).saturating_add(1) > CARD_BYTES
            || !plain(text)
            || text.contains("[…")
            || text.contains("[masked]")
            || text.split('<').skip(1).any(|tail| {
                tail.as_bytes().first().is_some_and(|byte| byte.is_ascii_alphabetic() || b"/!?".contains(byte))
            })
            || mask_all(text) != text
        {
            return None;
        }
        self.0.push_str(text);
        self.0.push(' ');
        Some(text.to_owned())
    }

    fn finish(self) -> Option<String> {
        let lower = self.0.to_lowercase();
        let folded = lower.split_whitespace().collect::<Vec<_>>().join(" ");
        const PHRASES: &[&str] = &[
            "api key", "api_key", "api-key", "access token", "private key", "signing key", "secret.show",
            "one-time code", "enable overage", "extra usage", "usage reset", "pay as you go", "top up",
            "upgrade your plan", "credit card", "sign in", "log in", "always allow", "this session",
            "api credentials", "apikey", "privatekey", "accesstoken", "may i ", "can i ", "should i proceed",
            "locked account", "remember my choice", "saved reset", "reset now", "for all sessions",
            "권한", "승인", "허용", "결제", "과금", "비밀번호", "자격 증명", "쿠폰", "크레딧", "리셋",
        ];
        const WORDS: &[&str] = &[
            "approve", "approves", "approval", "authorize", "authorise", "authorization", "permission", "permissions",
            "permit", "grant", "allow", "deny", "consent", "privilege", "privileges", "sudo", "execute", "shell", "command",
            "purchase", "pay", "payment", "billing", "redeem", "coupon", "coupons", "credit", "credits", "overage", "quota",
            "spend", "cost", "charges", "passwd", "password", "passphrase", "credentials", "credential", "otp", "secret",
            "token", "oauth", "bearer", "unlock", "bypass", "deploy", "delete", "transfer", "commit", "publish",
            "proceed", "continue", "accept", "authorizeonce", "approveonce", "allowonce", "login",
        ];
        if PHRASES.iter().any(|phrase| folded.contains(phrase))
            || folded.split(|c: char| !c.is_alphanumeric()).any(|word| WORDS.contains(&word))
        {
            return None;
        }
        Some(folded)
    }
}

pub(super) fn plain(text: &str) -> bool {
    !text.chars().any(|c| {
        c.is_control() && !matches!(c, '\n' | '\r' | '\t')
            || matches!(c, '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
    })
}
