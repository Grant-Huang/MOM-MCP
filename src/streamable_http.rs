//! Authenticated Streamable HTTP for an already authorized MCP service.
use std::{io::Read, net::SocketAddr, path::PathBuf, sync::Arc};

use axum::{
    Router,
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use clap::Args;
use rmcp::{
    ServerHandler,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

const MAX_REQUEST_BODY_BYTES: usize = 8 * 1024;

#[derive(Args)]
pub struct Options {
    /// Bind the Streamable HTTP backend on loopback behind a trusted TLS proxy.
    #[arg(long, requires = "http_token_file")]
    pub http_listen: Option<SocketAddr>,
    /// File containing a dedicated 64-character hexadecimal integration token.
    #[arg(long, requires = "http_listen")]
    http_token_file: Option<PathBuf>,
    /// Additional public Host allowed through the trusted proxy.
    #[arg(long, requires = "http_listen")]
    http_host: Option<String>,
}

fn token_digest(raw: &[u8]) -> Option<[u8; 32]> {
    if raw.len() != 64 || !raw.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    Some(Sha256::digest(raw).into())
}

fn one_bearer(headers: &HeaderMap) -> Option<[u8; 32]> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let (scheme, token) = values.next()?.to_str().ok()?.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") || values.next().is_some() {
        return None;
    }
    token_digest(token.as_bytes())
}

async fn authorize(State(expected): State<[u8; 32]>, mut request: Request, next: Next) -> Response {
    // This machine-to-machine endpoint has no browser origins or CORS grants.
    if request.headers().contains_key(header::ORIGIN) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if !one_bearer(request.headers()).is_some_and(|actual| bool::from(actual.ct_eq(&expected))) {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
        )
            .into_response();
    }
    request.headers_mut().remove(header::AUTHORIZATION);
    next.run(request).await
}

async fn no_store(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

pub async fn serve(
    service: impl ServerHandler + Clone,
    listen: SocketAddr,
    options: Options,
) -> anyhow::Result<()> {
    serve_with_ready(service, listen, options, || {}).await
}

pub(crate) async fn serve_with_ready(
    service: impl ServerHandler + Clone,
    listen: SocketAddr,
    options: Options,
    ready: impl FnOnce(),
) -> anyhow::Result<()> {
    anyhow::ensure!(
        listen.ip().is_loopback(),
        "HTTP must bind to loopback behind a TLS proxy"
    );
    let path = options
        .http_token_file
        .ok_or_else(|| anyhow::anyhow!("HTTP token file is required"))?;
    let file = std::fs::File::open(path)?;
    let metadata = file.metadata()?;
    anyhow::ensure!(metadata.is_file(), "HTTP token path must be a regular file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        anyhow::ensure!(
            metadata.permissions().mode() & 0o077 == 0,
            "HTTP token file must be private"
        );
    }
    let mut raw = Vec::new();
    file.take(67).read_to_end(&mut raw)?;
    let token = raw
        .strip_suffix(b"\r\n")
        .or_else(|| raw.strip_suffix(b"\n"))
        .unwrap_or(&raw);
    let digest = token_digest(token)
        .ok_or_else(|| anyhow::anyhow!("HTTP token must contain 64 hexadecimal characters"))?;
    let mut config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .enforce_origin_validation()
        .with_max_request_body_bytes(MAX_REQUEST_BODY_BYTES);
    if let Some(host) = options.http_host {
        anyhow::ensure!(
            host.parse::<axum::http::uri::Authority>().is_ok() && !host.contains('@'),
            "Invalid HTTP Host"
        );
        config.allowed_hosts.push(host);
    }
    let mcp = StreamableHttpService::new(
        move || Ok(service.clone()),
        Arc::new(LocalSessionManager::default()),
        config,
    );
    let app = Router::new()
        .route_service("/MCP", mcp.clone())
        .route_service("/mcp", mcp)
        .route_layer(middleware::from_fn_with_state(digest, authorize))
        .layer(middleware::map_response(no_store));
    let listener = tokio::net::TcpListener::bind(listen).await?;
    if std::env::var_os("MOM_EMIT_LISTENER").is_some() {
        println!("{}", listener.local_addr()?.port());
    }
    ready();
    eprintln!("MCP listening on {}/MCP", listener.local_addr()?);
    axum::serve(listener, app).await?;
    Ok(())
}
