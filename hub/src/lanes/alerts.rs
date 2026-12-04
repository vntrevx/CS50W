//! Lane alerts (COORD req. 8-10; WS req. 18-27): where an alert for the owner goes and its words.
//! An alert the owner should see posts in the lane's own thread, else in the Discord room the lane
//! started from, where he follows the lane; his home room gets it only when the lane has neither
//! or that post fails, so he still hears of a held lane while no lead runs. The lead hears every
//! alert either way. The owner reads one or two plain sentences in `[hub] language` (DESIGN 12.2
//! A19), as in the hub's other owner notices; the facts for the lead (reasons, times, counters,
//! the session) stay in the event's `detail` field, which the lead's copy carries.

use super::{Lanes, Posted};
use crate::config::Language;
use crate::host::Runtime;
use crate::jobs::event::{Emit, EventKind, Severity, TEXT_MAX, one_line};
use crate::log;
use crate::sys::now_ms;

/// A last report in an alert, at most this many characters.
const EXCERPT: usize = 120;

/// What the owner reads for one alert, in each language.
#[derive(Debug)]
pub(super) struct Said {
    pub(super) korean: String,
    pub(super) english: String,
}

impl Said {
    fn of(key: &str, korean: &str, english: &str) -> Self {
        Self {
            korean: format!("{key}: {korean}"),
            english: format!("{key}: {english}"),
        }
    }

    fn into_words(self, language: Language) -> String {
        match language {
            Language::Korean => self.korean,
            Language::English => self.english,
        }
    }
}

/// One lane alert before routing.
pub(super) struct Alert<'a> {
    /// The alert's name, English, for the lead and the event's fields.
    pub(super) what: &'a str,
    /// The facts for the lead, English; the owner does not read them.
    pub(super) detail: &'a str,
    /// The owner's words when [`said`]'s table has none for `what` (a stall's or stuck turn's
    /// facts).
    pub(super) said: Option<Said>,
    /// A hold, a ceiling, a dialog waiting, a delivery in doubt, a stall: the owner hears it even
    /// with `[lanes] owner_alerts` off.
    pub(super) urgent: bool,
    /// Off for an alert about a post to the lane's thread that failed: it goes to the home room.
    pub(super) thread: bool,
}

impl<'a> Alert<'a> {
    pub(super) fn new(what: &'a str, detail: &'a str, urgent: bool) -> Self {
        Self {
            what,
            detail,
            said: None,
            urgent,
            thread: true,
        }
    }
}

/// The owner's words for an alert of kind `what` on lane `key`.
fn said(key: &str, what: &str) -> Said {
    let (korean, english) = match what {
        "start held" => ("시작이 보류되었습니다.", "Its start is on hold."),
        "start held: model" => (
            "지정한 모델과 다른 모델이 잡혀 시작을 보류했습니다.",
            "Its start is on hold: OMP is on another model than the one set.",
        ),
        "failed start record not saved" => (
            "시작이 실패했는데 그 기록을 저장하지 못했습니다.",
            "Its start failed, and the record of it could not be saved.",
        ),
        "start unconfirmed" => (
            "시작됐는지 확인하지 못했습니다.",
            "Its start could not be confirmed.",
        ),
        "session starting" => (
            "세션을 아직 여는 중입니다. 대화와 작업은 그대로 있습니다.",
            "Its session is still starting; its conversation and work are kept.",
        ),
        "model hold" => (
            "지정한 모델과 다른 모델이 잡혀 이번 턴을 멈췄습니다.",
            "This turn is on hold: OMP is on another model than the one set.",
        ),
        "goal not set" => (
            "OMP가 목표를 받지 않아 목표 없이 진행합니다.",
            "OMP did not take its goal; it goes on without one.",
        ),
        "goal resumed" => (
            "멈춰 두었던 목표를 새 메시지에 맞춰 다시 이어 갑니다.",
            "It took up its paused goal again for a new message.",
        ),
        "held lane active" => (
            "보류 중에 턴을 시작했습니다. 계속하라고 하실 때까지 보류 상태입니다.",
            "It started a turn while on hold; it stays on hold until you continue it.",
        ),
        "lane restored" => (
            "끊겼던 연결이 같은 세션으로 돌아왔습니다.",
            "Its connection is back, on the same session.",
        ),
        "claim turned into an objection" => (
            "완료라고 했지만 마감 검사를 통과하지 못해 계속 작업합니다.",
            "It claimed to be done but failed the closing checks; it goes on working.",
        ),
        "held by a dialog" => (
            "확인 창의 답을 기다리고 있습니다.",
            "It waits for an answer to a dialog.",
        ),
        "messages undelivered" => (
            "주인님이나 lead의 메시지를 아직 받지 못하고 있습니다.",
            "Messages from you or the lead wait undelivered.",
        ),
        "ceiling" => (
            "정해 둔 상한에 닿아 멈췄습니다. 상한을 올리면 이어서 합니다.",
            "It reached its ceiling and is on hold; raise the ceiling to continue.",
        ),
        "ceiling unchecked" => (
            "사용량 합계를 알 수 없어 상한을 확인하지 못합니다.",
            "Its spend is unknown, so its ceiling cannot be checked.",
        ),
        "delivery in doubt" => (
            "보낸 메시지가 닿았는지 확실하지 않아 다시 보내지 않았습니다.",
            "A message to it may not have arrived; it is not sent again.",
        ),
        "kickoff not posted" => (
            "시작 안내를 스레드에 올리지 못했습니다.",
            "Its kickoff could not be posted in its thread.",
        ),
        "report held" => (
            "보고를 스레드에 올리지 않았습니다.",
            "A report was not posted in its thread.",
        ),
        "report not posted" => (
            "보고를 스레드에 올리지 못했습니다.",
            "A report could not be posted in its thread.",
        ),
        "worker note not posted" => (
            "작업 PC 소식을 스레드에 올리지 못했습니다.",
            "A note about its work PC could not be posted in its thread.",
        ),
        "recovery result thread unavailable" => (
            "복구 결과를 올릴 스레드를 찾지 못했습니다.",
            "No thread was found for its recovery result.",
        ),
        "recovery result not posted" => (
            "복구 결과를 스레드에 올리지 못했습니다.",
            "Its recovery result could not be posted in its thread.",
        ),
        other => return Said::of(key, &format!("알림: {other}"), &format!("Alert: {other}.")),
    };
    Said::of(key, korean, english)
}

