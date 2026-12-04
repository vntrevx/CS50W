//! The ops room against the web store: alerts are durable notice posts, resolved by a reply, and
//! the panel is the `web.panel` projection.

use super::*;
use crate::store::tests::open_temp;
use crate::store::web::{PostRow, WebDone, WebWrite};

const MIN: i64 = 60_000;
const START: i64 = 1_800_000_000_000;
const ROOM: &str = "ops";
const DEST: &str = "cataly-ops";

fn event(kind: &str, job: &str, at: i64, fields: Option<&str>) -> EventRecord {
    EventRecord {
        id: at,
        at_ms: at,
        job: job.into(),
        subject: job.into(),
        kind: kind.into(),
        severity: "warning".into(),
        text: format!("{job} {kind}"),
        body: None,
        body_path: None,
        urgent: false,
        dry: false,
        fields: fields.map(str::to_string),
    }
}

fn job(name: &str, failures: i64) -> JobView {
    JobView {
        name: name.into(),
        kind: "backup".into(),
        trigger: "every 30m".into(),
        enabled: true,
        dry_run: false,
        state: "waiting for trigger".into(),
        held: false,
        consumed: false,
        needs_ack: false,
        web_enable: false,
        next_due_ms: None,
        skipped: 0,
        error_streak: failures,
        last_good_ms: None,
        last_error: Some("git push failed".into()),
        destinations: vec![DEST.into()],
        last_run: None,
    }
}

struct Room {
    store: Store,
    settings: OpsSettings,
    _keep: (crate::store::WriterHandle, crate::sys::fs::tests::Scratch),
}

impl Room {
    fn new(tag: &str) -> Self {
        let (store, handle, dir) = open_temp(tag);
        Self {
            store,
            settings: OpsSettings::default(),
            _keep: (handle, dir),
        }
    }

    async fn at(&self, now: i64, events: Vec<EventRecord>, jobs: Option<&[JobView]>, lang: Language) {
        let extra = Extra {
            host: "부하 172%".into(),
        };
        Turn {
            store: &self.store,
            settings: &self.settings,
            lang,
            dest: DEST,
            room: ROOM,
            now,
        }
        .run(&events, jobs, &extra)
        .await
        .unwrap();
    }

    async fn posts(&self) -> Vec<PostRow> {
        self.store
            .read(|r| r.web_posts(Some(ROOM), None, None, 100))
            .await
            .unwrap()
    }
}

/// Five minutes over the alert level make one alert, answered by a resolved reply when it clears;
/// a second one within the hour is not posted; muted alerts are not posted either.
#[tokio::test]
async fn pressure_alert_resolves_with_a_reply() {
    let room = Room::new("ops-alert");
    let ko = Language::Korean;
    let alert = event(
        "pressure.alert",
        "host",
        START,
        Some(r#"{"reasons":"load 172% above 150%","cause":"load"}"#),
    );
    room.at(START, vec![alert.clone()], None, ko).await;
    let posts = room.posts().await;
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].kind, "notice");
    assert_eq!(posts[0].title.as_deref(), Some("🔥 서버 부하가 5분 넘게 높아요"));
    assert_eq!(posts[0].text, "부하 172%");
    // The same alert again changes nothing.
    room.at(START + MIN, vec![alert], None, ko).await;
    assert_eq!(room.posts().await.len(), 1);
    let clear = event("pressure.clear", "host", START + 9 * MIN, None);
    room.at(START + 9 * MIN, vec![clear], None, ko).await;
    let posts = room.posts().await;
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[1].title.as_deref(), Some("경보 해제"));
    assert_eq!(
        posts[1].reply_to.as_deref(),
        Some(format!("web:{ROOM}/{}", posts[0].id).as_str())
    );
    // Within the hour a new pressure alert is not posted.
    let again = event("pressure.alert", "host", START + 20 * MIN, None);
    room.at(START + 20 * MIN, vec![again], None, ko).await;
    assert_eq!(room.posts().await.len(), 2);
    // Muted: a usage alert opens no post.
    let mute = Mute {
        until_ms: Some(START + 2 * HOUR_MS),
    };
    docs::put(&room.store, MUTE_STATE, MUTE_ID, &mute, None)
        .await
        .unwrap();
    let level = event(
        "quota.level",
        "anthropic#1/five_hour",
        START + 90 * MIN,
        Some(r#"{"provider":"anthropic","percent":"85"}"#),
    );
    room.at(START + 90 * MIN, vec![level], None, ko).await;
    assert_eq!(room.posts().await.len(), 2);
}

