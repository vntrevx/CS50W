//! Session writes are serialized on this socket; catalog and transcript reads never switch it.

use super::{End, Flight, Link, READ_MS, Session, ended};
use crate::sessions::{Archive, Catalog, Change, Id, Intent, Receipt};
use futures_util::SinkExt;
use gloo_net::websocket::Message;
use gloo_timers::future::TimeoutFuture;
use proto::web::{self, WEB_SESSIONS, WEB_SESSION_HISTORY};
use proto::{ErrorBody, Reply};
use serde_json::{Value, json};

// Create/open can wait for the local OMP runtime to bind. A lost receipt is never retried.
const CHANGE_MS: u32 = 120_000;
const UNCERTAIN: &str = "요청이 적용됐는지 확인하지 못했어요. 목록을 확인한 뒤 다시 시도해 주세요.";
const READ_FAILED: &str = "OMP 세션 목록을 읽지 못했어요. 목록을 다시 읽어 주세요.";
const HISTORY_FAILED: &str = "OMP 대화 기록을 읽지 못했어요. 기록을 다시 읽어 주세요.";

pub(super) enum CatalogRead {
    Refresh,
    Observe,
    Older(Id),
}

#[derive(Default)]
pub(super) struct SessionRpc {
    pub(super) catalog: Option<Flight<CatalogRead>>,
    pub(super) history: Option<Flight<Id>>,
    pub(super) change: Option<Flight<Write>>,
    older_loaded: bool,
    catalog_follow_up: bool,
    pub(super) history_dirty: bool,
}

pub(super) struct Write {
    change: Change,
    navigation_generation: u64,
}

impl SessionRpc {
    pub(super) fn handles(&self, id: u64) -> bool {
        self.catalog.as_ref().is_some_and(|flight| flight.id == id)
            || self.history.as_ref().is_some_and(|flight| flight.id == id)
            || self.change.as_ref().is_some_and(|flight| flight.id == id)
    }

    pub(super) fn disconnected(link: &mut Link<'_>) {
        let state = &mut link.workspace.sessions;
        state.observe_live(None);
        state.list_reading = false;
        state.history_reading = false;
        if state.catalog.is_some() {
            state.list_error = Some("연결되면 세션 목록을 다시 확인해요.".into());
        }
        if let Some(label) = state.changing.take() {
            state.action_notice = Some(format!("{label}: {UNCERTAIN}"));
        }
        state.unsupported = false;
    }
}

impl Session {
    pub(super) async fn session_intent(&mut self, link: &mut Link<'_>, intent: Intent) -> Result<(), End> {
        match intent {
            Intent::Refresh => self.session_catalog(link, CatalogRead::Refresh).await,
            Intent::More => {
                let before = link.workspace.sessions.catalog.as_ref().and_then(|list| list.next.clone());
                if let Some(id) = before {
                    self.session_catalog(link, CatalogRead::Older(id)).await?;
                }
                Ok(())
            }
            Intent::RefreshHistory => self.session_history(link).await,
            Intent::View(id) => self.view_session(link, id).await,
            Intent::Change { change, expected } => self.change_session(link, change, expected.as_ref()).await,
        }
    }

    pub(super) async fn session_catalog(&mut self, link: &mut Link<'_>, read: CatalogRead) -> Result<(), End> {
        if self.session_rpc.catalog.is_some() || self.session_rpc.change.is_some()
            || link.workspace.sessions.unsupported
        {
            return Ok(());
        }
        link.workspace.sessions.list_reading = true;
        link.render();
        let params = match &read {
            CatalogRead::Refresh | CatalogRead::Observe => json!({}),
            CatalogRead::Older(before) => json!({ "before": before.as_str() }),
        };
        self.session_rpc.catalog = Some(self.session_flight(WEB_SESSIONS, params, read, READ_MS).await?);
        Ok(())
    }

