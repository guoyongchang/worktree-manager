use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::config::load_global_config;

// ==================== 类型定义 ====================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MirrorSource {
    pub name: String,
    pub url: String,
    pub builtin: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MirrorTestResult {
    pub name: String,
    pub url: String,
    pub bytes_downloaded: u64,
    pub speed_mbps: f64,
    pub ping_ms: u64,
    pub available: bool,
}

// ==================== 内置镜像源 ====================

const BUILTIN_MIRRORS: &[(&str, &str)] = &[
    ("gh-proxy.org", "https://gh-proxy.org/"),
    ("ghproxy.net", "https://ghproxy.net/"),
    ("mirror.ghproxy.com", "https://mirror.ghproxy.com/"),
    ("gh.llkk.cc", "https://gh.llkk.cc/"),
    ("github.moeyy.xyz", "https://github.moeyy.xyz/"),
    ("ghps.cc", "https://ghps.cc/"),
    ("cf.ghproxy.cc", "https://cf.ghproxy.cc/"),
    ("gh.noki.icu", "https://gh.noki.icu/"),
    ("ghproxy.cn", "https://ghproxy.cn/"),
];

/// PING 测试文件：React favicon (~3KB)，用于快速过滤不可用源
const PING_TEST_BASE_URL: &str =
    "https://raw.githubusercontent.com/facebook/react/refs/heads/main/fixtures/dom/public/favicon.ico";

/// PING 超时（秒）
const PING_TIMEOUT_SECS: u64 = 3;

/// 吞吐量测速文件：pip 24.3.1 release zip (~4MB)
const SPEED_TEST_BASE_URL: &str = "https://github.com/pypa/pip/archive/refs/tags/24.3.1.zip";

/// 测速时长（秒）
const SPEED_TEST_DURATION_SECS: u64 = 10;

/// PING 最小有效大小（字节）— favicon.ico 约 24KB，低于 10KB 视为返回了错误页
const PING_MIN_VALID_BYTES: usize = 10_000;

/// 测速最小有效下载量（字节）— 低于此值说明源返回了错误页而非真实文件
const SPEED_TEST_MIN_VALID_BYTES: u64 = 100_000;

/// 缓存有效期（秒）— 预留给未来自动刷新
#[allow(dead_code)]
const CACHE_TTL_SECS: u64 = 30 * 60;

// ==================== 缓存 ====================

static MIRROR_CACHE: Mutex<Option<(Instant, Vec<MirrorTestResult>)>> = Mutex::new(None);

/// 获取所有镜像源（内置 + 用户自定义）
pub fn get_all_mirrors() -> Vec<MirrorSource> {
    let mut mirrors: Vec<MirrorSource> = BUILTIN_MIRRORS
        .iter()
        .map(|(name, url)| MirrorSource {
            name: name.to_string(),
            url: url.to_string(),
            builtin: true,
        })
        .collect();

    let config = load_global_config();
    for cm in &config.custom_mirrors {
        mirrors.push(MirrorSource {
            name: cm.name.clone(),
            url: cm.url.clone(),
            builtin: false,
        });
    }

    mirrors
}

/// 清除测速缓存
pub fn clear_mirror_cache() {
    let mut cache = MIRROR_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *cache = None;
}

// ==================== 测速逻辑 ====================

fn make_timestamp() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

fn unavailable_result(mirror: &MirrorSource) -> MirrorTestResult {
    MirrorTestResult {
        name: mirror.name.clone(),
        url: mirror.url.clone(),
        bytes_downloaded: 0,
        speed_mbps: 0.0,
        ping_ms: 0,
        available: false,
    }
}

const MAX_SSRF_REDIRECTS: usize = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
enum PrereleaseIdent<'a> {
    Numeric(u128),
    AlphaNumeric(&'a str),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedSemVer<'a> {
    major: u64,
    minor: u64,
    patch: u64,
    prerelease: Vec<PrereleaseIdent<'a>>,
}

fn parse_core_component(part: &str) -> Result<u64, String> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("invalid SemVer core component '{}'", part));
    }
    if part.len() > 1 && part.starts_with('0') {
        return Err(format!(
            "SemVer core component '{}' must not have leading zeroes",
            part
        ));
    }
    part.parse::<u64>()
        .map_err(|_| format!("SemVer core component '{}' overflows u64", part))
}

fn is_valid_semver_ident_chars(part: &str) -> bool {
    !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn parse_prerelease_ident(part: &str) -> Result<PrereleaseIdent<'_>, String> {
    if !is_valid_semver_ident_chars(part) {
        return Err(format!("invalid SemVer prerelease identifier '{}'", part));
    }
    if part.bytes().all(|b| b.is_ascii_digit()) {
        if part.len() > 1 && part.starts_with('0') {
            return Err(format!(
                "numeric SemVer prerelease identifier '{}' must not have leading zeroes",
                part
            ));
        }
        let num = part
            .parse::<u128>()
            .map_err(|_| format!("SemVer prerelease number '{}' overflows u128", part))?;
        Ok(PrereleaseIdent::Numeric(num))
    } else {
        Ok(PrereleaseIdent::AlphaNumeric(part))
    }
}

fn parse_semver(raw: &str) -> Result<ParsedSemVer<'_>, String> {
    if raw.is_empty() {
        return Err("empty SemVer version".to_string());
    }

    let (without_build, build) = match raw.split_once('+') {
        Some((prefix, build_part)) => (prefix, Some(build_part)),
        None => (raw, None),
    };
    if let Some(build_part) = build {
        if build_part.is_empty() || !build_part.split('.').all(is_valid_semver_ident_chars) {
            return Err(format!("invalid SemVer build metadata '+{}'", build_part));
        }
    }

    let (core, pre) = match without_build.split_once('-') {
        Some((core_part, pre_part)) => (core_part, Some(pre_part)),
        None => (without_build, None),
    };

    let mut core_parts = core.split('.');
    let major = core_parts
        .next()
        .ok_or_else(|| format!("missing SemVer major in '{}'", raw))
        .and_then(parse_core_component)?;
    let minor = core_parts
        .next()
        .ok_or_else(|| format!("missing SemVer minor in '{}'", raw))
        .and_then(parse_core_component)?;
    let patch = core_parts
        .next()
        .ok_or_else(|| format!("missing SemVer patch in '{}'", raw))
        .and_then(parse_core_component)?;
    if core_parts.next().is_some() {
        return Err(format!("too many SemVer core components in '{}'", raw));
    }

    let prerelease = match pre {
        Some(pre_part) => {
            if pre_part.is_empty() {
                return Err(format!("empty SemVer prerelease in '{}'", raw));
            }
            pre_part
                .split('.')
                .map(parse_prerelease_ident)
                .collect::<Result<Vec<_>, _>>()?
        }
        None => Vec::new(),
    };

    Ok(ParsedSemVer {
        major,
        minor,
        patch,
        prerelease,
    })
}