#[tokio::test]
async fn job_failing_twice_alerts_once_and_resolves() {
    let room = Room::new("ops-jobs");
    let en = Language::English;
    room.at(START, Vec::new(), Some(&[job("home", 1)]), en).await;
    assert!(room.posts().await.is_empty(), "one failure is no alert");
    room.at(START + MIN, Vec::new(), Some(&[job("home", 2)]), en).await;
    room.at(START + 2 * MIN, Vec::new(), Some(&[job("home", 3)]), en).await;
    let posts = room.posts().await;
    assert_eq!(posts.len(), 1, "{posts:?}");
    assert!(posts[0].title.as_deref().is_some_and(|t| t.contains("home")));
    assert!(posts[0].text.contains("Failed 2 times in a row."));
    room.at(START + 3 * MIN, Vec::new(), Some(&[job("home", 0)]), en).await;
    let posts = room.posts().await;
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[1].title.as_deref(), Some("Alert resolved"));
}

/// Routine events stay out of the recent list; the list keeps the last three.
#[tokio::test]
async fn recent_keeps_the_last_events_without_routine_ones() {
    let room = Room::new("ops-recent");
    let mut events = vec![event("pressure.busy", "host", START, None)];
    for i in 1..=5 {
        events.push(event("items.new", &format!("mail{i}"), START + i, None));
    }
    room.at(START, events, None, Language::English).await;
    let (state, _) = docs::get::<State>(&room.store, STATE, DEST)
        .await
        .unwrap()
        .unwrap();
    let jobs: Vec<&str> = state.recent.iter().map(|r| r.job.as_str()).collect();
    assert_eq!(jobs, ["mail3", "mail4", "mail5"]);
}

fn configured() -> Config {
    crate::config::parse(
        "[hub]\nlanguage = \"en\"\n[destinations.cataly-ops]\nkind = \"web\"\nroom = \"ops\"\n",
    )
    .unwrap()
}

