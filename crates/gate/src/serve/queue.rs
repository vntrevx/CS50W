//! One browser's response queue, bounded by line count and by bytes. A line that does not fit
//! waits with its producer, which then stops reading from the hub; nothing is dropped.

use std::sync::Arc;

use proto::MAX_LINE;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};

/// Lines waiting for one browser, excluding the writer and one line per in-flight relay.
pub(super) const RESPONSE_QUEUE: usize = 8;
/// Bytes of the lines waiting for one browser: one maximum line, or many small ones. A burst
/// of large pages holds this much, not a full queue of them.
const QUEUE_BYTES: usize = MAX_LINE;

#[derive(Clone)]
pub(super) struct Queue {
    lines: mpsc::Sender<Queued>,
    bytes: Arc<Semaphore>,
}

/// A line and its share of the queue's bytes, which return once the line is written.
pub(super) struct Queued {
    pub(super) line: String,
    pub(super) room: OwnedSemaphorePermit,
}

impl Queue {
    pub(super) fn new() -> (Self, mpsc::Receiver<Queued>) {
        let (lines, receiver) = mpsc::channel(RESPONSE_QUEUE);
        let bytes = Arc::new(Semaphore::new(QUEUE_BYTES));
        (Self { lines, bytes }, receiver)
    }

    /// Waits for room, then queues `line`. False once the browser's writer has stopped.
    pub(super) async fn send(&self, line: String) -> bool {
        let cost = u32::try_from(line.len().min(QUEUE_BYTES)).unwrap_or(u32::MAX);
        let Ok(room) = Arc::clone(&self.bytes).acquire_many_owned(cost).await else {
            return false;
        };
        self.lines.send(Queued { line, room }).await.is_ok()
    }

    /// Passes the embedded follow's lines, received on its own one-line channel, into this
    /// queue until either side ends.
    pub(super) async fn forward(self, mut lines: mpsc::Receiver<String>) {
        while let Some(line) = lines.recv().await {
            if !self.send(line).await {
                return;
            }
        }
    }

    #[cfg(test)]
    pub(super) fn capacity(&self) -> usize {
        self.lines.capacity()
    }
}
