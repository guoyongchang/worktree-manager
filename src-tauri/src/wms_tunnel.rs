use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::mpsc;

// ==================== Tunnel discovery ====================

/// Configuration returned by the WMS server's discovery endpoint (`GET /api/tunnel/config`).
#[derive(Debug, Clone, Deserialize)]
#[allow(dead_code)]
struct TunnelDiscoveryResponse {
    /// WebSocket connect path, e.g. "/tunnel/connect"
    #[serde(default)]
    tunnel_ws_path: Option<String>,
    /// Public URL template with `{subdomain}` placeholder,
    /// e.g. "https://{subdomain}.tunnel.kirov-opensource.com"
    #[serde(default)]
    tunnel_domain_template: Option<String>,
    /// Server-recommended heartbeat interval (informational, reserved for future use)
    #[serde(default)]
    heartbeat_interval_secs: Option<u64>,
    #[serde(default)]
    routing_mode: Option<String>,
    #[serde(default)]
    desktop_max_peer_connections: Option<usize>,
    #[serde(default)]
    center_peer_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TunnelPeerCandidate {
    pub id: String,
    pub tunnel_ws_url: String,
    pub public_base_url: String,
    pub public_ws_url: String,
    pub region: String,
    pub weight: i32,
}

#[derive(Debug, Clone, Deserialize)]
struct TunnelPeerCandidatesResponse {
    peers: Vec<TunnelPeerCandidate>,
}

/// Resolved tunnel connection parameters.
struct ResolvedTunnelConfig {
    ws_url: String,
    public_url: String,
}

/// Default WebSocket path when discovery is unavailable.
const DEFAULT_TUNNEL_WS_PATH: &str = "/tunnel/connect";

const TRUSTED_TUNNEL_DOMAINS: &[&str] = &["kirov-opensource.com"];

fn is_forbidden_tunnel_host(host: &str) -> bool {
    let normalized = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if normalized.is_empty()
        || normalized.starts_with('[')
        || normalized.parse::<std::net::IpAddr>().is_ok()
    {
        return true;
    }
    crate::mirror::is_forbidden_hostname(&normalized)
}

fn extract_base_domain(host: &str) -> Option<String> {
    let normalized = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if is_forbidden_tunnel_host(&normalized) {
        return None;
    }
    let labels: Vec<&str> = normalized.split('.').collect();
    if labels.len() < 2 || labels.iter().any(|l| l.is_empty()) {
        return None;
    }
    let second_level_tlds = ["co", "com", "net", "org", "gov", "edu", "ac"];
    if labels.len() >= 3
        && labels[labels.len() - 1].len() == 2
        && second_level_tlds.contains(&labels[labels.len() - 2])
    {
        return Some(labels[labels.len() - 3..].join("."));
    }
    Some(labels[labels.len() - 2..].join("."))
}

fn host_matches_domain(host: &str, domain: &str) -> bool {
    host == domain || host.ends_with(&format!(".{}", domain))
}

pub(crate) fn is_trusted_tunnel_host(host: &str, configured_server_url: Option<&str>) -> bool {
    let normalized = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if is_forbidden_tunnel_host(&normalized) {
        return false;
    }

    if TRUSTED_TUNNEL_DOMAINS
        .iter()
        .any(|d| host_matches_domain(&normalized, d))
    {
        return true;
    }

    if let Some(server_url) = configured_server_url {
        if let Ok(parsed) = url::Url::parse(server_url.trim()) {
            if let Some(url::Host::Domain(server_host)) = parsed.host() {
                let server_host = server_host.trim_end_matches('.').to_ascii_lowercase();
                if !is_forbidden_tunnel_host(&server_host) {
                    if host_matches_domain(&normalized, &server_host) {
                        return true;
                    }
                    if let Some(base) = extract_base_domain(&server_host) {
                        if host_matches_domain(&normalized, &base) {
                            return true;
                        }
                    }
                }
            }
        }
    }

    false
}

pub(crate) fn validate_tunnel_subdomain(subdomain: &str) -> Result<(), String> {
    if subdomain.is_empty() || subdomain.len() > 63 {
        return Err("Invalid tunnel subdomain length".to_string());
    }
    if subdomain.starts_with('-')
        || subdomain.ends_with('-')
        || !subdomain
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(format!("Invalid tunnel subdomain '{}'", subdomain));
    }
    Ok(())
}