#[tokio::test]
async fn alert_pages_skip_conversation_notices_and_project_a_resolution_without_payloads() {
    const PRIVATE: &str = "private-fixture-payload";
    let room = Room::new("ops-page");
    let alert = event("pressure.alert", PRIVATE, START, Some(r#"{"cause":"load"}"#));
    room.at(START, vec![alert], None, Language::English).await;
    let opened = room.posts().await[0].id;

    let private = web::post(
        &room.store,
        web::Post {
            room: ROOM.into(),
            kind: "notice",
            lane: None,
            title: Some(PRIVATE.into()),
            text: PRIVATE.into(),
            seed: "return:fixture".into(),
            reply_to: Some(format!("web:{ROOM}/{opened}")),
            files: Vec::new(),
        },
    ).await.unwrap();
    let config = configured();
    let active = alerts::page(&room.store, &config, None, 1, START).await.unwrap();
    assert_eq!(active["notices"][0]["id"], opened);
    assert_eq!(active["notices"][0]["state"], "active");
    assert!(active["next"].is_null());

    let clear = event("pressure.clear", PRIVATE, START + MIN, None);
    let unknown = event(PRIVATE, PRIVATE, START + MIN + 1, Some(r#"{"secret":"private-fixture-payload"}"#));
    room.at(START + MIN, vec![clear, unknown], None, Language::English).await;
    let newest = alerts::page(&room.store, &config, None, 1, START + MIN).await.unwrap();
    let resolution = newest["next"].as_i64().unwrap();
    assert!(resolution > private);
    assert_eq!(newest["notices"][0]["state"], "resolution");
    assert!(!newest.to_string().contains(PRIVATE));
    let older = alerts::page(&room.store, &config, Some(resolution), 1, START + MIN).await.unwrap();
    assert_eq!(older["notices"][0]["id"], opened);
    assert_eq!(older["notices"][0]["state"], "resolved");
    assert_eq!(older["notices"][0]["read"], false);
    assert!(older["next"].is_null());
}

#[tokio::test]
async fn acknowledging_an_alert_requires_its_room_and_does_not_mark_the_conversation() {
    let room = Room::new("ops-ack");
    let alert = event("pressure.alert", "host", START, None);
    let clear = event("pressure.clear", "host", START + MIN, None);
    room.at(START, vec![alert], None, Language::English).await;
    room.at(START + MIN, vec![clear], None, Language::English).await;
    let posts = room.posts().await;
    let (original, resolution) = (posts[0].id, posts[1].id);

    for (room_name, id, found) in [
        ("home", resolution, false),
        (ROOM, resolution, true),
        (ROOM, resolution, true),
    ] {
        let done = room.store.web(WebWrite::ReadAlert { room: room_name.into(), id }).await.unwrap();
        assert_eq!(done, WebDone::AlertRead(found));
    }
    let config = configured();
    let acknowledged = alerts::page(&room.store, &config, None, 2, START + MIN).await.unwrap();
    assert_eq!(acknowledged["notices"][0]["read"], true);
    assert_eq!(acknowledged["notices"][1]["id"], original);
    assert_eq!(acknowledged["notices"][1]["read"], false);
    assert!(room.posts().await.iter().all(|post| !post.read));

    room.store.web(WebWrite::Read { room: ROOM.into(), upto: resolution }).await.unwrap();
    let after_room_jump = alerts::page(&room.store, &config, None, 2, START + MIN).await.unwrap();
    assert_eq!(after_room_jump["notices"][1]["read"], false);
}

#[tokio::test]
async fn mute_expires_without_hiding_an_unposted_active_alarm() {
    let room = Room::new("ops-muted-feed");
    let until = START + MIN;
    docs::put(&room.store, MUTE_STATE, MUTE_ID, &Mute { until_ms: Some(until) }, None).await.unwrap();
    let failure = event("backup.refused", "backup", START, None);
    room.at(START, vec![failure], None, Language::English).await;
    let config = configured();
    let muted = alerts::page(&room.store, &config, None, 2, until - 1).await.unwrap();
    assert_eq!(muted["muted_until_ms"], until);
    assert_eq!(muted["suppressed_active"], 1);
    assert_eq!(muted["notices"], json!([]));
    assert_eq!(muted["recent"][0]["at_ms"], START);
    let expired = alerts::page(&room.store, &config, None, 2, until).await.unwrap();
    assert!(expired["muted_until_ms"].is_null());
    assert_eq!(expired["suppressed_active"], 1);
    let clear = event("backup.clean", "backup", until, None);
    room.at(until, vec![clear], None, Language::English).await;
    let resolved = alerts::page(&room.store, &config, None, 2, until).await.unwrap();
    assert_eq!(resolved["suppressed_active"], 0);
}

/// The projection words the facts the browser shows: a near-spent provider a live session uses
/// makes the panel worth a look; one no session uses does not.
#[test]
fn a_high_limit_counts_only_for_a_provider_in_use() {
    let mut p = render::tests::sample();
    let view = render::panel(&p, Language::English, "0.1.4");
    assert_eq!(view["level"], "watch", "{view}");
    assert_eq!(view["limits"][1]["high"], true);
    assert_eq!(view["version"], "0.1.4");
    p.people.models = vec!["anthropic/claude-opus-5-5".into()];
    p.people.lead = render::LeadState::Idle;
    let view = render::panel(&p, Language::English, "0.1.4");
    assert_eq!(view["level"], "fine", "{view}");
    assert_eq!(view["limits"][1]["high"], false);
    assert_eq!(view["people"]["lead"], "idle");
    assert_eq!(view["people"]["sessions"], 1);
}
