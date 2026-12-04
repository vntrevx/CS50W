//! Browser voice's owner-facing state, shared by CLI status and the ops panel.

use crate::config::Language;

#[cfg_attr(
    not(feature = "voice"),
    expect(dead_code, reason = "only voice builds produce voice states")
)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Voice {
    /// Voice runs; no browser call is attached, so nothing is paid.
    Ready,
    /// A browser call is attached.
    InCall,
    Held(String),
    Stopped(String),
}

impl Voice {
    pub(crate) fn text(&self, language: Language) -> String {
        match (self, language) {
            (Self::Ready, Language::English) => "ready: start a call in the web workspace".into(),
            (Self::Ready, Language::Korean) => "준비됨: 웹 작업 공간에서 통화를 시작해".into(),
            (Self::InCall, Language::English) => "in a browser call".into(),
            (Self::InCall, Language::Korean) => "브라우저에서 통화 중".into(),
            (Self::Held(reason), Language::English) => format!("held: {reason}"),
            (Self::Held(reason), Language::Korean) => format!("보류: {reason}"),
            (Self::Stopped(reason), Language::English) => format!("stopped: {reason}"),
            (Self::Stopped(reason), Language::Korean) => format!("멈춤: {reason}"),
        }
    }
}
