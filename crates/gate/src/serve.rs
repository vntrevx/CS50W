//! The app's WebSocket bridge. Either a local browser talks to it directly or `tailscale serve`
//! terminates HTTPS and supplies the owner's login. A Linux local browser can authenticate
//! with its OS user; other clients use a pairing token before any hub traffic. On Linux every
//! loopback connection is also traced to its process ([`peer`]): one inside a session the hub
//! runs never gets the owner's authority, whatever it presents. After the handshake only the
//! browser surface of [`proto::web`] reaches the hub.

mod lead_watch;
pub(crate) mod peer;
mod queue;
mod reply;
mod websocket;

use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{ConnectInfo, Request as HttpRequest, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::serve::ListenerExt;
use futures_util::future::BoxFuture;
use futures_util::{SinkExt, StreamExt};
use proto::gate::{Hello, LEAD_STATUS, LEAD_WATCH, UNPAIRED, Welcome};
use proto::lead::EVENTS_FOLLOW;
use proto::{Request, VERSION};
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;

use crate::{access, hub, pair, web};
use lead_watch::{LeadWatch, Subscription};
use peer::{Proof, Source};
use queue::{Queue, Queued, RESPONSE_QUEUE};
use reply::Projection;
use websocket::{CloseFrame, Message, WebSocket};

pub enum Mode {
    Local(PathBuf),
    Tailnet {
        owner: String,
        web_dir: Option<PathBuf>,
    },
}

/// Time a new connection has to present its token.
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// Hub requests one connection may have open at once (streams included).
const MAX_IN_FLIGHT: usize = 32;
/// Disconnect when one frame cannot be flushed; this also cancels the connected hub relays.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

pub struct Config {
    pub socket: PathBuf,
    pub tokens: PathBuf,
}

pub(crate) type Follow =
    Box<dyn Fn(u64, Value, mpsc::Sender<String>) -> BoxFuture<'static, ()> + Send + Sync>;

struct Bridge {
    config: Config,
    bound: SocketAddr,
    /// Local mode: the browser may present the local marker instead of a token.
    local: bool,
    lead_watch: Arc<LeadWatch>,
    follow: Option<Follow>,
    proof: Proof,
}

fn router(
    bound: SocketAddr,
    config: Config,
    mode: Mode,
    follow: Option<Follow>,
    proof: Proof,
) -> io::Result<Router> {
    let bridge = Router::new()
        .route("/ws", get(upgrade))
        .with_state(Arc::new(Bridge {
            config,
            bound,
            local: matches!(&mode, Mode::Local(_)),
            lead_watch: Arc::new(LeadWatch::new()),
            follow,
            proof,
        }));
    let app = match mode {
        Mode::Local(dir) => bridge
            .route("/api/local-session", get(local_mode))
            .route_layer(middleware::from_fn(access::local_upgrade))
            .merge(web::router(&dir)?)
            .layer(middleware::from_fn_with_state(bound, access::local_host)),
        Mode::Tailnet { owner, web_dir } => {
            let bridge = bridge.route_layer(middleware::from_fn_with_state(
                bound,
                access::tailnet_upgrade,
            ));
            let app = match web_dir {
                Some(dir) => bridge.merge(web::router(&dir)?),
                None => bridge,
            };
            app.route_layer(middleware::from_fn_with_state(
                Arc::<str>::from(owner),
                access::tailnet_owner,
            ))
        }
    };
    Ok(app)
}

/// Serves until the listener fails.
pub(crate) async fn run(
    listen: SocketAddr,
    config: Config,
    mode: Mode,
    follow: Option<Follow>,
) -> io::Result<()> {
    let listener = TcpListener::bind(listen).await?;
    let bound = listener.local_addr()?;
    let socket = config.socket.display().to_string();
    let tokens = config.tokens.display().to_string();
    let app = router(bound, config, mode, follow, Proof::hub())?;
    eprintln!("gate: listening on {bound}, hub {socket}, tokens {tokens}");
    serve_listener(listener, app).await
}

async fn serve_listener(listener: TcpListener, app: Router) -> io::Result<()> {
    let listener = listener.tap_io(|stream| {
        // Keep adjacent stream items/terminal replies out of Nagle's delayed-ACK wait.
        if let Err(e) = stream.set_nodelay(true) {
            eprintln!("gate: setting TCP_NODELAY: {e}");
        }
    });
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
}

async fn local_mode(headers: HeaderMap) -> Result<Response, StatusCode> {
    if !cfg!(target_os = "linux") {
        return Err(StatusCode::NOT_FOUND);
    }
    if !headers.get("x-cataly-local").is_some_and(|v| v == "1") {
        return Err(StatusCode::FORBIDDEN);
    }
    // Public mode indicator, not a bearer credential. The WebSocket authenticates its own peer.
    Ok((
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::CONTENT_TYPE, "application/json"),
        ],
        r#"{"token":"local"}"#,
    )
        .into_response())
}

