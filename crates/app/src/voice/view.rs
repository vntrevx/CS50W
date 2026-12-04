//! Projects native voice status and notes into a plain-text dialog view.

use proto::web::CALL_MAX;
use serde::Serialize;
use serde_json::Value;
use std::fmt::Write as _;

const NOTE_LIMIT: usize = 40;
const NOTE_CHARS: usize = 2_000;

#[derive(Clone, Default)]
pub(crate) struct VoiceView {
    pub(crate) status: String,
    pub(crate) offer: Option<String>,
    pub(crate) can_start: bool,
    pub(crate) starting: bool,
    pub(crate) live: bool,
    pub(crate) closed: bool,
    pub(crate) other_call: bool,
    pub(crate) notes: Vec<String>,
    pub(crate) notes_pending: bool,
    pub(crate) notes_error: Option<String>,
}

/// Consent binds to the offer and exact replacement target shown together, not to a later read.
#[derive(Serialize)]
pub(super) struct JoinOffer {
    offer_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    replace: Option<String>,
}

impl VoiceView {
    pub(super) fn status_read(&mut self, response: Result<Value, String>) -> Option<JoinOffer> {
        self.can_start = false;
        self.other_call = false;
        self.offer = None;
        let v = match response {
            Ok(v) => v,
            Err(why) => {
                self.status = format!("음성을 쓸 수 없어요: {why}");
                return None;
            }
        };
        self.other_call = v["active_call"].is_string() || v["browser"] == true;
        self.offer = offer_text(&v);
        let blocked = if let Some(reason) = v["held"].as_str() {
            Some(format!("음성이 보류됐어요: {reason}"))
        } else if v["state"] == "checking" {
            Some("허브가 음성 설정을 확인하는 중이에요. 잠시 후 상태를 새로 확인해 주세요.".into())
        } else if v["state"] != "running" {
            Some(format!(
                "음성이 꺼져 있어요: {}. OMP 로그인과 별도로 음성 공급자 키와 설정이 필요해요. 서버에서 cataly setup --voice on으로 확인해 주세요.",
                v["reason"].as_str().unwrap_or("설정을 확인해 주세요")
            ))
        } else if let Some(reason) = v["offer_reason"].as_str() {
            Some(format!("통화를 시작할 수 없어요: {reason}"))
        } else {
            None
        };
        if let Some(status) = blocked {
            self.status = status;
            return None;
        }
        let replace = match v.get("active_call") {
            Some(Value::Null) if !self.other_call => Some(None),
            Some(value) => opaque_id(value).map(|id| Some(id.to_owned())),
            None => None,
        };
        let binding = match (opaque_id(&v["offer_id"]), replace, &self.offer) {
            (Some(offer_id), Some(replace), Some(_)) => Some(JoinOffer {
                offer_id: offer_id.to_owned(),
                replace,
            }),
            _ => None,
        };
        self.can_start = binding.is_some();
        self.status = match (self.can_start, self.other_call) {
            (true, true) => "다른 창에서 통화 중이에요. 확인하면 이 창으로 전환할 수 있어요.",
            (true, false) => "통화를 시작할 수 있어요.",
            (false, true) => "다른 창에서 통화 중이에요. 상태를 새로 확인해 주세요.",
            (false, false) => "통화 조건을 확인할 수 없어요.",
        }
        .into();
        binding
    }

    pub(super) fn notes_read(&mut self, response: Result<Value, String>) {
        self.notes_pending = false;
        match response.and_then(|v| notes(&v).map_err(str::to_owned)) {
            Ok(notes) => {
                self.notes = notes;
                self.notes_error = None;
            }
            Err(why) => {
                self.notes.clear();
                self.notes_error = Some(format!("음성 노트를 읽을 수 없어요: {why}"));
            }
        }
    }
}

pub(super) fn opaque_id(value: &Value) -> Option<&str> {
    value.as_str().filter(|id| !id.is_empty() && id.len() <= CALL_MAX)
}

