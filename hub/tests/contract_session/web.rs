//! Browser model selection and forms against stock OMP with a loopback model.

use serde_json::json;

use super::support::web::{HOME, Web};
use super::{CASE, Sandbox, enabled, lead_hub, models_yml, tool_results, wait_lead};

#[test]
fn web_model_picker_requires_an_exact_stock_catalog_id() {
    use std::os::unix::fs::PermissionsExt as _;

    if !enabled() {
        return;
    }
    let sandbox = Sandbox::new("web-model-picker");
    std::fs::write(
        sandbox.root.join("agent/models.yml"),
        models_yml(
            sandbox.model.port,
            &["primary", "secondary", "secondary:7b", "Secondary:7b"],
        ),
    )
    .unwrap();
    // OMP's role settings supply suggestions; they neither enumerate nor validate its catalog.
    std::fs::write(
        sandbox.root.join("agent/config.yml"),
        "modelRoles:\n  smol: fake/secondary:7b\n  slow: fake/secondary:14b\n",
    )
    .unwrap();
    let mut hub = lead_hub(&sandbox, "fake/primary", "");
    let path = hub.config_path();
    std::fs::set_permissions(path.parent().unwrap(), std::fs::Permissions::from_mode(0o700))
        .unwrap();
    hub.start();
    let web = Web::new(&hub);
    web.ready(CASE);
    let idle = || wait_lead(&hub, |v| v["phase"] == "live" && v["session"]["status"] == "idle");
    let witnessed = |text: &str, model: &str| {
        let before = sandbox.model.seen().len();
        let sent = web.send(HOME, text);
        assert_eq!(web.answer_to(HOME, &sent, CASE)["text"], "ok");
        assert_eq!(
            sandbox.model.seen().get(before).map(String::as_str),
            Some(model)
        );
        idle();
    };
    idle();
    let original = std::fs::read_to_string(&path).unwrap();
    let invalid = hub.cli(&["lead", "model", "fake/secondary:missing:high", "--json"]);
    assert!(!invalid.status.success(), "{invalid:?}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    witnessed("after invalid CLI selection", "primary");

    let context = web.models(None).unwrap();
    let options = context["options"].as_array().unwrap();
    assert!(options.contains(&json!("fake/secondary:7b")), "{context}");
    assert!(options.contains(&json!("fake/secondary:14b")), "{context}");
    assert!(!options.contains(&json!("fake/Secondary:7b")), "{context}");
    let missing = web
        .set_model(None, &context, "fake/secondary:14b")
        .unwrap_err();
    assert_eq!(missing["code"], "refused", "{missing}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    witnessed("after missing catalog tag", "primary");

    for model_id in ["secondary:7b", "Secondary:7b"] {
        let selector = format!("fake/{model_id}");
        let context = web.models(None).unwrap();
        let accepted = web.set_model(None, &context, &selector).unwrap();
        assert_eq!(accepted["model"], selector);
        let saved: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["lead"]["model"].as_str(), Some(selector.as_str()));
        witnessed(&format!("after selecting {selector}"), model_id);
    }
    assert!(hub.stop().success());
}

#[test]
fn stock_headless_ask_is_answered_once_from_the_web_form() {
    if !enabled() {
        return;
    }
    let sandbox = Sandbox::new("web-ask");
    let mut hub = lead_hub(&sandbox, "fake/primary", "[web]\nform_auto_answer = false\n");
    hub.start();
    let web = Web::new(&hub);
    web.ready(CASE);
    wait_lead(&hub, |v| v["phase"] == "live" && v["bridge"]["connected"] == true);
    let request = web.send(HOME, "ASK me something");
    let page = hub.until(CASE, || {
        let page = web.ok("web.forms", &json!({}));
        (!page["forms"].as_array().unwrap().is_empty() || page["local_only"] != 0).then_some(page)
    });
    assert_eq!(page["local_only"], 0, "{page}");
    let [form] = page["forms"].as_array().unwrap().as_slice() else {
        panic!("expected one lead form: {page}");
    };
    assert_eq!(form["owner"], "lead", "{form}");
    // Stock OMP presents this ask tool call as a native radio form, not a structured ask dialog.
    assert_eq!(form["kind"], "form", "{form}");
    let field = &form["fields"][0];
    assert_eq!(field["label"], "Pick a color", "{form}");
    assert_eq!(field["kind"], "one", "{form}");
    assert_eq!(
        field["options"],
        json!([{"label": "Red", "selected": false}, {"label": "Blue", "selected": true}])
    );
    let mut respond = json!({
        "ticket": form["ticket"], "answer": { "action": "submit", "fields": [{"selected": [2]}] },
    });
    assert_eq!(
        web.call("web.form.respond", &respond).unwrap_err()["code"],
        "bad_request"
    );
    assert_eq!(web.ok("web.forms", &json!({}))["forms"], json!([form]));
    respond["answer"]["fields"][0]["selected"] = json!([0]);
    web.ok("web.form.respond", &respond);
    assert_eq!(web.answer_to(HOME, &request, CASE)["text"], "ok");
    assert_eq!(
        web.call("web.form.respond", &respond).unwrap_err()["code"],
        "refused"
    );
    assert_eq!(web.ok("web.forms", &json!({}))["forms"], json!([]));
    let results = tool_results(&sandbox.model);
    assert!(
        results.iter().any(|(_, tool, result)| {
            tool == "ask" && result.contains("Red") && !result.contains("Blue")
        }),
        "stock OMP did not return the selected color instead of its recommendation: {results:?}"
    );
    assert!(hub.stop().success());
}
