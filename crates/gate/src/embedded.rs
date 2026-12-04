//! Run the gateway in a process that already owns the Cataly hub.

use std::io;
use std::path::PathBuf;

use serde_json::Value;
use tokio::sync::mpsc;

/// Serves with the standalone `gate serve` flags and pairing rules.
///
/// Only `lead.events.follow` is handled by `follow`; other hub calls still use the
/// supplied hub socket. Send complete hub replies for the given request ID, one
/// JSON object per string without a newline, up to [`proto::MAX_LINE`] bytes each.
/// Await sends for backpressure. The future is dropped when the browser disconnects.
/// The gateway projects private dialog data before forwarding replies to the browser.
///
/// # Errors
/// Returns an error for invalid flags, unavailable configuration or web assets,
/// or a failure to bind or serve the listener.
pub async fn serve<F, Fut>(args: &[&str], socket: PathBuf, follow: F) -> io::Result<()>
where
    F: Fn(u64, Value, mpsc::Sender<String>) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let (listen, mode) = super::serve_args(args)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    let config = super::serve_config(socket)?;
    let follow: super::serve::Follow =
        Box::new(move |id, params, out| Box::pin(follow(id, params, out)));
    super::serve::run(listen, config, mode, Some(follow)).await
}