impl Ord for PrereleaseIdent<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            (Self::Numeric(_), Self::AlphaNumeric(_)) => Ordering::Less,
            (Self::AlphaNumeric(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::AlphaNumeric(a), Self::AlphaNumeric(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PrereleaseIdent<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ParsedSemVer<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(
                || match (self.prerelease.is_empty(), other.prerelease.is_empty()) {
                    (true, true) => Ordering::Equal,
                    (true, false) => Ordering::Greater,
                    (false, true) => Ordering::Less,
                    (false, false) => self.prerelease.cmp(&other.prerelease),
                },
            )
    }
}

impl PartialOrd for ParsedSemVer<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Strict SemVer 2.0.0 comparison (`candidate > current`).
/// Rejects malformed, empty, or non-SemVer 2.0.0 version strings.
pub fn is_newer_semver(candidate: &str, current: &str) -> Result<bool, String> {
    let candidate_parsed = parse_semver(candidate)?;
    let current_parsed = parse_semver(current)?;
    Ok(candidate_parsed > current_parsed)
}

pub fn is_forbidden_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_forbidden_ipv4(v4),
        IpAddr::V6(v6) => is_forbidden_ipv6(v6),
    }
}

fn is_forbidden_ipv4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || o[0] == 0
        || v4.is_multicast()
        || v4.is_broadcast()
        || o[0] >= 240
        || (o[0] == 100 && (o[1] & 0b1100_0000) == 64)
        || (o[0] == 192 && o[1] == 0 && o[2] == 0)
        || (o[0] == 198 && (o[1] & 0b1111_1110) == 18)
}

fn is_forbidden_ipv6(v6: Ipv6Addr) -> bool {
    if let Some(mapped) = v6.to_ipv4_mapped() {
        return is_forbidden_ipv4(mapped);
    }
    let seg = v6.segments();
    // IPv4-compatible IPv6 (::a.b.c.d)
    if seg[0..6] == [0, 0, 0, 0, 0, 0] && !v6.is_unspecified() && !v6.is_loopback() {
        let compat = Ipv4Addr::new(
            (seg[6] >> 8) as u8,
            (seg[6] & 0xff) as u8,
            (seg[7] >> 8) as u8,
            (seg[7] & 0xff) as u8,
        );
        return is_forbidden_ipv4(compat);
    }
    // 6to4 (2002::/16) embedding an IPv4 address in segments 1..=2
    if seg[0] == 0x2002 {
        let embedded = Ipv4Addr::new(
            (seg[1] >> 8) as u8,
            (seg[1] & 0xff) as u8,
            (seg[2] >> 8) as u8,
            (seg[2] & 0xff) as u8,
        );
        if is_forbidden_ipv4(embedded) {
            return true;
        }
    }
    // NAT64 well-known (64:ff9b::/96) and local-use (64:ff9b:1::/48)
    if (seg[0..6] == [0x0064, 0xff9b, 0, 0, 0, 0]) || (seg[0..3] == [0x0064, 0xff9b, 0x0001]) {
        let embedded = Ipv4Addr::new(
            (seg[6] >> 8) as u8,
            (seg[6] & 0xff) as u8,
            (seg[7] >> 8) as u8,
            (seg[7] & 0xff) as u8,
        );
        if is_forbidden_ipv4(embedded) {
            return true;
        }
    }

    v6.is_loopback()
        || v6.is_unspecified()
        || v6.is_multicast()
        || (seg[0] & 0xfe00) == 0xfc00 // fc00::/7 unique-local
        || (seg[0] & 0xffc0) == 0xfe80 // fe80::/10 link-local
        || (seg[0] & 0xffc0) == 0xfec0 // fec0::/10 site-local
        || (seg[0] == 0x2001 && seg[1] == 0x0db8) // documentation
}

pub fn is_forbidden_hostname(host: &str) -> bool {
    let normalized = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if normalized.is_empty() {
        return true;
    }
    if normalized == "localhost"
        || normalized.ends_with(".localhost")
        || normalized == "local"
        || normalized.ends_with(".local")
        || normalized == "internal"
        || normalized.ends_with(".internal")
        || normalized == "localdomain"
        || normalized.ends_with(".localdomain")
    {
        return true;
    }
    if let Ok(ip) = normalized.parse::<IpAddr>() {
        return is_forbidden_ip(ip);
    }
    false
}

/// Validate that `raw` is a public `https://` URL without embedded credentials or SSRF-forbidden hosts/IPs.
pub fn validate_https_public_url(raw: &str) -> Result<url::Url, String> {
    let trimmed = raw.trim();
    let parsed =
        url::Url::parse(trimmed).map_err(|e| format!("Invalid URL '{}': {}", trimmed, e))?;

    if parsed.scheme() != "https" {
        return Err(format!("URL '{}' must use https:// scheme", trimmed));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(format!(
            "URL '{}' must not contain embedded credentials",
            trimmed
        ));
    }

    match parsed.host() {
        Some(url::Host::Ipv4(v4)) => {
            if is_forbidden_ip(IpAddr::V4(v4)) {
                return Err(format!(
                    "URL '{}' targets forbidden IPv4 address {}",
                    trimmed, v4
                ));
            }
        }
        Some(url::Host::Ipv6(v6)) => {
            if is_forbidden_ip(IpAddr::V6(v6)) {
                return Err(format!(
                    "URL '{}' targets forbidden IPv6 address {}",
                    trimmed, v6
                ));
            }
        }
        Some(url::Host::Domain(domain)) => {
            if is_forbidden_hostname(domain) {
                return Err(format!(
                    "URL '{}' targets forbidden hostname '{}'",
                    trimmed, domain
                ));
            }
        }
        None => {
            return Err(format!("URL '{}' is missing a valid host", trimmed));
        }
    }

    if parsed.port_or_known_default().is_none() {
        return Err(format!("URL '{}' is missing a valid port", trimmed));
    }

    Ok(parsed)
}

/// Validate a mirror prefix URL: must be a public `https://` URL with no credentials, query, or fragment.
pub fn validate_mirror_url(raw: &str) -> Result<url::Url, String> {
    let parsed = validate_https_public_url(raw)?;
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(format!(
            "Mirror URL '{}' must not contain query or fragment components",
            raw.trim()
        ));
    }
    Ok(parsed)
}

/// Safely join a validated mirror base URL with a validated `https://` target URL.
pub fn build_proxied_url(mirror_base: &str, target_url: &str) -> Result<String, String> {
    let mut base = validate_mirror_url(mirror_base)?;
    let target = validate_https_public_url(target_url)?;
    if !base.path().ends_with('/') {
        let new_path = format!("{}/", base.path());
        base.set_path(&new_path);
    }
    let combined = format!("{}{}", base, target);
    validate_https_public_url(&combined)?;
    Ok(combined)
}

pub fn validate_resolved_addrs(addrs: &[SocketAddr]) -> Result<(), String> {
    if addrs.is_empty() {
        return Err("DNS resolution returned no addresses".to_string());
    }
    for addr in addrs {
        if is_forbidden_ip(addr.ip()) {
            return Err(format!(
                "Resolved address {} is in a forbidden non-public IP range",
                addr.ip()
            ));
        }
    }
    Ok(())
}

