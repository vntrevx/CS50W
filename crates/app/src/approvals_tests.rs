use super::{Decision, FieldAnswer, FormAnswer, FormList, Inbox, List, Outcome, Request};
use proto::ErrorBody;
use serde_json::{Value, json};

const FIRST: &str = "0123456789abcdef0123456789abcdef";
const REPLACEMENT: &str = "0123456789abcdef0123456789abcdee";

fn listing(tickets: &[&str]) -> Value {
    let cards: Vec<_> = tickets
        .iter()
        .map(|ticket| json!({
            "ticket": ticket,
            "owner": "lane",
            "lane": "fixture-lane",
            "room": "th-fixture-lane",
            "title": "Tool permission",
            "message": "Run fixture tool",
        }))
        .collect();
    json!({"enabled": true, "approvals": cards})
}

fn refusal(code: &str) -> ErrorBody {
    ErrorBody { code: code.into(), message: "fixture refusal".into() }
}

fn decision(ticket: &str) -> Request {
    Request::Decide { ticket: ticket.to_owned(), decision: Decision::Deny }
}

#[test]
fn pending_decision_blocks_repeated_activation_and_success_consumes_the_ticket() {
    let mut inbox = Inbox::default();
    inbox.reply(&Request::List, Ok(listing(&[FIRST])));

    let request = decision(FIRST);
    assert!(inbox.begin(&request));
    assert!(!inbox.begin(&request));
    inbox.reply(&request, Ok(json!({})));

    assert_eq!(inbox.outcome(), Some(&Outcome::Sent(Decision::Deny)));
    assert!(!inbox.begin(&request));
}

#[test]
fn refusal_removes_the_stale_card_while_a_new_opening_is_actionable() {
    let mut inbox = Inbox::default();
    inbox.reply(&Request::List, Ok(listing(&[FIRST])));
    let request = decision(FIRST);
    assert!(inbox.begin(&request));

    inbox.reply(&request, Err(refusal("not_found")));
    assert_eq!(inbox.outcome(), Some(&Outcome::Refused));
    assert_eq!(inbox.list(), &List::Ready(vec![]));
    inbox.reply(&Request::List, Ok(listing(&[REPLACEMENT])));

    assert!(!inbox.begin(&request));
    assert!(inbox.begin(&decision(REPLACEMENT)));
}

#[test]
fn uncertain_decision_cannot_be_replayed_even_when_reconnect_lists_the_same_ticket() {
    for settlement in ["gate", "internal", "timeout", "disconnect"] {
        let mut inbox = Inbox::default();
        inbox.reply(&Request::List, Ok(listing(&[FIRST])));
        let request = decision(FIRST);
        assert!(inbox.begin(&request));

        match settlement {
            "timeout" => inbox.expire(&request),
            "disconnect" => inbox.disconnect(),
            code => inbox.reply(&request, Err(refusal(code))),
        }
        // The heap survives a new socket, but the listing does not.
        inbox.disconnect();
        assert_eq!(inbox.list(), &List::Unread);
        inbox.reply(&Request::List, Ok(listing(&[FIRST, REPLACEMENT])));

        assert_eq!(inbox.outcome(), Some(&Outcome::Uncertain));
        assert!(!inbox.begin(&request));
        assert!(inbox.begin(&decision(REPLACEMENT)));
    }
}

#[test]
fn disabled_or_failed_listing_does_not_leave_cached_cards_actionable() {
    let mut inbox = Inbox::default();
    inbox.reply(&Request::List, Ok(listing(&[FIRST])));

    inbox.reply(&Request::List, Err(refusal("gate")));
    assert_eq!(inbox.list(), &List::Failed);
    assert!(!inbox.begin(&decision(FIRST)));
    inbox.reply(&Request::List, Ok(json!({"enabled": false, "approvals": []})));

    assert_eq!(inbox.list(), &List::Off);
    assert!(!inbox.begin(&decision(FIRST)));
}