    pub(super) async fn observe_session_identity(&mut self, link: &mut Link<'_>) -> Result<(), End> {
        let workspace = &mut link.workspace;
        let live = workspace.lead_session.as_ref().and_then(|key| key.session_id.as_deref());
        if workspace.sessions.observe_live(live) {
            if self.session_rpc.catalog.is_some() {
                // This observation may be newer than the catalog already in flight.
                self.session_rpc.catalog_follow_up = true;
            } else if workspace.sessions.active_disagrees() {
                self.session_catalog(link, CatalogRead::Observe).await?;
            }
        }
        Ok(())
    }

    pub(super) fn viewing_live_session(link: &Link<'_>) -> bool {
        let workspace = &link.workspace;
        workspace.sessions.selected.as_ref().is_some_and(|id| {
            workspace.lead_session.as_ref().and_then(|key| key.session_id.as_deref())
                == Some(id.as_str())
        })
    }

    /// A newly observed terminal event invalidates an older in-flight history read once.
    pub(super) async fn session_history_changed(&mut self, link: &mut Link<'_>) -> Result<(), End> {
        if self.session_rpc.history.is_some() {
            self.session_rpc.history_dirty = true;
            Ok(())
        } else {
            self.session_history(link).await
        }
    }

    pub(super) async fn view_session(&mut self, link: &mut Link<'_>, id: Id) -> Result<(), End> {
        if !link.workspace.sessions.knows(&id) {
            link.workspace.sessions.action_notice = Some("이 세션은 현재 목록에 없어요. 목록을 다시 읽어 주세요.".into());
            link.render();
            return Ok(());
        }
        if link.select_session(id) {
            self.room_changed(link);
        }
        self.session_history(link).await
    }

    pub(super) async fn session_history(&mut self, link: &mut Link<'_>) -> Result<(), End> {
        let Some(id) = link.workspace.sessions.selected.clone() else { return Ok(()) };
        if self.session_rpc.history.is_some() {
            return Ok(());
        }
        self.session_rpc.history_dirty = false;
        let params = json!({ "id": id.as_str() });
        link.workspace.sessions.history_reading = true;
        link.render();
        self.session_rpc.history = Some(self.session_flight(WEB_SESSION_HISTORY, params, id, READ_MS).await?);
        Ok(())
    }

    async fn change_session(&mut self, link: &mut Link<'_>, change: Change, expected: Option<&Id>) -> Result<(), End> {
        let w = &mut link.workspace;
        if self.session_rpc.change.is_some() || w.sending {
            return Ok(());
        }
        let active = w.sessions.catalog.as_ref().and_then(|list| list.active.as_ref());
        if !w.sessions.can_change()
            || (change.switches() && active != expected)
            || change.target().is_some_and(|id| !w.sessions.knows(id))
        {
            w.sessions.action_notice = Some("세션 목록이 바뀌었어요. 목록을 확인하고 다시 시도해 주세요.".into());
            link.render();
            return self.session_catalog(link, CatalogRead::Refresh).await;
        }
        let (method, params) = change.request(expected);
        if web::admit(method, &params).is_err() {
            w.sessions.action_notice = Some("올바르지 않은 세션 요청이라 보내지 않았어요.".into());
            link.render();
            return Ok(());
        }
        // Earlier reads cannot replace the acknowledged selection once this write completes.
        self.session_rpc.catalog = None;
        self.session_rpc.catalog_follow_up = false;
        w.sessions.list_reading = false;
        w.sessions.changing = Some(change.label());
        w.sessions.action_notice = None;
        link.render();
        let write = Write { change, navigation_generation: link.navigation_generation };
        self.session_rpc.change = Some(self.session_flight(method, params, write, CHANGE_MS).await?);
        Ok(())
    }

    async fn session_flight<T>(&mut self, method: &str, params: Value, value: T, ms: u32) -> Result<Flight<T>, End> {
        let (id, line) = self.line(method, params).map_err(End::Closed)?;
        self.socket.send(Message::Text(line)).await.map_err(ended)?;
        Ok(Flight { id, value, timer: TimeoutFuture::new(ms) })
    }

