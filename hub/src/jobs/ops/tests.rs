//! The ops room against the web store: alerts are durable notice posts, resolved by a reply, and
//! the panel is the `web.panel` projection.

use super::*;
use crate::store::tests::open_temp;
use crate::store::web::PostRow;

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