fn form_card(ticket: &str, kind: &str) -> Value {
    json!({
        "ticket": ticket, "owner": "lead", "kind": kind, "title": "Profile",
        "message": "Choose a display preference",
        "fields": [{"label": "Display name", "kind": "text", "required": true}],
    })
}

fn form_submission(ticket: &str, value: &str) -> Request {
    Request::RespondForm {
        ticket: ticket.into(),
        answer: FormAnswer::Submit {
            fields: vec![FieldAnswer { text: Some(value.into()), selected: Vec::new() }],
        },
    }
}

#[test]
fn unknown_form_is_local_only_without_disabling_a_safe_sibling() {
    let mut inbox = Inbox::default();
    inbox.reply(&Request::ListForms, Ok(json!({
        "forms": [form_card(FIRST, "input"), form_card(REPLACEMENT, "unknown")],
        "local_only": 2,
    })));

    assert!(matches!(inbox.forms(), FormList::Ready(list) if list.local_only == 3));
    assert!(!inbox.begin(&form_submission(REPLACEMENT, "Unavailable")));
    assert!(inbox.begin(&form_submission(FIRST, "Available")));
}

#[test]
fn invalid_form_answer_can_be_corrected_without_consuming_its_ticket() {
    let mut inbox = Inbox::default();
    inbox.reply(&Request::ListForms, Ok(json!({"forms": [form_card(FIRST, "input")], "local_only": 0})));
    let request = form_submission(FIRST, "Original");
    assert!(inbox.begin(&request));

    inbox.reply(&request, Err(refusal(proto::web::BAD_REQUEST)));

    assert_eq!(inbox.outcome(), Some(&Outcome::InvalidForm));
    assert!(!inbox.begin(&form_submission(FIRST, "")));
    assert!(inbox.begin(&form_submission(FIRST, "Corrected")));
}

#[test]
fn uncertain_form_cancellation_stays_unavailable_after_reconnect() {
    let mut inbox = Inbox::default();
    inbox.reply(&Request::ListForms, Ok(json!({"forms": [form_card(FIRST, "input")], "local_only": 0})));
    let cancel = Request::RespondForm { ticket: FIRST.into(), answer: FormAnswer::Cancel };
    assert!(inbox.begin(&cancel));

    inbox.disconnect();
    inbox.reply(&Request::List, Ok(listing(&[])));
    inbox.reply(&Request::ListForms, Ok(json!({
        "forms": [form_card(FIRST, "input"), form_card(REPLACEMENT, "input")], "local_only": 0,
    })));

    assert_eq!(inbox.outcome(), Some(&Outcome::Uncertain));
    assert!(!inbox.begin(&cancel));
    assert!(inbox.begin(&form_submission(REPLACEMENT, "New instance")));
}

#[test]
fn explicit_refresh_blocks_form_actions_until_current_ticket_is_known() {
    let mut inbox = Inbox::default();
    inbox.reply(&Request::ListForms, Ok(json!({"forms": [form_card(FIRST, "input")], "local_only": 0})));

    inbox.loading(true);
    assert!(!inbox.begin(&form_submission(FIRST, "While refreshing")));
    inbox.reply(&Request::List, Ok(listing(&[])));
    assert!(!inbox.begin(&form_submission(FIRST, "Approval list alone settled")));
    inbox.reply(&Request::ListForms, Ok(json!({
        "forms": [form_card(REPLACEMENT, "input")], "local_only": 0,
    })));

    assert!(!inbox.begin(&form_submission(FIRST, "Expired ticket")));
    assert!(inbox.begin(&form_submission(REPLACEMENT, "Current ticket")));
}

#[test]
fn optional_data_field_allows_empty_value_but_checks_nonempty_length() {
    let mut inbox = Inbox::default();
    let mut card = form_card(FIRST, "form");
    card["fields"][0]["required"] = json!(false);
    card["fields"][0]["min_len"] = json!(3);
    inbox.reply(&Request::ListForms, Ok(json!({"forms": [card], "local_only": 0})));

    assert!(!inbox.begin(&form_submission(FIRST, "ab")));
    assert!(inbox.begin(&form_submission(FIRST, "")));
}