    pub(super) async fn receive_session(&mut self, link: &mut Link<'_>, id: u64, reply: Reply) -> Result<(), End> {
        let result = match reply {
            Reply::Ok(value) => Ok(value),
            Reply::Err(error) => Err(error),
            Reply::Item(_) => return Ok(()),
        };
        if let Some(flight) = self.session_rpc.catalog.take_if(|flight| flight.id == id) {
            self.receive_catalog(link, flight.value, result).await?;
        } else if let Some(flight) = self.session_rpc.history.take_if(|flight| flight.id == id) {
            let state = &mut link.workspace.sessions;
            if state.selected.as_ref() == Some(&flight.value) {
                state.history_reading = false;
                match result.and_then(parse::<Archive>) {
                    Ok(archive) => state.set_archive(archive),
                    Err(error) if error.code == "not_found" => {
                        state.action_notice = Some("이 세션이 더 이상 목록에 없어요.".into());
                        if let Some(catalog) = &mut state.catalog {
                            catalog.sessions.retain(|entry| entry.id != flight.value);
                            state.catalog_changed();
                        }
                        link.forget_session_view();
                        self.room_changed(link);
                        self.session_catalog(link, CatalogRead::Refresh).await?;
                    }
                    Err(_) => state.history_error = Some(HISTORY_FAILED.into()),
                }
            }
            if self.session_rpc.history_dirty {
                self.session_history(link).await?;
            }
        } else if let Some(flight) = self.session_rpc.change.take_if(|flight| flight.id == id) {
            self.receive_change(link, flight.value, result).await?;
        }
        link.render();
        Ok(())
    }

    async fn receive_catalog(&mut self, link: &mut Link<'_>, read: CatalogRead, result: Result<Value, ErrorBody>) -> Result<(), End> {
        let state = &mut link.workspace.sessions;
        state.list_reading = false;
        match result.and_then(parse::<Catalog>) {
            Ok(list) => {
                state.list_error = None;
                match (read, state.catalog.as_mut()) {
                    (CatalogRead::Observe, Some(current)) if self.session_rpc.older_loaded => {
                        let mut changed = current.active != list.active;
                        current.active = list.active;
                        for entry in list.sessions {
                            if let Some(row) = current.sessions.iter_mut().find(|row| row.id == entry.id)
                                && *row != entry
                            {
                                *row = entry;
                                changed = true;
                            }
                        }
                        if changed {
                            state.catalog_changed();
                        }
                    }
                    (CatalogRead::Older(before), Some(current)) => {
                        if list.next.as_ref() == Some(&before) {
                            state.list_error = Some(READ_FAILED.into());
                        } else {
                            current.append(list);
                            self.session_rpc.older_loaded = true;
                            state.catalog_changed();
                        }
                    }
                    _ => {
                        self.session_rpc.older_loaded = false;
                        state.replace_catalog(list);
                    }
                }
                if let Some(id) = link.restore_session.take() {
                    // A saved entry can be older than the first page. Checking its history is read-only.
                    link.select_session(id);
                    self.room_changed(link);
                }
                if link.workspace.sessions.archive.is_none() && link.workspace.sessions.history_error.is_none() {
                    self.session_history(link).await?;
                }
            }
            Err(error) => {
                state.unsupported = error.code == "unknown_method" || error.code == web::NOT_ALLOWED;
                state.list_error = Some(if state.unsupported {
                    "이 허브에서는 OMP 세션 목록을 사용할 수 없어요."
                } else { READ_FAILED }.into());
            }
        }
        if std::mem::take(&mut self.session_rpc.catalog_follow_up)
            && link.workspace.sessions.active_disagrees()
        {
            self.session_catalog(link, CatalogRead::Observe).await?;
        }
        Ok(())
    }

