use super::{Category, Detail, Identity, Kind, LaneBoard, LaneRequest, Snapshot, thread_room, wire};
use serde_json::Value;

impl LaneBoard {
    pub(super) fn accept(&mut self, request: &LaneRequest, value: Value) -> Result<Option<LaneRequest>, serde_json::Error> {
        match request {
            LaneRequest::List { .. } => {
                let snapshot = serde_json::from_value::<Snapshot>(value)?;
                self.loaded = true;
                if self.snapshot.as_ref() != Some(&snapshot) {
                    self.snapshot = Some(snapshot);
                    self.list_version = self.list_version.wrapping_add(1);
                }
                if let Some(id) = &self.selected {
                    if let Some(row) = self.snapshot.as_ref().and_then(|list| list.find(id))
                        && self.detail.as_ref().is_some_and(|detail| detail.lane.target != row.target)
                    {
                        self.fresh = false;
                    }
                    return Ok(Some(LaneRequest::Detail(id.clone())));
                }
                Ok(None)
            }
            LaneRequest::Detail(id) | LaneRequest::Promoted(id) => {
                let detail = serde_json::from_value::<Detail>(value)?;
                let target = &detail.lane.target;
                let binding = target.source.as_deref().zip(target.thread.as_deref());
                let expected = self.binding.as_ref().map(|(source, thread)| (source.as_str(), thread.as_str()));
                if &target.id != id || (expected.is_some() && binding != expected) {
                    self.read_failed("다른 작업의 상세 정보가 돌아왔어요.".into());
                    return Ok(None);
                }
                if matches!(request, LaneRequest::Promoted(_)) {
                    let request = self.retarget_category(Category::Active);
                    self.selected = Some(id.clone());
                    self.replace_detail(Some(detail));
                    return Ok(Some(request));
                }
                self.replace_detail(Some(detail));
                self.fresh = true;
                Ok(None)
            }
            LaneRequest::Open(open) => {
                let receipt = serde_json::from_value::<wire::Opened>(value)?;
                let Some(thread) = thread_room(&receipt.thread).filter(|room| {
                    *room == format!("th-{}", open.source.id)
                }) else {
                    return Ok(self.expire(request));
                };
                if receipt.key != open.key {
                    return Ok(self.expire(request));
                }
                let queued = receipt.outcome.starts_with("queued");
                let kind = if queued { Kind::Queued } else { Kind::Lane };
                self.pages.category = if queued { Category::Queued } else { Category::Active };
                self.change_page();
                self.selected = Some(Identity { key: receipt.key, kind });
                self.binding = Some((open.source.wire(), receipt.thread.clone()));
                self.opened_thread = Some(thread.to_owned());
                self.open_version = self.open_version.wrapping_add(1);
                let result = if queued { "워커 대기열에 등록했어요." } else { "Lane을 열었어요." };
                self.outcome = Some(format!("{result} ({})", open.key));
                Ok(Some(self.pages.first()))
            }
            LaneRequest::Apply { .. } => {
                let receipt = serde_json::from_value::<wire::Applied>(value)?;
                self.outcome = Some(format!("작업 결과: {}", action_outcome(&receipt.outcome)));
                self.fresh = false;
                let category = match receipt.outcome.as_str() {
                    "reviewed" => Some(Category::Archived),
                    "reopened" => Some(Category::Active),
                    _ => None,
                };
                if let Some(category) = category {
                    return Ok(Some(self.retarget_category(category)));
                }
                if receipt.outcome == "cancelled" {
                    self.selected = None;
                    self.replace_detail(None);
                }
                Ok(Some(self.pages.request()))
            }
        }
    }

    fn retarget_category(&mut self, category: Category) -> LaneRequest {
        let selected = self.selected.take();
        let binding = self.binding.take();
        self.pages.category = category;
        self.change_page();
        self.selected = selected;
        self.binding = binding;
        self.pages.first()
    }
}

fn action_outcome(value: &str) -> &str {
    match value {
        "interrupted" => "중단했어요.",
        "paused" => "일시정지했어요.",
        "resumed" => "재개했어요.",
        "reopened" => "작업을 다시 열었어요.",
        "held" => "작업이 보류됐어요.",
        "recovering" => "같은 작업의 연결을 복구하는 중이에요.",
        "check_passed" => "자동 검사를 통과했어요.",
        "check_failed" => "자동 검사에 실패했어요. 검사 내역을 확인해 주세요.",
        "reviewed" => "검수를 완료하고 작업을 닫았어요.",
        "objected" => "완료 주장에 이의를 남겼어요.",
        "repair_sent" => "보완 지시가 같은 작업 세션에 도착했어요.",
        "repair_uncertain" | "unconfirmed" => "요청 처리 여부가 불확실해요. 다시 보내기 전에 작업 상태를 확인해 주세요.",
        "started" => "대기 중인 작업을 시작했어요.",
        "cancelled" => "대기를 취소했어요.",
        _ => value,
    }
}