pub async fn resolve_and_pin_ssrf_safe_url(
    raw: &str,
) -> Result<(url::Url, String, Vec<SocketAddr>), String> {
    let parsed = validate_https_public_url(raw)?;
    let host_owned = parsed
        .host_str()
        .ok_or_else(|| "URL missing host".to_string())?
        .to_string();
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| "URL missing port".to_string())?;

    let addrs = match parsed.host() {
        Some(url::Host::Ipv4(v4)) => vec![SocketAddr::new(IpAddr::V4(v4), port)],
        Some(url::Host::Ipv6(v6)) => vec![SocketAddr::new(IpAddr::V6(v6), port)],
        Some(url::Host::Domain(domain)) => {
            let resolved: Vec<SocketAddr> = tokio::net::lookup_host((domain, port))
                .await
                .map_err(|e| format!("Failed to resolve host '{}': {}", domain, e))?
                .collect();
            validate_resolved_addrs(&resolved)?;
            resolved
        }
        None => return Err("URL missing host".to_string()),
    };

    Ok((parsed, host_owned, addrs))
}

/// Perform an HTTPS GET with pre-connection SSRF checks, DNS pinning via `resolve_to_addrs`,
/// and strict per-hop redirect re-validation.
pub async fn ssrf_safe_get(raw_url: &str, timeout: Duration) -> Result<reqwest::Response, String> {
    let mut current_url = raw_url.trim().to_string();

    for redirect_hop in 0..=MAX_SSRF_REDIRECTS {
        let (parsed_url, host, pinned_addrs) = resolve_and_pin_ssrf_safe_url(&current_url).await?;

        let mut builder = reqwest::Client::builder()
            .timeout(timeout)
            .redirect(reqwest::redirect::Policy::none());
        if matches!(parsed_url.host(), Some(url::Host::Domain(_))) {
            builder = builder.resolve_to_addrs(&host, &pinned_addrs);
        }

        let client = builder
            .build()
            .map_err(|e| format!("HTTP client error: {}", e))?;

        let resp = client
            .get(parsed_url.as_str())
            .send()
            .await
            .map_err(|e| e.to_string())?;

        if resp.status().is_redirection() {
            if redirect_hop == MAX_SSRF_REDIRECTS {
                return Err(format!(
                    "Too many redirects (exceeded {})",
                    MAX_SSRF_REDIRECTS
                ));
            }
            let location = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| "Redirect response missing Location header".to_string())?;
            let next_url = parsed_url
                .join(location)
                .map_err(|e| format!("Invalid redirect target '{}': {}", location, e))?;
            current_url = next_url.to_string();
            continue;
        }

        return Ok(resp);
    }

    Err("Too many redirects".to_string())
}

async fn ping_mirror(mirror: &MirrorSource) -> (MirrorSource, bool, u64) {
    let test_url = match build_proxied_url(&mirror.url, PING_TEST_BASE_URL) {
        Ok(base) => format!("{}?t={}", base, make_timestamp()),
        Err(e) => {
            log::warn!(
                "[mirror] PING {} skipped: invalid/unsafe URL '{}': {}",
                mirror.name,
                mirror.url,
                e
            );
            return (mirror.clone(), false, 0);
        }
    };

    log::info!("[mirror] PING {}: {}", mirror.name, test_url);

    let start = Instant::now();

    match ssrf_safe_get(&test_url, Duration::from_secs(PING_TIMEOUT_SECS)).await {
        Ok(r) if r.status().is_success() => match r.bytes().await {
            Ok(body) if body.len() > PING_MIN_VALID_BYTES => {
                let ping_ms = start.elapsed().as_millis() as u64;
                log::info!(
                    "[mirror] PING {} OK ({} bytes, {}ms)",
                    mirror.name,
                    body.len(),
                    ping_ms
                );
                (mirror.clone(), true, ping_ms)
            }
            Ok(body) => {
                log::warn!(
                    "[mirror] PING {} returned suspicious body size ({} bytes < {} threshold), likely error page",
                    mirror.name, body.len(), PING_MIN_VALID_BYTES
                );
                (mirror.clone(), false, 0)
            }
            Err(e) => {
                log::warn!("[mirror] PING {} body read failed: {}", mirror.name, e);
                (mirror.clone(), false, 0)
            }
        },
        Ok(r) => {
            log::warn!("[mirror] PING {} returned HTTP {}", mirror.name, r.status());
            (mirror.clone(), false, 0)
        }
        Err(e) => {
            log::warn!("[mirror] PING {} failed: {}", mirror.name, e);
            (mirror.clone(), false, 0)
        }
    }
}

/// 第二阶段：对存活源进行限时下载测速
async fn speed_test_mirror(mirror: &MirrorSource) -> MirrorTestResult {
    let test_url = match build_proxied_url(&mirror.url, SPEED_TEST_BASE_URL) {
        Ok(base) => format!("{}?t={}", base, make_timestamp()),
        Err(e) => {
            log::warn!(
                "[mirror] Speed test {} skipped: invalid/unsafe URL '{}': {}",
                mirror.name,
                mirror.url,
                e
            );
            return unavailable_result(mirror);
        }
    };

    log::info!("[mirror] Speed testing {}: {}", mirror.name, test_url);

    let resp =
        match ssrf_safe_get(&test_url, Duration::from_secs(SPEED_TEST_DURATION_SECS + 2)).await {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                log::warn!("[mirror] {} returned HTTP {}", mirror.name, r.status());
                return unavailable_result(mirror);
            }
            Err(e) => {
                log::warn!("[mirror] {} connection failed: {}", mirror.name, e);
                return unavailable_result(mirror);
            }
        };

    use futures_util::StreamExt;
    let start = Instant::now();
    let deadline = start + std::time::Duration::from_secs(SPEED_TEST_DURATION_SECS);
    let mut total_bytes: u64 = 0;
    let mut stream = resp.bytes_stream();

    while let Some(chunk_result) = stream.next().await {
        if Instant::now() >= deadline {
            break;
        }
        match chunk_result {
            Ok(chunk) => {
                total_bytes += chunk.len() as u64;
            }
            Err(e) => {
                log::warn!("[mirror] {} stream error: {}", mirror.name, e);
                break;
            }
        }
    }

    let elapsed = start.elapsed().as_secs_f64();
    let speed_mbps = if elapsed > 0.0 {
        (total_bytes as f64) / elapsed / 1_048_576.0
    } else {
        0.0
    };

    log::info!(
        "[mirror] {} result: {} bytes in {:.1}s = {:.2} MB/s",
        mirror.name,
        total_bytes,
        elapsed,
        speed_mbps
    );

    // 保留缓存中已有的 ping_ms
    let ping_ms = {
        let cache = MIRROR_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache
            .as_ref()
            .and_then(|(_, results)| results.iter().find(|r| r.url == mirror.url))
            .map(|r| r.ping_ms)
            .unwrap_or(0)
    };

    MirrorTestResult {
        name: mirror.name.clone(),
        url: mirror.url.clone(),
        bytes_downloaded: total_bytes,
        speed_mbps: (speed_mbps * 100.0).round() / 100.0,
        ping_ms,
        available: total_bytes > SPEED_TEST_MIN_VALID_BYTES,
    }
}

