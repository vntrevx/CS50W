//! Validate browser WebSocket origins without changing native clients' pairing handshake.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::http::header::{HOST, ORIGIN};
use axum::http::uri::Authority;
use axum::middleware::Next;
use axum::response::Response;

/// Supplied by `tailscale serve` to the loopback listener in tailnet mode only.
pub(super) const LOGIN_HEADER: &str = "tailscale-user-login";

pub(super) async fn local_host(
    State(bound): State<SocketAddr>,
    request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    if !request_host(&request).is_some_and(|host| is_bound_host(&host, bound)) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(next.run(request).await)
}

pub(super) async fn local_upgrade(request: Request, next: Next) -> Result<Response, StatusCode> {
    if !same_origin(&request, request_host(&request).as_ref(), "http://", 80) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(next.run(request).await)
}

pub(super) async fn tailnet_owner(
    State(owner): State<Arc<str>>,
    request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let mut logins = request.headers().get_all(LOGIN_HEADER).iter();
    if !matches!(logins.next(), Some(login) if login.as_bytes() == owner.as_bytes())
        || logins.next().is_some()
    {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(next.run(request).await)
}

pub(super) async fn tailnet_upgrade(
    State(bound): State<SocketAddr>,
    request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let host = request_host(&request);
    // Direct local verification uses HTTP; Tailscale preserves the public Host at TLS termination.
    // Forwarded Host/Proto headers are not needed and cannot expand the accepted origins.
    let (scheme, port) = if host.as_ref().is_some_and(|host| is_bound_host(host, bound)) {
        ("http://", 80)
    } else {
        ("https://", 443)
    };
    if !same_origin(&request, host.as_ref(), scheme, port) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(next.run(request).await)
}

fn request_host(request: &Request) -> Option<Authority> {
    let mut hosts = request.headers().get_all(HOST).iter();
    let host = authority(hosts.next()?.to_str().ok()?)?;
    if hosts.next().is_some()
        || request
            .uri()
            .authority()
            .is_some_and(|other| other != &host)
    {
        return None;
    }
    Some(host)
}

fn authority(value: &str) -> Option<Authority> {
    if value.contains('@') {
        return None;
    }
    let authority: Authority = value.parse().ok()?;
    let host = authority.host();
    if host.is_empty() || (host.len() != value.len() && authority.port_u16().is_none()) {
        return None;
    }
    Some(authority)
}

fn is_bound_host(authority: &Authority, bound: SocketAddr) -> bool {
    let host = authority.host();
    let ip = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host)
        .parse::<IpAddr>();
    authority.port_u16().unwrap_or(80) == bound.port()
        && (host.eq_ignore_ascii_case("localhost") || matches!(ip, Ok(ip) if ip == bound.ip()))
}

fn same_origin(request: &Request, host: Option<&Authority>, scheme: &str, port: u16) -> bool {
    let mut origins = request.headers().get_all(ORIGIN).iter();
    let Some(value) = origins.next() else {
        return true;
    };
    let Some(origin) = value
        .to_str()
        .ok()
        .and_then(|value| value.strip_prefix(scheme))
        .and_then(authority)
    else {
        return false;
    };
    origins.next().is_none()
        && host.is_some_and(|host| {
            host.host().eq_ignore_ascii_case(origin.host())
                && host.port_u16().unwrap_or(port) == origin.port_u16().unwrap_or(port)
        })
}
