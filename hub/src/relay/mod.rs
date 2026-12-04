//! Relays (DESIGN 5.1): one trait per chat platform and one shared pipeline. A relay normalises what
//! it receives into an [`Inbound`] owner message (MSG-01) after its owner gate (MSG-02); everything
//! after that is shared ([`pipeline`], [`intake`]): the durable arrival queue, hand-off to the lead
//! through its inbox, the read mark, the owed reply, the answer posted as a reply in parts, the
//! optional channel facts and earlier-conversation lines ([`context`]), and fencing a room when a
//! hand-off failed; one in doubt is given up, the lead told, and the room goes on (DESIGN 9.3).
//! Web rooms, Telegram and Slack implement the same [`Relay`] trait.

pub(crate) mod context;
pub(crate) mod http;
pub(crate) mod intake;
pub(crate) mod pipeline;
pub(crate) mod slack;
pub(crate) mod telegram;
pub(crate) mod text;
pub(crate) mod web;

/// One admitted owner message, normalised across transports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Inbound {
    pub(crate) room: String,
    /// The parent room of a followed thread.
    pub(crate) parent: Option<String>,
    pub(crate) message: String,
    /// Orders messages within the room.
    pub(crate) seq: i64,
    pub(crate) reply_to: Option<String>,
    /// The owner's own text, exactly.
    pub(crate) text: String,
    /// Lines the owner did not write (reply context): passed as data, never as the request
    /// (OPC-08, OPC-11).
    pub(crate) data: Vec<String>,
    /// One line per attachment.
    pub(crate) attachments: Vec<String>,
    /// No reference, forward, or attachment.
    pub(crate) plain: bool,
    /// The same message with expiring URL parts removed, for the hand-off digest.
    pub(crate) stable: String,
}

/// How posting one answer part ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PartOutcome {
    /// Created; `linked` when it is a confirmed reply to the requested message.
    Posted { id: String, linked: bool },
    /// The message to reply to no longer exists: nothing more is posted for it.
    SourceGone,
    /// Nothing was created.
    Rejected(String),
    /// Nothing was created: the room is missing, closed, or out of reach.
    Closed(String),
    /// It may exist; a part with a deterministic enforced nonce may be posted again.
    Uncertain(String),
}

/// What a relay knows about one room, for the channel facts line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Facts {
    pub(crate) name: Option<String>,
    pub(crate) topic: Option<String>,
    /// A direct conversation with the owner.
    pub(crate) dm: bool,
}

/// One chat platform (DESIGN 5.1).
pub(crate) trait Relay: Send + Sync + 'static {
    /// Store key and envelope label: `web`, `telegram`, or `slack`.
    const NAME: &'static str;
    /// The relay enforces the nonce, so a part whose post ended uncertain may be posted again.
    const REPEATABLE: bool;
    /// Whether a live arrival can only be rediscovered by history after a restart. Relays that
    /// replay unacknowledged live messages or scan their durable queue commit before handing off.
    const LIVE_ONCE: bool;
    /// Retry a refused first part as a reply in the request room. Slack keeps the thread because
    /// replying would target the same one.
    const REFUSED_FALLBACK: bool = true;
    /// The room's position proves that older arrivals are already handled. Slack can redeliver
    /// an unadmitted older message after a newer one; it needs a queue or hand-off record instead.
    const POSITION_DEDUPE: bool = true;

    /// The answer text as the parts this platform takes (outgoing checks applied, tables rendered,
    /// split at its limit), or why it cannot be posted.
    fn parts(&self, text: &str) -> Result<Vec<String>, String>;

    /// The deterministic nonce of part `index` of the reply to `source` in `room`.
    fn nonce(&self, room: &str, source: &str, index: usize) -> String;

    /// The queued raw message as the normalised owner message (MSG-01).
    fn normalise(&self, row: &crate::store::relay::QueueRow) -> Result<Inbound, String>;

    /// Another room bound to `source` that takes the answer instead of a reply in `room`.
    /// `None` leaves the answer in `room`; a failed lookup is retried a bounded number of times.
    fn answer_room(
        &self,
        _room: &str,
        _source: &str,
    ) -> impl Future<Output = Result<Option<String>, String>> + Send {
        async { Ok(None) }
    }

    /// A short message posted in the request's room just before the rest of an answer begun in
    /// the bound room `from` continues there, pointing back to it; `None` posts none. It is its
    /// own message, so no part's text ever changes with where it goes.
    fn moved_note(&self, _from: &str) -> Option<String> {
        None
    }

    /// Posts one part; the first part of an answer replies to `reply_to`.
    fn post(
        &self,
        room: &str,
        reply_to: Option<&str>,
        text: &str,
        nonce: &str,
    ) -> impl Future<Output = PartOutcome> + Send;

    /// Posts one part with attachments. The web inbox rereads the paths, leaving out any files
    /// that no longer pass its checks and naming them beneath the answer.
    fn post_files(
        &self,
        _room: &str,
        _text: &str,
        _nonce: &str,
        _paths: &[String],
    ) -> impl Future<Output = PartOutcome> + Send {
        async { PartOutcome::Rejected(format!("{} takes no files", Self::NAME)) }
    }

    /// Adds the seen mark to an admitted message (MSG-04).
    fn seen(&self, room: &str, message: &str) -> impl Future<Output = Result<(), String>> + Send;

    /// Replaces the seen mark with the done mark once the request's answer was posted (MSG-04):
    /// the done mark first, then the seen mark removed, so the request never shows neither.
    fn done(&self, room: &str, message: &str) -> impl Future<Output = Result<(), String>> + Send;

    /// Shows that an answer is being written; relays without such a signal say so.
    fn typing(&self, room: &str) -> impl Future<Output = Result<(), String>> + Send;

    /// The room's name, topic and kind, one bounded lookup (DISC-IN req. 53).
    fn facts(&self, room: &str) -> impl Future<Output = Result<Facts, String>> + Send;
}