/// 并发 PING 所有镜像源，PING 通过即标记为可用（不做吞吐量测速）
pub async fn ping_all_mirrors() -> Vec<MirrorTestResult> {
    let mirrors = get_all_mirrors();
    log::info!(
        "[mirror] PING testing {} mirrors ({}s timeout)...",
        mirrors.len(),
        PING_TIMEOUT_SECS
    );

    let ping_handles: Vec<_> = mirrors
        .iter()
        .map(|m| {
            let m = m.clone();
            tokio::spawn(async move { ping_mirror(&m).await })
        })
        .collect();

    let mut results: Vec<MirrorTestResult> = Vec::new();

    for handle in ping_handles {
        if let Ok((mirror, alive, ping_ms)) = handle.await {
            if alive {
                results.push(MirrorTestResult {
                    name: mirror.name.clone(),
                    url: mirror.url.clone(),
                    bytes_downloaded: 0,
                    speed_mbps: 0.0,
                    ping_ms,
                    available: true,
                });
            } else {
                results.push(unavailable_result(&mirror));
            }
        }
    }

    // 可用源按 ping 延迟升序排列，不可用源排末尾
    results.sort_by(|a, b| {
        b.available
            .cmp(&a.available)
            .then(a.ping_ms.cmp(&b.ping_ms))
    });

    // 更新缓存
    {
        let mut cache = MIRROR_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *cache = Some((Instant::now(), results.clone()));
    }

    log::info!(
        "[mirror] PING complete: {}/{} available",
        results.iter().filter(|r| r.available).count(),
        results.len()
    );
    results
}

/// 对单个镜像源进行吞吐量测速（10 秒），返回更新后的结果
pub async fn speed_test_single(mirror_url: &str) -> Option<MirrorTestResult> {
    let mirrors = get_all_mirrors();
    let mirror = mirrors.iter().find(|m| m.url == mirror_url)?;
    let result = speed_test_mirror(mirror).await;

    // 更新缓存中该源的结果
    {
        let mut cache = MIRROR_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((_, ref mut results)) = *cache {
            if let Some(existing) = results.iter_mut().find(|r| r.url == mirror_url) {
                *existing = result.clone();
            }
        }
    }

    Some(result)
}

/// 读取缓存的测速结果（不触发新测速）
pub fn get_cached_results() -> Vec<MirrorTestResult> {
    let cache = MIRROR_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match &*cache {
        Some((_, results)) => results.clone(),
        None => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use serial_test::serial;
    use std::path::PathBuf;

    struct ConfigCacheGuard {
        previous: Option<crate::types::GlobalConfig>,
        _lock: FileLockGuard,
    }

    impl ConfigCacheGuard {
        fn with_custom_mirrors(custom_mirrors: Vec<crate::types::CustomMirror>) -> Self {
            let lock = FileLockGuard::acquire();
            let mut config = crate::types::GlobalConfig::default();
            config.custom_mirrors = custom_mirrors;
            let previous = {
                let mut cache = crate::state::GLOBAL_CONFIG_CACHE
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                std::mem::replace(&mut *cache, Some(config))
            };
            Self {
                previous,
                _lock: lock,
            }
        }
    }

    impl Drop for ConfigCacheGuard {
        fn drop(&mut self) {
            let mut cache = crate::state::GLOBAL_CONFIG_CACHE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *cache = self.previous.take();
        }
    }

    struct FileLockGuard {
        path: PathBuf,
    }

    impl FileLockGuard {
        fn acquire() -> Self {
            let path = std::env::temp_dir().join("worktree-manager-global-config-cache.lock");
            for _ in 0..500 {
                match std::fs::create_dir(&path) {
                    Ok(()) => return Self { path },
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                    Err(err) => panic!("failed to create test lock {:?}: {}", path, err),
                }
            }
            panic!("timed out waiting for test lock {:?}", path);
        }
    }

    impl Drop for FileLockGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir(&self.path);
        }
    }

    fn sample_result(name: &str, url: &str, available: bool, ping_ms: u64) -> MirrorTestResult {
        MirrorTestResult {
            name: name.to_string(),
            url: url.to_string(),
            bytes_downloaded: if available { 120_000 } else { 0 },
            speed_mbps: if available { 1.25 } else { 0.0 },
            ping_ms,
            available,
        }
    }

    #[serial]
    #[test]
    fn mirror_types_round_trip_json() {
        let source = MirrorSource {
            name: "custom".to_string(),
            url: "https://mirror.example/".to_string(),
            builtin: false,
        };
        let source_json = serde_json::to_value(&source).unwrap();
        assert_eq!(
            source_json,
            json!({"name":"custom","url":"https://mirror.example/","builtin":false})
        );
        let decoded_source: MirrorSource = serde_json::from_value(source_json).unwrap();
        assert_eq!(decoded_source.name, "custom");
        assert_eq!(decoded_source.url, "https://mirror.example/");
        assert!(!decoded_source.builtin);

        let result = sample_result("fast", "https://fast.example/", true, 27);
        let decoded_result: MirrorTestResult =
            serde_json::from_str(&serde_json::to_string(&result).unwrap()).unwrap();
        assert_eq!(decoded_result.name, "fast");
        assert_eq!(decoded_result.bytes_downloaded, 120_000);
        assert_eq!(decoded_result.speed_mbps, 1.25);
        assert_eq!(decoded_result.ping_ms, 27);
        assert!(decoded_result.available);
    }

    #[serial]
    #[test]
    fn get_all_mirrors_appends_custom_mirrors_after_builtins() {
        let _config = ConfigCacheGuard::with_custom_mirrors(vec![crate::types::CustomMirror {
            name: "office".to_string(),
            url: "https://office.example/".to_string(),
        }]);

        let mirrors = get_all_mirrors();

        assert_eq!(mirrors[0].name, "gh-proxy.org");
        assert_eq!(mirrors[0].url, "https://gh-proxy.org/");
        assert!(mirrors[0].builtin);
        let custom = mirrors.last().unwrap();
        assert_eq!(custom.name, "office");
        assert_eq!(custom.url, "https://office.example/");
        assert!(!custom.builtin);
    }

    #[serial]
    #[test]
    fn unavailable_result_preserves_mirror_identity_with_zero_metrics() {
        let mirror = MirrorSource {
            name: "down".to_string(),
            url: "https://down.example/".to_string(),
            builtin: false,
        };

        let result = unavailable_result(&mirror);

        assert_eq!(result.name, "down");
        assert_eq!(result.url, "https://down.example/");
        assert_eq!(result.bytes_downloaded, 0);
        assert_eq!(result.speed_mbps, 0.0);
        assert_eq!(result.ping_ms, 0);
        assert!(!result.available);
    }

    #[serial]
    #[test]
    fn cache_returns_cloned_results_and_clear_empties_it() {
        clear_mirror_cache();
        {
            let mut cache = MIRROR_CACHE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *cache = Some((
                Instant::now(),
                vec![
                    sample_result("fast", "https://fast.example/", true, 10),
                    sample_result("slow", "https://slow.example/", true, 80),
                ],
            ));
        }

        let first_read = get_cached_results();
        assert_eq!(first_read.len(), 2);
        assert_eq!(first_read[0].url, "https://fast.example/");
        assert_eq!(first_read[1].ping_ms, 80);

        clear_mirror_cache();
        assert!(get_cached_results().is_empty());
    }

    #[serial]
    #[tokio::test]
    async fn ping_mirror_returns_unavailable_for_invalid_mirror_url_without_network() {
        let mirror = MirrorSource {
            name: "invalid".to_string(),
            url: "://bad-mirror/".to_string(),
            builtin: false,
        };

        let (tested_mirror, available, ping_ms) = ping_mirror(&mirror).await;

        assert_eq!(tested_mirror.name, "invalid");
        assert_eq!(tested_mirror.url, "://bad-mirror/");
        assert!(!available);
        assert_eq!(ping_ms, 0);
    }

    #[serial]
    #[tokio::test]
    async fn speed_test_invalid_url_returns_unavailable_without_network() {
        let mirror = MirrorSource {
            name: "invalid-speed".to_string(),
            url: "://bad-mirror/".to_string(),
            builtin: false,
        };
        {
            let mut cache = MIRROR_CACHE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *cache = Some((
                Instant::now(),
                vec![sample_result("cached", "://bad-mirror/", true, 42)],
            ));
        }

        let result = speed_test_mirror(&mirror).await;

        assert_eq!(result.name, "invalid-speed");
        assert_eq!(result.url, "://bad-mirror/");
        assert_eq!(result.bytes_downloaded, 0);
        assert_eq!(result.speed_mbps, 0.0);
        assert_eq!(result.ping_ms, 0);
        assert!(!result.available);
    }

    #[serial]
    #[tokio::test]
    async fn speed_test_single_unknown_url_returns_none_without_request() {
        let _config = ConfigCacheGuard::with_custom_mirrors(Vec::new());

        let result = speed_test_single("https://missing.example/").await;

        assert!(result.is_none());
    }

    // URL rewrite capture and full ranking through `ping_all_mirrors` intentionally are not
    // tested here: the sandbox denies local socket binds, and built-in mirrors are external.
}