pub(crate) fn validate_peer_tunnel_ws_url(
    raw_url: &str,
    configured_server_url: Option<&str>,
) -> Result<url::Url, String> {
    let trimmed = raw_url.trim();
    let parsed = url::Url::parse(trimmed)
        .map_err(|e| format!("Invalid peer tunnel_ws_url '{}': {}", trimmed, e))?;

    if parsed.scheme() != "wss" {
        return Err(format!(
            "Untrusted peer tunnel_ws_url '{}': must use wss://",
            trimmed
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(format!(
            "Untrusted peer tunnel_ws_url '{}': embedded credentials forbidden",
            trimmed
        ));
    }
    if parsed.fragment().is_some() {
        return Err(format!(
            "Untrusted peer tunnel_ws_url '{}': fragment forbidden",
            trimmed
        ));
    }

    match parsed.host() {
        Some(url::Host::Domain(host)) => {
            if !is_trusted_tunnel_host(host, configured_server_url) {
                return Err(format!(
                    "Untrusted peer tunnel_ws_url host '{}': not in allowlist",
                    host
                ));
            }
        }
        Some(url::Host::Ipv4(_) | url::Host::Ipv6(_)) => {
            return Err(format!(
                "Untrusted peer tunnel_ws_url '{}': IP literals are forbidden",
                trimmed
            ));
        }
        None => {
            return Err(format!(
                "Invalid peer tunnel_ws_url '{}': missing host",
                trimmed
            ));
        }
    }

    Ok(parsed)
}

fn validate_tunnel_ws_path(ws_path: &str) -> Result<String, String> {
    let trimmed = ws_path.trim();
    if trimmed.is_empty()
        || !trimmed.starts_with('/')
        || trimmed.starts_with("//")
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.contains('@')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed.chars().any(char::is_control)
    {
        return Err(format!("Invalid tunnel_ws_path '{}'", ws_path));
    }
    Ok(trimmed.to_string())
}

pub(crate) fn validate_tunnel_domain_template(
    template: &str,
    subdomain: &str,
    configured_server_url: Option<&str>,
) -> Result<String, String> {
    validate_tunnel_subdomain(subdomain)?;
    let trimmed = template.trim();
    if !trimmed.contains("{subdomain}") {
        return Err("tunnel_domain_template must contain {subdomain}".to_string());
    }
    if trimmed.starts_with("//")
        || trimmed.contains('@')
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.contains('\\')
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(format!(
            "Invalid tunnel_domain_template '{}': disallowed characters",
            trimmed
        ));
    }
    if let Some(scheme_pos) = trimmed.find("://") {
        let scheme = &trimmed[..scheme_pos];
        if !scheme.eq_ignore_ascii_case("https") {
            return Err(format!(
                "Invalid tunnel_domain_template '{}': must use https://",
                trimmed
            ));
        }
    } else if trimmed.contains(':') && !trimmed.contains('{') {
        return Err(format!(
            "Invalid tunnel_domain_template '{}': unexpected scheme/port syntax",
            trimmed
        ));
    }

    let replaced = trimmed.replace("{subdomain}", subdomain);
    if replaced.contains('{') || replaced.contains('}') {
        return Err(format!(
            "Invalid tunnel_domain_template '{}': unresolved placeholder",
            trimmed
        ));
    }
    let with_scheme = if replaced.starts_with("https://") {
        replaced
    } else {
        format!("https://{}", replaced)
    };
    let mut normalized = with_scheme;
    if !normalized.ends_with('/') {
        normalized.push('/');
    }

    validate_tunnel_public_url_internal(&normalized, configured_server_url, subdomain)?;
    Ok(normalized)
}

fn validate_tunnel_public_url_internal(
    public_url: &str,
    configured_server_url: Option<&str>,
    subdomain: &str,
) -> Result<(), String> {
    validate_tunnel_subdomain(subdomain)?;
    let parsed = url::Url::parse(public_url.trim())
        .map_err(|e| format!("Invalid tunnel public URL '{}': {}", public_url, e))?;

    if parsed.scheme() != "https" {
        return Err(format!(
            "Tunnel public URL '{}' must use https://",
            public_url
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(format!(
            "Tunnel public URL '{}' must not contain userinfo",
            public_url
        ));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(format!(
            "Tunnel public URL '{}' must not contain query or fragment",
            public_url
        ));
    }

    match parsed.host() {
        Some(url::Host::Domain(host)) => {
            if !is_trusted_tunnel_host(host, configured_server_url) {
                return Err(format!(
                    "Tunnel public URL host '{}' is not in trusted domain allowlist",
                    host
                ));
            }
        }
        _ => {
            return Err(format!(
                "Tunnel public URL '{}' must have a trusted domain hostname",
                public_url
            ));
        }
    }

    let expected_sub_path = format!("/t/{}/", subdomain);
    let expected_sub_path_no_slash = format!("/t/{}", subdomain);
    let path = parsed.path();
    if path != "/" && path != expected_sub_path && path != expected_sub_path_no_slash {
        return Err(format!(
            "Tunnel public URL '{}' contains unexpected path '{}'",
            public_url, path
        ));
    }

    Ok(())
}

pub(crate) fn validate_tunnel_public_url(
    public_url: &str,
    configured_server_url: &str,
    subdomain: &str,
) -> Result<(), String> {
    validate_tunnel_public_url_internal(public_url, Some(configured_server_url), subdomain)
}

/// Fetch tunnel configuration from the server's discovery endpoint.
/// Returns `None` on any failure (network, parse, non-2xx).
async fn discover_tunnel_config(server_url: &str) -> Option<TunnelDiscoveryResponse> {
    let url = format!("{}/api/tunnel/config", server_url.trim_end_matches('/'));
    log::info!("[wms-tunnel] Fetching discovery config from {}", url);

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .ok()?;

    match client.get(&url).send().await {
        Ok(resp) if resp.status().is_success() => {
            match resp.json::<TunnelDiscoveryResponse>().await {
                Ok(config) => {
                    log::info!("[wms-tunnel] Discovery config: {:?}", config);
                    Some(config)
                }
                Err(e) => {
                    log::warn!("[wms-tunnel] Failed to parse discovery response: {}", e);
                    None
                }
            }
        }
        Ok(resp) => {
            log::warn!(
                "[wms-tunnel] Discovery endpoint returned status {}",
                resp.status()
            );
            None
        }
        Err(e) => {
            log::warn!("[wms-tunnel] Discovery request failed: {}", e);
            None
        }
    }
}

/// Build resolved tunnel URLs from discovery response (with hardcoded fallback).
fn resolve_tunnel_config(
    server_url: &str,
    token: Option<&str>,
    subdomain: &str,
    discovery: Option<&TunnelDiscoveryResponse>,
) -> Result<ResolvedTunnelConfig, String> {
    validate_tunnel_subdomain(subdomain)?;

    let ws_path = match discovery.and_then(|d| d.tunnel_ws_path.as_deref()) {
        Some(path) => validate_tunnel_ws_path(path)?,
        None => DEFAULT_TUNNEL_WS_PATH.to_string(),
    };

    // Build WebSocket base URL (https -> wss, http -> ws)
    let ws_base = if server_url.starts_with("https://") {
        server_url.replacen("https://", "wss://", 1)
    } else if server_url.starts_with("http://") {
        server_url.replacen("http://", "ws://", 1)
    } else {
        format!("wss://{}", server_url)
    };

    let ws_base_trimmed = ws_base.trim_end_matches('/');
    let ws_path_trimmed = ws_path.trim_start_matches('/');

    let ws_url = if let Some(t) = token {
        format!(
            "{}/{}?token={}&subdomain={}",
            ws_base_trimmed,
            ws_path_trimmed,
            urlencoding::encode(t),
            urlencoding::encode(subdomain)
        )
    } else {
        format!(
            "{}/{}?subdomain={}",
            ws_base_trimmed,
            ws_path_trimmed,
            urlencoding::encode(subdomain)
        )
    };

    // Build public URL from discovery template or hardcoded fallback
    let public_url =
        if let Some(template) = discovery.and_then(|d| d.tunnel_domain_template.as_deref()) {
            validate_tunnel_domain_template(template, subdomain, Some(server_url))?
        } else {
            // Hardcoded default: {protocol}://{host}/t/{subdomain}/
            let host = server_url
                .trim_start_matches("https://")
                .trim_start_matches("http://")
                .trim_end_matches('/');
            let protocol = if server_url.starts_with("http://") {
                "http"
            } else {
                "https"
            };
            format!("{}://{}/t/{}/", protocol, host, subdomain)
        };

    Ok(ResolvedTunnelConfig { ws_url, public_url })
}

fn peer_tunnel_ws_url(
    peer: &TunnelPeerCandidate,
    token: Option<&str>,
    subdomain: &str,
    configured_server_url: Option<&str>,
) -> Result<String, String> {
    validate_tunnel_subdomain(subdomain)?;
    let validated = validate_peer_tunnel_ws_url(&peer.tunnel_ws_url, configured_server_url)?;
    let base = validated.as_str();
    let separator = if base.contains('?') { '&' } else { '?' };
    Ok(match token {
        Some(token) => format!(
            "{}{}token={}&subdomain={}&peer_id={}",
            base,
            separator,
            urlencoding::encode(token),
            urlencoding::encode(subdomain),
            urlencoding::encode(&peer.id),
        ),
        None => format!(
            "{}{}subdomain={}&peer_id={}",
            base,
            separator,
            urlencoding::encode(subdomain),
            urlencoding::encode(&peer.id),
        ),
    })
}

async fn fetch_tunnel_peers(
    server_url: &str,
    access_token: Option<&str>,
    subdomain: &str,
) -> Vec<TunnelPeerCandidate> {
    let url = format!(
        "{}/api/tunnel/peers?subdomain={}",
        server_url.trim_end_matches('/'),
        urlencoding::encode(subdomain)
    );
    let client = match reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(5))
        .build()
    {
        Ok(client) => client,
        Err(_) => return Vec::new(),
    };
    let mut req = client.get(&url);
    if let Some(token) = access_token {
        req = req.bearer_auth(token);
    }

    match req.send().await {
        Ok(resp) if resp.status().is_success() => resp
            .json::<TunnelPeerCandidatesResponse>()
            .await
            .map(|body| body.peers)
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

// ==================== Reconnection state shared with frontend ====================

/// Shared state for WMS tunnel reconnection, polled by the frontend via get_share_state.
#[derive(Default)]
pub struct WmsTunnelReconnectState {
    /// Whether the tunnel is currently in the reconnection loop (not connected).
    pub reconnecting: bool,
    /// Current reconnection attempt number (resets to 0 on successful connect).
    pub attempt: u32,
    /// When the next retry will happen (used to compute countdown).
    pub next_retry_at: Option<std::time::Instant>,
}

impl WmsTunnelReconnectState {
    /// Returns the number of seconds until the next retry, or 0 if not waiting.
    pub fn next_retry_secs(&self) -> u32 {
        self.next_retry_at
            .map(|t| {
                t.checked_duration_since(std::time::Instant::now())
                    .map(|d| d.as_secs() as u32 + if d.subsec_millis() > 0 { 1 } else { 0 })
                    .unwrap_or(0)
            })
            .unwrap_or(0)
    }
}

// ==================== Protocol types (matching WMS server tunnel/protocol.rs) ====================

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type")]
enum ServerMessage {
    HttpRequest {
        request_id: String,
        method: String,
        uri: String,
        headers: Vec<(String, String)>,
        body: Option<String>,
        #[serde(default)]
        client_ip: Option<String>,
    },
    WsOpen {
        stream_id: String,
        path: String,
        headers: Vec<(String, String)>,
        #[serde(default)]
        client_ip: Option<String>,
    },
    WsFrame {
        stream_id: String,
        data: String,
    },
    WsClose {
        stream_id: String,
    },
    Ping {
        timestamp: i64,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type")]
enum ClientMessage {
    HttpResponse {
        request_id: String,
        status: u16,
        headers: Vec<(String, String)>,
        body: Option<String>,
    },
    WsOpened {
        stream_id: String,
    },
    WsFrame {
        stream_id: String,
        data: String,
    },
    WsClose {
        stream_id: String,
    },
    WsError {
        stream_id: String,
        error: String,
    },
    Pong {
        timestamp: i64,
    },
}

// Hop-by-hop headers that should not be forwarded
const HOP_BY_HOP_HEADERS: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailers",
    "transfer-encoding",
    "upgrade",
];

fn is_hop_by_hop(name: &str) -> bool {
    HOP_BY_HOP_HEADERS
        .iter()
        .any(|h| name.eq_ignore_ascii_case(h))
}

/// Marker header injected on every request proxied in from the WMS tunnel.
/// The local server's `localhost_only_middleware` treats any request carrying this
/// header as remote-originated, so host-only operations (open terminal/editor,
/// tunnel control, token setters, ...) cannot be reached through the public tunnel
/// even though the proxied request arrives from a loopback address.
pub const TUNNEL_MARKER_HEADER: &str = "x-wms-tunnel";

/// Reject server-supplied request targets that could rewrite the authority of the
/// hardcoded `http(s)://localhost:{port}` base (SSRF / host-injection defense).
/// A safe origin-form target starts with a single '/' (path), never '//' (which some
/// parsers read as a protocol-relative authority).
fn is_safe_forward_target(target: &str) -> bool {
    target.starts_with('/') && !target.starts_with("//")
}

/// Redact sensitive query parameter values (`token=`, `session_id=`, `route_token=`)
/// before writing URLs to log files.
fn redact_ws_url(url: &str) -> String {
    let Some((base, query)) = url.split_once('?') else {
        return url.to_string();
    };
    let redacted_query: Vec<String> = query
        .split('&')
        .map(|pair| {
            if let Some((key, _val)) = pair.split_once('=') {
                if matches!(
                    key.to_ascii_lowercase().as_str(),
                    "token" | "session_id" | "route_token" | "route_session_id"
                ) {
                    return format!("{}=***", key);
                }
            }
            pair.to_string()
        })
        .collect();
    format!("{}?{}", base, redacted_query.join("&"))
}

fn is_forwarded_ip_header(name: &str) -> bool {
    name.eq_ignore_ascii_case("x-forwarded-for")
        || name.eq_ignore_ascii_case("x-real-ip")
        || name.eq_ignore_ascii_case("forwarded")
}

fn trusted_forwarded_ip(client_ip: Option<&str>) -> Option<String> {
    client_ip
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse::<std::net::IpAddr>().ok())
        .map(|ip| ip.to_string())
}

fn build_proxied_http_headers(
    headers: &[(String, String)],
    client_ip: Option<&str>,
) -> reqwest::header::HeaderMap {
    let mut header_map = reqwest::header::HeaderMap::new();
    for (name, value) in headers {
        if is_hop_by_hop(name)
            || name.eq_ignore_ascii_case(TUNNEL_MARKER_HEADER)
            || is_forwarded_ip_header(name)
        {
            continue;
        }
        if let (Ok(hn), Ok(hv)) = (
            reqwest::header::HeaderName::from_bytes(name.as_bytes()),
            reqwest::header::HeaderValue::from_str(value),
        ) {
            header_map.append(hn, hv);
        }
    }
    if let Some(ip) = trusted_forwarded_ip(client_ip) {
        if let Ok(hv) = reqwest::header::HeaderValue::from_str(&ip) {
            header_map.insert(
                reqwest::header::HeaderName::from_static("x-forwarded-for"),
                hv,
            );
        }
    }
    header_map.insert(
        reqwest::header::HeaderName::from_static(TUNNEL_MARKER_HEADER),
        reqwest::header::HeaderValue::from_static("1"),
    );
    header_map
}

fn build_proxied_ws_headers(
    headers: &[(String, String)],
    client_ip: Option<&str>,
) -> tokio_tungstenite::tungstenite::http::HeaderMap {
    use tokio_tungstenite::tungstenite::http::header::{HeaderMap, HeaderName, HeaderValue};

    let mut header_map = HeaderMap::new();
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("origin") {
            if let (Ok(hn), Ok(hv)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(value),
            ) {
                header_map.insert(hn, hv);
            }
        }
    }
    if let Some(ip) = trusted_forwarded_ip(client_ip) {
        if let Ok(hv) = HeaderValue::from_str(&ip) {
            header_map.insert(HeaderName::from_static("x-forwarded-for"), hv);
        }
    }
    header_map.insert(
        HeaderName::from_static(TUNNEL_MARKER_HEADER),
        HeaderValue::from_static("1"),
    );
    header_map
}

/// Map an HTTP method string to a `reqwest::Method`, returning `None` for anything
/// unrecognized (so the proxy can fail with 405 instead of silently downgrading to GET).
fn parse_http_method(method: &str) -> Option<reqwest::Method> {
    Some(match method.to_uppercase().as_str() {
        "GET" => reqwest::Method::GET,
        "POST" => reqwest::Method::POST,
        "PUT" => reqwest::Method::PUT,
        "DELETE" => reqwest::Method::DELETE,
        "PATCH" => reqwest::Method::PATCH,
        "HEAD" => reqwest::Method::HEAD,
        "OPTIONS" => reqwest::Method::OPTIONS,
        _ => return None,
    })
}

/// Proxy an HTTP request to the local server and return the response as a ClientMessage.
#[allow(clippy::too_many_arguments)]
async fn proxy_http(
    client: &reqwest::Client,
    local_port: u16,
    request_id: String,
    method: String,
    uri: String,
    headers: Vec<(String, String)>,
    body: Option<String>,
    client_ip: Option<String>,
) -> ClientMessage {
    // SECURITY: reject targets that could rewrite the authority of the localhost base.
    if !is_safe_forward_target(&uri) {
        log::warn!(
            "[wms-tunnel] Rejected proxy request with unsafe uri (request_id={}): {}",
            request_id,
            redact_ws_path(&uri)
        );
        return ClientMessage::HttpResponse {
            request_id,
            status: 400,
            headers: vec![("content-type".to_string(), "text/plain".to_string())],
            body: Some(BASE64.encode(b"Invalid request target")),
        };
    }

    let url = format!("http://localhost:{}{}", local_port, uri);
    log::debug!(
        "[wms-tunnel] Proxying HTTP request: {} {} (request_id={})",
        method,
        redact_ws_path(&uri),
        request_id
    );

    let Some(req_method) = parse_http_method(&method) else {
        log::warn!(
            "[wms-tunnel] Rejected proxy request with unsupported method '{}' (request_id={})",
            method,
            request_id
        );
        return ClientMessage::HttpResponse {
            request_id,
            status: 405,
            headers: vec![("content-type".to_string(), "text/plain".to_string())],
            body: Some(BASE64.encode(format!("Method not allowed: {}", method).as_bytes())),
        };
    };

    let proxied_headers = build_proxied_http_headers(&headers, client_ip.as_deref());
    let mut builder = client.request(req_method, &url).headers(proxied_headers);

    if let Some(b) = body {
        match BASE64.decode(&b) {
            Ok(decoded) => builder = builder.body(decoded),
            Err(_) => builder = builder.body(b.into_bytes()),
        }
    }

    match builder.send().await {
        Ok(resp) => {
            let status = resp.status().as_u16();
            log::debug!(
                "[wms-tunnel] Proxy response: status={} (request_id={})",
                status,
                request_id
            );
            let resp_headers: Vec<(String, String)> = resp
                .headers()
                .iter()
                .filter(|(name, _)| !is_hop_by_hop(name.as_str()))
                .map(|(name, value)| (name.to_string(), value.to_str().unwrap_or("").to_string()))
                .collect();

            match resp.bytes().await {
                Ok(bytes) => {
                    let body = if bytes.is_empty() {
                        None
                    } else {
                        Some(BASE64.encode(&bytes))
                    };
                    ClientMessage::HttpResponse {
                        request_id,
                        status,
                        headers: resp_headers,
                        body,
                    }
                }
                Err(e) => ClientMessage::HttpResponse {
                    request_id,
                    status: 502,
                    headers: vec![],
                    body: Some(
                        BASE64.encode(format!("Failed to read response body: {}", e).as_bytes()),
                    ),
                },
            }
        }
        Err(e) => {
            log::error!(
                "[wms-tunnel] Proxy error for request_id={}: {}",
                request_id,
                e
            );
            ClientMessage::HttpResponse {
                request_id,
                status: 502,
                headers: vec![("content-type".to_string(), "text/plain".to_string())],
                body: Some(BASE64.encode(format!("Proxy error: {}", e).as_bytes())),
            }
        }
    }
}

/// Handle a WebSocket open request: connect to local WS server and bridge frames.
///
/// `session_cancel_rx` is a per-session watch channel: when the owning tunnel session
/// ends (disconnect or shutdown) it flips to `true`, so both bridge tasks terminate
/// and release the local WebSocket connection instead of leaking across reconnects.
fn redact_ws_path(path: &str) -> String {
    match path.split_once('?') {
        Some((base, _)) => format!("{}?***", base),
        None => path.to_string(),
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_ws_open(
    local_port: u16,
    stream_id: String,
    path: String,
    headers: Vec<(String, String)>,
    client_ip: Option<String>,
    send_tx: mpsc::UnboundedSender<ClientMessage>,
    ws_streams: Arc<tokio::sync::Mutex<HashMap<String, mpsc::UnboundedSender<String>>>>,
    session_cancel_rx: tokio::sync::watch::Receiver<bool>,
) {
    // SECURITY: reject server-supplied paths that could rewrite the local authority.
    if !is_safe_forward_target(&path) {
        log::warn!(
            "[wms-tunnel] Rejected WS open with unsafe path: stream_id={}, path={}",
            stream_id,
            redact_ws_path(&path)
        );
        let _ = send_tx.send(ClientMessage::WsError {
            stream_id,
            error: "Invalid WS path".to_string(),
        });
        return;
    }

    let url = format!("ws://localhost:{}{}", local_port, path);
    log::info!(
        "[wms-tunnel] Opening WS bridge: stream_id={}, path={}",
        stream_id,
        redact_ws_path(&path)
    );

    let mut ws_request =
        match tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(&url) {
            Ok(req) => req,
            Err(e) => {
                log::error!(
                    "[wms-tunnel] Failed to build WS bridge request: stream_id={}, error={}",
                    stream_id,
                    e
                );
                let _ = send_tx.send(ClientMessage::WsError {
                    stream_id,
                    error: format!("Invalid WS request: {}", e),
                });
                return;
            }
        };
    // Strip incoming X-Forwarded-For / X-Real-IP / Forwarded headers, preserve Origin,
    // overwrite X-Forwarded-For from trusted server-provided client_ip (if valid), and
    // always stamp TUNNEL_MARKER_HEADER.
    let safe_ws_headers = build_proxied_ws_headers(&headers, client_ip.as_deref());
    for (name, value) in safe_ws_headers.iter() {
        ws_request.headers_mut().insert(name.clone(), value.clone());
    }

    match tokio_tungstenite::connect_async(ws_request).await {
        Ok((ws_stream, _)) => {
            log::info!("[wms-tunnel] WS bridge connected: stream_id={}", stream_id);
            let _ = send_tx.send(ClientMessage::WsOpened {
                stream_id: stream_id.clone(),
            });

            let (mut ws_sink, mut ws_source) = ws_stream.split();
            // Channel for frames from tunnel → local WS
            let (frame_tx, mut frame_rx) = mpsc::unbounded_channel::<String>();

            // Register this stream
            {
                let mut streams = ws_streams.lock().await;
                streams.insert(stream_id.clone(), frame_tx);
            }

            let sid_read = stream_id.clone();
            let send_tx_read = send_tx.clone();

            // Task: local WS → tunnel (read from local, send to tunnel)
            let ws_streams_clone = ws_streams.clone();
            let mut cancel_read = session_cancel_rx.clone();
            let read_task = tokio::spawn(async move {
                loop {
                    tokio::select! {
                        msg = ws_source.next() => {
                            match msg {
                                Some(Ok(tokio_tungstenite::tungstenite::Message::Text(text))) => {
                                    let _ = send_tx_read.send(ClientMessage::WsFrame {
                                        stream_id: sid_read.clone(),
                                        data: BASE64.encode(text.as_bytes()),
                                    });
                                }
                                Some(Ok(tokio_tungstenite::tungstenite::Message::Binary(bin))) => {
                                    let _ = send_tx_read.send(ClientMessage::WsFrame {
                                        stream_id: sid_read.clone(),
                                        data: BASE64.encode(&bin),
                                    });
                                }
                                Some(Ok(tokio_tungstenite::tungstenite::Message::Close(_)))
                                | Some(Err(_))
                                | None => break,
                                _ => {}
                            }
                        }
                        _ = cancel_read.changed() => break,
                    }
                }
                let _ = send_tx_read.send(ClientMessage::WsClose {
                    stream_id: sid_read.clone(),
                });
                let mut streams = ws_streams_clone.lock().await;
                streams.remove(&sid_read);
            });

            // Task: tunnel → local WS (receive from tunnel, write to local)
            let mut cancel_write = session_cancel_rx.clone();
            let write_task = tokio::spawn(async move {
                loop {
                    tokio::select! {
                        data_opt = frame_rx.recv() => {
                            let Some(data) = data_opt else { break };
                            let msg = match BASE64.decode(&data) {
                                // Prefer Text (local WS server only handles Text frames),
                                // fall back to Binary for non-UTF-8 data. from_utf8 consumes
                                // the buffer and hands it back on error, avoiding a copy.
                                Ok(decoded) => match String::from_utf8(decoded) {
                                    Ok(text) => {
                                        tokio_tungstenite::tungstenite::Message::Text(text.into())
                                    }
                                    Err(e) => tokio_tungstenite::tungstenite::Message::Binary(
                                        e.into_bytes().into(),
                                    ),
                                },
                                Err(_) => tokio_tungstenite::tungstenite::Message::Text(data.into()),
                            };
                            if ws_sink.send(msg).await.is_err() {
                                break;
                            }
                        }
                        _ = cancel_write.changed() => break,
                    }
                }
                let _ = ws_sink.close().await;
            });

            // Wait for either task to finish (or session cancel), then abort the other so
            // neither the local socket nor the task lingers past the bridge's lifetime.
            let mut read_task = read_task;
            let mut write_task = write_task;
            tokio::select! {
                _ = &mut read_task => { write_task.abort(); }
                _ = &mut write_task => { read_task.abort(); }
            }

            // Cleanup
            let mut streams = ws_streams.lock().await;
            streams.remove(&stream_id);
        }
        Err(e) => {
            log::error!(
                "[wms-tunnel] WS bridge connection failed: stream_id={}, error={}",
                stream_id,
                e
            );
            let _ = send_tx.send(ClientMessage::WsError {
                stream_id,
                error: format!("Failed to connect to local WS: {}", e),
            });
        }
    }
}

/// Type alias for the WebSocket stream used by tokio-tungstenite.
type WsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Server sends Ping every 30s. If we receive nothing within this timeout,
/// consider the connection dead and trigger reconnection.
const RECV_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(45);

/// Run a single tunnel session on an already-connected WebSocket stream.
///
/// Handles proxying HTTP/WS requests until the connection drops or shutdown is signaled.
/// Returns `true` if shutdown was requested (caller should not reconnect).
async fn run_tunnel_session(
    local_port: u16,
    ws_stream: WsStream,
    shutdown_rx: &tokio::sync::watch::Receiver<bool>,
) -> bool {
    log::info!(
        "[wms-tunnel] Session started, proxying to localhost:{}",
        local_port
    );
    let (mut ws_sink, mut ws_source) = ws_stream.split();

    let (send_tx, mut send_rx) = mpsc::unbounded_channel::<ClientMessage>();

    let ws_streams: Arc<tokio::sync::Mutex<HashMap<String, mpsc::UnboundedSender<String>>>> =
        Arc::new(tokio::sync::Mutex::new(HashMap::new()));

    // Per-session cancellation: flipped once the session ends so all spawned WS bridges
    // tear down instead of lingering (and holding local sockets) across reconnects.
    let (session_cancel_tx, session_cancel_rx) = tokio::sync::watch::channel(false);
    // Handles of spawned WS bridge tasks, aborted when the session ends.
    let bridge_handles: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));

    // A finite request timeout keeps a slow/hung local endpoint from parking a proxy
    // task (and its buffered body) forever.
    let http_client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(300))
        .build()
        .unwrap_or_default();

    let mut shutdown_rx_send = shutdown_rx.clone();
    let send_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                msg_opt = send_rx.recv() => {
                    let Some(msg) = msg_opt else { break };
                    if let Ok(json) = serde_json::to_string(&msg) {
                        if ws_sink
                            .send(tokio_tungstenite::tungstenite::Message::Text(json.into()))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                }
                _ = shutdown_rx_send.changed() => {
                    log::info!("[wms-tunnel] Sending Close frame for graceful shutdown");
                    let _ = ws_sink.send(tokio_tungstenite::tungstenite::Message::Close(None)).await;
                    let _ = ws_sink.close().await;
                    break;
                }
            }
        }
    });

    let recv_task = {
        let send_tx = send_tx.clone();
        let ws_streams = ws_streams.clone();
        let mut shutdown_rx_recv = shutdown_rx.clone();
        let session_cancel_rx = session_cancel_rx.clone();
        let bridge_handles = bridge_handles.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    recv_result = tokio::time::timeout(RECV_TIMEOUT, ws_source.next()) => {
                        let msg_result_opt = match recv_result {
                            Ok(v) => v,
                            Err(_) => {
                                log::warn!("[wms-tunnel] No message received in {}s, assuming connection dead", RECV_TIMEOUT.as_secs());
                                break;
                            }
                        };
                        let Some(msg_result) = msg_result_opt else { break };
                        let msg = match msg_result {
                            Ok(m) => m,
                            Err(e) => {
                                log::error!("[wms-tunnel] WebSocket error: {}", e);
                                break;
                            }
                        };

                        let text = match msg {
                            tokio_tungstenite::tungstenite::Message::Text(t) => t,
                            tokio_tungstenite::tungstenite::Message::Ping(data) => {
                                let _ = data;
                                continue;
                            }
                            tokio_tungstenite::tungstenite::Message::Close(_) => break,
                            _ => continue,
                        };

                        let server_msg: ServerMessage = match serde_json::from_str(&text) {
                            Ok(m) => m,
                            Err(e) => {
                                log::warn!("[wms-tunnel] Failed to parse server message: {}", e);
                                continue;
                            }
                        };

                        match server_msg {
                            ServerMessage::HttpRequest {
                                request_id,
                                method,
                                uri,
                                headers,
                                body,
                                client_ip,
                            } => {
                                log::debug!(
                                    "[wms-tunnel] Received HttpRequest: {} {} (id={})",
                                    method,
                                    redact_ws_path(&uri),
                                    request_id
                                );
                                let client = http_client.clone();
                                let tx = send_tx.clone();
                                tokio::spawn(async move {
                                    let resp = proxy_http(
                                        &client,
                                        local_port,
                                        request_id,
                                        method,
                                        uri,
                                        headers,
                                        body,
                                        client_ip,
                                    )
                                    .await;
                                    let _ = tx.send(resp);
                                });
                            }
                            ServerMessage::WsOpen {
                                stream_id,
                                path,
                                headers,
                                client_ip,
                            } => {
                                log::debug!(
                                    "[wms-tunnel] Received WsOpen: stream_id={}, path={}",
                                    stream_id,
                                    redact_ws_path(&path)
                                );
                                let tx = send_tx.clone();
                                let streams = ws_streams.clone();
                                let cancel = session_cancel_rx.clone();
                                let handle = tokio::spawn(handle_ws_open(
                                    local_port, stream_id, path, headers, client_ip, tx, streams,
                                    cancel,
                                ));
                                if let Ok(mut handles) = bridge_handles.lock() {
                                    // Drop handles of bridges that already finished to bound growth.
                                    handles.retain(|h| !h.is_finished());
                                    handles.push(handle);
                                }
                            }
                            ServerMessage::WsFrame { stream_id, data } => {
                                let streams = ws_streams.lock().await;
                                if let Some(frame_tx) = streams.get(&stream_id) {
                                    let _ = frame_tx.send(data);
                                }
                            }
                            ServerMessage::WsClose { stream_id } => {
                                log::debug!("[wms-tunnel] Received WsClose: stream_id={}", stream_id);
                                let mut streams = ws_streams.lock().await;
                                streams.remove(&stream_id);
                            }
                            ServerMessage::Ping { timestamp } => {
                                log::trace!("[wms-tunnel] Received Ping, sending Pong (timestamp={})", timestamp);
                                let _ = send_tx.send(ClientMessage::Pong { timestamp });
                            }
                        }
                    }
                    _ = shutdown_rx_recv.changed() => {
                        log::info!("[wms-tunnel] Recv loop: shutdown signal received");
                        break;
                    }
                }
            }
        })
    };

    let mut send_task = send_task;
    let mut recv_task = recv_task;
    tokio::select! {
        _ = &mut send_task => { recv_task.abort(); }
        _ = &mut recv_task => { send_task.abort(); }
    }

    // Session over: cancel and abort every WS bridge so no local socket or task leaks.
    let _ = session_cancel_tx.send(true);
    if let Ok(mut handles) = bridge_handles.lock() {
        for handle in handles.drain(..) {
            handle.abort();
        }
    }

    *shutdown_rx.borrow()
}

