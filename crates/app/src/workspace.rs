//! Browser workspace state and the outcomes of submitting one Lead request.

use proto::Reply;
use serde::Deserialize;

/// Connection and pairing state, distinct from Lead availability.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Connection {
    Unpaired,
    Connecting,
    Connected,
    Offline,
}

/// Whether the hub has a Lead that can take a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeadState {
    Unknown,
    Unavailable,
    Ready,
    Working,
}

/// A role that can appear in the chat transcript.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Owner,
    Assistant,
}

/// Text as reported by a Lead message event.
#[derive(Debug, PartialEq, Eq)]
pub struct ChatMessage {
    pub role: Role,
    pub text: String,
}

/// Browser workspace state; the draft belongs to the caller, not the transport.
pub struct Workspace {
    pub connection: Connection,
    pub paired: bool,
    pub lead: LeadState,
    pub model: Option<String>,
    pub messages: Vec<ChatMessage>,
    pub notice: Option<String>,
    pub sending: bool,
    /// Advances only for a receipt acknowledging this exact submission.
    pub submitted: u64,
    /// Advances when a send attempt settles, including a refusal or uncertain outcome.
    pub finished: u64,
    pub(super) connection_notice: Option<String>,
    pub(super) send_notice: Option<String>,
    pub(super) read_notice: Option<String>,
    pub(super) history_missed: bool,
    pub(super) history_truncated: bool,
}

impl Workspace {
    #[must_use]
    pub const fn new(paired: bool) -> Self {
        Self {
            connection: if paired {
                Connection::Connecting
            } else {
                Connection::Unpaired
            },
            paired,
            lead: LeadState::Unknown,
            model: None,
            messages: Vec::new(),
            notice: None,
            sending: false,
            submitted: 0,
            finished: 0,
            connection_notice: None,
            send_notice: None,
            read_notice: None,
            history_missed: false,
            history_truncated: false,
        }
    }

    pub(super) fn update_notice(&mut self) {
        let parts = [
            self.connection_notice.as_deref(),
            self.send_notice.as_deref(),
            self.read_notice.as_deref(),
            self.history_missed
                .then_some("허브에 남아 있지 않은 이전 이벤트는 표시할 수 없어요."),
            self.history_truncated
                .then_some("일부 메시지는 허브에서 잘린 내용만 표시해요."),
        ];
        let text = parts.into_iter().flatten().collect::<Vec<_>>().join(" ");
        self.notice = (!text.is_empty()).then_some(text);
    }

    pub(super) fn finish_send(&mut self, notice: Option<String>) {
        self.sending = false;
        self.finished = self.finished.wrapping_add(1);
        self.send_notice = notice;
        self.update_notice();
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ReceiptState {
    Waiting,
    Sent,
    Delivered,
    InDoubt,
    Failed,
    Duplicate,
}

#[derive(Deserialize)]
struct Receipt {
    request_id: String,
    state: ReceiptState,
    reason: Option<String>,
}

/// One pending browser submission and its transcript position before a reply could arrive.
pub(super) struct Submission {
    pub(super) request_id: String,
    pub(super) text: String,
    pub(super) position: usize,
}

pub(super) const SEND_UNCERTAIN: &str =
    "요청이 접수됐는지 확인할 수 없어요. 다시 보내기 전에 대화 내역을 확인해 주세요.";

impl Workspace {
    pub(super) fn accept_send_reply(&mut self, request: Submission, reply: Reply) {
        let (accepted, notice) = match reply {
            Reply::Ok(value) => match serde_json::from_value::<Receipt>(value) {
                Ok(receipt) if receipt.request_id == request.request_id => match receipt.state {
                    ReceiptState::Waiting => {
                        (true, Some("허브가 요청을 대기열에 넣었어요.".into()))
                    }
                    ReceiptState::Sent | ReceiptState::Delivered => (true, None),
                    ReceiptState::Duplicate => (
                        true,
                        Some("같은 요청이 이미 접수되어 다시 보내지 않았어요.".into()),
                    ),
                    ReceiptState::InDoubt => (
                        false,
                        Some(with_reason(SEND_UNCERTAIN, receipt.reason.as_deref())),
                    ),
                    ReceiptState::Failed => (
                        false,
                        Some(with_reason(
                            "요청을 전달하지 못했어요.",
                            receipt.reason.as_deref(),
                        )),
                    ),
                },
                _ => (false, Some(SEND_UNCERTAIN.into())),
            },
            Reply::Err(error) => {
                let notice = if error.code == "gate" {
                    SEND_UNCERTAIN
                } else {
                    "허브가 요청을 거절했어요."
                };
                (false, Some(with_reason(notice, Some(&error.message))))
            }
            Reply::Item(_) => (false, Some(SEND_UNCERTAIN.into())),
        };
        if accepted {
            self.submitted = self.submitted.wrapping_add(1);
            self.messages.insert(
                request.position.min(self.messages.len()),
                ChatMessage {
                    role: Role::Owner,
                    text: request.text,
                },
            );
        }
        self.finish_send(notice);
    }
}

fn with_reason(notice: &str, reason: Option<&str>) -> String {
    match reason {
        Some(reason) => format!("{notice} {reason}"),
        None => notice.to_owned(),
    }
}