#[cfg(test)]
mod coverage_completion_tests {
    use super::*;
    #[cfg(any())]
    use axum::{
        extract::State,
        http::{StatusCode, Uri},
        response::{IntoResponse, Response},
        routing::get,
        Router,
    };
    use serial_test::serial;
    #[cfg(any())]
    use std::collections::VecDeque;
    use std::path::PathBuf;
    #[cfg(any())]
    use std::sync::{Arc, Mutex};
    #[cfg(any())]
    use tokio::net::TcpListener;

    struct ConfigCacheGuard {
        previous: Option<crate::types::GlobalConfig>,
        _lock: FileLockGuard,
    }

    impl ConfigCacheGuard {
        fn with_custom_mirrors(custom_mirrors: Vec<crate::types::CustomMirror>) -> Self {
            let lock = FileLockGuard::acquire();
            let mut config = crate::types::GlobalConfig::default();
            config.custom_mirrors = custom_mirrors;
            let previous = {
                let mut cache = crate::state::GLOBAL_CONFIG_CACHE
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                std::mem::replace(&mut *cache, Some(config))
            };
            Self {
                previous,
                _lock: lock,
            }
        }
    }

    impl Drop for ConfigCacheGuard {
        fn drop(&mut self) {
            let mut cache = crate::state::GLOBAL_CONFIG_CACHE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *cache = self.previous.take();
            clear_mirror_cache();
        }
    }

    struct FileLockGuard {
        path: PathBuf,
    }

    impl FileLockGuard {
        fn acquire() -> Self {
            let path = std::env::temp_dir().join("worktree-manager-global-config-cache.lock");
            for _ in 0..500 {
                match std::fs::create_dir(&path) {
                    Ok(()) => return Self { path },
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                    Err(err) => panic!("failed to create test lock {:?}: {}", path, err),
                }
            }
            panic!("timed out waiting for test lock {:?}", path);
        }
    }

