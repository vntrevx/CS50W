use super::*;
use crate::jobs::tests::{ctx_with, jobs_of, probe_config};
use crate::store::{JobPatch, JobRegistration};

#[tokio::test]
async fn command_job_preview_does_not_execute_the_configured_command() {
    let scratch = crate::sys::fs::tests::scratch("web-job-command");
    let marker = scratch.join("executed");
    let argv = serde_json::json!(["touch", marker]);
    let (ctx, _stop, _dir) = ctx_with(&probe_config(&argv.to_string(), ""), "web-job-preview");

    let preview = jobs_of(&ctx).web_job_preview("p").await.unwrap();

    assert_eq!(preview.mode, PreviewMode::Configuration);
    assert!(!marker.exists());
}

#[tokio::test]
async fn local_health_preview_runs_in_dry_memory_without_touching_live_state() {
    let (ctx, _stop, _dir) = ctx_with("[jobs.local]\nkind = 'health'", "web-job-health");

    let preview = jobs_of(&ctx).web_job_preview("local").await.unwrap();

    assert_eq!(preview.mode, PreviewMode::DryRun);
    let dry = ctx.store.read(|r| r.memory("local", true)).await.unwrap();
    let live = ctx.store.read(|r| r.memory("local", false)).await.unwrap();
    assert!(dry.iter().any(|(subject, key, _)| subject == crate::jobs::owner::TICK && key == "last_good"));
    assert!(live.is_empty());
}

#[tokio::test]
async fn web_enable_cannot_unhold_a_diagnostic_with_a_command_destination() {
    let (ctx, _stop, _dir) = ctx_with(
        "[destinations.other]\nkind = 'command'\nargv = ['true']\n\
         [jobs.local]\nkind = 'health'\ndestinations = ['other']",
        "web-job-command-destination",
    );
    ctx.store
        .register_job(JobRegistration {
            name: "local".into(),
            kind: "health".into(),
            trigger: "every 5m".into(),
            next_due_ms: Some(0),
            now_ms: 0,
        })
        .await
        .unwrap();
    ctx.store
        .patch_job("local".into(), JobPatch { held: Some(true), ..JobPatch::default() })
        .await
        .unwrap();

    let result = jobs_of(&ctx).web_job_enable("local", false).await;

    assert!(matches!(result, Err(JobsError::Refused(_))));
    let row = ctx.store.read(|r| r.job("local")).await.unwrap().unwrap();
    assert!(row.held);
}