fn offer_text(v: &Value) -> Option<String> {
    let provider = v["provider"].as_str()?;
    let model = v["speech_model"].as_str()?;
    let transport = v["transport"].as_str()?;
    let caps = &v["caps"];
    let minutes = caps["daily_minutes"].as_u64()?;
    let spending = caps["spending_cap_usd"].as_f64()?;
    let mut text = format!(
        "유료 통화: {provider} · {model} ({transport}) · 하루 {minutes}분, 백엔드 지출 {spending:.2} USD 한도"
    );
    if let Some(total) = caps["total_minutes"].as_u64().filter(|t| *t > 0) {
        let _ = write!(text, ", 전체 {total}분");
    }
    let price = caps["speech_price_per_minute"].as_f64()?;
    let estimate = caps["estimated_daily_usd"].as_f64()?;
    let _ = write!(
        text,
        " · 음성 분당 {price:.4} USD, 하루 예상 {estimate:.2} USD (실제 청구액과 다를 수 있어요)"
    );
    if let Some(today) = v.get("today").filter(|t| t.is_object()) {
        let _ = write!(
            text,
            " · 오늘 {:.1}분, {:.2} USD 사용",
            today["speech_seconds"].as_f64().unwrap_or(0.0) / 60.0,
            today["spend_usd"].as_f64().unwrap_or(0.0),
        );
    }
    Some(text)
}

fn notes(v: &Value) -> Result<Vec<String>, &'static str> {
    let lines = v["notes"].as_array().ok_or("노트 형식이 올바르지 않아요.")?;
    lines
        .iter()
        .skip(lines.len().saturating_sub(NOTE_LIMIT))
        .map(|line| {
            let text = line["text"].as_str().ok_or("노트 형식이 올바르지 않아요.")?;
            // The dialog renders this as text, never HTML. Preserve line breaks but not controls.
            Ok(text
                .chars()
                .filter(|c| matches!(c, '\n' | '\t') || !c.is_control())
                .take(NOTE_CHARS)
                .collect())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{VoiceView, notes};
    use serde_json::{Value, json};

    #[test]
    fn paid_consent_binds_to_the_reviewed_offer_and_exact_replacement_target() {
        let mut view = VoiceView::default();
        let mut status = json!({
            "state": "running", "provider": "fixture", "speech_model": "test", "transport": "websocket",
            "caps": {
                "daily_minutes": 3, "spending_cap_usd": 1.0,
                "speech_price_per_minute": 0.04, "estimated_daily_usd": 1.12,
            },
            "offer_id": "ab".repeat(16), "active_call": "cd".repeat(16), "browser": true,
        });
        let offer = view.status_read(Ok(status.clone())).unwrap();
        assert!(view.other_call);
        assert_eq!(
            json!(offer),
            json!({"offer_id": "ab".repeat(16), "replace": "cd".repeat(16)})
        );

        status["active_call"] = Value::Null;
        assert!(
            view.status_read(Ok(status.clone())).is_none(),
            "unknown replacement target"
        );
        status["browser"] = json!(false);
        assert_eq!(
            json!(view.status_read(Ok(status)).unwrap()),
            json!({"offer_id": "ab".repeat(16)})
        );
    }

    #[test]
    fn voice_notes_keep_newest_plain_text_with_a_character_bound() {
        let text = "한글".repeat(1_200);
        let mut rows: Vec<Value> = (0..46).map(|i| json!({"id": i, "text": i.to_string()})).collect();
        rows.push(json!({"id": 46, "text": format!("<i>\u{1b}\n{text}")}));
        let lines = notes(&json!({"notes": rows})).unwrap();
        assert_eq!(lines.first().map(String::as_str), Some("7"));
        let last = lines.last().unwrap();
        assert!(last.starts_with("<i>\n한글"));
        assert_eq!(last.chars().count(), 2_000);
    }

    #[test]
    fn failed_voice_notes_are_not_reported_as_a_confirmed_empty_list() {
        let mut view = VoiceView::default();
        view.notes_read(Ok(json!({"notes": [{"id": 46}]})));
        assert!(view.notes_error.is_some());

        view.notes_read(Ok(json!({"notes": []})));
        assert!(view.notes_error.is_none());
        assert!(view.notes.is_empty());
    }
}
