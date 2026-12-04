use super::{add, attr, button, thread_link, state_label, worker_label};
use crate::lane_board::{Detail, thread_room};
use crate::ops::PostRef;
use crate::transcript::clock;
use web_sys::wasm_bindgen::UnwrapThrowExt;
use web_sys::{Document, Element};

pub(super) fn show(doc: &Document, parent: &Element, detail: &Detail) {
    let lane = &detail.lane;
    let section = doc.create_element("section").unwrap_throw();
    section.set_class_name("lane-detail");
    let title = add(doc, &section, "h3", "", Some(&format!("{} · {}", lane.title, lane.target.id.key)));
    attr(&title, "tabindex", "-1");
    attr(&title, "id", "lane-detail-title");
    attr(&section, "aria-labelledby", "lane-detail-title");
    let status = state_label(lane.state);
    let worker = worker_label(lane);
    add(doc, &section, "p", "lane-meta", Some(&format!("{status} · {worker}")));
    if let Some(outcome) = &lane.outcome { add(doc, &section, "p", "lane-text", Some(outcome)); }
    if let Some(time) = lane.opened_ms { add(doc, &section, "p", "lane-meta", Some(&format!("열림: {}", clock(time)))); }
    if let Some(time) = lane.closed_ms { add(doc, &section, "p", "lane-meta", Some(&format!("닫힘: {}", clock(time)))); }
    let links = add(doc, &section, "div", "lane-provenance", None);
    if let Some(source) = lane.target.source.as_deref().and_then(PostRef::parse) {
        let link = button(doc, &links, &format!("원래 요청 · {} #{}", source.room, source.id));
        attr(&link, "data-lane-jump", "");
        attr(&link, "data-lane-source", &source.wire());
    } else {
        add(doc, &links, "span", "lane-meta", Some("연결된 웹 원문 없음"));
    }
    if let Some(thread) = lane.target.thread.as_deref().and_then(thread_room) {
        thread_link(doc, &links, thread, "Lane 스레드 열기");
    }
    evidence(doc, &section, detail);
    for select in ["[data-evidence=worktrees]", "[data-evidence=review]", "[data-evidence=reports]", "[data-evidence=output]"] {
        if let Some(previous) = parent.query_selector(select).unwrap_throw()
            && let Some(updated) = section.query_selector(select).unwrap_throw()
        {
            updated.toggle_attribute_with_force("open", previous.has_attribute("open")).unwrap_throw();
        }
    }
    parent.set_text_content(None);
    parent.append_child(&section).unwrap_throw();
}
fn evidence(doc: &Document, parent: &Element, detail: &Detail) {
    if detail.cwd.is_some() || !detail.worktrees.is_empty() {
        let trees = disclosure(doc, parent, "작업 디렉터리와 워크트리", false);
        attr(&trees, "data-evidence", "worktrees");
        if let Some(cwd) = &detail.cwd {
            add(doc, &trees, "p", "lane-text", Some(&format!("작업 디렉터리: {cwd}")));
        }
        for tree in &detail.worktrees {
            add(doc, &trees, "p", "lane-text", Some(tree));
        }
    }
    let review = disclosure(doc, parent, "검사 및 검수 근거", true);
    attr(&review, "data-evidence", "review");
    if let Some(claim) = &detail.claim {
        add(doc, &review, "p", "lane-text", Some(&format!("완료 주장: {}", claim.evidence)));
        if claim.explicit_review {
            add(doc, &review, "p", "lane-meta", Some("소유자가 검수할 때까지 기다리는 작업이에요."));
        } else if let Some(time) = claim.close_at_ms.filter(|time| *time > 0) {
            add(doc, &review, "p", "lane-meta", Some(&format!("자동 종료 예정: {}", clock(time))));
        }
    }
    for objection in &detail.objection {
        add(doc, &review, "p", "lane-text", Some(&format!("이의: {objection}")));
    }
    if detail.checks.is_empty() {
        add(doc, &review, "p", "lane-meta", Some("아직 표시할 자동 검사 결과가 없어요."));
    }
    for check in &detail.checks {
        let (status, class) = if check.pass { ("통과", "lane-text") } else { ("실패", "lane-text lane-fail") };
        add(doc, &review, "p", class, Some(&format!("{status} · {} — {}", check.signal, check.detail)));
    }
    if !detail.reports.is_empty() {
        let reports = disclosure(doc, parent, "작업 보고", true);
        attr(&reports, "data-evidence", "reports");
        for report in &detail.reports {
            let section = add(doc, &reports, "section", "lane-row", None);
            add(doc, &section, "h4", "", Some(&format!("{} · {}", report.id, report.status)));
            add(doc, &section, "p", "lane-meta", Some(&clock(report.at_ms)));
            if !report.summary.is_empty() { add(doc, &section, "p", "lane-text", Some(&report.summary)); }
            if !report.text.is_empty() { add(doc, &section, "p", "lane-text", Some(&report.text)); }
            for check in &report.checks { add(doc, &section, "p", "lane-text", Some(&format!("보고된 검사: {check}"))); }
            for output in &report.outputs { add(doc, &section, "p", "lane-text", Some(&format!("산출물: {output}"))); }
        }
    }
    if !detail.output.is_empty() {
        let output = disclosure(doc, parent, "최근 Lane 응답", false);
        attr(&output, "data-evidence", "output");
        for line in &detail.output {
            add(doc, &output, "p", "lane-text", Some(line));
        }
    }
}

fn disclosure(doc: &Document, parent: &Element, label: &str, open: bool) -> Element {
    let section = add(doc, parent, "details", "lane-evidence", None);
    add(doc, &section, "summary", "", Some(label));
    if open { attr(&section, "open", ""); }
    section
}