async fn run_single_tunnel_session(
    local_port: u16,
    ws_url: String,
    shutdown_rx: tokio::sync::watch::Receiver<bool>,
    connected_flag: Arc<AtomicBool>,
) -> Result<(), String> {
    const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
    log::info!(
        "[wms-tunnel] Connecting peer session to: {}",
        redact_ws_url(&ws_url)
    );

    let mut shutdown = shutdown_rx.clone();
    let ws_stream = tokio::select! {
        result = tokio::time::timeout(CONNECT_TIMEOUT, tokio_tungstenite::connect_async(&ws_url)) => {
            match result {
                Ok(Ok((stream, _))) => stream,
                Ok(Err(e)) => return Err(format!("WMS Peer 连接失败: {}", e)),
                Err(_) => return Err("WMS Peer 连接超时".to_string()),
            }
        }
        _ = shutdown.changed() => return Ok(()),
    };

    connected_flag.store(true, Ordering::Relaxed);
    let _shutdown_requested = run_tunnel_session(local_port, ws_stream, &shutdown_rx).await;
    connected_flag.store(false, Ordering::Relaxed);
    Ok(())
}

const PEER_STABLE_SESSION: std::time::Duration = std::time::Duration::from_secs(30);
const PEER_MAX_BACKOFF_SECS: u64 = 30;

