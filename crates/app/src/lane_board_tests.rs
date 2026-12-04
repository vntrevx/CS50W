use super::{Action, Category, Identity, Kind, LaneBoard, LaneIntent, LaneRequest};
use proto::ErrorBody;
use serde_json::{Value, json};

fn row(kind: &str, revision: &str, room: &str) -> Value {
    json!({
        "target": {"key":"repair-docs", "kind":kind, "revision":revision,
            "room":"th-7", "source": format!("web:{room}/7"), "thread":"web:th-7"},
        "title":"문서 수정", "state":"running", "worker":"box", "worker_online":true,
        "actions":["pause"], "outcome":null, "opened_ms":100, "closed_ms":null,
    })
}

fn detail(row: Value) -> Value {
    json!({"lane":row, "reports":[], "checks":[], "claim":null, "objection":[],
        "worktrees":[], "cwd":null, "output":[]})
}

fn selected(board: &mut LaneBoard, kind: Kind, row: Value) -> LaneRequest {
    let list = match kind {
        Kind::Lane => json!({"lanes":[row], "queued":[], "workers":[], "repos":[], "next":null}),
        Kind::Queued => json!({"lanes":[], "queued":[row], "workers":[], "repos":[], "next":null}),
    };
    drop(board.reply(&board.pages.request(), Ok(list)));
    let id = Identity { kind, key: "repair-docs".into() };
    board.start(LaneIntent::Select(id), "home").unwrap()
}

#[test]
fn old_rendered_action_cannot_use_refreshed_lane_revision() {
    let mut board = LaneBoard::default();
    let request = selected(&mut board, Kind::Lane, row("lane", "initial", "home"));
    drop(board.reply(&request, Ok(detail(row("lane", "initial", "home")))));
    let before = board.detail.as_ref().unwrap().lane.target.clone();
    drop(board.reply(&request, Ok(detail(row("lane", "new", "home")))));
    let current = board.detail.as_ref().unwrap().lane.target.clone();
    assert!(board.start(LaneIntent::Apply {target: before, action: Action::Pause, note: None}, "home").is_none());
    assert!(matches!(board.start(LaneIntent::Apply {target: current, action: Action::Pause, note: None}, "home"),
        Some(LaneRequest::Apply {target, action: Action::Pause, ..}) if target.revision == "new"));
}

#[test]
fn queued_lane_follows_matching_provenance_not_just_the_same_key() {
    let mut board = LaneBoard::default();
    board.pages.category = Category::Queued;
    let request = selected(&mut board, Kind::Queued, row("queued", "queue-rev", "home"));
    let promoted = board.reply(&request, Err(ErrorBody { code: "not_found".into(), message: "".into() })).unwrap();
    assert!(matches!(&promoted, LaneRequest::Promoted(id) if id.kind == Kind::Lane));
    assert!(board.reply(&promoted, Ok(detail(row("lane", "wrong-room", "other")))).is_none());
    assert_eq!(board.pages.category, Category::Queued);
    assert!(board.detail.is_none());
    assert!(matches!(board.reply(&promoted, Ok(detail(row("lane", "same-work", "home")))),
        Some(LaneRequest::List { category: Category::Active, after: None })));
    assert_eq!(board.detail.as_ref().unwrap().lane.target.revision, "same-work");
    assert_eq!(board.selected.as_ref().unwrap().kind, Kind::Lane);
}
