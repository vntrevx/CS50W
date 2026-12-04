//! Lane threads in the web inbox: a thread is the room `th-<post>` started from an owner post, its
//! status word kept beside its title, and a lane's posts made once per seed.

use crate::lanes::attach::File;
use crate::lanes::{BoxFut, Posted, Threads};
use crate::store::web::{THREAD_PREFIX, WebDone, WebWrite};

use super::Web;

/// Status words lanes put in front of a thread's title; the web keeps the word apart.
const WORDS: [&str; 3] = ["working", "waiting", "done"];

/// The title without its leading status words, and the first word found.
fn untitled(title: &str) -> (Option<&'static str>, &str) {
    let mut base = title.trim();
    let mut word = None;
    while let Some((w, rest)) = WORDS.iter().find_map(|w| {
        base.strip_prefix('[')
            .and_then(|b| b.strip_prefix(w))
            .and_then(|b| b.strip_prefix("] "))
            .map(|rest| (*w, rest))
    }) {
        word.get_or_insert(w);
        base = rest.trim_start();
    }
    (word, base)
}

impl Web {
    async fn thread_post(&self, thread: &str, text: &str, seed: &str, files: &[File]) -> Posted {
        let post = super::Post {
            room: thread.to_string(),
            kind: "lane",
            lane: None,
            title: None,
            text: text.to_string(),
            seed: seed.to_string(),
            reply_to: None,
            files: files.to_vec(),
        };
        match super::post(&self.store, post).await {
            Ok(_) => Posted::Confirmed,
            Err(why) => Posted::Rejected(why),
        }
    }

    async fn thread_status(&self, thread: &str, word: &str, archive: bool) -> Result<(), String> {
        let write = WebWrite::Status {
            room: thread.to_string(),
            status: word.to_string(),
            archived: archive,
        };
        match self.store.web(write).await.map_err(|e| e.to_string())? {
            WebDone::Done => Ok(()),
            WebDone::Refused(why) => Err(why),
            _ => Err("unexpected status receipt".into()),
        }
    }

    /// The thread `th-<message>` from the owner's post `message` in `room`: the post must be the
    /// owner's own and in that room. A message in a thread starts its thread beside it, under
    /// the same parent room. Made again, the same thread is kept.
    async fn thread_create(
        &self,
        room: &str,
        message: &str,
        title: &str,
    ) -> Result<String, (bool, String)> {
        let id: i64 = message
            .parse()
            .ok()
            .filter(|id| *id > 0)
            .ok_or((false, format!("'{message}' is not a web post ID")))?;
        let source = self
            .store
            .read(move |r| r.web_post(id))
            .await
            .map_err(|e| (false, e.to_string()))?
            .filter(|p| p.kind == "owner")
            .ok_or((false, "the source is not an owner message".to_string()))?;
        if source.room != room {
            return Err((
                false,
                format!("the source message is in {}, not in {room}", source.room),
            ));
        }
        let parent = if room.starts_with(THREAD_PREFIX) {
            let r = room.to_string();
            self.store
                .read(move |q| q.web_room(&r))
                .await
                .map_err(|e| (false, e.to_string()))?
                .and_then(|r| r.parent)
                .unwrap_or_else(|| room.to_string())
        } else {
            room.to_string()
        };
        let thread = format!("{THREAD_PREFIX}{id}");
        let (word, base) = untitled(title);
        if base.is_empty() {
            return Err((false, "the thread title is empty".into()));
        }
        let made = WebWrite::Thread {
            room: thread.clone(),
            parent,
            title: base.to_string(),
        };
        match self.store.web(made).await {
            Ok(WebDone::Done) => {}
            Ok(WebDone::Refused(why)) => return Err((false, why)),
            Ok(_) => return Err((true, "unexpected thread receipt".into())),
            Err(e) => return Err((true, e.to_string())),
        }
        self.thread_status(&thread, word.unwrap_or("working"), false)
            .await
            .map_err(|why| (true, why))?;
        Ok(thread)
    }
}

impl Threads for Web {
    fn post<'a>(
        &'a self,
        thread: &'a str,
        text: &'a str,
        seed: &'a str,
        files: &'a [File],
    ) -> BoxFut<'a, Posted> {
        Box::pin(self.thread_post(thread, text, seed, files))
    }

    fn status<'a>(
        &'a self,
        thread: &'a str,
        word: &'a str,
        archive: bool,
    ) -> BoxFut<'a, Result<(), String>> {
        Box::pin(self.thread_status(thread, word, archive))
    }

    fn create<'a>(
        &'a self,
        room: &'a str,
        message: &'a str,
        title: &'a str,
    ) -> BoxFut<'a, Result<String, (bool, String)>> {
        Box::pin(self.thread_create(room, message, title))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tokio::sync::watch;

    use super::*;
    use crate::config::Config;
    use crate::store::tests::open_temp;

    async fn owner(store: &crate::store::Store, room: &str, seed: &str) -> i64 {
        let post = super::super::Post {
            room: room.into(),
            kind: "owner",
            lane: None,
            title: None,
            text: "start a lane".into(),
            seed: seed.into(),
            reply_to: None,
            files: Vec::new(),
        };
        super::super::post(store, post).await.unwrap()
    }

    #[tokio::test]
    async fn threads_start_only_from_the_owners_post_in_its_room() {
        let (store, _writer, _dir) = open_temp("web-threads");
        let (_tx, config) = watch::channel(Arc::new(Config::default()));
        let web = Web::new(store.clone(), config);
        let id = owner(&store, "alpha", "s1").await;
        let other = owner(&store, "beta", "s2").await;

        // A source in another room is refused and makes no room.
        let refused = web.create("alpha", &other.to_string(), "[working] x").await;
        assert!(matches!(refused, Err((false, _))), "{refused:?}");
        let gone = format!("th-{other}");
        assert!(store.read(move |r| r.web_room(&gone)).await.unwrap().is_none());

        let thread = web.create("alpha", &id.to_string(), "[working] Lane").await.unwrap();
        assert_eq!(thread, format!("th-{id}"));
        assert_eq!(
            web.create("alpha", &id.to_string(), "[working] Lane").await.unwrap(),
            thread
        );
        let t = thread.clone();
        let row = store.read(move |r| r.web_room(&t)).await.unwrap().unwrap();
        assert_eq!(
            (row.title.as_deref(), row.parent.as_deref(), row.status.as_deref()),
            (Some("Lane"), Some("alpha"), Some("working"))
        );

        // A message in the thread starts the next thread beside it, under the same parent.
        let inner = owner(&store, &thread, "s3").await;
        let beside = web.create(&thread, &inner.to_string(), "Next").await.unwrap();
        let b = beside.clone();
        let row = store.read(move |r| r.web_room(&b)).await.unwrap().unwrap();
        assert_eq!(row.parent.as_deref(), Some("alpha"));

        // Posts are made once per seed; status and archive land on the room.
        assert_eq!(web.post(&thread, "hi", "k1", &[]).await, Posted::Confirmed);
        assert_eq!(web.post(&thread, "hi", "k1", &[]).await, Posted::Confirmed);
        let t = thread.clone();
        let posts = store
            .read(move |r| r.web_posts(Some(&t), Some(0), None, 50))
            .await
            .unwrap();
        assert_eq!(posts.iter().filter(|p| p.kind == "lane").count(), 1);
        web.status(&thread, "done", true).await.unwrap();
        let t = thread.clone();
        let row = store.read(move |r| r.web_room(&t)).await.unwrap().unwrap();
        assert!(row.archived && row.status.as_deref() == Some("done"));
    }
}
