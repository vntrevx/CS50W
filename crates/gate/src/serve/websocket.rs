//! The browser WebSocket: the HTTP/1.1 upgrade and outgoing text framing. A long text message
//! leaves as fragments (RFC 6455 section 5.4), so a connection's write buffer stays near the
//! fragment size instead of growing to, and keeping for its whole life, its largest message.

use axum::extract::Request;
use axum::http::{HeaderMap, HeaderName, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::{Sink, SinkExt};
use hyper_util::rt::TokioIo;
use proto::MAX_LINE;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::error::CapacityError;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::frame::Frame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::{Data, OpCode};
use tokio_tungstenite::tungstenite::protocol::{Role, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Bytes, Error};

pub(super) use tokio_tungstenite::tungstenite::Message;
pub(super) use tokio_tungstenite::tungstenite::protocol::CloseFrame;

pub(super) type WebSocket = WebSocketStream<TokioIo<hyper::upgrade::Upgraded>>;

/// Keep idle sockets small without making large frames take tiny reads.
const READ_BUFFER: usize = 16 * 1024;
/// Payload of one outgoing frame. Shorter messages go whole, and queued frames are written
/// together up to this size.
const FRAGMENT: usize = 16 * 1024;

/// Accepts the upgrade with axum's request checks and rejections, then runs `session` on the
/// upgraded connection.
pub(super) fn accept<F, Fut>(mut request: Request, session: F) -> Response
where
    F: FnOnce(WebSocket) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let headers = request.headers();
    let accept = headers
        .get(header::SEC_WEBSOCKET_KEY)
        .map(|key| derive_accept_key(key.as_bytes()));
    let rejection = if request.method() != Method::GET {
        Some((
            StatusCode::METHOD_NOT_ALLOWED,
            "Request method must be `GET`",
        ))
    } else if !header_contains(headers, &header::CONNECTION, "upgrade") {
        Some((
            StatusCode::BAD_REQUEST,
            "Connection header did not include 'upgrade'",
        ))
    } else if !header_eq(headers, &header::UPGRADE, "websocket") {
        Some((
            StatusCode::BAD_REQUEST,
            "`Upgrade` header did not include 'websocket'",
        ))
    } else if accept.is_none() {
        Some((
            StatusCode::BAD_REQUEST,
            "`Sec-WebSocket-Key` header missing",
        ))
    } else if !header_eq(headers, &header::SEC_WEBSOCKET_VERSION, "13") {
        Some((
            StatusCode::BAD_REQUEST,
            "`Sec-WebSocket-Version` header did not include '13'",
        ))
    } else {
        None
    };
    let on_upgrade = request
        .extensions_mut()
        .remove::<hyper::upgrade::OnUpgrade>();
    let (None, Some(accept), Some(on_upgrade)) = (rejection, accept, on_upgrade) else {
        let rejection = rejection.unwrap_or((
            StatusCode::UPGRADE_REQUIRED,
            "WebSocket request couldn't be upgraded since no upgrade state was present",
        ));
        return rejection.into_response();
    };
    let config = WebSocketConfig::default()
        .read_buffer_size(READ_BUFFER)
        .write_buffer_size(FRAGMENT)
        .max_frame_size(Some(MAX_LINE))
        .max_message_size(Some(MAX_LINE));
    tokio::spawn(async move {
        let Ok(upgraded) = on_upgrade.await else {
            return;
        };
        let socket =
            WebSocketStream::from_raw_socket(TokioIo::new(upgraded), Role::Server, Some(config))
                .await;
        session(socket).await;
    });
    (
        StatusCode::SWITCHING_PROTOCOLS,
        [
            (header::CONNECTION, "upgrade".to_owned()),
            (header::UPGRADE, "websocket".to_owned()),
            (header::SEC_WEBSOCKET_ACCEPT, accept),
        ],
    )
        .into_response()
}

fn header_eq(headers: &HeaderMap, key: &HeaderName, value: &str) -> bool {
    headers
        .get(key)
        .is_some_and(|header| header.as_bytes().eq_ignore_ascii_case(value.as_bytes()))
}

fn header_contains(headers: &HeaderMap, key: &HeaderName, value: &str) -> bool {
    headers
        .get(key)
        .and_then(|header| header.to_str().ok())
        .is_some_and(|header| header.to_ascii_lowercase().contains(value))
}

/// Queues one text message without flushing it. The embedded callback does not pass through
/// `HubLines`' size check, so the protocol line limit is enforced here.
pub(super) async fn feed_text<S>(sink: &mut S, line: String) -> Result<(), Error>
where
    S: Sink<Message, Error = Error> + Unpin,
{
    if line.len() > MAX_LINE {
        return Err(Error::Capacity(CapacityError::MessageTooLong {
            size: line.len(),
            max_size: MAX_LINE,
        }));
    }
    if line.len() <= FRAGMENT {
        return sink.feed(Message::text(line)).await;
    }
    // Slices share the line's buffer; each one is copied into the socket buffer in turn.
    let payload = Bytes::from(line);
    let mut opcode = OpCode::Data(Data::Text);
    let mut start = 0;
    while start < payload.len() {
        let end = payload.len().min(start + FRAGMENT);
        let frame = Frame::message(payload.slice(start..end), opcode, end == payload.len());
        sink.feed(Message::Frame(frame)).await?;
        opcode = OpCode::Data(Data::Continue);
        start = end;
    }
    Ok(())
}