/// `text` on one line, cut to at most `max` characters at a sentence end, else at a word, with
/// "…" where it was cut.
pub(super) fn excerpt(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    let head: String = flat.chars().take(max).collect();
    let rest = &flat[head.len()..];
    let half = head.len() / 2;
    // A sentence end: punctuation followed by a space, or by the cut itself at a space.
    let sentence = head
        .char_indices()
        .filter(|(i, c)| {
            matches!(c, '.' | '!' | '?' | '。')
                && head[i + c.len_utf8()..]
                    .chars()
                    .next()
                    .map_or(rest.starts_with(' '), |n| n == ' ')
        })
        .map(|(i, c)| i + c.len_utf8())
        .rfind(|&end| end >= half);
    if let Some(end) = sentence {
        return format!("{} …", &head[..end]);
    }
    let word = if rest.starts_with(' ') {
        Some(head.len())
    } else {
        head.rfind(' ').filter(|&at| at >= half)
    };
    format!("{}…", head[..word.unwrap_or(head.len())].trim_end())
}

/// A stall alert: the owner's words and the lead's facts. `minutes` since the last progress the
/// hub saw (`since`, a time); `last` the last report and how many minutes ago it came.
pub(super) fn stall(
    key: &str,
    minutes: i64,
    since: &str,
    reminders: u8,
    last: Option<(&str, i64)>,
    session: &str,
) -> (Said, String) {
    let last_said = last.map(|(text, ago)| (excerpt(text, EXCERPT), ago));
    let said = Said {
        korean: match &last_said {
            Some((text, ago)) => format!(
                "{key}: {minutes}분째 보고도 작업 변화도 없습니다. 마지막 보고({ago}분 전): {text}"
            ),
            None => {
                format!("{key}: {minutes}분째 보고도 작업 변화도 없습니다. 아직 보고가 없습니다.")
            }
        },
        english: match &last_said {
            Some((text, ago)) => format!(
                "{key}: No report and no work for {minutes} minutes. Last report ({ago} min ago): \
                 {text}"
            ),
            None => {
                format!("{key}: No report and no work for {minutes} minutes, and no report yet.")
            }
        },
    };
    let detail = format!(
        "no report with new evidence, no file or commit change in its worktrees and no turn of its \
         own for {minutes} min (since {since}); reminders sent {reminders}; last report {}; session \
         {session}. Next: check it, re-brief it, or close it.",
        last_said.as_ref().map_or("none", |(text, _)| text.as_str())
    );
    (said, detail)
}

/// A stuck alert's words for the owner: one turn has run `minutes` and shows no work for `quiet`.
pub(super) fn stuck(key: &str, minutes: i64) -> Said {
    Said {
        korean: format!(
            "{key}: 한 턴이 {minutes}분째 이어지는데 한동안 보고도 파일 변화도 도구 실행도 없습니다."
        ),
        english: format!(
            "{key}: One turn has run for {minutes} minutes with no report, file change or tool call \
             for a while."
        ),
    }
}