async fn upgrade(
    State(bridge): State<Arc<Bridge>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: HttpRequest,
) -> Response {
    // Once per connection, while it is open: never on the per-message path.
    let source = bridge.proof.source(peer, bridge.bound, !bridge.local).await;
    if source == Source::Refused {
        return StatusCode::FORBIDDEN.into_response();
    }
    let browser = request.headers().contains_key(header::ORIGIN);
    websocket::accept(request, move |socket| session(socket, bridge, source, browser))
}

async fn session(mut ws: WebSocket, bridge: Arc<Bridge>, source: Source, browser: bool) {
    if !hello(&mut ws, &bridge, source, browser).await {
        let close = CloseFrame {
            code: UNPAIRED.into(),
            reason: "unpaired".into(),
        };
        let _ = ws.send(Message::Close(Some(close))).await;
        return;
    }
    let welcome = Welcome {
        gate: env!("CARGO_PKG_VERSION").to_owned(),
    };
    let Ok(welcome) = serde_json::to_string(&welcome) else {
        return;
    };
    if ws.send(Message::text(welcome)).await.is_err() {
        return;
    }

    let (mut sink, mut incoming) = ws.split();
    let (out, mut lines) = Queue::new();
    let (start, watch_id) = oneshot::channel::<u64>();
    let mut start = Some(start);
    let writer_bridge = Arc::clone(&bridge);
    let writer = async move {
        let registration = async {
            match watch_id.await {
                Ok(id) => id,
                Err(_) => std::future::pending().await,
            }
        };
        tokio::pin!(registration);
        let mut subscription: Option<(u64, Subscription)> = None;
        loop {
            let (line, room) = tokio::select! {
                next = lines.recv() => match next {
                    Some(Queued { line, room }) => (line, Some(room)),
                    None => break,
                },
                id = &mut registration, if subscription.is_none() => {
                    let changes = writer_bridge
                        .lead_watch
                        .subscribe(&writer_bridge.config.socket)
                        .await;
                    subscription = Some((id, changes));
                    continue;
                },
                item = async {
                    let (id, changes) = subscription.as_mut()?;
                    let changed = changes.next().await?;
                    Some(serde_json::json!({"v": VERSION, "id": *id, "item": changed}).to_string())
                }, if subscription.is_some() => match item {
                    Some(line) => (line, None),
                    None => break,
                },
            };
            // Flush a lone notification immediately. If frames are already queued, write
            // them together rather than forcing one TCP packet per tiny stream item. Each
            // line's queue room returns once the socket buffer has its copy.
            let write_ready = async {
                websocket::feed_text(&mut sink, line).await?;
                drop(room);
                for _ in 1..RESPONSE_QUEUE {
                    let Ok(Queued { line, room }) = lines.try_recv() else {
                        break;
                    };
                    websocket::feed_text(&mut sink, line).await?;
                    drop(room);
                }
                sink.flush().await
            };
            if !matches!(
                tokio::time::timeout(WRITE_TIMEOUT, write_ready).await,
                Ok(Ok(()))
            ) {
                break;
            }
        }
    };
    let mut in_flight = JoinSet::new();
    let reader = async {
        loop {
            let message = tokio::select! {
                // Free finished requests while the browser is quiet, not at its next message.
                Some(_) = in_flight.join_next(), if !in_flight.is_empty() => continue,
                message = incoming.next() => message,
            };
            let Some(Ok(message)) = message else { break };
            let text = match message {
                Message::Text(text) => text,
                Message::Close(_) => break,
                _ => continue,
            };
            while in_flight.try_join_next().is_some() {}
            let watching = start.is_none();
            // Only the browser surface reaches the hub, each method in its typed shape.
            let decoded = Request::decode(&text)
                .map_err(|e| error_line(0, "bad_request", &e.to_string()))
                .and_then(|request| match proto::web::admit(&request.method, &request.params) {
                    Ok(()) => Ok(request),
                    Err(refusal) => Err(error_line(request.id, refusal.code, &refusal.message)),
                });
            let error = match decoded {
                Ok(request) if request.method == LEAD_WATCH => {
                    if !no_params(&request.params) {
                        error_line(request.id, "bad_request", "watch takes no params")
                    } else if in_flight.len() == MAX_IN_FLIGHT {
                        busy_line(request.id)
                    } else if let Some(start_watch) = start.take() {
                        if start_watch.send(request.id).is_err() {
                            break;
                        }
                        continue;
                    } else {
                        error_line(request.id, "duplicate_watch", "already watching Lead")
                    }
                }
                Ok(request) if in_flight.len() + usize::from(watching) < MAX_IN_FLIGHT => {
                    if request.method == "lead.send" {
                        bridge.lead_watch.lead_sent().await;
                    }
                    if request.method == EVENTS_FOLLOW
                        && let Some(follow) = &bridge.follow
                    {
                        // The follow API takes a plain sender; its one-line channel feeds the
                        // shared queue, which bounds its pages by bytes too.
                        let (follow_out, follow_lines) = mpsc::channel(1);
                        let follow = follow(request.id, request.params, follow_out);
                        let forward = reply::forward_follow(request.id, follow_lines, out.clone());
                        in_flight.spawn(async move {
                            tokio::join!(follow, forward);
                        });
                    } else {
                        in_flight.spawn(relay(bridge.config.socket.clone(), request, out.clone()));
                    }
                    continue;
                }
                Ok(request) => busy_line(request.id),
                Err(line) => line,
            };
            if !out.send(error).await {
                break;
            }
        }
    };
    // Both halves belong to this session. Losing either one cancels the other and its hub streams.
    tokio::select! {
        () = writer => {}
        () = reader => {}
    }
    in_flight.shutdown().await;
}

