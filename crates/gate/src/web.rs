//! Serve the published app without letting a path or symlink escape its asset root.

use std::fs::File;
use std::io;
use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path as RoutePath, State};
use axum::http::StatusCode;
use axum::http::header::{
    CONTENT_LENGTH, CONTENT_SECURITY_POLICY, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS,
};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures_util::stream;
use rustix::fs::{Mode, OFlags, open, openat};
use tokio::io::AsyncReadExt;

const INDEX: &str = "index.html";
const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::CLOEXEC);

pub(super) fn router(dir: &Path) -> io::Result<Router> {
    let root = open(dir, DIRECTORY, Mode::empty())
        .map(File::from)
        .map_err(io::Error::from)
        .map_err(|err| io::Error::new(err.kind(), format!("{}: {err}", dir.display())))?;
    open_file(&root, INDEX).map_err(|err| {
        io::Error::new(err.kind(), format!("{}: {err}", dir.join(INDEX).display()))
    })?;
    Ok(Router::new()
        .route("/", get(index))
        .route("/{*asset}", get(asset))
        .with_state(Arc::new(root)))
}

async fn index(State(root): State<Arc<File>>) -> Result<Response, StatusCode> {
    serve_file(root, INDEX.to_owned()).await
}

async fn asset(
    State(root): State<Arc<File>>,
    RoutePath(path): RoutePath<String>,
) -> Result<Response, StatusCode> {
    serve_file(root, path).await
}

async fn serve_file(root: Arc<File>, path: String) -> Result<Response, StatusCode> {
    let content_type = content_type(&path);
    let (file, size) = tokio::task::spawn_blocking(move || open_file(&root, &path))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .map_err(|_| StatusCode::NOT_FOUND)?;
    let file = tokio::fs::File::from_std(file).take(size);
    let chunks = stream::try_unfold(file, |mut file| async move {
        let mut chunk = vec![0; 64 * 1024];
        let count = file.read(&mut chunk).await?;
        chunk.truncate(count);
        Ok::<_, io::Error>((count != 0).then_some((chunk, file)))
    });
    Ok((
        [
            (CONTENT_TYPE, content_type.to_owned()),
            (CONTENT_LENGTH, size.to_string()),
            (X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
            (CONTENT_SECURITY_POLICY, "frame-ancestors 'none'".to_owned()),
        ],
        Body::from_stream(chunks),
    )
        .into_response())
}

fn open_file(root: &File, path: &str) -> io::Result<(File, u64)> {
    let mut segments = path.split('/');
    let name = segments.next_back().ok_or(io::ErrorKind::NotFound)?;
    let mut directory = None;
    // Resolve one decoded component at a time from an already-open directory. NOFOLLOW on
    // each open prevents links (including an intermediate directory) from changing that root.
    for segment in segments {
        let parent = directory.as_ref().unwrap_or(root);
        directory = Some(File::from(openat(
            parent,
            visible_component(segment)?,
            DIRECTORY | OFlags::NOFOLLOW,
            Mode::empty(),
        )?));
    }
    let file = File::from(openat(
        directory.as_ref().unwrap_or(root),
        visible_component(name)?,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    )?);
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::ErrorKind::NotFound.into());
    }
    Ok((file, metadata.len()))
}

fn visible_component(segment: &str) -> io::Result<&str> {
    if segment.is_empty() || segment.starts_with('.') || segment.contains(['\\', '\0']) {
        return Err(io::ErrorKind::NotFound.into());
    }
    Ok(segment)
}

fn content_type(path: &str) -> &'static str {
    match Path::new(path).extension().and_then(|value| value.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json" | "map") => "application/json",
        Some("webmanifest") => "application/manifest+json",
        Some("wasm") => "application/wasm",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("avif") => "image/avif",
        Some("gif") => "image/gif",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("ttf") => "font/ttf",
        _ => "application/octet-stream",
    }
}
