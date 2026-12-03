//! The gate WebSocket. A text frame stays a JS string until the session reads it, then enters
//! wasm memory once at its exact UTF-8 length. Linear memory never shrinks, so the passing
//! convention's three-bytes-per-UTF-16-unit reservation for a large non-ASCII frame, or a
//! backlog of already-superseded draft frames, would otherwise stay reserved for the page.

use futures_util::{Sink, Stream};
use gloo_net::websocket::{Message, WebSocketError, events::CloseEvent};
use proto::MAX_LINE;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};
use wasm_bindgen::prelude::wasm_bindgen;
use web_sys::js_sys::{Error, Function, JsString, Uint8Array};
use web_sys::wasm_bindgen::{JsCast, JsValue, closure::Closure};
use web_sys::{BinaryType, MessageEvent};

#[wasm_bindgen]
extern "C" {
    type TextEncoder;
    #[wasm_bindgen(constructor)]
    fn new() -> TextEncoder;
    /// web-sys takes `&str` here; this takes the JS string itself.
    #[wasm_bindgen(method)]
    fn encode(this: &TextEncoder, text: &JsValue) -> Uint8Array;
}

/// A UTF-8 line of at most [`MAX_LINE`] bytes has at most as many UTF-16 units, so no frame
/// the protocol accepts is refused here.
const FRAME_UNITS: usize = MAX_LINE;
/// Room for a full-size history snapshot behind a burst of full-size frames still unread.
const QUEUED_UNITS: usize = 4 * MAX_LINE;
/// Bound queue metadata as well, including empty frames that use no text budget.
const QUEUED_FRAMES: usize = 256;
/// RFC 6455 "message too big", reported as this socket's own end.
const TOO_BIG: u16 = 1009;
/// RFC 6455 "invalid frame payload data".
const INVALID: u16 = 1007;

/// UTF-16 units of text frames received but not yet read by the session.
#[derive(Default)]
struct Budget {
    queued: usize,
}

impl Budget {
    /// Whether a frame of `units` fits behind the frames already queued; counts it if so.
    fn admit(&mut self, units: usize) -> bool {
        let queued = self.queued.saturating_add(units);
        let fits = units <= FRAME_UNITS && queued <= QUEUED_UNITS;
        if fits {
            self.queued = queued;
        }
        fits
    }

    fn release(&mut self, units: usize) {
        self.queued -= units;
    }
}

enum Incoming {
    Text(JsString),
    Bytes,
    Error,
    Close(CloseEvent),
}

#[derive(Default)]
struct Shared {
    incoming: VecDeque<Incoming>,
    budget: Budget,
    /// Set once the queue overflowed: everything after it is ignored until this socket ends.
    overflowed: bool,
    reader: Option<Waker>,
    writer: Option<Waker>,
}

impl Shared {
    fn wake_writer(cell: &RefCell<Self>) {
        if let Some(writer) = cell.borrow_mut().writer.take() {
            writer.wake();
        }
    }

    fn push(cell: &RefCell<Self>, incoming: Incoming) {
        let mut shared = cell.borrow_mut();
        if shared.overflowed {
            return;
        }
        let fits = shared.incoming.len() < QUEUED_FRAMES
            && match &incoming {
                Incoming::Text(text) => shared.budget.admit(text.length() as usize),
                _ => true,
            };
        if !fits {
            // Unread frames are dropped with the stream: the session ends on this error, and a
            // reconnected stream replays the history it would have carried.
            shared.overflowed = true;
            shared.incoming.clear();
            shared.budget = Budget::default();
        }
        if !shared.overflowed {
            shared.incoming.push_back(incoming);
        }
        if let Some(reader) = shared.reader.take() {
            reader.wake();
        }
    }
}

pub(crate) struct WebSocket {
    ws: web_sys::WebSocket,
    shared: Rc<RefCell<Shared>>,
    encoder: TextEncoder,
    /// The stream has reported its end; later polls return `None`.
    closed: bool,
    // Held for the socket's handler properties, which `Drop` clears.
    _listeners: [Closure<dyn FnMut(JsValue)>; 4],
}

impl WebSocket {
    pub(crate) fn open(url: &str) -> Result<Self, String> {
        let ws = web_sys::WebSocket::new(url).map_err(|error| describe(&error))?;
        ws.set_binary_type(BinaryType::Arraybuffer);
        let shared = Rc::new(RefCell::new(Shared::default()));
        let listener = |handle: fn(&RefCell<Shared>, JsValue)| {
            let shared = Rc::clone(&shared);
            Closure::<dyn FnMut(JsValue)>::new(move |event| handle(&shared, event))
        };
        let listeners = [
            listener(|shared, _| Shared::wake_writer(shared)),
            listener(|shared, event| {
                let data = event.unchecked_into::<MessageEvent>().data();
                let incoming = match data.dyn_into::<JsString>() {
                    Ok(text) => Incoming::Text(text),
                    Err(_) => Incoming::Bytes,
                };
                Shared::push(shared, incoming);
            }),
            listener(|shared, _| {
                Shared::wake_writer(shared);
                Shared::push(shared, Incoming::Error);
            }),
            listener(|shared, event| {
                let event = event.unchecked_into::<web_sys::CloseEvent>();
                let close = CloseEvent {
                    code: event.code(),
                    reason: event.reason(),
                    was_clean: event.was_clean(),
                };
                Shared::wake_writer(shared);
                Shared::push(shared, Incoming::Close(close));
            }),
        ];
        let [open, message, error, close] = listeners.each_ref().map(|listener| {
            let handler: &Function = listener.as_ref().unchecked_ref();
            Some(handler)
        });
        // Handler properties cannot fail to set, so no socket is left partly wired.
        ws.set_onopen(open);
        ws.set_onmessage(message);
        ws.set_onerror(error);
        ws.set_onclose(close);
        Ok(Self {
            ws,
            shared,
            encoder: TextEncoder::new(),
            closed: false,
            _listeners: listeners,
        })
    }

