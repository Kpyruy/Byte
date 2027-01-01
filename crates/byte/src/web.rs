mod auth;
pub(crate) mod miniapp;

use axum::{
    Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use std::net::{Ipv4Addr, SocketAddr};
use tokio::net::TcpListener;

pub(crate) use auth::run as run_auth;
pub(crate) use miniapp::run as run_miniapp;
pub(crate) type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const ASSETS: &[(&str, &str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/byte-web.rs"));
const DENIED: StatusCode = StatusCode::FORBIDDEN;

#[derive(Clone)]
struct Boundary {
    host: String,
    origin: String,
    telegram_frames: bool,
}

async fn boundary(State(boundary): State<Boundary>, request: Request, next: Next) -> Response {
    if !allowed(&boundary, request.headers(), request.method()) {
        return DENIED.into_response();
    }
    let mut response =
        match tokio::time::timeout(std::time::Duration::from_secs(8), next.run(request)).await {
            Ok(response) => response,
            Err(_) => StatusCode::REQUEST_TIMEOUT.into_response(),
        };
    let headers = response.headers_mut();
    for (name, value) in [
        ("cache-control", "no-store"),
        ("referrer-policy", "no-referrer"),
        ("x-content-type-options", "nosniff"),
        (
            "content-security-policy",
            "default-src 'none'; script-src 'self'; style-src 'self'; img-src data: 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
        ),
    ] {
        headers.insert(name, value.parse().expect("static response header"));
    }
    if boundary.telegram_frames {
        headers.insert(
            "content-security-policy",
            "default-src 'none'; script-src 'self'; style-src 'self'; img-src data: 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors https://web.telegram.org"
                .parse().expect("static response header"),
        );
    }
    response
}

fn allowed(boundary: &Boundary, headers: &HeaderMap, method: &axum::http::Method) -> bool {
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok());
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok());
    host == Some(boundary.host.as_str())
        && (origin == Some(boundary.origin.as_str())
            || (*method == axum::http::Method::GET && !headers.contains_key(header::ORIGIN)))
}

fn protect(router: Router, host: String, origin: String) -> Router {
    router
        .layer(DefaultBodyLimit::max(16 * 1024))
        .layer(middleware::from_fn_with_state(
            Boundary {
                host,
                telegram_frames: origin.starts_with("https://"),
                origin,
            },
            boundary,
        ))
}

fn asset(path: &str) -> Response {
    ASSETS.iter().find(|asset| asset.0 == path).map_or_else(
        || StatusCode::NOT_FOUND.into_response(),
        |(_, mime, data)| ([(header::CONTENT_TYPE, *mime)], *data).into_response(),
    )
}

async fn auth_asset(uri: axum::http::Uri) -> Response {
    scoped_asset(uri.path(), "/assets/auth.js")
}

async fn miniapp_asset(uri: axum::http::Uri) -> Response {
    scoped_asset(uri.path(), "/assets/miniapp.js")
}

fn scoped_asset(path: &str, entry: &str) -> Response {
    if path == entry || matches!(path, "/assets/ui.css" | "/assets/ui.js") {
        asset(path)
    } else {
        StatusCode::NOT_FOUND.into_response()
    }
}

pub(crate) fn token() -> Result<String> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let mut bytes = [0; 32];
    openssl::rand::rand_bytes(&mut bytes)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn equal(secret: &str, value: &str) -> bool {
    secret.len() == value.len() && openssl::memcmp::eq(secret.as_bytes(), value.as_bytes())
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

async fn loopback(port: u16) -> Result<TcpListener> {
    if ASSETS.is_empty() {
        return Err("Web assets unavailable. Build web/ before rebuilding Byte".into());
    }
    Ok(TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port))).await?)
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?)
}