struct PeerReconnectPolicy {
    backoff_secs: u64,
}

impl Default for PeerReconnectPolicy {
    fn default() -> Self {
        Self { backoff_secs: 1 }
    }
}

impl PeerReconnectPolicy {
    fn backoff_secs(&self) -> u64 {
        self.backoff_secs
    }

    fn record_session_end(&mut self, elapsed: std::time::Duration) {
        if elapsed >= PEER_STABLE_SESSION {
            self.backoff_secs = 1;
        } else {
            self.record_connect_failure();
        }
    }

    fn record_connect_failure(&mut self) {
        self.backoff_secs = (self.backoff_secs * 2).min(PEER_MAX_BACKOFF_SECS);
    }
}

async fn run_tunnel_to_peer(
    local_port: u16,
    server_url: String,
    peer: TunnelPeerCandidate,
    token: Option<String>,
    subdomain: String,
    shutdown_rx: tokio::sync::watch::Receiver<bool>,
    connected_flag: Arc<AtomicBool>,
) -> Result<(), String> {
    let ws_url = peer_tunnel_ws_url(&peer, token.as_deref(), &subdomain, Some(&server_url))?;
    log::info!(
        "[wms-tunnel] Starting peer tunnel: id={}, region={}, weight={}, public_base_url={}, public_ws_url={}",
        peer.id,
        peer.region,
        peer.weight,
        peer.public_base_url,
        peer.public_ws_url
    );

    let mut policy = PeerReconnectPolicy::default();
    loop {
        if *shutdown_rx.borrow() {
            return Ok(());
        }

        let session_start = std::time::Instant::now();
        match run_single_tunnel_session(
            local_port,
            ws_url.clone(),
            shutdown_rx.clone(),
            connected_flag.clone(),
        )
        .await
        {
            Ok(()) if *shutdown_rx.borrow() => return Ok(()),
            Ok(()) => {
                policy.record_session_end(session_start.elapsed());
                log::warn!(
                    "[wms-tunnel] Peer tunnel disconnected: id={}, retrying in {}s",
                    peer.id,
                    policy.backoff_secs()
                );
            }
            Err(e) => {
                policy.record_connect_failure();
                log::warn!(
                    "[wms-tunnel] Peer tunnel connect failed: id={}, error={}, retrying in {}s",
                    peer.id,
                    e,
                    policy.backoff_secs()
                );
            }
        }

        let mut peer_shutdown = shutdown_rx.clone();
        tokio::select! {
            _ = tokio::time::sleep(std::time::Duration::from_secs(policy.backoff_secs())) => {}
            _ = peer_shutdown.changed() => return Ok(()),
        }
    }
}

