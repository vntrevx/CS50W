//! The owner's web inbox through the hub's control socket: the `web.*` methods, `lead.answer` and
//! the worker reads the browser gate admits, called as the owner (the test process is a plain
//! shell of the owner, as the gate is). Nothing here speaks to a network service.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use super::TestHub;

/// The owner's home room (`config::WEB_HOME_ROOM`).
pub const HOME: &str = "home";
/// Posts read per `web.posts` page (its maximum).
const PAGE: u64 = 200;

/// An owner message the hub took: its reference and post ID.
#[derive(Debug, Clone)]
pub struct Sent {
    /// `web:<room>/<id>`, as `thread_from`, `origin` and `reply_to` name it.
    pub message: String,
    pub id: i64,
    pub duplicate: bool,
}

/// The lane thread room started from owner post `id`.
pub fn thread_of(id: i64) -> String {
    format!("th-{id}")
}

/// The owner's web inbox on one test hub.
pub struct Web<'a> {
    hub: &'a TestHub,
}

impl<'a> Web<'a> {
    pub const fn new(hub: &'a TestHub) -> Self {
        Self { hub }
    }

    /// One method as the owner: `Ok` with its answer, `Err` with the error body (`code`,
    /// `message`).
    pub fn call(&self, method: &str, params: &Value) -> Result<Value, Value> {
        let line = json!({ "v": 1, "id": 1, "method": method, "params": params }).to_string();
        let reply = self.hub.request(&line);
        match reply.get("ok") {
            Some(ok) => Ok(ok.clone()),
            None => Err(reply["err"].clone()),
        }
    }

    /// One method that must succeed.
    pub fn ok(&self, method: &str, params: &Value) -> Value {
        self.call(method, params)
            .unwrap_or_else(|e| panic!("{method} {params} failed: {e}"))
    }

    /// `web.status`.
    pub fn status(&self) -> Value {
        self.ok("web.status", &json!({}))
    }

    /// Waits until the web inbox runs.
    pub fn ready(&self, limit: Duration) {
        self.hub.until(limit, || {
            (self.status()["state"] == "connected").then_some(())
        });
    }

    /// An owner message in `room`, with a request ID of its own.
    pub fn send(&self, room: &str, text: &str) -> Sent {
        static N: AtomicU64 = AtomicU64::new(0);
        let request_id = format!(
            "test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        );
        self.send_as(room, text, &request_id)
    }

    /// An owner message with the caller's request ID (for dedupe checks).
    pub fn send_as(&self, room: &str, text: &str, request_id: &str) -> Sent {
        let v = self.ok(
            "web.send",
            &json!({ "room": room, "text": text, "request_id": request_id }),
        );
        Sent {
            message: v["message"].as_str().unwrap().to_string(),
            id: v["id"].as_i64().unwrap(),
            duplicate: v["duplicate"] == true,
        }
    }

    /// Every post in `room` (every room when `None`), oldest first.
    pub fn posts(&self, room: Option<&str>) -> Vec<Value> {
        let mut out = Vec::new();
        let mut after = 0;
        loop {
            let mut params = json!({ "after": after, "limit": PAGE });
            if let Some(room) = room {
                params["room"] = json!(room);
            }
            let page = self.ok("web.posts", &params);
            out.extend(page["posts"].as_array().unwrap().iter().cloned());
            after = page["next"].as_i64().unwrap();
            if page["more"] != true {
                return out;
            }
        }
    }

    /// The first post in `room` that `f` accepts, waiting up to `limit`.
    pub fn wait_post(
        &self,
        room: &str,
        limit: Duration,
        mut f: impl FnMut(&Value) -> bool,
    ) -> Value {
        self.hub
            .until(limit, || self.posts(Some(room)).into_iter().find(|p| f(p)))
    }

    /// The hub's answer to `sent` in `room`: its first part, a reply to the owner's message.
    pub fn answer_to(&self, room: &str, sent: &Sent, limit: Duration) -> Value {
        self.wait_post(room, limit, |p| {
            p["kind"] == "answer" && p["reply_to"] == sent.message.as_str()
        })
    }

    /// The texts of the lane posts in `room`, oldest first.
    pub fn lane_texts(&self, room: &str) -> Vec<String> {
        self.posts(Some(room))
            .into_iter()
            .filter(|p| p["kind"] == "lane")
            .filter_map(|p| p["text"].as_str().map(str::to_string))
            .collect()
    }

    /// `web.rooms`: the room named `room`, if listed.
    pub fn room(&self, room: &str) -> Option<Value> {
        self.ok("web.rooms", &json!({}))["rooms"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["room"] == room)
            .cloned()
    }

    /// The open dialogs the owner may answer: lead dialogs and lane eval approvals.
    pub fn dialogs(&self) -> Vec<Value> {
        self.ok("web.dialogs", &json!({}))["dialogs"]
            .as_array()
            .unwrap()
            .clone()
    }

    /// The owner's answer to a lead dialog.
    pub fn answer_lead(&self, dialog: &str, answer: &Value) -> Result<Value, Value> {
        self.call(
            "lead.answer",
            &json!({ "dialog": dialog, "answer": answer }),
        )
    }

    /// `web.panel`.
    pub fn panel(&self) -> Value {
        self.ok("web.panel", &json!({}))
    }

    /// `web.panel`'s row for worker `name`.
    pub fn panel_worker(&self, name: &str) -> Option<Value> {
        self.panel()["people"]["workers"]
            .as_array()?
            .iter()
            .find(|w| w["name"] == name)
            .cloned()
    }

    /// `web.models` for the lead (`None`) or a lane.
    pub fn models(&self, lane: Option<&str>) -> Result<Value, Value> {
        let params = lane.map_or_else(|| json!({}), |key| json!({ "lane": key }));
        self.call("web.models", &params)
    }

    /// `web.model.set` for the session `models` named.
    pub fn set_model(
        &self,
        lane: Option<&str>,
        models: &Value,
        selector: &str,
    ) -> Result<Value, Value> {
        let mut params = json!({
            "handle": models["handle"],
            "session_id": models["session_id"],
            "selector": selector,
        });
        if let Some(key) = lane {
            params["lane"] = json!(key);
        }
        self.call("web.model.set", &params)
    }
}

/// The config lines of an ops destination in the web inbox, room `room`.
pub fn ops_destination(room: &str) -> String {
    format!("[destinations.cataly-ops]\nkind = \"web\"\nroom = \"{room}\"\n")
}
