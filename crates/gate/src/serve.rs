//! The app's WebSocket bridge. Either a local browser talks to it directly or `tailscale serve`
//! terminates HTTPS and supplies the owner's login. Both modes require a pairing token before
//! any hub traffic.

mod lead_watch;

use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::middleware;
use axum::response::Response;
use axum::routing::get;
use futures_util::{SinkExt, StreamExt};
use proto::gate::{Hello, LEAD_STATUS, LEAD_WATCH, UNPAIRED, Welcome};
use proto::{MAX_LINE, Reply, Request, VERSION};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;

use crate::{access, hub, pair, web};
use lead_watch::{LeadWatch, Subscription};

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
/// Responses waiting for one browser, excluding the writer and one frame per in-flight relay.
const RESPONSE_QUEUE: usize = 8;
/// Disconnect when one frame cannot be flushed; this also cancels the connected hub relays.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

pub struct Config {
    pub socket: PathBuf,
    pub tokens: PathBuf,
}

struct Bridge {
    config: Config,
    lead_watch: Arc<LeadWatch>,
}

fn router(bound: SocketAddr, config: Config, mode: Mode) -> io::Result<Router> {
    let bridge = Router::new()
        .route("/ws", get(upgrade))
        .with_state(Arc::new(Bridge {
            config,
            lead_watch: Arc::new(LeadWatch::new()),
        }));
    let app = match mode {
        Mode::Local(dir) => bridge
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
pub async fn run(listen: SocketAddr, config: Config, mode: Mode) -> io::Result<()> {
    let listener = tokio::net::TcpListener::bind(listen).await?;
    let bound = listener.local_addr()?;
    let socket = config.socket.display().to_string();
    let tokens = config.tokens.display().to_string();
    let app = router(bound, config, mode)?;
    eprintln!("gate: listening on {bound}, hub {socket}, tokens {tokens}");
    axum::serve(listener, app).await
}

async fn upgrade(State(bridge): State<Arc<Bridge>>, ws: WebSocketUpgrade) -> Response {
    ws.max_message_size(MAX_LINE)
        .on_upgrade(move |socket| session(socket, bridge))
}

async fn session(mut ws: WebSocket, bridge: Arc<Bridge>) {
    if !hello(&mut ws, &bridge.config).await {
        let close = CloseFrame {
            code: UNPAIRED,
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
    if ws.send(Message::Text(welcome.into())).await.is_err() {
        return;
    }

    let (mut sink, mut incoming) = ws.split();
    let (out, mut lines) = mpsc::channel::<String>(RESPONSE_QUEUE);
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
            let line = tokio::select! {
                next = lines.recv() => match next {
                    Some(line) => line,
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
                    Some(line) => line,
                    None => break,
                },
            };
            if !matches!(
                tokio::time::timeout(WRITE_TIMEOUT, sink.send(Message::Text(line.into()))).await,
                Ok(Ok(()))
            ) {
                break;
            }
        }
    };
    let mut in_flight = JoinSet::new();
    let reader = async {
        while let Some(Ok(message)) = incoming.next().await {
            let text = match message {
                Message::Text(text) => text,
                Message::Close(_) => break,
                _ => continue,
            };
            while in_flight.try_join_next().is_some() {}
            let watching = start.is_none();
            let error = match Request::decode(&text) {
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
                    in_flight.spawn(relay(bridge.config.socket.clone(), request, out.clone()));
                    continue;
                }
                Ok(request) => busy_line(request.id),
                Err(e) => error_line(0, "bad_request", &e.to_string()),
            };
            if out.send(error).await.is_err() {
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

/// Reads the first message and checks its token.
async fn hello(ws: &mut WebSocket, config: &Config) -> bool {
    let Ok(Some(Ok(Message::Text(text)))) = tokio::time::timeout(HELLO_TIMEOUT, ws.recv()).await
    else {
        return false;
    };
    let Ok(hello) = serde_json::from_str::<Hello>(&text) else {
        return false;
    };
    match pair::verify(&config.tokens, &hello.token) {
        Ok(known) => known,
        Err(e) => {
            eprintln!("gate: reading {}: {e}", config.tokens.display());
            false
        }
    }
}

/// Runs one request against the hub, projecting only the gate-local status method.
async fn relay(socket: PathBuf, request: Request, out: mpsc::Sender<String>) {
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
        let _ = out.send(line).await;
        return;
    }

    let result = async {
        let mut lines = hub::connect(&socket, &request).await?;
        loop {
            let (line, response) = lines.next_response(request.id).await?;
            let terminal = !matches!(response.reply, Reply::Item(_));
            drop(response);
            // If the queue is full, leave the remaining stream on the hub socket.
            if out.send(line).await.is_err() || terminal {
                return Ok::<(), hub::CallError>(());
            }
        }
    }
    .await;
    if let Err(e) = result {
        let _ = out
            .send(error_line(request.id, "gate", &e.to_string()))
            .await;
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