    async fn receive_change(&mut self, link: &mut Link<'_>, write: Write, result: Result<Value, ErrorBody>) -> Result<(), End> {
        let state = &mut link.workspace.sessions;
        state.changing = None;
        match result.and_then(parse::<Receipt>) {
            Ok(Receipt { id }) if write.change.target().is_none_or(|target| target == &id) => {
                state.confirm_change(&write.change, &id);
                match write.change {
                    Change::Create | Change::Open(_) => {
                        let unchanged = link.navigation_generation == write.navigation_generation;
                        state.action_notice = Some(if unchanged { "세션을 열었어요." } else {
                            "세션이 활성화됐어요. 지금 보고 있는 대화방은 그대로예요."
                        }.into());
                        if unchanged {
                            link.select_session(id);
                            self.room_changed(link);
                            self.session_history(link).await?;
                        }
                    }
                    Change::Hide(_) | Change::Delete(_) => {
                        state.action_notice = Some(if matches!(write.change, Change::Hide(_)) {
                            "목록에서 숨겼어요. OMP 대화 기록은 남아 있어요."
                        } else { "OMP 세션을 영구 삭제했어요." }.into());
                        if state.selected.as_ref() == Some(&id) {
                            link.forget_session_view();
                            self.room_changed(link);
                        }
                    }
                }
            }
            Ok(_) => self.session_change_uncertain(link, write.change.label()),
            Err(error) if matches!(error.code.as_str(), "gate" | "invalid_response") => {
                self.session_change_uncertain(link, write.change.label());
            }
            Err(error) => {
                let why = change_refusal(&error);
                state.action_notice = Some(format!("{}: {why}", write.change.label()));
                state.list_error = Some("세션 목록을 다시 확인해 주세요.".into());
            }
        }
        let read = if matches!(write.change, Change::Create) && link.workspace.sessions.list_error.is_none() {
            CatalogRead::Refresh
        } else {
            CatalogRead::Observe
        };
        self.session_catalog(link, read).await
    }

    fn session_change_uncertain(&self, link: &mut Link<'_>, label: &str) {
        let state = &mut link.workspace.sessions;
        state.changing = None;
        state.action_notice = Some(format!("{label}: {UNCERTAIN}"));
        state.list_error = Some("세션 목록을 다시 확인해 주세요.".into());
    }

    pub(super) fn session_catalog_timeout(&mut self, link: &mut Link<'_>) {
        self.session_rpc.catalog = None;
        self.session_rpc.catalog_follow_up = false;
        let state = &mut link.workspace.sessions;
        state.list_reading = false;
        state.list_error = Some(READ_FAILED.into());
        link.render();
    }

    pub(super) fn session_history_timeout(&mut self, link: &mut Link<'_>) {
        self.session_rpc.history = None;
        let state = &mut link.workspace.sessions;
        state.history_reading = false;
        state.history_error = Some(HISTORY_FAILED.into());
        link.render();
    }

    pub(super) async fn session_change_timeout(&mut self, link: &mut Link<'_>) -> Result<(), End> {
        if let Some(flight) = self.session_rpc.change.take() {
            self.session_change_uncertain(link, flight.value.change.label());
            self.session_catalog(link, CatalogRead::Refresh).await?;
        }
        Ok(())
    }
}

fn change_refusal(error: &ErrorBody) -> &'static str {
    match (error.code.as_str(), error.message.as_str()) {
        ("not_found", _) => "이 세션을 더 이상 찾을 수 없어요.",
        ("refused", "select another OMP session before removing this one") =>
            "활성 세션은 제거할 수 없어요. 먼저 다른 세션에서 계속하거나 새 세션을 만들어 주세요.",
        ("refused", "the OMP session is still held by a running process") =>
            "이미 실행 중인 OMP에서 이 세션을 사용하고 있어요. OMP에서 세션 사용을 마친 뒤 다시 시도해 주세요.",
        ("refused", "a lane is using that OMP session") =>
            "Lane이 이 세션을 사용 중이에요. Lane 작업이 끝난 뒤 다시 시도해 주세요.",
        ("refused", _) if error.message.starts_with("the active OMP session changed") =>
            "다른 곳에서 활성 세션이 바뀌었어요. 목록을 확인한 뒤 다시 시도해 주세요.",
        ("refused" | "busy", _) =>
            "OMP가 작업 중이거나 지금 이 세션을 사용할 수 없어요. 목록과 작업 상태를 확인해 주세요.",
        _ => "허브가 요청을 거절했어요.",
    }
}

fn parse<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, ErrorBody> {
    serde_json::from_value(value).map_err(|_| ErrorBody {
        code: "invalid_response".into(),
        message: "응답을 읽을 수 없어요.".into(),
    })
}
