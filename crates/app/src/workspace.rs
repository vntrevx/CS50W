//! Browser workspace state and the outcome of submitting one web inbox message.

use crate::board::Board;
use crate::ops::{self, SendReceipt};
use crate::transcript::Transcript;
use proto::Reply;

/// Connection and pairing state, distinct from Lead availability.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Connection {
    /// Asking the gate whether this browser needs a pairing code; nothing is offered yet.
    Checking,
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

/// Browser workspace state; the draft belongs to the caller, not the transport.
pub struct Workspace {
    pub connection: Connection,
    pub paired: bool,
    /// The gate on this computer admits the browser without a pairing code to forget.
    pub local: bool,
    pub lead: LeadState,
    pub model: Option<String>,
    pub(crate) messages: Transcript,
    /// The shown room, its post cursors and the room list.
    pub(crate) board: Board,
    /// The last request whose arrival is not settled. Sending the same text to the same room
    /// again reuses its request ID, so the hub stores it at most once.
    pub(super) pending: Option<Pending>,
    pub notice: Option<String>,
    pub sending: bool,
    /// Advances only for a receipt acknowledging this exact submission.
    pub submitted: u64,
    /// Advances when a send attempt settles, including a refusal or uncertain outcome.
    pub finished: u64,
    pub(super) connection_notice: Option<String>,
    pub(super) send_notice: Option<String>,
    pub(super) read_notice: Option<String>,
}

impl Workspace {
    #[must_use]
    pub fn new(paired: bool) -> Self {
        Self {
            connection: if paired {
                Connection::Connecting
            } else {
                Connection::Checking
            },
            paired,
            local: false,
            lead: LeadState::Unknown,
            model: None,
            messages: Transcript::new(),
            board: Board::new(),
            pending: None,
            notice: None,
            sending: false,
            submitted: 0,
            finished: 0,
            connection_notice: None,
            send_notice: None,
            read_notice: None,
        }
    }

    pub(super) fn update_notice(&mut self) {
        let parts = [
            self.connection_notice.as_deref(),
            self.send_notice.as_deref(),
            self.read_notice.as_deref(),
            self.board.notice.as_ref().map(|(_, text)| text.as_str()),
        ];
        let text = parts.into_iter().flatten().collect::<Vec<_>>().join(" ");
        self.notice = (!text.is_empty()).then_some(text);
    }

    pub(super) fn finish_send(&mut self, notice: Option<String>) {
        self.sending = false;
        self.finished = self.finished.wrapping_add(1);
        self.send_notice = notice;
        // A request still marked as sending got no receipt: it may or may not have arrived.
        self.messages.doubt_sending();
        self.update_notice();
    }
}

/// One browser submission; the transcript shows it as sending until the hub stores it.
pub(super) struct Submission {
    pub(super) request_id: String,
}

/// A request whose arrival is unsettled, kept for an idempotent resend.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct Pending {
    pub(super) room: String,
    pub(super) text: String,
    pub(super) request_id: String,
}

impl Workspace {
    /// The request ID for sending `text` to the shown room: the unsettled request's when it is
    /// the same message, otherwise `fresh`.
    pub(super) fn request_for(&self, text: &str, fresh: impl FnOnce() -> Option<String>) -> Option<String> {
        match &self.pending {
            Some(p) if p.room == self.board.room && p.text == text => Some(p.request_id.clone()),
            _ => fresh(),
        }
    }
}

pub(super) const SEND_UNCERTAIN: &str =
    "요청이 접수됐는지 확인할 수 없어요. 다시 보내기 전에 대화 내역을 확인해 주세요.";
const INBOX_OFF: &str = "웹 수신함이 꺼져 있어 보내지 못했어요. Cataly 설정에서 [web] 수신함을 켜 주세요.";

impl Workspace {
    /// Settles the request shown as sending from the hub's answer to its `web.send`. A stored
    /// request takes the place of its post, so the history shows it once.
    pub(super) fn accept_send_reply(&mut self, request: &Submission, reply: Reply) {
        let notice = match reply {
            Reply::Ok(value) => match serde_json::from_value::<SendReceipt>(value) {
                Ok(receipt) => {
                    self.submitted = self.submitted.wrapping_add(1);
                    self.pending = None;
                    self.messages
                        .accept_sending(&request.request_id, receipt.id);
                    receipt
                        .duplicate
                        .then(|| "같은 요청이 이미 접수되어 다시 보내지 않았어요.".to_owned())
                }
                Err(_) => {
                    self.messages.doubt_sending();
                    Some(SEND_UNCERTAIN.into())
                }
            },
            Reply::Err(error) if error.code == "gate" => {
                self.messages.doubt_sending();
                Some(with_reason(SEND_UNCERTAIN, Some(&error.message)))
            }
            Reply::Err(error) => {
                // The composer keeps the refused text for another attempt.
                self.pending = None;
                self.messages.withdraw_sending(&request.request_id);
                Some(if error.message.starts_with("web inbox is off") {
                    INBOX_OFF.to_owned()
                } else {
                    with_reason("허브가 요청을 거절했어요.", Some(&ops::error_text(&error)))
                })
            }
            Reply::Item(_) => {
                self.messages.doubt_sending();
                Some(SEND_UNCERTAIN.into())
            }
        };
        self.finish_send(notice);
    }
}

fn with_reason(notice: &str, reason: Option<&str>) -> String {
    match reason {
        Some(reason) => format!("{notice} {reason}"),
        None => notice.to_owned(),
    }
}