impl<R: Runtime> Lanes<R> {
    /// A lane alert: the lead hears it, and the owner, in the lane's room
    /// ([`super::record::Record::room`]), when it is urgent or `[lanes] owner_alerts` is on.
    pub(super) async fn alert(&self, key: &str, what: &str, detail: &str, urgent: bool) {
        self.raise(key, Alert::new(what, detail, urgent)).await;
    }

    /// [`Lanes::alert`] for a post to the lane's thread that failed: the owner hears it in his home
    /// room, never in that thread.
    pub(super) async fn alert_home(&self, key: &str, what: &str, detail: &str, urgent: bool) {
        let alert = Alert {
            thread: false,
            ..Alert::new(what, detail, urgent)
        };
        self.raise(key, alert).await;
    }

    /// Words and routes one alert. The home room gets it when the lane's room is unknown or its
    /// post failed or may have failed: a doubled alert is better than a lost one.
    pub(super) async fn raise(&self, key: &str, alert: Alert<'_>) {
        let config = self.cfg();
        let words = alert
            .said
            .unwrap_or_else(|| said(key, alert.what))
            .into_words(config.hub.language);
        let emit = Emit::new(EventKind::LaneAlert, Severity::Warning, alert.urgent, key)
            .with("lane", key)
            .with("what", alert.what)
            .with("detail", alert.detail)
            .with("notice", &words);
        if !(alert.urgent || config.lanes.owner_alerts) {
            self.emit(emit.for_owner_via_lead());
            return;
        }
        let posted = alert.thread && self.post_alert(key, alert.what, &words).await;
        self.emit(if posted {
            emit.for_owner_via_lead()
        } else {
            emit.for_owner()
        });
    }

    /// Posts an alert's words in the lane's room; true once Discord confirmed it.
    async fn post_alert(&self, key: &str, what: &str, words: &str) -> bool {
        let Ok((rec, _)) = self.load(key).await else {
            return false;
        };
        let Some(room) = rec.room() else {
            return false;
        };
        let text = words
            .lines()
            .map(|line| one_line(line, TEXT_MAX))
            .collect::<Vec<_>>()
            .join("\n");
        let seed = format!("alert:{key}:{what}:{}", now_ms());
        match self.env.threads.post(room, &text, &seed, &[]).await {
            Posted::Confirmed => true,
            Posted::Rejected(why) | Posted::Uncertain(why) => {
                log::warn(
                    "lane alert not posted in the lane's room; it goes to the home room",
                    &[("lane", &key), ("room", &room), ("error", &why)],
                );
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use serde_json::json;
    use tokio::sync::watch;

    use super::super::record::{self, OpenInput, State};
    use super::super::{BoxFut, Env, Threads, attach};
    use super::*;
    use crate::config::{Config, HOME_DESTINATION};
    use crate::jobs::event::hub_post;
    use crate::omp::Omp;
    use crate::store::Store;

    const THREAD: &str = "100000000000000020";
    const ROOM: &str = "100000000000000010";
    const EN: &str = "[hub]\nlanguage = \"en\"\n";
    const NOWHERE: Vec<String> = Vec::new();
    const NO_POSTS: Vec<(String, String)> = Vec::new();

    /// A thread client that records each post and answers with `answer`.
    struct Fake {
        answer: Posted,
        posts: Mutex<Vec<(String, String)>>,
    }

    impl Threads for Fake {
        fn post<'a>(
            &'a self,
            thread: &'a str,
            text: &'a str,
            _seed: &'a str,
            _files: &'a [attach::File],
        ) -> BoxFut<'a, Posted> {
            self.posts
                .lock()
                .unwrap()
                .push((thread.to_string(), text.to_string()));
            Box::pin(std::future::ready(self.answer.clone()))
        }

        fn status<'a>(&'a self, _: &'a str, _: &'a str, _: bool) -> BoxFut<'a, Result<(), String>> {
            Box::pin(std::future::ready(Ok(())))
        }

