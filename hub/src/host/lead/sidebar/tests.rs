#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use super::*;
use crate::host::headless::Headless;
use crate::host::lead::Env;
use crate::store::Store;
use crate::store::web::{NewPost, WebWrite};
use tokio::sync::watch;

#[tokio::test]
async fn stale_selection_busy_runtime_quota_and_an_unscanned_post_each_refuse_switching() {
    let state = crate::sys::fs::tests::scratch("sidebar-fence");
    let (store, writer) = Store::open(&state.join("hub.db"), &state).unwrap();
    let config = crate::config::parse("[lead]\nmodel = 'fake/primary'\n").unwrap();
    let language = config.hub.language;
    let lead = Lead::<Headless>::new(Env {
        config: watch::channel(Arc::new(config)).1,
        omp: crate::omp::Omp::new(),
        bridge_link: Arc::new(|| Ok(())),
        events: Arc::new(|_| {}),
        store: store.clone(),
        state_dir: state.to_path_buf(),
        make: Box::new(|_, _, _| panic!("a refused switch must never start a runtime")),
    });
    let stale = "005d8c0f-35d2-44e5-89d5-2797f120c641";
    assert!(lead.sidebar_create(Some(stale)).await.unwrap_err().contains("changed"));

    let room = format!("omp-{stale}");
    let refusal = lead.with_web_send(&room, async || Ok::<_, ()>(())).await;
    assert!(refusal.unwrap_err().contains("no longer active"));

    // Ordinary rooms beginning with 'omp-' are still writable during the supervisor's initial start.
    let supervisor = lead.starting.lock().await;
    lead.with_web_send("omp-dev", async || Ok::<_, ()>(())).await.unwrap().unwrap();
    drop(supervisor);

    // The runtime owns the work state: a new readback can observe a running turn even if the
    // earlier published snapshot still said idle.
    let fake = crate::host::testing::Fake::start();
    let (session, _) = fake.bind(crate::host::testing::spec("sidebar-busy", None)).await.unwrap();
    fake.set(|state| state.streaming = true);
    assert!(lead.sidebar_quiet(Some(session.as_ref())).await.unwrap_err().contains("must be idle"));
    fake.set(|state| state.streaming = false);
    session.close(true).await.unwrap();

    lead.keep_quota(Some("fixture quota")).await;
    assert!(lead.sidebar_create(None).await.unwrap_err().contains("quota exhaustion"));
    lead.keep_quota(None).await;

    // A post of a session room can only ever reach that session, so it never holds a switch.
    let bound = store.web(WebWrite::OwnerPost {
        post: Box::new(NewPost {
            room: format!("omp-{stale}"), kind: "owner".into(), lane: None, thread: None,
            reply_to: None, title: None, text: "input for one conversation".into(),
            seed: "send:sidebar-bound".into(), digest: Some("bound".into()),
            question: None, files: Vec::new(),
        }),
        reply_id: None, away_ms: 0, language,
    }).await.unwrap();
    assert!(matches!(bound, crate::store::web::WebDone::Posted { duplicate: false, .. }));
    let past_backlog = lead.sidebar_create(None).await.unwrap_err();
    assert!(!past_backlog.contains("queued messages"), "{past_backlog}");

    // The relay hasn't scanned this post yet. A switch must not see it as an idle inbox.
    let posted = store.web(WebWrite::OwnerPost {
        post: Box::new(NewPost {
            room: "home".into(), kind: "owner".into(), lane: None, thread: None,
            reply_to: None, title: None, text: "a queued test message".into(),
            seed: "send:sidebar-fence".into(), digest: Some("fingerprint".into()),
            question: None, files: Vec::new(),
        }),
        reply_id: None, away_ms: 0, language,
    }).await.unwrap();
    assert!(matches!(posted, crate::store::web::WebDone::Posted { duplicate: false, .. }));
    assert!(lead.sidebar_create(None).await.unwrap_err().contains("queued messages"));
    assert_eq!(lead.selected_session().await.unwrap(), None);
    drop(lead);
    drop(store);
    writer.join().unwrap().unwrap();
}

#[tokio::test]
async fn a_fresh_journal_has_a_verified_id_and_no_conversation_entries() {
    let state = crate::sys::fs::tests::scratch("sidebar-seed");
    let cwd = std::fs::canonicalize(&state).unwrap();
    let seed = fresh::create(cwd.clone(), cwd.clone()).await.unwrap();
    let found = transcript::verify_exact(seed.path, cwd.clone(), seed.id.clone(), Folder::Exactly(cwd.clone())).await.unwrap();
    assert!(crate::omp::catalog::valid_id(&seed.id));
    assert_eq!(found.cwd, cwd);
    assert!(found.model.is_none());
}