/// Run the WMS tunnel client with automatic reconnection.
///
/// Connects to the WMS server via WebSocket and proxies HTTP/WS requests to `localhost:{local_port}`.
/// The `url_tx` channel is used to send back the public URL (or an error) once the first connection is established.
/// The `shutdown_rx` watch channel signals graceful shutdown.
/// The `connected_flag` reflects real-time connection status for the frontend to poll.
/// The `reconnect_state` is shared with the frontend for detailed reconnection status.
/// The `manual_reconnect_rx` allows the frontend to trigger an immediate reconnection attempt.
///
/// On disconnect, automatically reconnects with exponential backoff (1s -> 2s -> 4s -> ... -> 30s cap).
/// First connection failure returns an error via `url_tx` (no retry, likely config error).
/// User-initiated shutdown (via `shutdown_rx`) stops reconnection.
#[allow(clippy::too_many_arguments)]
pub async fn run_tunnel(
    local_port: u16,
    server_url: String,
    token: Option<String>,
    subdomain: String,
    url_tx: tokio::sync::oneshot::Sender<Result<String, String>>,
    shutdown_rx: tokio::sync::watch::Receiver<bool>,
    connected_flag: Arc<AtomicBool>,
    reconnect_state: Arc<std::sync::Mutex<WmsTunnelReconnectState>>,
    mut manual_reconnect_rx: tokio::sync::mpsc::UnboundedReceiver<()>,
) {
    /// Handshake timeout for a single connection attempt (first and reconnect).
    const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
    /// A session must stay up at least this long to count as "stable" and reset backoff;
    /// shorter sessions escalate backoff so an accept-then-drop server can't spin a tight loop.
    const STABLE_SESSION: std::time::Duration = std::time::Duration::from_secs(30);
    const MAX_BACKOFF_SECS: u64 = 30;
    // Fetch tunnel config from discovery endpoint (falls back to hardcoded defaults)
    let discovery = discover_tunnel_config(&server_url).await;
    let resolved = match resolve_tunnel_config(
        &server_url,
        token.as_deref(),
        &subdomain,
        discovery.as_ref(),
    ) {
        Ok(cfg) => cfg,
        Err(e) => {
            log::error!("[wms-tunnel] Invalid tunnel config: {}", e);
            let _ = url_tx.send(Err(e));
            return;
        }
    };
    let ws_url = resolved.ws_url;
    let public_url = resolved.public_url;

    // Redact the token query param so the long-lived credential never lands in the logs.
    log::info!("[wms-tunnel] Connecting to: {}", redact_ws_url(&ws_url));

    // Helper: one bounded connection attempt that also aborts if shutdown is signaled.
    // Returns Ok(Some(stream)) on success, Ok(None) on shutdown, Err(msg) on failure/timeout.
    async fn connect_once(
        ws_url: &str,
        shutdown_rx: &tokio::sync::watch::Receiver<bool>,
        connect_timeout: std::time::Duration,
    ) -> Result<Option<WsStream>, String> {
        let mut shutdown = shutdown_rx.clone();
        tokio::select! {
            result = tokio::time::timeout(connect_timeout, tokio_tungstenite::connect_async(ws_url)) => {
                match result {
                    Ok(Ok((stream, _))) => Ok(Some(stream)),
                    Ok(Err(e)) => Err(format!("WMS 连接失败: {}", e)),
                    Err(_) => Err("WMS 连接超时".to_string()),
                }
            }
            _ = shutdown.changed() => Ok(None),
        }
    }

    // First connection attempt — failure here means a likely config error; report it and
    // don't retry. Success reports the public URL back to the caller.
    log::info!("[wms-tunnel] First connection attempt...");
    let first_stream = match connect_once(&ws_url, &shutdown_rx, CONNECT_TIMEOUT).await {
        Ok(Some(stream)) => {
            log::info!("[wms-tunnel] First connection succeeded");
            stream
        }
        Ok(None) => {
            log::info!("[wms-tunnel] Shutdown before first connection completed");
            let _ = url_tx.send(Err("WMS 隧道已取消".to_string()));
            return;
        }
        Err(e) => {
            log::error!("[wms-tunnel] First connection failed (no retry): {}", e);
            let _ = url_tx.send(Err(e));
            return;
        }
    };

    let _ = url_tx.send(Ok(public_url));
    connected_flag.store(true, Ordering::Relaxed);
    log::info!("[wms-tunnel] Connected, public URL sent to caller");

    let mut backoff_secs: u64 = 1;
    let mut attempt: u32 = 0;
    let mut current_stream = first_stream;

    'outer: loop {
        // Run a session on the freshly connected stream.
        if let Ok(mut rs) = reconnect_state.lock() {
            rs.reconnecting = false;
            rs.attempt = 0;
            rs.next_retry_at = None;
        }
        let session_start = std::time::Instant::now();
        let shutdown_requested = run_tunnel_session(local_port, current_stream, &shutdown_rx).await;
        connected_flag.store(false, Ordering::Relaxed);

        if shutdown_requested {
            log::info!("[wms-tunnel] Disconnected (shutdown requested)");
            break;
        }

        // A session that dropped almost immediately must NOT reset backoff, otherwise a
        // server that accepts the handshake then instantly closes would spin us into a
        // ~1s reconnect loop. Only a stable session earns a backoff reset.
        if session_start.elapsed() >= STABLE_SESSION {
            backoff_secs = 1;
            attempt = 0;
        } else {
            backoff_secs = (backoff_secs * 2).min(MAX_BACKOFF_SECS);
        }
        log::info!("[wms-tunnel] Disconnected, will attempt to reconnect...");

        // Reconnect with backoff until we obtain a fresh stream (or shutdown).
        current_stream = loop {
            if *shutdown_rx.borrow() {
                log::info!("[wms-tunnel] Shutdown requested, stopping reconnection");
                break 'outer;
            }

            attempt += 1;
            let sleep_until =
                std::time::Instant::now() + std::time::Duration::from_secs(backoff_secs);
            if let Ok(mut rs) = reconnect_state.lock() {
                rs.reconnecting = true;
                rs.attempt = attempt;
                rs.next_retry_at = Some(sleep_until);
            }
            log::info!(
                "[wms-tunnel] Reconnecting in {}s (attempt {})",
                backoff_secs,
                attempt
            );

            // Sleep with shutdown check and manual-reconnect interrupt.
            let mut shutdown_rx_sleep = shutdown_rx.clone();
            enum WakeReason {
                TimerExpired,
                Shutdown,
                ManualReconnect,
            }
            let wake_reason = tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_secs(backoff_secs)) => WakeReason::TimerExpired,
                _ = shutdown_rx_sleep.changed() => WakeReason::Shutdown,
                _ = manual_reconnect_rx.recv() => WakeReason::ManualReconnect,
            };
            match wake_reason {
                WakeReason::Shutdown => {
                    log::info!("[wms-tunnel] Shutdown requested during backoff, stopping");
                    break 'outer;
                }
                WakeReason::ManualReconnect => {
                    log::info!("[wms-tunnel] Manual reconnect triggered, skipping backoff");
                    backoff_secs = 1;
                    attempt = 0;
                }
                WakeReason::TimerExpired => {}
            }

            if let Ok(mut rs) = reconnect_state.lock() {
                rs.next_retry_at = None;
            }
            log::info!("[wms-tunnel] Attempting reconnection...");

            match connect_once(&ws_url, &shutdown_rx, CONNECT_TIMEOUT).await {
                Ok(Some(stream)) => {
                    connected_flag.store(true, Ordering::Relaxed);
                    log::info!("[wms-tunnel] Reconnected successfully");
                    break stream;
                }
                Ok(None) => {
                    log::info!("[wms-tunnel] Shutdown requested during reconnect, stopping");
                    break 'outer;
                }
                Err(e) => {
                    log::warn!("[wms-tunnel] Reconnection failed: {}", e);
                    backoff_secs = (backoff_secs * 2).min(MAX_BACKOFF_SECS);
                }
            }
        };
    }

    // Clear reconnecting state on exit
    if let Ok(mut rs) = reconnect_state.lock() {
        rs.reconnecting = false;
        rs.attempt = 0;
        rs.next_retry_at = None;
    }

    connected_flag.store(false, Ordering::Relaxed);
    log::info!("[wms-tunnel] Tunnel stopped");
}