/// Verify the credential against the selected mode before accepting a hub request, then, for a
/// local process, that it runs outside every session the hub hosts.
async fn hello(ws: &mut WebSocket, bridge: &Bridge, source: Source, browser: bool) -> bool {
    let config = &bridge.config;
    let Ok(Some(Ok(Message::Text(text)))) = tokio::time::timeout(HELLO_TIMEOUT, ws.next()).await
    else {
        return false;
    };
    let Ok(hello) = serde_json::from_str::<Hello>(&text) else {
        return false;
    };
    let credential = if hello.token == "local" {
        // The marker names the browser's OS user; only a socket of that user carries it.
        bridge.local && browser && matches!(source, Source::Local { .. })
    } else {
        match pair::verify(&config.tokens, &hello.token) {
            Ok(known) => known,
            Err(e) => {
                eprintln!("gate: reading {}: {e}", config.tokens.display());
                false
            }
        }
    };
    if !credential {
        return false;
    }
    match source {
        Source::Local { inode } => bridge.proof.outside_sessions(&config.socket, inode).await,
        Source::Ingress => true,
        #[cfg(not(target_os = "linux"))]
        Source::Unverified => true,
        Source::Refused => false,
    }
}

/// Runs one browser request and projects any owner-only fields before queueing its replies.
async fn relay(socket: PathBuf, request: Request, out: Queue) {
    if request.method == LEAD_STATUS {
        let id = request.id;
        let line = if !no_params(&request.params) {
            error_line(id, "bad_request", "status takes no params")
        } else {
            match hub::lead_status(&socket, id).await {
                Ok(status) => status
                    .encode_response(id)
                    .unwrap_or_else(|e| error_line(id, "gate", &e.to_string())),
                Err(hub::CallError::Hub(e)) => error_line(id, &e.code, &e.message),
                Err(e) => error_line(id, "gate", &e.to_string()),
            }
        };
        out.send(line).await;
        return;
    }

    let id = request.id;
    let projection = Projection::for_request(&request);
    let result = async {
        let mut lines = hub::connect(&socket, &request).await?;
        // The hub has the request now; a long stream need not keep its params.
        drop(request);
        loop {
            let (line, end) = lines.next_reply(id).await?;
            let line = projection.line(line).map_err(hub::CallError::Proto)?;
            // If the queue is full, leave the remaining stream on the hub socket.
            if !out.send(line).await || end {
                return Ok::<(), hub::CallError>(());
            }
        }
    }
    .await;
    if let Err(e) = result {
        out.send(error_line(id, "gate", &e.to_string())).await;
    }
}

fn no_params(params: &serde_json::Value) -> bool {
    params.is_null() || params.as_object().is_some_and(serde_json::Map::is_empty)
}

fn busy_line(id: u64) -> String {
    error_line(id, "busy", "too many requests in flight")
}

fn error_line(id: u64, code: &str, message: &str) -> String {
    serde_json::json!({"v": VERSION, "id": id, "err": {"code": code, "message": message}})
        .to_string()
}

#[cfg(test)]
mod tests;
