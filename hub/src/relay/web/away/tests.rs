//! Owner post commits, then notice readback through the same room-history query the web uses.

use rusqlite::Connection;

use crate::config::Language;
use crate::store::Store;
use crate::store::tests::{event, open_temp};
use crate::store::web::{NewPost, WebDone, WebWrite, write};

const AWAY_MS: i64 = 1_000;

fn post(room: &str, kind: &str, seed: &str, text: &str) -> NewPost {
    NewPost {
        room: room.into(),
        kind: kind.into(),
        lane: None,
        thread: None,
        reply_to: None,
        title: None,
        text: text.into(),
        seed: seed.into(),
        digest: None,
        question: None,
        files: Vec::new(),
    }
}

fn owner(room: &str, request: &str) -> WebWrite {
    let mut post = post(room, "owner", &format!("send:{request}"), "Owner message");
    post.digest = Some(format!("{room}:{request}"));
    WebWrite::OwnerPost {
        post: Box::new(post),
        reply_id: None,
        away_ms: AWAY_MS,
        language: Language::English,
    }
}

fn commit(conn: &mut Connection, post: WebWrite, now: i64) -> WebDone {
    let tx = conn.transaction().unwrap();
    let done = write(&tx, &post, now).unwrap();
    tx.commit().unwrap();
    done
}

fn id(done: WebDone) -> i64 {
    let WebDone::Posted {
        id,
        duplicate: false,
    } = done
    else {
        panic!("expected a new post, got {done:?}");
    };
    id
}

#[tokio::test]
async fn a_new_owner_message_at_the_interval_writes_once_across_receipt_loss_and_restart() {
    let (store, writer, dir) = open_temp("web-away-restart");
    let db = dir.join("cataly.db");
    let backup = dir.join("backup");
    let mut conn = Connection::open(&db).unwrap();

    // The first two sends are owner activity even across rooms and before any Lead hand-off.
    id(commit(&mut conn, owner("home", "first"), 10_000));
    id(commit(&mut conn, owner("private", "active"), 10_999));
    id(commit(&mut conn, owner("home", "not-yet"), 11_998));
    let returned = id(commit(&mut conn, owner("home", "return"), 12_998));
    drop(conn);
    drop(store);
    writer.join().unwrap().unwrap();

    let (store, _writer) = Store::open(&db, &backup).unwrap();
    let mut conn = Connection::open(&db).unwrap();
    // Repeat the logical send after losing its reply and after enough time for a new digest.
    assert_eq!(
        commit(&mut conn, owner("home", "return"), 20_000),
        WebDone::Posted {
            id: returned,
            duplicate: true,
        }
    );
    assert!(matches!(
        commit(&mut conn, owner("private", "return"), 20_000),
        WebDone::Refused(_)
    ));
    let again = id(commit(&mut conn, owner("private", "back-again"), 20_000));

    let posts = store
        .read(|r| r.web_posts(None, None, None, 30))
        .await
        .unwrap();
    let notices: Vec<_> = posts.iter().filter(|p| p.kind == "notice").collect();
    let [first, second] = notices.as_slice() else {
        panic!("expected two return notices, got {notices:?}");
    };
    assert_eq!(
        (first.room.as_str(), second.room.as_str()),
        ("home", "private")
    );
    assert_eq!((first.created_ms, second.created_ms), (12_998, 20_000));
    for id in [returned, again] {
        let owner_post = posts.iter().find(|post| post.id == id).unwrap();
        assert_eq!(owner_post.kind, "owner");
        assert_eq!(
            owner_post.mark, None,
            "ordinary intake should still owe this post"
        );
    }
}

#[tokio::test]
async fn room_digest_excludes_private_unposted_and_credential_content() {
    const RAW_CREDENTIAL: &str = "UnmarkedFixtureCredentialValue";
    let (store, _writer, dir) = open_temp("web-away-scope");
    let mut conn = Connection::open(dir.join("cataly.db")).unwrap();
    let old = id(commit(
        &mut conn,
        WebWrite::Post(Box::new(post("home", "answer", "old", "before"))),
        100,
    ));
    // A pre-upgrade owner post still defines when the owner was last seen.
    id(commit(
        &mut conn,
        WebWrite::Post(Box::new(post("private", "owner", "send:legacy", "previous"))),
        1_000,
    ));
    let reply = id(commit(
        &mut conn,
        WebWrite::Post(Box::new(post("home", "answer", "reply", RAW_CREDENTIAL))),
        1_001,
    ));

    let mut github = event("fixture", "github.pr", &["home-notices", "also-home"]);
    github.at_ms = 1_002;
    github.text = RAW_CREDENTIAL.into();
    github.body = Some(RAW_CREDENTIAL.into());
    let mut foreign = event("private-job", "session.stopped", &["private-notices"]);
    foreign.at_ms = 1_003;
    foreign.text = "Foreign private fixture".into();
    let mut pending = event("not-yet-posted", "session.stopped", &["home-notices"]);
    pending.at_ms = 1_004;
    let routed = store.append_events(vec![github, foreign, pending]).await.unwrap();
    let [github, foreign, _pending] = routed.as_slice() else {
        panic!("expected three fixture events");
    };
    let route_post = |room, dest, event: &crate::store::EventRecord| {
        let seed = format!("job:{dest}:{}", event.id);
        WebWrite::Post(Box::new(post(room, "notice", &seed, &event.text)))
    };
    let notice = id(commit(
        &mut conn,
        route_post("home", "home-notices", github),
        1_005,
    ));
    id(commit(
        &mut conn,
        route_post("home", "also-home", github),
        1_006,
    ));
    let private = id(commit(
        &mut conn,
        route_post("private", "private-notices", foreign),
        1_007,
    ));
    let trigger = id(commit(&mut conn, owner("home", "return"), 2_000));

    let posts = store
        .read(|r| r.web_posts(None, None, None, 30))
        .await
        .unwrap();
    let notices: Vec<_> = posts
        .iter()
        .filter(|p| p.id > trigger && p.kind == "notice")
        .collect();
    let [digest] = notices.as_slice() else {
        panic!("expected one digest, got {notices:?}");
    };
    assert_eq!(digest.room, "home");
    assert!(digest.text.contains(&format!("#{reply} · Reply")));
    assert!(digest.text.contains(&format!("#{notice} · GitHub event")));
    assert!(digest.text.contains("Room posts: 3 · Events: 1"));
    for excluded in [old, private, trigger] {
        assert!(!digest.text.contains(&format!("#{excluded} ·")), "{digest:?}");
    }
    for excluded in [RAW_CREDENTIAL, "Foreign private fixture", "Session event"] {
        assert!(!digest.text.contains(excluded), "{digest:?}");
    }
}
