use super::{Section, add, button, disabled};
use crate::board::{Board, Poll};
use crate::ops::{Call, Worker, WorkerCheck};
use crate::transcript::clock;
use std::collections::BTreeSet;
use web_sys::wasm_bindgen::{JsCast, UnwrapThrowExt};
use web_sys::{Element, HtmlElement};

pub(super) fn host(section: &Section, board: &Board) {
    if let Some(panel) = &board.panel {
        section.host.set_text_content(Some(&format!("Cataly {} · {} · {}", panel.version, panel.summary, panel.host.text)));
        let people = &panel.people;
        let mut lead = format!("Lead · {}", people.lead_text);
        if let Some(model) = &people.model { lead.push_str(&format!(" · {model}")); }
        if let Some(fallback) = &people.fallback {
            lead.push_str(&format!(" → {} ({})", fallback.model, fallback.cause));
        }
        section.lead.set_text_content(Some(&lead));
    } else {
        section.host.set_text_content(Some(unavailable(board, Poll::Panel, "운영 요약을 아직 받지 못했어요.")));
        section.lead.set_text_content(None);
    }
    let inbox = board.inbox_health.as_ref().map_or_else(
        || unavailable(board, Poll::InboxStatus, "웹 수신함 상태를 아직 받지 못했어요.").to_owned(),
        |inbox| {
            let mut fields = vec![format!("웹 수신함 · {}", inbox.state)];
            fields.extend(inbox.reason.iter().chain(&inbox.last_error).cloned());
            fields.join(" · ")
        },
    );
    section.inbox.set_text_content(Some(&inbox));
    section.health.set_text_content(None);
    let Some(health) = &board.health else {
        put(&section.health, "li", "approval-origin", unavailable(board, Poll::Health, "상태 점검 결과를 아직 받지 못했어요."));
        return;
    };
    for check in &health.checks {
        let status = match check.level.as_str() { "ok" => "정상", "warn" => "경고", _ => "안내" };
        let row = put(&section.health, "li", "approval-message", &format!("{status} · {}: {}", check.name, check.detail));
        if let Some(next) = &check.next { put(&row, "p", "approval-origin", next); }
    }
}

pub(super) fn jobs(root: &Element, board: &Board, online: bool) {
    root.set_text_content(None);
    let Some(jobs) = &board.jobs else {
        put(root, "p", "approval-origin", unavailable(board, Poll::Jobs, "작업 목록을 아직 받지 못했어요."));
        return;
    };
    if jobs.is_empty() {
        put(root, "p", "approval-message", "예약 작업이 없어요.");
        return;
    }
    let list = put(root, "ul", "approvals-list", "");
    for job in jobs {
        let row = put(&list, "li", "approval-card", "");
        put(&row, "h4", "approval-title", &job.name);
        let state = match job.state.as_str() {
            "running" => "실행 중",
            "disabled" => "설정에서 꺼짐",
            "consumed" => "일회성 작업 완료",
            "on hold" => "보류 중",
            "waiting for trigger" => "트리거 대기",
            _ => "상태 미확인",
        };
        let schedule = if job.dry_run { "시험 모드 일정" } else { "실제 실행 일정" };
        put(&row, "p", "approval-origin", &format!("{} · {} · {state} · {schedule}", job.kind, job.trigger));
        if let Some(due) = job.next_due_ms.filter(|_| job.enabled && !job.held) {
            put(&row, "p", "approval-origin", &format!("다음 실행: {}", clock(due)));
        }
        if let Some(run) = &job.last_run {
            let status = run.outcome.as_deref().unwrap_or(if run.ended_ms.is_some() { "결과 미확인" } else { "실행 중" });
            put(&row, "p", "approval-origin", &format!("최근 실행: {} · {status}", clock(run.started_ms)));
        }
        if let Some(error) = &job.last_error {
            put(&row, "p", "approval-message", &format!("최근 오류: {error}"));
        }
        if job.needs_ack {
            put(&row, "p", "approval-message", "중단된 회차를 확인해야 일정을 재개할 수 있어요. 그 회차를 다시 실행하지는 않습니다.");
        }
        if job.held && job.enabled && !job.consumed && !job.web_enable {
            put(&row, "p", "approval-message", "이 작업의 재개는 브라우저에서 지원하지 않습니다. 호스트에서 작업과 대상을 확인한 뒤 cataly job enable을 사용하세요.");
        }
        let controls = put(&row, "div", "approval-actions", "");
        let ready = online && !board.is_working(&Call::JobPreview { name: job.name.clone() });
        let local = matches!(job.kind.as_str(), "health" | "pressure");
        let label = if local { "시험 실행" } else { "설정 미리보기" };
        target_button(&controls, "preview", label, &job.name, !ready || (local && job.state == "running"));
        if job.enabled && !job.consumed {
            if !job.held {
                target_button(&controls, "disable", "일정 보류", &job.name, !ready);
            } else if job.web_enable {
                let (action, label) = if job.needs_ack { ("ack", "중단 확인 후 일정 재개") } else { ("enable", "일정 재개") };
                target_button(&controls, action, label, &job.name, !ready || job.state == "running");
            }
        }
        if online && !ready { put(&row, "p", "approval-origin", "요청 처리 결과를 기다리는 중이에요."); }
    }
}