        fn create<'a>(
            &'a self,
            _: &'a str,
            _: &'a str,
            _: &'a str,
        ) -> BoxFut<'a, Result<String, (bool, String)>> {
            Box::pin(std::future::ready(Err((false, "not here".into()))))
        }
    }

    struct Rig {
        lanes: Arc<Lanes<crate::host::headless::Headless>>,
        fake: Arc<Fake>,
        emitted: Arc<Mutex<Vec<Emit>>>,
        config: Config,
    }

    /// A lane `a-1` with `thread` and `origin` under the config `toml` (the owner's language and the
    /// like), posts answered with `answer`.
    async fn lane(
        tag: &str,
        toml: &str,
        thread: Option<&str>,
        origin: Option<&str>,
        answer: Posted,
    ) -> (Rig, impl Sized) {
        let (store, writer, dir): (Store, _, _) = crate::store::tests::open_temp(tag);
        let config = crate::config::parse(&format!(
            "{toml}"
        ))
        .unwrap();
        let input = OpenInput {
            key: "a-1".into(),
            title: "Alerts".into(),
            brief: Some("Watch it".into()),
            model: Some("fake/primary".into()),
            cwd: Some(dir.display().to_string()),
            thread: thread.map(|t| format!("web:{t}")),
            origin: origin.map(str::to_string),
            checks: json!([{ "kind": "command", "argv": ["true"] }]),
            ..OpenInput::default()
        };
        let valid = record::validate(&input, &config.lanes).unwrap();
        let mut rec =
            Lanes::<crate::host::headless::Headless>::build(&valid, &config, "run".into());
        rec.state = State::Running;
        let fake = Arc::new(Fake {
            answer,
            posts: Mutex::new(Vec::new()),
        });
        let emitted = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&emitted);
        let (_, watched) = watch::channel(Arc::new(config.clone()));
        let lanes = Lanes::new(Env {
            config: watched,
            omp: Omp::new(),
            store,
            state_dir: dir.to_path_buf(),
            events: Arc::new(move |e| sink.lock().unwrap().push(e)),
            make: Box::new(|_, _, _| panic!("alerts start no sessions")),
            bridge_link: Arc::new(|| panic!("alerts start no bridge")),
            lead_live: Arc::new(|| false),
            lead_nudge: Arc::new(|| panic!("alerts do not nudge the lead")),
            threads: Arc::clone(&fake) as Arc<dyn Threads>,
        });
        lanes.save(&rec, None, Some("opened".into())).await.unwrap();
        (
            Rig {
                lanes,
                fake,
                emitted,
                config,
            },
            (writer, dir),
        )
    }

    impl Rig {
        fn posts(&self) -> Vec<(String, String)> {
            self.fake.posts.lock().unwrap().clone()
        }

        /// The one event emitted, as the hub stores and routes it.
        fn event(&self) -> crate::store::NewEvent {
            let emitted = self.emitted.lock().unwrap();
            assert_eq!(emitted.len(), 1, "one event per alert");
            hub_post(emitted[0].clone(), &self.config, 5)
        }
    }

    #[tokio::test]
    async fn an_urgent_alert_goes_to_the_lanes_thread_not_the_home_room() {
        let (rig, _keep) = lane("alert-thread", EN, Some(THREAD), None, Posted::Confirmed).await;
        rig.lanes.alert("a-1", "start held", "pinned x", true).await;
        assert_eq!(
            rig.posts(),
            [(THREAD.to_string(), "a-1: Its start is on hold.".to_string())]
        );
        let event = rig.event();
        assert_eq!(event.destinations, NOWHERE);
        assert_eq!(
            event.text, "a-1: Its start is on hold.",
            "the lead hears it"
        );
        let detail = crate::jobs::event::field(event.fields.as_deref(), "detail");
        assert_eq!(detail.as_deref(), Some("pinned x"), "with the facts");
    }

    #[tokio::test]
    async fn a_lane_without_a_thread_posts_in_the_room_it_started_from() {
        let origin = format!("web:{ROOM}/100000000000000099");
        let (rig, _keep) = lane("alert-origin", EN, None, Some(&origin), Posted::Confirmed).await;
        rig.lanes.alert("a-1", "start held", "why", true).await;
        assert_eq!(rig.posts()[0].0, ROOM);
        assert_eq!(rig.event().destinations, NOWHERE);
    }

    #[tokio::test]
    async fn the_home_room_gets_it_when_the_lane_has_no_room_or_the_post_fails() {
        let (rig, _keep) = lane("alert-none", EN, None, None, Posted::Confirmed).await;
        rig.lanes.alert("a-1", "stall", "nothing moved", true).await;
        assert_eq!(rig.posts(), NO_POSTS);
        assert_eq!(rig.event().destinations, [HOME_DESTINATION]);
        for answer in [
            Posted::Rejected("missing access".into()),
            Posted::Uncertain("timed out".into()),
        ] {
            let (rig, _keep) = lane("alert-failed", EN, Some(THREAD), None, answer).await;
            rig.lanes.alert("a-1", "stall", "nothing moved", true).await;
            assert_eq!(rig.posts().len(), 1);
            assert_eq!(rig.event().destinations, [HOME_DESTINATION]);
        }
    }

    #[tokio::test]
    async fn an_alert_about_a_failed_thread_post_skips_the_thread() {
        let (rig, _keep) = lane("alert-home", EN, Some(THREAD), None, Posted::Confirmed).await;
        rig.lanes
            .alert_home("a-1", "report not posted", "report a-1#2: 403", true)
            .await;
        assert_eq!(rig.posts(), NO_POSTS);
        assert_eq!(rig.event().destinations, [HOME_DESTINATION]);
    }

    /// `[lanes] owner_alerts = false` keeps a non-urgent alert with the lead; an urgent one still
    /// reaches the owner, in the lane's thread.
    #[tokio::test]
    async fn owner_alerts_off_keeps_non_urgent_alerts_with_the_lead() {
        let off = "[hub]\nlanguage = \"en\"\n[lanes]\nowner_alerts = false\n";
        let (rig, _keep) = lane("alert-quiet", off, Some(THREAD), None, Posted::Confirmed).await;
        rig.lanes
            .alert("a-1", "goal not set", "refused", false)
            .await;
        assert_eq!(
            rig.posts(),
            NO_POSTS,
            "a non-urgent alert stays with the lead"
        );
        assert_eq!(rig.event().destinations, NOWHERE);
        rig.emitted.lock().unwrap().clear();
        rig.lanes.alert("a-1", "start held", "why", true).await;
        assert_eq!(rig.posts().len(), 1, "an urgent one reaches the thread");
        assert_eq!(rig.event().destinations, NOWHERE);
    }

    /// The owner reads plain words in his language: no English, no internal counters, no session
    /// ID, no raw time; the last report cut at a sentence. The facts stay in the lead's detail.
    #[tokio::test]
    async fn a_korean_owner_reads_the_alert_in_plain_korean() {
        let (rig, _keep) = lane(
            "alert-ko",
            "[hub]\nlanguage = \"ko\"\n",
            Some(THREAD),
            None,
            Posted::Confirmed,
        )
        .await;
        let report = "주인님, 세 가지 수정과 추가 요청하신 stuck 수정까지 코드에 넣었습니다. 지금 전체 \
                      테스트를 돌리는 중입니다. 1) 위치: 레인 알림은 이제 그 레인의 스레드에 \
                      올라갑니다. 스레드가 없으면 레인이 시작된 방에 올립니다.";
        let (said, detail) = stall(
            "a-1",
            41,
            "2026-12-01T08:51:59.983Z",
            0,
            Some((report, 3)),
            "01a230cd",
        );
        let alert = Alert {
            said: Some(said),
            ..Alert::new("stall", &detail, true)
        };
        rig.lanes.raise("a-1", alert).await;
        let posted = &rig.posts()[0].1;
        assert_eq!(
            *posted,
            "a-1: 41분째 보고도 작업 변화도 없습니다. 마지막 보고(3분 전): 주인님, 세 가지 수정과 \
             추가 요청하신 stuck 수정까지 코드에 넣었습니다. 지금 전체 테스트를 돌리는 중입니다. \
             1) 위치: 레인 알림은 이제 그 레인의 스레드에 올라갑니다. …"
        );
        for internal in ["01a230cd", "2026-12-01", "reminders", "truncated", "Next:"] {
            assert!(!posted.contains(internal), "{internal} in {posted}");
        }
        let event = rig.event();
        assert_eq!(event.text, *posted, "the lead reads the same words");
        let detail = crate::jobs::event::field(event.fields.as_deref(), "detail").unwrap();
        assert!(detail.contains("session 01a230cd"), "{detail}");
        rig.emitted.lock().unwrap().clear();
        rig.lanes
            .alert("a-1", "goal not set", "goal not set: refused", true)
            .await;
        assert_eq!(
            rig.posts()[1].1,
            "a-1: OMP가 목표를 받지 않아 목표 없이 진행합니다."
        );
    }

    /// A cut falls at a sentence end, else at a word, and says so with "…".
    #[test]
    fn excerpts_cut_at_a_sentence_or_a_word() {
        assert_eq!(excerpt("short  and\nflat", 40), "short and flat");
        assert_eq!(
            excerpt("First sentence here. Second one runs on and on", 30),
            "First sentence here. …"
        );
        assert_eq!(
            excerpt("one two three four five six seven", 20),
            "one two three four…"
        );
        assert_eq!(excerpt("가나다라마바사아자차카타파하", 5), "가나다라마…");
    }
}
