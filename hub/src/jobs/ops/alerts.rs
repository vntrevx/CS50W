//! The browser alert feed reads only indexed notices, safe event labels and the current mute.

use serde_json::{Value, json};

use super::{Jobs, Recent, STATE, State, muted_until};
use crate::config::{Config, Destination, Language};
use crate::lanes::docs;
use crate::store::web::{WebDone, WebWrite};
use crate::store::{Store, alerts::Notice};
use crate::sys::now_ms;

impl Jobs {
    pub(crate) async fn web_alerts(&self, before: Option<i64>, limit: u32) -> Result<Value, String> {
        let config = self.ctx.config();
        page(&self.ctx.store, &config, before, limit, now_ms()).await
    }

    pub(crate) async fn web_read_alert(&self, room: String, id: i64) -> Result<bool, String> {
        match self.ctx.store.web(WebWrite::ReadAlert { room, id }).await {
            Ok(WebDone::AlertRead(found)) => Ok(found),
            Ok(_) => Err("unexpected alert read receipt".into()),
            Err(e) => Err(e.to_string()),
        }
    }
}

pub(super) async fn page(
    store: &Store,
    config: &Config,
    before: Option<i64>,
    limit: u32,
    now: i64,
) -> Result<Value, String> {
    let mut rows = store
        .read(move |r| r.web_alerts(before, limit + 1))
        .await
        .map_err(|e| e.to_string())?;
    let next = if rows.len() > limit as usize {
        drop(rows.pop());
        rows.last().map(|row| row.id)
    } else {
        None
    };
    let dest = config.ops.destination.as_deref().and_then(|dest| {
        match config.destinations.get(dest) {
            Some(Destination::Web { room }) => Some((dest, room.as_str())),
            _ => None,
        }
    });
    let (room, state) = match dest {
        Some((dest, room)) => {
            let (state, _) = docs::get::<State>(store, STATE, dest).await?.unwrap_or_default();
            (Some(room), state)
        }
        None => (None, State::default()),
    };
    let active: std::collections::HashSet<_> = state.alerts.values()
        .filter(|a| a.resolved_ms.is_none())
        .filter_map(|a| a.message.as_deref().and_then(|id| id.parse::<i64>().ok()))
        .collect();
    let suppressed_active = state.alerts.values()
        .filter(|a| a.resolved_ms.is_none() && a.message.is_none())
        .count();
    let notices: Vec<_> = rows.into_iter().map(|row| {
        let is_active = room == Some(row.room.as_str()) && active.contains(&row.id);
        notice(row, is_active, config.hub.language)
    }).collect();
    Ok(json!({
        "notices": notices,
        "recent": recent(&state.recent, config.hub.language),
        "next": next,
        "muted_until_ms": muted_until(store, now).await?,
        "default_mute_minutes": config.ops.mute.as_secs().div_ceil(60),
        "suppressed_active": suppressed_active,
    }))
}

fn notice(row: Notice, active: bool, lang: Language) -> Value {
    let state = if row.resolution {
        "resolution"
    } else if row.resolved {
        "resolved"
    } else if active {
        "active"
    } else {
        "notice"
    };
    let (ko, en) = match row.category.as_deref() {
        Some("pressure") => ("호스트 자원 경보", "Host resource alert"),
        Some("quota") => ("사용량 경보", "Usage alert"),
        Some("jobs") => ("작업 실패 경보", "Job failure alert"),
        Some("backup") => ("백업 경보", "Backup alert"),
        Some("github") => ("GitHub 알림", "GitHub notice"),
        Some("mail") => ("새 소식 알림", "New item notice"),
        _ if row.resolution => ("경보 해제", "Alert resolved"),
        _ => ("운영 알림", "Operations notice"),
    };
    json!({
        "id": row.id, "room": row.room, "at_ms": row.at_ms, "read": row.read,
        "state": state, "text": localized(lang, ko, en),
    })
}

pub(super) fn recent(events: &[Recent], lang: Language) -> Vec<Value> {
    events.iter().rev().take(super::RECENT_KEEP).map(|r| {
        // Unknown event types and all event-provided fields, job names and text stay private.
        let (ko, en) = match r.kind.as_str() {
            "pressure.alert" => ("호스트 자원 경보", "Host resource alert"),
            "pressure.clear" => ("호스트 자원 경보 해제", "Host resource alert cleared"),
            "quota.level" => ("사용량 경보", "Usage alert"),
            "quota.recovered" => ("사용량 경보 해제", "Usage alert cleared"),
            "job.failed" => ("작업 실패", "Job failing"),
            "job.recovered" => ("작업 복구", "Job recovered"),
            "run.broken" => ("실행 중단 · 보류", "Run interrupted and held"),
            "probe.error" => ("확인 오류", "Probe error"),
            "probe.recovered" => ("확인 복구", "Probe recovered"),
            "backup.refused" => ("백업 거부됨", "Backup refused"),
            "backup.clean" => ("백업 경보 해제", "Backup alert cleared"),
            "backup.push_failed" => ("백업 푸시 실패", "Backup push failed"),
            "health.problem" => ("상태 점검 문제", "Health check problem"),
            "health.cleared" => ("상태 점검 복구", "Health check recovered"),
            "github.pr" => ("새 PR", "New pull request"),
            "github.notification" => ("GitHub 알림", "GitHub notice"),
            "pr.feedback" => ("PR 피드백", "Pull request feedback"),
            "pr.check_failed" => ("PR 검사 실패", "Pull request check failed"),
            "pr.merged" => ("PR 병합", "Pull request merged"),
            "pr.closed" => ("PR 닫힘", "Pull request closed"),
            "items.new" => ("새 소식", "New item"),
            _ => ("운영 이벤트", "Operations event"),
        };
        json!({ "at_ms": r.at_ms, "text": localized(lang, ko, en) })
    }).collect()
}

fn localized(lang: Language, ko: &'static str, en: &'static str) -> &'static str {
    match lang {
        Language::Korean => ko,
        Language::English => en,
    }
}
