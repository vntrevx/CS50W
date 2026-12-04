use super::*;
use serde_json::json;

fn live_lead() -> Workspace {
    let mut workspace = Workspace::new(true);
    workspace.connection = Connection::Connected;
    workspace.lead_session = Some(SessionKey {
        handle: "lead-one".into(),
        session_id: Some("same-conversation".into()),
        view: None,
        started_ms: None,
    });
    workspace
}

fn read_models(view: &mut ModelView, workspace: &mut Workspace, current: Option<&str>) {
    let call = Call::Models { lane: None };
    view.sync(workspace);
    view.sent(call.clone());
    workspace.board.apply(
        &mut workspace.messages,
        &call,
        Ok(json!({
            "handle": "lead-one",
            "session_id": "same-conversation",
            "current": current,
            "options": ["fake/other:high"],
        })),
    );
    view.sync(workspace);
}

#[test]
fn lead_restart_invalidates_review_even_when_it_resumes_same_conversation() {
    let mut workspace = live_lead();
    let mut view = ModelView::default();
    read_models(&mut view, &mut workspace, Some("fake/primary:low"));
    assert!(view.review("fake/other:high".into()));
    assert_eq!(
        view.confirmed_call("fake/other:high"),
        Some(Call::SetModel {
            lane: None,
            handle: "lead-one".into(),
            session_id: "same-conversation".into(),
            selector: "fake/other:high".into(),
        }),
    );

    workspace.lead_session.as_mut().unwrap().handle = "lead-two".into();
    view.sync(&workspace);

    assert_eq!(view.confirmed_call("fake/other:high"), None);
    assert!(!view.review("fake/other:high".into()));
}

#[test]
fn model_suggestions_do_not_authorize_a_change_without_current_model_readback() {
    let mut workspace = live_lead();
    let mut view = ModelView::default();
    read_models(&mut view, &mut workspace, None);

    assert!(!view.review("fake/other:high".into()));
    assert_eq!(view.confirmed_call("fake/other:high"), None);
}