pub(super) fn limits(root: &Element, board: &Board) {
    root.set_text_content(None);
    let Some(limits) = &board.limits else {
        put(root, "p", "approval-origin", unavailable(board, Poll::Limits, "사용량 데이터를 아직 받지 못했어요."));
        return;
    };
    if let Some(error) = &limits.error { put(root, "p", "approval-message", error); }
    let Some(fetched) = limits.fetched_ms else {
        put(root, "p", "approval-message", "저장된 사용량 데이터가 없어요.");
        return;
    };
    let freshness = if limits.stale { "오래된 값" } else { "저장된 값" };
    put(root, "p", "approval-origin", &format!("{freshness} · {} 수집", clock(fetched)));
    if limits.accounts.is_empty() {
        put(root, "p", "approval-message", "이 스냅샷에 보고된 계정 한도가 없어요.");
        return;
    }
    let accounts = put(root, "ul", "approvals-list", "");
    for account in &limits.accounts {
        let row = put(&accounts, "li", "approval-card", "");
        put(&row, "h4", "approval-title", &format!("{} · 계정 {}", account.provider, account.account));
        let windows = put(&row, "ul", "approvals-list", "");
        for window in &account.windows {
            let used = window.used_percent.map_or_else(|| "사용량 미보고".to_owned(), |n| format!("{n:.0}% 사용"));
            let reset = window.reset_ms.map_or_else(|| "갱신 시각 미보고".to_owned(), |ms| format!("{} 갱신", clock(ms)));
            put(&windows, "li", "approval-origin", &format!("{} · {used} · {reset}", window.label));
        }
        for note in &account.notes { put(&row, "p", "approval-origin", note); }
    }
}

pub(super) fn workers(section: &Section, board: &Board, online: bool) {
    let root = &section.workers;
    let open = open_workers(root);
    root.set_text_content(None);
    let Some(panel) = &board.panel else { return; };
    if panel.people.workers_total == 0 {
        put(root, "p", "approval-message", "등록된 워커가 없어요.");
        return;
    }
    let shown = panel.people.workers.len();
    if u64::try_from(shown).is_ok_and(|n| n < panel.people.workers_total) {
        put(root, "p", "approval-origin", &format!("전체 {}대 중 {shown}대가 표시됩니다.", panel.people.workers_total));
    }
    for worker in &panel.people.workers {
        worker_card(root, board, worker, online, open.contains(&worker.name));
    }
    let extra = section.worker_name.value();
    let waiting = working(board, extra.trim());
    for action in ["other-check", "other-doctor"] {
        let selector = format!("button[data-overview='{action}']");
        if let Some(button) = section.other_worker.query_selector(&selector).unwrap_throw() {
            disabled(&button, !online || waiting);
        }
    }
    section.extra_checks.set_text_content(None);
    worker_result(&section.extra_checks, board, extra.trim(), waiting);
}