    /// Ends the stream with `code` and closes the socket; nothing more is collected from it.
    fn fail(&mut self, code: u16, reason: &str) -> WebSocketError {
        self.closed = true;
        self.ws.set_onmessage(None);
        drop(self.ws.close());
        WebSocketError::ConnectionClose(CloseEvent {
            code,
            reason: reason.to_owned(),
            was_clean: false,
        })
    }
}

fn describe(error: &JsValue) -> String {
    match error.dyn_ref::<Error>() {
        Some(error) => format!("{}: {}", error.name(), error.message()),
        None => format!("{error:?}"),
    }
}

impl Stream for WebSocket {
    type Item = Result<Message, WebSocketError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.closed {
            return Poll::Ready(None);
        }
        let mut shared = this.shared.borrow_mut();
        let overflowed = shared.overflowed;
        let incoming = shared.incoming.pop_front();
        if let Some(Incoming::Text(text)) = &incoming {
            shared.budget.release(text.length() as usize);
        }
        if incoming.is_none() && !overflowed {
            shared.reader = Some(cx.waker().clone());
            return Poll::Pending;
        }
        drop(shared);
        Poll::Ready(Some(match incoming {
            None => Err(this.fail(TOO_BIG, "게이트 응답이 브라우저 수신 한도를 넘었어요.")),
            Some(Incoming::Text(text)) => {
                match String::from_utf8(this.encoder.encode(&text).to_vec()) {
                    Ok(text) => Ok(Message::Text(text)),
                    Err(_) => Err(this.fail(INVALID, "게이트 응답이 UTF-8이 아니에요.")),
                }
            }
            // The session rejects binary frames without reading them.
            Some(Incoming::Bytes) => Ok(Message::Bytes(Vec::new())),
            Some(Incoming::Error) => Err(WebSocketError::ConnectionError),
            Some(Incoming::Close(close)) => {
                this.closed = true;
                Err(WebSocketError::ConnectionClose(close))
            }
        }))
    }
}

impl Sink<Message> for WebSocket {
    type Error = WebSocketError;

    fn poll_ready(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        if self.ws.ready_state() == web_sys::WebSocket::CONNECTING {
            self.shared.borrow_mut().writer = Some(cx.waker().clone());
            Poll::Pending
        } else {
            Poll::Ready(Ok(()))
        }
    }

    fn start_send(self: Pin<&mut Self>, item: Message) -> Result<(), Self::Error> {
        let sent = match item {
            Message::Text(text) => self.ws.send_with_str(&text),
            Message::Bytes(bytes) => self.ws.send_with_u8_array(&bytes),
        };
        // Sending throws only before the socket opens, which `poll_ready` waits out.
        sent.map_err(|_| WebSocketError::ConnectionError)
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }
}

impl Drop for WebSocket {
    fn drop(&mut self) {
        // The handlers go before their closures; `close()` without a code cannot throw.
        self.ws.set_onopen(None);
        self.ws.set_onmessage(None);
        self.ws.set_onerror(None);
        self.ws.set_onclose(None);
        drop(self.ws.close());
    }
}

#[cfg(test)]
mod tests {
    use super::{Budget, FRAME_UNITS, Incoming, QUEUED_FRAMES, QUEUED_UNITS, Shared};
    use std::cell::RefCell;

    #[test]
    fn overflow_releases_even_a_queue_of_frames_with_no_text() {
        let shared = RefCell::new(Shared::default());
        for _ in 0..QUEUED_FRAMES {
            Shared::push(&shared, Incoming::Bytes);
        }
        assert_eq!(shared.borrow().incoming.len(), QUEUED_FRAMES);
        Shared::push(&shared, Incoming::Bytes);
        assert!(shared.borrow().overflowed);
        assert!(shared.borrow().incoming.is_empty());
    }

    #[test]
    fn admits_full_frames_until_the_queue_is_full() {
        let mut budget = Budget::default();
        for _ in 0..QUEUED_UNITS / FRAME_UNITS {
            assert!(budget.admit(FRAME_UNITS));
        }
        assert!(!budget.admit(1), "a full queue refuses even a small frame");
        budget.release(FRAME_UNITS);
        assert!(budget.admit(FRAME_UNITS), "reading a frame frees its room");
    }

    #[test]
    fn refuses_a_frame_longer_than_any_protocol_line() {
        let mut budget = Budget::default();
        assert!(!budget.admit(FRAME_UNITS + 1));
        assert!(budget.admit(FRAME_UNITS), "a refused frame is not counted");
    }
}