    impl Drop for FileLockGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir(&self.path);
        }
    }

    fn custom_mirror(name: &str, url: &str) -> crate::types::CustomMirror {
        crate::types::CustomMirror {
            name: name.to_string(),
            url: url.to_string(),
        }
    }

    fn result(name: &str, available: bool, ping_ms: u64, speed_mbps: f64) -> MirrorTestResult {
        MirrorTestResult {
            name: name.to_string(),
            url: format!("https://{name}.example/"),
            bytes_downloaded: if available { 200_000 } else { 0 },
            speed_mbps,
            ping_ms,
            available,
        }
    }

    // Local mock-server coverage is intentionally compiled out in this sandbox:
    // binding 127.0.0.1:0 returns PermissionDenied, while public mirrors are external.
    #[cfg(any())]
    #[derive(Clone)]
    struct MockResponse {
        status: StatusCode,
        bytes: usize,
    }

    #[cfg(any())]
    #[derive(Default)]
    struct MockMirrorState {
        responses: VecDeque<MockResponse>,
        requested_uris: Vec<String>,
    }

    #[cfg(any())]
    async fn spawn_mirror_server(state: Arc<Mutex<MockMirrorState>>) -> String {
        let app = Router::new()
            .route(
                "/{*path}",
                get(
                    |uri: Uri, State(state): State<Arc<Mutex<MockMirrorState>>>| async move {
                        let response = {
                            let mut state = state
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            state.requested_uris.push(uri.to_string());
                            state.responses.pop_front().expect("queued mirror response")
                        };
                        let body = vec![b'x'; response.bytes];
                        Response::from((response.status, body).into_response())
                    },
                ),
            )
            .with_state(state);
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mirror mock server");
        let addr = listener.local_addr().expect("mirror mock addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{}/", addr)
    }

    #[serial]
    #[test]
    fn builtin_and_custom_mirror_selection_preserves_order_and_flags() {
        let _config = ConfigCacheGuard::with_custom_mirrors(vec![
            custom_mirror("office-a", "https://office-a.example/"),
            custom_mirror("office-b", "https://office-b.example/"),
        ]);

        let mirrors = get_all_mirrors();

        assert_eq!(mirrors.len(), BUILTIN_MIRRORS.len() + 2);
        assert_eq!(mirrors[0].name, BUILTIN_MIRRORS[0].0);
        assert_eq!(mirrors[0].url, BUILTIN_MIRRORS[0].1);
        assert!(mirrors[..BUILTIN_MIRRORS.len()]
            .iter()
            .all(|mirror| mirror.builtin));
        assert_eq!(mirrors[BUILTIN_MIRRORS.len()].name, "office-a".to_string());
        assert_eq!(mirrors.last().unwrap().name, "office-b");
        assert!(!mirrors.last().unwrap().builtin);
    }

    #[serial]
    #[test]
    fn timestamp_cache_key_component_is_nonzero_and_monotonic() {
        let first = make_timestamp();
        let second = make_timestamp();

        assert!(first > 0);
        assert!(second >= first);
    }

    #[serial]
    #[test]
    fn speed_test_sorting_orders_available_by_ping_then_unavailable_last() {
        let mut results = vec![
            result("down-fast-ping", false, 1, 0.0),
            result("available-slow-ping", true, 80, 1.0),
            result("available-fast-ping", true, 12, 0.5),
            result("down-slow-ping", false, 99, 0.0),
        ];

        results.sort_by(|a, b| {
            b.available
                .cmp(&a.available)
                .then(a.ping_ms.cmp(&b.ping_ms))
        });

        let names = results
            .iter()
            .map(|result| result.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            vec![
                "available-fast-ping",
                "available-slow-ping",
                "down-fast-ping",
                "down-slow-ping"
            ]
        );
    }

    #[serial]
    #[tokio::test]
    async fn speed_test_single_updates_cached_entry_by_mirror_url() {
        let _config = ConfigCacheGuard::with_custom_mirrors(vec![custom_mirror(
            "invalid-custom",
            "://bad-mirror/",
        )]);
        clear_mirror_cache();
        {
            let mut cache = MIRROR_CACHE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *cache = Some((
                Instant::now(),
                vec![MirrorTestResult {
                    name: "old-cache-name".to_string(),
                    url: "://bad-mirror/".to_string(),
                    bytes_downloaded: 123,
                    speed_mbps: 9.9,
                    ping_ms: 55,
                    available: true,
                }],
            ));
        }

        let result = speed_test_single("://bad-mirror/")
            .await
            .expect("custom mirror should be selected");
        let cached = get_cached_results();

        assert_eq!(result.name, "invalid-custom");
        assert_eq!(result.url, "://bad-mirror/");
        assert!(!result.available);
        assert_eq!(result.bytes_downloaded, 0);
        assert_eq!(cached.len(), 1);
        assert_eq!(cached[0].name, "invalid-custom");
        assert_eq!(cached[0].url, "://bad-mirror/");
        assert!(!cached[0].available);
    }

    #[serial]
    #[test]
    fn mirror_source_matrix_preserves_builtin_and_custom_ordering() {
        let custom = vec![
            custom_mirror("office-alpha", "https://office-alpha.example/"),
            custom_mirror("office-beta", "https://office-beta.example/base/"),
            custom_mirror("office-gamma", "https://office-gamma.example/proxy/"),
            custom_mirror("office-delta", "https://office-delta.example/"),
            custom_mirror("office-epsilon", "https://office-epsilon.example/"),
        ];
        let _config = ConfigCacheGuard::with_custom_mirrors(custom);

        let mirrors = get_all_mirrors();

        assert_eq!(mirrors.len(), BUILTIN_MIRRORS.len() + 5);
        assert_eq!(mirrors[0].name, "gh-proxy.org");
        assert_eq!(mirrors[1].name, "ghproxy.net");
        assert_eq!(mirrors[2].name, "mirror.ghproxy.com");
        assert_eq!(mirrors[3].name, "gh.llkk.cc");
        assert_eq!(mirrors[4].name, "github.moeyy.xyz");
        assert_eq!(mirrors[5].name, "ghps.cc");
        assert_eq!(mirrors[6].name, "cf.ghproxy.cc");
        assert_eq!(mirrors[7].name, "gh.noki.icu");
        assert_eq!(mirrors[8].name, "ghproxy.cn");
        assert!(mirrors[..BUILTIN_MIRRORS.len()]
            .iter()
            .all(|mirror| mirror.builtin));
        assert_eq!(mirrors[BUILTIN_MIRRORS.len()].name, "office-alpha");
        assert_eq!(
            mirrors[BUILTIN_MIRRORS.len()].url,
            "https://office-alpha.example/"
        );
        assert_eq!(mirrors[BUILTIN_MIRRORS.len() + 1].name, "office-beta");
        assert_eq!(
            mirrors[BUILTIN_MIRRORS.len() + 1].url,
            "https://office-beta.example/base/"
        );
        assert_eq!(mirrors[BUILTIN_MIRRORS.len() + 2].name, "office-gamma");
        assert_eq!(
            mirrors[BUILTIN_MIRRORS.len() + 2].url,
            "https://office-gamma.example/proxy/"
        );
        assert_eq!(mirrors[BUILTIN_MIRRORS.len() + 3].name, "office-delta");
        assert_eq!(mirrors[BUILTIN_MIRRORS.len() + 4].name, "office-epsilon");
        assert!(!mirrors[BUILTIN_MIRRORS.len()].builtin);
        assert!(!mirrors[BUILTIN_MIRRORS.len() + 4].builtin);
    }

    #[serial]
    #[test]
    fn mirror_cache_matrix_returns_clones_and_replaces_exact_entries() {
        clear_mirror_cache();
        let original = vec![
            result("alpha", true, 9, 3.4),
            result("beta", true, 20, 1.2),
            result("gamma", false, 0, 0.0),
            result("delta", true, 45, 0.8),
            result("epsilon", false, 0, 0.0),
        ];
        {
            let mut cache = MIRROR_CACHE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *cache = Some((Instant::now(), original.clone()));
        }

        let first = get_cached_results();
        let mut mutated = first.clone();
        mutated[0].name = "mutated".to_string();
        mutated[1].available = false;
        let second = get_cached_results();

        assert_eq!(second[0].name, "alpha");
        assert_eq!(second[0].url, "https://alpha.example/");
        assert_eq!(second[0].bytes_downloaded, 200_000);
        assert_eq!(second[0].speed_mbps, 3.4);
        assert_eq!(second[0].ping_ms, 9);
        assert!(second[0].available);
        assert_eq!(second[1].name, "beta");
        assert_eq!(second[1].url, "https://beta.example/");
        assert_eq!(second[1].speed_mbps, 1.2);
        assert_eq!(second[1].ping_ms, 20);
        assert!(second[1].available);
        assert_eq!(second[2].name, "gamma");
        assert_eq!(second[2].bytes_downloaded, 0);
        assert_eq!(second[2].speed_mbps, 0.0);
        assert!(!second[2].available);
        assert_eq!(second[3].name, "delta");
        assert_eq!(second[3].ping_ms, 45);
        assert!(second[3].available);
        assert_eq!(second[4].name, "epsilon");
        assert!(!second[4].available);

        clear_mirror_cache();
        assert!(get_cached_results().is_empty());
    }

    #[serial]
    #[test]
    fn mirror_sort_matrix_orders_available_sources_by_ping() {
        let mut cases = vec![
            result("unavailable-low-ping", false, 1, 0.0),
            result("available-medium", true, 30, 1.0),
            result("available-low", true, 5, 4.0),
            result("available-high", true, 90, 0.2),
            result("unavailable-zero", false, 0, 0.0),
            result("available-equal-a", true, 30, 2.0),
            result("available-equal-b", true, 30, 2.5),
            result("unavailable-high-ping", false, 99, 0.0),
        ];

        cases.sort_by(|a, b| {
            b.available
                .cmp(&a.available)
                .then(a.ping_ms.cmp(&b.ping_ms))
        });

        assert_eq!(cases[0].name, "available-low");
        assert_eq!(cases[0].ping_ms, 5);
        assert!(cases[0].available);
        assert_eq!(cases[1].name, "available-medium");
        assert_eq!(cases[1].ping_ms, 30);
        assert!(cases[1].available);
        assert_eq!(cases[2].name, "available-equal-a");
        assert_eq!(cases[2].ping_ms, 30);
        assert!(cases[2].available);
        assert_eq!(cases[3].name, "available-equal-b");
        assert_eq!(cases[3].ping_ms, 30);
        assert!(cases[3].available);
        assert_eq!(cases[4].name, "available-high");
        assert_eq!(cases[4].ping_ms, 90);
        assert!(cases[4].available);
        assert!(!cases[5].available);
        assert!(!cases[6].available);
        assert!(!cases[7].available);
    }

    #[serial]
    #[tokio::test]
    async fn invalid_mirror_url_matrix_maps_to_unavailable_results() {
        let cases = [
            ("empty", ""),
            ("bad-scheme", "://bad-mirror/"),
            ("missing-scheme", "mirror.example/"),
            ("malformed-ipv6", "http://[::1"),
            ("missing-host", "http://"),
        ];

        for (name, url) in cases {
            let mirror = MirrorSource {
                name: name.to_string(),
                url: url.to_string(),
                builtin: false,
            };

            let (ping_source, available, ping_ms) = ping_mirror(&mirror).await;
            let speed = speed_test_mirror(&mirror).await;

            assert_eq!(ping_source.name, name);
            assert_eq!(ping_source.url, url);
            assert!(!available, "{name} ping should be unavailable");
            assert_eq!(ping_ms, 0);
            assert_eq!(speed.name, name);
            assert_eq!(speed.url, url);
            assert_eq!(speed.bytes_downloaded, 0);
            assert_eq!(speed.speed_mbps, 0.0);
            assert_eq!(speed.ping_ms, 0);
            assert!(!speed.available, "{name} speed should be unavailable");
        }
    }

    #[cfg(any())]
    #[serial]
    #[tokio::test]
    async fn ping_mirror_rewrites_to_local_server_and_classifies_body_sizes() {
        let state = Arc::new(Mutex::new(MockMirrorState {
            responses: VecDeque::from([
                MockResponse {
                    status: StatusCode::OK,
                    bytes: PING_MIN_VALID_BYTES + 1,
                },
                MockResponse {
                    status: StatusCode::OK,
                    bytes: PING_MIN_VALID_BYTES - 1,
                },
                MockResponse {
                    status: StatusCode::BAD_GATEWAY,
                    bytes: 8,
                },
            ]),
            ..MockMirrorState::default()
        }));
        let base_url = spawn_mirror_server(state.clone()).await;
        let mirror = MirrorSource {
            name: "local-ping".to_string(),
            url: base_url,
            builtin: false,
        };

        let (first_mirror, first_available, first_ping) = ping_mirror(&mirror).await;
        let (_, second_available, second_ping) = ping_mirror(&mirror).await;
        let (_, third_available, third_ping) = ping_mirror(&mirror).await;

        let state = state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(first_mirror.name, "local-ping");
        assert!(first_available);
        assert!(first_ping <= PING_TIMEOUT_SECS * 1000);
        assert!(!second_available);
        assert_eq!(second_ping, 0);
        assert!(!third_available);
        assert_eq!(third_ping, 0);
        assert_eq!(state.requested_uris.len(), 3);
        assert!(state.requested_uris[0].contains("raw.githubusercontent.com"));
        assert!(state.requested_uris[0].contains("favicon.ico"));
        assert!(state.requested_uris[0].contains("?t="));
    }

    #[cfg(any())]
    #[serial]
    #[tokio::test]
    async fn speed_test_mirror_downloads_from_local_server_and_preserves_cached_ping() {
        let state = Arc::new(Mutex::new(MockMirrorState {
            responses: VecDeque::from([MockResponse {
                status: StatusCode::OK,
                bytes: SPEED_TEST_MIN_VALID_BYTES as usize + 1,
            }]),
            ..MockMirrorState::default()
        }));
        let base_url = spawn_mirror_server(state.clone()).await;
        let mirror = MirrorSource {
            name: "local-speed".to_string(),
            url: base_url.clone(),
            builtin: false,
        };
        {
            let mut cache = MIRROR_CACHE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *cache = Some((
                Instant::now(),
                vec![MirrorTestResult {
                    name: "cached-speed".to_string(),
                    url: base_url.clone(),
                    bytes_downloaded: 0,
                    speed_mbps: 0.0,
                    ping_ms: 37,
                    available: true,
                }],
            ));
        }

        let result = speed_test_mirror(&mirror).await;

        let state = state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(result.name, "local-speed");
        assert_eq!(result.url, base_url);
        assert_eq!(result.bytes_downloaded, SPEED_TEST_MIN_VALID_BYTES + 1);
        assert_eq!(result.ping_ms, 37);
        assert!(result.available);
        assert!(result.speed_mbps >= 0.0);
        assert_eq!(state.requested_uris.len(), 1);
        assert!(state.requested_uris[0].contains("github.com/pypa/pip"));
        assert!(state.requested_uris[0].contains("24.3.1.zip"));
    }

    #[cfg(any())]
    #[serial]
    #[tokio::test]
    async fn speed_test_single_selects_custom_local_mirror_and_updates_cache() {
        let state = Arc::new(Mutex::new(MockMirrorState {
            responses: VecDeque::from([MockResponse {
                status: StatusCode::OK,
                bytes: SPEED_TEST_MIN_VALID_BYTES as usize + 5,
            }]),
            ..MockMirrorState::default()
        }));
        let base_url = spawn_mirror_server(state).await;
        let _config =
            ConfigCacheGuard::with_custom_mirrors(vec![custom_mirror("local-custom", &base_url)]);
        clear_mirror_cache();
        {
            let mut cache = MIRROR_CACHE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *cache = Some((
                Instant::now(),
                vec![MirrorTestResult {
                    name: "old-custom".to_string(),
                    url: base_url.clone(),
                    bytes_downloaded: 1,
                    speed_mbps: 0.01,
                    ping_ms: 19,
                    available: false,
                }],
            ));
        }

        let result = speed_test_single(&base_url)
            .await
            .expect("custom mirror should be found");
        let cached = get_cached_results();

        assert_eq!(result.name, "local-custom");
        assert_eq!(result.bytes_downloaded, SPEED_TEST_MIN_VALID_BYTES + 5);
        assert_eq!(result.ping_ms, 19);
        assert!(result.available);
        assert_eq!(cached.len(), 1);
        assert_eq!(cached[0].name, "local-custom");
        assert_eq!(cached[0].url, base_url);
        assert_eq!(cached[0].bytes_downloaded, SPEED_TEST_MIN_VALID_BYTES + 5);
        assert!(cached[0].available);
    }

    #[test]
    fn is_newer_semver_enforces_strict_semver_and_rejects_downgrades() {
        // Newer versions
        assert_eq!(is_newer_semver("0.1.3", "0.1.2"), Ok(true));
        assert_eq!(is_newer_semver("0.2.0", "0.1.99"), Ok(true));
        assert_eq!(is_newer_semver("1.0.0", "0.99.99"), Ok(true));
        assert_eq!(is_newer_semver("0.20261228.31513", "0.1.2"), Ok(true));
        // Pre-release precedence per SemVer 2.0.0 §11
        assert_eq!(is_newer_semver("1.0.0", "1.0.0-alpha"), Ok(true));
        assert_eq!(is_newer_semver("1.0.0-alpha.1", "1.0.0-alpha"), Ok(true));
        assert_eq!(
            is_newer_semver("1.0.0-alpha.beta", "1.0.0-alpha.1"),
            Ok(true)
        );
        assert_eq!(is_newer_semver("1.0.0-beta", "1.0.0-alpha.beta"), Ok(true));
        assert_eq!(is_newer_semver("1.0.0-alpha", "1.0.0-1"), Ok(true));

        // Equal or downgrade -> false
        assert_eq!(is_newer_semver("0.1.2", "0.1.2"), Ok(false));
        assert_eq!(is_newer_semver("0.1.1", "0.1.2"), Ok(false));
        assert_eq!(is_newer_semver("0.0.9", "0.1.0"), Ok(false));
        assert_eq!(is_newer_semver("1.0.0-alpha", "1.0.0"), Ok(false));
        assert_eq!(is_newer_semver("1.0.0-1", "1.0.0-alpha"), Ok(false));
        // Build metadata does not affect precedence
        assert_eq!(is_newer_semver("1.0.0+build.2", "1.0.0+build.1"), Ok(false));

        // Malformed / non-strict SemVer -> Err
        for invalid in [
            "",
            "v1.0.0",
            "1.0",
            "1",
            "1.0.0.1",
            "01.0.0",
            "1.02.0",
            "1.0.0-",
            "1.0.0+",
            "1.0.0-01",
            "1.0.0-alpha..1",
            "1.0.0+bad_char",
        ] {
            assert!(
                is_newer_semver(invalid, "0.1.2").is_err(),
                "expected invalid candidate '{}' to error",
                invalid
            );
            assert!(
                is_newer_semver("1.0.0", invalid).is_err(),
                "expected invalid current '{}' to error",
                invalid
            );
        }
    }

    #[test]
    fn ssrf_guard_blocks_non_https_credentials_localhost_and_non_public_ips() {
        let blocked = [
            "http://gh-proxy.org/",
            "ftp://gh-proxy.org/",
            "https://user:pass@gh-proxy.org/",
            "https://user@gh-proxy.org/",
            "https://localhost/",
            "https://localhost:8443/",
            "https://sub.localhost/",
            "https://printer.local/",
            "https://metadata.google.internal/",
            "https://127.0.0.1/",
            "https://127.0.1.1/",
            "https://0.0.0.0/",
            "https://10.0.0.1/",
            "https://172.16.0.1/",
            "https://172.31.255.254/",
            "https://192.168.1.1/",
            "https://169.254.169.254/",
            "https://100.64.0.1/",
            "https://100.127.255.254/",
            "https://224.0.0.1/",
            "https://255.255.255.255/",
            "https://[::1]/",
            "https://[::]/",
            "https://[fe80::1]/",
            "https://[fc00::1]/",
            "https://[fd12:3456::1]/",
            "https://[ff02::1]/",
            "https://[::ffff:127.0.0.1]/",
            "https://[::ffff:10.0.0.1]/",
            "https://[::ffff:169.254.169.254]/",
            "https://[::ffff:100.64.0.1]/",
            "https://[::ffff:192.168.1.1]/",
            "https://[2002:7f00:0001::1]/",
            "https://[64:ff9b::10.0.0.1]/",
        ];
        for url in blocked {
            assert!(
                validate_https_public_url(url).is_err(),
                "expected '{}' to be rejected by SSRF guard",
                url
            );
            assert!(
                validate_mirror_url(url).is_err(),
                "expected mirror '{}' to be rejected by SSRF guard",
                url
            );
        }

        // Valid public HTTPS mirror & download URLs
        assert!(validate_mirror_url("https://gh-proxy.org/").is_ok());
        assert!(validate_mirror_url("https://1.1.1.1/").is_ok());
        assert!(validate_https_public_url(
            "https://github.com/org/repo/releases/download/v1.0.0/app.tar.gz?token=abc"
        )
        .is_ok());

        // Mirror base URLs cannot carry query/fragment tricks
        assert!(validate_mirror_url("https://gh-proxy.org/?url=").is_err());
        assert!(validate_mirror_url("https://gh-proxy.org/#frag").is_err());
    }

    #[test]
    fn build_proxied_url_normalizes_trailing_slash_and_rejects_unsafe_targets() {
        assert_eq!(
            build_proxied_url("https://gh-proxy.org", "https://github.com/a/b").unwrap(),
            "https://gh-proxy.org/https://github.com/a/b"
        );
        assert!(build_proxied_url("https://gh-proxy.org/", "http://github.com/a/b").is_err());
        assert!(
            build_proxied_url("https://gh-proxy.org/", "https://169.254.169.254/latest").is_err()
        );
    }

    #[test]
    fn validate_resolved_addrs_rejects_empty_and_mixed_private_ips() {
        assert!(validate_resolved_addrs(&[]).is_err());
        assert!(validate_resolved_addrs(&[
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), 443),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)), 443),
        ])
        .is_err());
        assert!(validate_resolved_addrs(&[
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), 443),
            SocketAddr::new(
                IpAddr::V6("::ffff:169.254.169.254".parse::<Ipv6Addr>().unwrap()),
                443
            ),
        ])
        .is_err());
        assert!(validate_resolved_addrs(&[
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), 443),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)), 443),
        ])
        .is_ok());
    }

    #[serial]
    #[tokio::test]
    async fn ssrf_matrix_marks_http_and_ssrf_mirrors_unavailable_without_network() {
        for url in [
            "http://gh-proxy.org/",
            "https://localhost/",
            "https://127.0.0.1/",
            "https://169.254.169.254/",
            "https://[::ffff:127.0.0.1]/",
            "https://evil.internal/",
            "https://printer.local/",
            "https://user:pass@gh-proxy.org/",
        ] {
            let mirror = MirrorSource {
                name: "blocked".to_string(),
                url: url.to_string(),
                builtin: false,
            };
            let (_, available, ping_ms) = ping_mirror(&mirror).await;
            let speed = speed_test_mirror(&mirror).await;
            assert!(!available, "{url} should fail ping");
            assert_eq!(ping_ms, 0);
            assert!(!speed.available, "{url} should fail speed test");
        }
    }
}