fn worker_card(root: &Element, board: &Board, worker: &Worker, online: bool, open: bool) {
    let name = &worker.name;
    let row = put(root, "details", "approval-card", "");
    row.set_attribute("data-worker", name).unwrap_throw();
    row.toggle_attribute_with_force("open", open).unwrap_throw();
    let label = if worker.display != *name && !worker.display.is_empty() { format!("{} ({name})", worker.display) } else { name.clone() };
    put(&row, "summary", "approval-title", &format!("{label} · {}", worker.status_text));
    let resources = [
        ("부하", worker.load_percent, "%"),
        ("가용 메모리", worker.memory_free_percent, "%"),
        ("가용 디스크", worker.disk_free_gb, " GB"),
    ];
    let stats = resources.iter().filter_map(|(label, value, unit)| value.map(|n| format!("{label} {n}{unit}"))).collect::<Vec<_>>();
    put(&row, "p", "approval-origin", &format!("Lane {}/{} · 연결 유실 {} · 저장소 {}", worker.lanes, worker.max_lanes, worker.lost, worker.repos));
    if !stats.is_empty() { put(&row, "p", "approval-origin", &stats.join(" · ")); }
    if let Some(reason) = &worker.reason { put(&row, "p", "approval-message", reason); }
    let details = [worker.version.as_deref(), worker.os.as_deref(), worker.arch.as_deref(), worker.omp.as_deref()].into_iter().flatten().collect::<Vec<_>>();
    if !details.is_empty() { put(&row, "p", "approval-origin", &details.join(" · ")); }
    if let Some(seen) = worker.seen_ms { put(&row, "p", "approval-origin", &format!("마지막 연결: {}", clock(seen))); }
    if let Some(checked) = worker.checked_ms { put(&row, "p", "approval-origin", &format!("마지막 가벼운 점검: {}", clock(checked))); }
    if let Some(update) = &worker.update { put(&row, "p", "approval-origin", &format!("최근 업데이트: {} · {}", clock(update.at_ms), update.text)); }
    let waiting = working(board, name);
    let actions = put(&row, "div", "approvals-controls", "");
    target_button(&actions, "worker-check", "가벼운 재확인", name, !online || waiting);
    target_button(&actions, "worker-doctor", "정밀 점검", name, !online || waiting);
    let output = put(&row, "ul", "approvals-list", "");
    worker_result(&output, board, name, waiting);
}

fn working(board: &Board, name: &str) -> bool {
    board.is_working(&Call::WorkerDoctor { name: name.to_owned() })
        || board.is_working(&Call::WorkerCheck { name: name.to_owned() })
}

fn worker_result(list: &Element, board: &Board, name: &str, working: bool) {
    if working {
        put(list, "li", "approval-origin", "점검 요청의 응답을 기다리는 중이에요.");
    } else if let Some((worker, checks)) = &board.doctor
        && worker == name
    {
        if checks.is_empty() { put(list, "li", "approval-message", "정밀 점검에서 확인할 결과를 받지 못했어요."); }
        for WorkerCheck { name, ok, detail } in checks {
            let result = if *ok { "정상" } else { "확인 필요" };
            put(list, "li", "approval-message", &format!("{result} · {name}: {detail}"));
        }
    }
}

fn open_workers(root: &Element) -> BTreeSet<String> {
    let open = root.query_selector_all("details[open][data-worker]").unwrap_throw();
    (0..open.length()).filter_map(|i| {
        open.item(i)?.dyn_into::<Element>().ok()?.get_attribute("data-worker")
    }).collect()
}

pub(super) fn focus_target(root: &Element) -> Option<(String, String)> {
    let focus = root.owner_document()?.active_element()?;
    if !root.contains(Some(&focus)) { return None; }
    Some((focus.get_attribute("data-overview")?, focus.get_attribute("data-target")?))
}

pub(super) fn restore_focus(root: &Element, focus: Option<&(String, String)>) {
    let Some((action, target)) = focus else { return; };
    let controls = root.query_selector_all("button[data-target]:not(:disabled)").unwrap_throw();
    for i in 0..controls.length() {
        if let Some(button) = controls.item(i).and_then(|n| n.dyn_into::<HtmlElement>().ok())
            && button.get_attribute("data-overview").as_ref() == Some(action)
            && button.get_attribute("data-target").as_ref() == Some(target)
        {
            drop(button.focus());
            return;
        }
    }
}

fn unavailable(board: &Board, poll: Poll, pending: &'static str) -> &'static str {
    if board.unsupported.contains(&poll) { "이 버전의 허브는 이 조회를 지원하지 않습니다." } else { pending }
}

fn target_button(parent: &Element, action: &str, label: &str, target: &str, blocked: bool) {
    let button = button(parent, action, label).unwrap_throw();
    button.set_attribute("data-target", target).unwrap_throw();
    disabled(&button, blocked);
}

fn put(parent: &Element, tag: &str, class: &str, text: &str) -> Element {
    add(parent, tag, class, text).unwrap_throw()
}