#[allow(clippy::too_many_arguments)]
pub async fn run_tunnel_pool(
    local_port: u16,
    server_url: String,
    access_token: Option<String>,
    tunnel_token: Option<String>,
    subdomain: String,
    url_tx: tokio::sync::oneshot::Sender<Result<String, String>>,
    shutdown_rx: tokio::sync::watch::Receiver<bool>,
    connected_flag: Arc<AtomicBool>,
    reconnect_state: Arc<std::sync::Mutex<WmsTunnelReconnectState>>,
    manual_reconnect_rx: mpsc::UnboundedReceiver<()>,
) {
    let discovery = discover_tunnel_config(&server_url).await;
    let max_peer_connections = discovery
        .as_ref()
        .and_then(|d| d.desktop_max_peer_connections)
        .unwrap_or(1)
        .max(1);
    let center_peer_id = discovery
        .as_ref()
        .and_then(|d| d.center_peer_id.as_deref())
        .unwrap_or("center")
        .to_string();

    let center_handle = tokio::spawn(run_tunnel(
        local_port,
        server_url.clone(),
        tunnel_token.clone(),
        subdomain.clone(),
        url_tx,
        shutdown_rx.clone(),
        connected_flag,
        reconnect_state,
        manual_reconnect_rx,
    ));

    let mut peer_handles = Vec::new();
    if max_peer_connections > 1 {
        let mut peers = fetch_tunnel_peers(&server_url, access_token.as_deref(), &subdomain).await;
        peers.retain(|peer| peer.id != center_peer_id);
        peers.sort_by(|a, b| a.weight.cmp(&b.weight).then_with(|| a.id.cmp(&b.id)));

        for peer in peers.into_iter().take(max_peer_connections - 1) {
            if let Err(e) = validate_peer_tunnel_ws_url(&peer.tunnel_ws_url, Some(&server_url)) {
                log::warn!("[wms-tunnel] Skipping untrusted peer id={}: {}", peer.id, e);
                continue;
            }
            let peer_flag = Arc::new(AtomicBool::new(false));
            let peer_shutdown = shutdown_rx.clone();
            let peer_token = tunnel_token.clone();
            let peer_subdomain = subdomain.clone();
            let peer_server_url = server_url.clone();
            peer_handles.push(tokio::spawn(async move {
                if let Err(e) = run_tunnel_to_peer(
                    local_port,
                    peer_server_url,
                    peer,
                    peer_token,
                    peer_subdomain,
                    peer_shutdown,
                    peer_flag,
                )
                .await
                {
                    log::warn!("[wms-tunnel] Peer tunnel ended: {}", e);
                }
            }));
        }
    }

    let _ = center_handle.await;
    for handle in peer_handles {
        handle.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_safe_forward_target_accepts_origin_form_paths() {
        assert!(is_safe_forward_target("/"));
        assert!(is_safe_forward_target("/api/list_worktrees"));
        assert!(is_safe_forward_target("/search?q=a@b&x=1"));
        // '@' inside the path/query is harmless once the authority is fixed by a leading '/'.
        assert!(is_safe_forward_target("/path/@handle"));
    }

    #[test]
    fn is_safe_forward_target_rejects_authority_rewrites() {
        assert!(!is_safe_forward_target("@evil.com/steal"));
        assert!(!is_safe_forward_target("//evil.com/steal"));
        assert!(!is_safe_forward_target("http://evil.com"));
        assert!(!is_safe_forward_target("api/relative"));
        assert!(!is_safe_forward_target(""));
    }

    #[test]
    fn redact_ws_url_masks_token_and_preserves_other_params() {
        assert_eq!(
            redact_ws_url("wss://h.example/tunnel/connect?token=SECRET123&subdomain=abc"),
            "wss://h.example/tunnel/connect?token=***&subdomain=abc"
        );
        // token as the last param
        assert_eq!(
            redact_ws_url("wss://h.example/c?subdomain=abc&token=SECRET"),
            "wss://h.example/c?subdomain=abc&token=***"
        );
        // no token → unchanged
        assert_eq!(
            redact_ws_url("wss://h.example/c?subdomain=abc"),
            "wss://h.example/c?subdomain=abc"
        );
    }

    #[test]
    fn parse_http_method_maps_known_and_rejects_unknown() {
        assert_eq!(parse_http_method("get"), Some(reqwest::Method::GET));
        assert_eq!(parse_http_method("POST"), Some(reqwest::Method::POST));
        assert_eq!(parse_http_method("Patch"), Some(reqwest::Method::PATCH));
        assert_eq!(parse_http_method("TRACE"), None);
        assert_eq!(parse_http_method("CONNECT"), None);
        assert_eq!(parse_http_method(""), None);
    }

    #[test]
    fn is_hop_by_hop_is_case_insensitive() {
        assert!(is_hop_by_hop("Connection"));
        assert!(is_hop_by_hop("TRANSFER-ENCODING"));
        assert!(!is_hop_by_hop("content-type"));
        assert!(!is_hop_by_hop("x-wms-tunnel"));
    }

    #[test]
    fn resolve_tunnel_config_uses_hardcoded_fallback_without_discovery() {
        let resolved =
            resolve_tunnel_config("https://wms.example.com", Some("tok en"), "sub", None)
                .expect("valid fallback config");
        assert_eq!(
            resolved.ws_url,
            "wss://wms.example.com/tunnel/connect?token=tok%20en&subdomain=sub"
        );
        assert_eq!(resolved.public_url, "https://wms.example.com/t/sub/");
    }

    #[test]
    fn resolve_tunnel_config_without_token_omits_token_param() {
        let resolved = resolve_tunnel_config("http://localhost:9000", None, "s", None)
            .expect("valid dev fallback config");
        assert_eq!(
            resolved.ws_url,
            "ws://localhost:9000/tunnel/connect?subdomain=s"
        );
        assert_eq!(resolved.public_url, "http://localhost:9000/t/s/");
    }

    #[test]
    fn resolve_tunnel_config_honors_discovery_template_and_ws_path() {
        let discovery = TunnelDiscoveryResponse {
            tunnel_ws_path: Some("/custom/ws".to_string()),
            tunnel_domain_template: Some("{subdomain}.tunnel.example.com".to_string()),
            heartbeat_interval_secs: None,
            routing_mode: None,
            desktop_max_peer_connections: None,
            center_peer_id: None,
        };
        let resolved = resolve_tunnel_config(
            "https://wms.example.com",
            Some("t"),
            "abc",
            Some(&discovery),
        )
        .expect("valid discovery template");
        assert_eq!(
            resolved.ws_url,
            "wss://wms.example.com/custom/ws?token=t&subdomain=abc"
        );
        // template lacks protocol + trailing slash → both are added
        assert_eq!(resolved.public_url, "https://abc.tunnel.example.com/");
    }

    #[test]
    fn discovery_deserializes_multi_peer_fields() {
        let json = r#"{
            "tunnel_ws_path": "/tunnel/connect",
            "tunnel_domain_template": "https://tunnel.example/t/{subdomain}/",
            "heartbeat_interval_secs": 30,
            "routing_mode": "multi_peer",
            "desktop_max_peer_connections": 4,
            "center_peer_id": "center"
        }"#;
        let config: TunnelDiscoveryResponse = serde_json::from_str(json).expect("parse");
        assert_eq!(config.routing_mode.as_deref(), Some("multi_peer"));
        assert_eq!(config.desktop_max_peer_connections, Some(4));
        assert_eq!(config.center_peer_id.as_deref(), Some("center"));
    }

    #[test]
    fn peer_candidate_builds_ws_url_with_peer_id_for_trusted_domain() {
        let peer = TunnelPeerCandidate {
            id: "eu-1".to_string(),
            tunnel_ws_url: "wss://eu-1.tunnel.kirov-opensource.com:8443/tunnel/connect".to_string(),
            public_base_url: "https://eu-1.tunnel.kirov-opensource.com:8443".to_string(),
            public_ws_url: "wss://eu-1.tunnel.kirov-opensource.com:8443".to_string(),
            region: "eu".to_string(),
            weight: 10,
        };
        let url = peer_tunnel_ws_url(
            &peer,
            Some("tok en"),
            "bliss-kind-drift",
            Some("https://wms.kirov-opensource.com"),
        )
        .expect("trusted peer url");
        assert_eq!(
            url,
            "wss://eu-1.tunnel.kirov-opensource.com:8443/tunnel/connect?token=tok%20en&subdomain=bliss-kind-drift&peer_id=eu-1"
        );
    }

    #[test]
    fn validate_peer_tunnel_ws_url_rejects_untrusted_ip_non_wss_and_credentials() {
        let server = Some("https://wms.example.com");
        // Trusted domains pass
        assert!(
            validate_peer_tunnel_ws_url("wss://kirov-opensource.com/tunnel/connect", server)
                .is_ok()
        );
        assert!(validate_peer_tunnel_ws_url(
            "wss://eu-1.tunnel.kirov-opensource.com:8443/tunnel/connect",
            server
        )
        .is_ok());
        assert!(validate_peer_tunnel_ws_url(
            "wss://eu-1.tunnel.example.com/tunnel/connect",
            server
        )
        .is_ok());

        // Untrusted / IP / non-wss / credentials / local hosts fail
        for bad in [
            "ws://eu-1.tunnel.kirov-opensource.com/tunnel/connect",
            "https://eu-1.tunnel.kirov-opensource.com/tunnel/connect",
            "wss://user:pass@eu-1.tunnel.kirov-opensource.com/tunnel/connect",
            "wss://167.235.103.66:8443/tunnel/connect",
            "wss://127.0.0.1:8443/tunnel/connect",
            "wss://[::1]:8443/tunnel/connect",
            "wss://localhost:8443/tunnel/connect",
            "wss://peer.local/tunnel/connect",
            "wss://peer.internal/tunnel/connect",
            "wss://evil.com/tunnel/connect",
            "wss://kirov-opensource.com.evil.com/tunnel/connect",
        ] {
            assert!(
                validate_peer_tunnel_ws_url(bad, server).is_err(),
                "expected peer url '{}' to be rejected",
                bad
            );
        }
    }

    #[test]
    fn validate_tunnel_domain_template_enforces_allowlist_and_blocks_injection() {
        let server = Some("https://wms.kirov-opensource.com");
        assert_eq!(
            validate_tunnel_domain_template(
                "https://{subdomain}.tunnel.kirov-opensource.com",
                "bliss-drift",
                server
            )
            .unwrap(),
            "https://bliss-drift.tunnel.kirov-opensource.com/"
        );
        assert_eq!(
            validate_tunnel_domain_template(
                "https://tunnel.kirov-opensource.com/t/{subdomain}/",
                "bliss-drift",
                server
            )
            .unwrap(),
            "https://tunnel.kirov-opensource.com/t/bliss-drift/"
        );

        for bad_template in [
            "https://tunnel.kirov-opensource.com/", // missing {subdomain}
            "http://{subdomain}.tunnel.kirov-opensource.com/", // non-https
            "https://user@{subdomain}.tunnel.kirov-opensource.com/", // userinfo
            "https://{subdomain}.tunnel.kirov-opensource.com/?x=1", // query
            "https://{subdomain}.tunnel.kirov-opensource.com/#frag", // fragment
            "https://{subdomain}.tunnel.kirov-opensource.com/evil/path", // injected path
            "https://{subdomain}.evil.com/",        // untrusted domain
            "https://{subdomain}.kirov-opensource.com.evil.com/", // suffix attack
            "https://{subdomain}.localhost/",       // local host
        ] {
            assert!(
                validate_tunnel_domain_template(bad_template, "bliss-drift", server).is_err(),
                "expected template '{}' to be rejected",
                bad_template
            );
        }

        // Subdomain injection blocked
        for bad_sub in ["a/b", "a@evil.com", "a?x=1", "../etc", "-bad", ""] {
            assert!(
                validate_tunnel_domain_template(
                    "https://{subdomain}.tunnel.kirov-opensource.com/",
                    bad_sub,
                    server
                )
                .is_err(),
                "expected subdomain '{}' to be rejected",
                bad_sub
            );
        }
    }

    #[test]
    fn build_proxied_headers_strips_spoofed_ip_headers_and_overwrites_xff() {
        let incoming = vec![
            (
                "x-forwarded-for".to_string(),
                "1.1.1.1, 2.2.2.2".to_string(),
            ),
            ("X-Forwarded-For".to_string(), "3.3.3.3".to_string()),
            ("x-real-ip".to_string(), "4.4.4.4".to_string()),
            ("forwarded".to_string(), "for=5.5.5.5".to_string()),
            ("x-wms-tunnel".to_string(), "0".to_string()),
            ("connection".to_string(), "keep-alive".to_string()),
            ("accept".to_string(), "application/json".to_string()),
            (
                "origin".to_string(),
                "https://app.kirov-opensource.com".to_string(),
            ),
        ];

        // With trusted client_ip: incoming XFF/XRI/Forwarded stripped, single XFF inserted
        let http_headers = build_proxied_http_headers(&incoming, Some("203.0.113.55"));
        let xff_vals: Vec<&str> = http_headers
            .get_all("x-forwarded-for")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect();
        assert_eq!(xff_vals, vec!["203.0.113.55"]);
        assert!(http_headers.get("x-real-ip").is_none());
        assert!(http_headers.get("forwarded").is_none());
        assert!(http_headers.get("connection").is_none());
        assert_eq!(http_headers.get(TUNNEL_MARKER_HEADER).unwrap(), "1");
        assert_eq!(http_headers.get("accept").unwrap(), "application/json");

        // Without trusted client_ip: spoofed XFF/XRI/Forwarded stripped completely
        let stripped = build_proxied_http_headers(&incoming, None);
        assert!(stripped.get("x-forwarded-for").is_none());
        assert!(stripped.get("x-real-ip").is_none());
        assert!(stripped.get("forwarded").is_none());
        assert_eq!(stripped.get(TUNNEL_MARKER_HEADER).unwrap(), "1");

        // WS headers: strips spoofed XFF/XRI/Forwarded, overwrites XFF from client_ip, preserves origin
        let ws_headers = build_proxied_ws_headers(&incoming, Some("198.51.100.9"));
        assert_eq!(ws_headers.get("x-forwarded-for").unwrap(), "198.51.100.9");
        assert!(ws_headers.get("x-real-ip").is_none());
        assert!(ws_headers.get("forwarded").is_none());
        assert_eq!(
            ws_headers.get("origin").unwrap(),
            "https://app.kirov-opensource.com"
        );
        assert_eq!(ws_headers.get(TUNNEL_MARKER_HEADER).unwrap(), "1");
    }

    #[test]
    fn redact_ws_url_and_path_mask_session_id_and_tokens() {
        assert_eq!(
            redact_ws_url("wss://h.example/ws?session_id=SID123&subdomain=abc&route_token=RT"),
            "wss://h.example/ws?session_id=***&subdomain=abc&route_token=***"
        );
        assert_eq!(redact_ws_path("/ws?session_id=SECRET_SID"), "/ws?***");
        assert_eq!(redact_ws_path("/ws"), "/ws");
    }

    #[test]
    fn peer_reconnect_policy_escalates_unstable_disconnects_and_caps() {
        let mut policy = PeerReconnectPolicy::default();
        assert_eq!(policy.backoff_secs(), 1);

        policy.record_session_end(std::time::Duration::from_secs(1));
        assert_eq!(policy.backoff_secs(), 2);

        policy.record_session_end(std::time::Duration::from_secs(1));
        assert_eq!(policy.backoff_secs(), 4);

        for _ in 0..10 {
            policy.record_session_end(std::time::Duration::from_secs(1));
        }
        assert_eq!(policy.backoff_secs(), 30);
    }

    #[test]
    fn peer_reconnect_policy_resets_after_stable_session() {
        let mut policy = PeerReconnectPolicy::default();
        policy.record_session_end(std::time::Duration::from_secs(1));
        assert_eq!(policy.backoff_secs(), 2);

        policy.record_session_end(std::time::Duration::from_secs(30));
        assert_eq!(policy.backoff_secs(), 1);
    }

    #[test]
    fn next_retry_secs_is_zero_when_no_retry_scheduled() {
        let state = WmsTunnelReconnectState::default();
        assert_eq!(state.next_retry_secs(), 0);
    }

    #[test]
    fn next_retry_secs_rounds_up_future_instant() {
        let state = WmsTunnelReconnectState {
            reconnecting: true,
            attempt: 2,
            next_retry_at: Some(std::time::Instant::now() + std::time::Duration::from_millis(2500)),
        };
        let secs = state.next_retry_secs();
        assert!((3..=4).contains(&secs), "unexpected countdown: {}", secs);
    }
}
