use once_cell::sync::Lazy;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::pty_manager::PtyManager;
use crate::types::{
    AuthRateLimiter, ConnectedClient, GlobalConfig, NonceCache, ShareState, TerminalState,
    WorkspaceConfig,
};

pub(crate) const MCP_SERVER_PORT: u16 = 42819;
pub(crate) static MCP_ACTIVE_PORT: AtomicU16 = AtomicU16::new(MCP_SERVER_PORT);

// PTY Manager 全局实例
pub(crate) static PTY_MANAGER: Lazy<Mutex<PtyManager>> =
    Lazy::new(|| Mutex::new(PtyManager::new()));

// 多窗口 workspace 绑定：window_label -> workspace_path
pub(crate) static WINDOW_WORKSPACES: Lazy<Mutex<HashMap<String, String>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

// 多窗口 worktree 锁定：(workspace_path, worktree_name) -> window_label
// 同一 worktree 只能被一个窗口独占选中
pub(crate) static WORKTREE_LOCKS: Lazy<Mutex<HashMap<(String, String), String>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

// Worktree 生命周期串行锁：每个 workspace 一把锁，串行化该 workspace 的
// create / archive / delete / restore / add_project / deploy 操作，防止并发竞态
// 破坏 workspace 配置文件、mapping.json 和 git worktree 注册状态。
pub(crate) static WORKTREE_LIFECYCLE_LOCKS: Lazy<
    Mutex<HashMap<String, std::sync::Arc<Mutex<()>>>>,
> = Lazy::new(|| Mutex::new(HashMap::new()));

/// 获取指定 workspace 的生命周期锁句柄。调用方需对返回的 Arc 调用 `.lock()` 并持有 guard
/// 到整个生命周期操作结束，从而串行化同一 workspace 的 worktree 增删改。
pub(crate) fn workspace_lifecycle_lock(workspace_path: &str) -> std::sync::Arc<Mutex<()>> {
    WORKTREE_LIFECYCLE_LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .entry(workspace_path.to_string())
        .or_insert_with(|| std::sync::Arc::new(Mutex::new(())))
        .clone()
}

/// 生命周期锁的最长等待时间。超过后放弃并向用户报错，而不是无限期阻塞
/// （例如某个卡住的 git 子进程仍持有兄弟操作的锁时，restore 不应永远显示“恢复中”）。
pub(crate) const LIFECYCLE_LOCK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// 带超时地获取 workspace 生命周期锁：每 50ms 轮询一次 `try_lock`，超时返回用户可读的中文错误。
/// 中毒的锁视为可用（上一个持有者 panic 不应永久锁死该 workspace）。
pub(crate) fn lock_lifecycle_with_timeout(
    lock: &std::sync::Arc<Mutex<()>>,
    timeout: std::time::Duration,
) -> Result<std::sync::MutexGuard<'_, ()>, String> {
    const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(50);
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match lock.try_lock() {
            Ok(guard) => return Ok(guard),
            Err(std::sync::TryLockError::Poisoned(poisoned)) => return Ok(poisoned.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => {}
        }
        if std::time::Instant::now() >= deadline {
            return Err(
                "另一个 Worktree 操作正在进行中（创建/归档/恢复/删除），请稍后重试".to_string(),
            );
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

// ==================== 分享状态 ====================

pub(crate) static SHARE_STATE: Lazy<Mutex<ShareState>> =
    Lazy::new(|| Mutex::new(ShareState::default()));

// 已认证的 session 集合
pub(crate) static AUTHENTICATED_SESSIONS: Lazy<Mutex<std::collections::HashSet<String>>> =
    Lazy::new(|| Mutex::new(std::collections::HashSet::new()));

#[derive(Clone, Copy, Debug)]
pub(crate) struct SessionTiming {
    pub(crate) created_at: std::time::Instant,
    pub(crate) last_active: std::time::Instant,
}

/// Absolute maximum lifetime of an authenticated sharing session (24 hours).
pub(crate) const SESSION_ABSOLUTE_TTL: std::time::Duration =
    std::time::Duration::from_secs(24 * 60 * 60);
/// Maximum idle lifetime of an authenticated sharing session (4 hours).
pub(crate) const SESSION_IDLE_TTL: std::time::Duration =
    std::time::Duration::from_secs(4 * 60 * 60);
/// Maximum number of active sharing sessions retained simultaneously.
pub(crate) const MAX_ACTIVE_SESSIONS: usize = 1024;
/// Interval between periodic security-cache sweeps.
const SECURITY_CACHE_PRUNE_INTERVAL: Duration = Duration::from_secs(30);
/// Also trigger periodic cache sweeps every N auth/session checks to bound growth under burst load.
const SECURITY_CACHE_PRUNE_OPS: usize = 32;

// 会话创建与最近活跃时间戳（用于绝对过期与空闲过期校验）
pub(crate) static SESSION_METADATA: Lazy<Mutex<HashMap<String, SessionTiming>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

// 已连接的客户端追踪
pub(crate) static CONNECTED_CLIENTS: Lazy<Mutex<HashMap<String, ConnectedClient>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

static LAST_SECURITY_PRUNE: Lazy<Mutex<Instant>> = Lazy::new(|| Mutex::new(Instant::now()));
static SECURITY_PRUNE_OPS: AtomicUsize = AtomicUsize::new(0);

/// Redact a bearer session ID before writing it to logs.
pub(crate) fn redact_session_id(sid: &str) -> String {
    let mut chars = sid.chars();
    let prefix: String = chars.by_ref().take(8).collect();
    if chars.next().is_some() {
        format!("{}...", prefix)
    } else {
        "***".to_string()
    }
}

/// Remove all expired sessions from `SESSION_METADATA`, `AUTHENTICATED_SESSIONS`, and
/// `CONNECTED_CLIENTS` (acquiring one lock at a time to preserve lock-order safety).
pub(crate) fn prune_expired_sessions() -> usize {
    let now = Instant::now();
    let expired: Vec<String> = {
        let mut meta = SESSION_METADATA
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut removed = Vec::new();
        meta.retain(|sid, timing| {
            let is_expired = now.duration_since(timing.created_at) >= SESSION_ABSOLUTE_TTL
                || now.duration_since(timing.last_active) >= SESSION_IDLE_TTL;
            if is_expired {
                removed.push(sid.clone());
                false
            } else {
                true
            }
        });
        removed
    };

    if !expired.is_empty() {
        {
            let mut sessions = AUTHENTICATED_SESSIONS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for sid in &expired {
                sessions.remove(sid);
            }
        }
        if let Ok(mut clients) = CONNECTED_CLIENTS.lock() {
            for sid in &expired {
                clients.remove(sid);
            }
        }
    }

    expired.len()
}

/// Enforce an upper bound (`max_sessions`) on active tracked sessions by evicting the oldest-active
/// entries once expired sessions have already been pruned.
fn enforce_session_capacity_with_limit(max_sessions: usize) {
    let evicted: Vec<String> = {
        let mut meta = SESSION_METADATA
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if meta.len() < max_sessions {
            return;
        }
        let target_keep = max_sessions.saturating_sub(1);
        let to_remove = meta.len().saturating_sub(target_keep);
        let mut entries: Vec<(String, Instant)> = meta
            .iter()
            .map(|(sid, timing)| (sid.clone(), timing.last_active))
            .collect();
        entries.sort_by_key(|(_, last_active)| *last_active);
        let evicted: Vec<String> = entries
            .into_iter()
            .take(to_remove)
            .map(|(sid, _)| sid)
            .collect();
        for sid in &evicted {
            meta.remove(sid);
        }
        evicted
    };

    if !evicted.is_empty() {
        {
            let mut sessions = AUTHENTICATED_SESSIONS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for sid in &evicted {
                sessions.remove(sid);
            }
        }
        if let Ok(mut clients) = CONNECTED_CLIENTS.lock() {
            for sid in &evicted {
                clients.remove(sid);
            }
        }
    }
}

/// Immediately prune expired entries from `SESSION_METADATA`/`AUTHENTICATED_SESSIONS`,
/// `AUTH_RATE_LIMITER`, and `NONCE_CACHE`.
pub(crate) fn prune_security_caches_now() {
    prune_expired_sessions();
    if let Ok(mut limiter) = AUTH_RATE_LIMITER.lock() {
        limiter.cleanup();
    }
    if let Ok(mut cache) = NONCE_CACHE.lock() {
        cache.cleanup();
    }
    if let Ok(mut last) = LAST_SECURITY_PRUNE.lock() {
        *last = Instant::now();
    }
}

/// Periodically prune expired entries across auth/session caches without blocking every fast path.
pub(crate) fn maybe_prune_security_caches() {
    let op = SECURITY_PRUNE_OPS.fetch_add(1, Ordering::Relaxed);
    let interval_elapsed = LAST_SECURITY_PRUNE
        .lock()
        .map(|last| last.elapsed() >= SECURITY_CACHE_PRUNE_INTERVAL)
        .unwrap_or(false);
    if op.is_multiple_of(SECURITY_CACHE_PRUNE_OPS) || interval_elapsed {
        prune_security_caches_now();
    }
}

/// Check and record an authentication attempt against `AUTH_RATE_LIMITER`, periodically pruning
/// expired per-IP buckets so spoofed/rotating IPs cannot accumulate unbounded state.
pub(crate) fn check_auth_rate_limit(ip: &str) -> bool {
    let op = SECURITY_PRUNE_OPS.fetch_add(1, Ordering::Relaxed);
    let interval_elapsed = LAST_SECURITY_PRUNE
        .lock()
        .map(|last| last.elapsed() >= SECURITY_CACHE_PRUNE_INTERVAL)
        .unwrap_or(false);
    let should_prune = op.is_multiple_of(SECURITY_CACHE_PRUNE_OPS) || interval_elapsed;

    let allowed = AUTH_RATE_LIMITER
        .lock()
        .map(|mut limiter| {
            if should_prune {
                limiter.cleanup();
            }
            limiter.check_and_record(ip)
        })
        .unwrap_or(false);

    if should_prune {
        if let Ok(mut cache) = NONCE_CACHE.lock() {
            cache.cleanup();
        }
        prune_expired_sessions();
        if let Ok(mut last) = LAST_SECURITY_PRUNE.lock() {
            *last = Instant::now();
        }
    }

    allowed
}

/// Generate a challenge nonce while pruning expired nonces first so unverified challenges do not
/// accumulate unbounded memory.
pub(crate) fn generate_auth_nonce() -> Result<String, String> {
    let mut cache = NONCE_CACHE
        .lock()
        .map_err(|_| "Internal error".to_string())?;
    cache.cleanup();
    cache.generate()
}

/// Register a newly authenticated session in both the active session set and TTL tracker.
pub(crate) fn register_authenticated_session(sid: &str) {
    prune_expired_sessions();
    enforce_session_capacity_with_limit(MAX_ACTIVE_SESSIONS);

    let now = std::time::Instant::now();
    {
        let mut sessions = AUTHENTICATED_SESSIONS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        sessions.insert(sid.to_string());
    }
    {
        let mut meta = SESSION_METADATA
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        meta.insert(
            sid.to_string(),
            SessionTiming {
                created_at: now,
                last_active: now,
            },
        );
    }
}

/// Remove a single session from active sessions and TTL metadata.
pub(crate) fn revoke_authenticated_session(sid: &str) -> bool {
    let removed = {
        let mut sessions = AUTHENTICATED_SESSIONS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        sessions.remove(sid)
    };
    {
        let mut meta = SESSION_METADATA
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        meta.remove(sid);
    }
    removed
}

/// Clear all authenticated sessions and TTL metadata. Returns the number cleared.
pub(crate) fn clear_authenticated_sessions() -> usize {
    let count = {
        let mut sessions = AUTHENTICATED_SESSIONS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let len = sessions.len();
        sessions.clear();
        len
    };
    {
        let mut meta = SESSION_METADATA
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        meta.clear();
    }
    count
}

/// Check whether `sid` is authenticated and within both absolute and idle TTLs.
/// Expired sessions are evicted immediately; valid sessions have `last_active` refreshed.
pub(crate) fn validate_and_touch_session(sid: &str) -> bool {
    let in_set = {
        let sessions = AUTHENTICATED_SESSIONS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        sessions.contains(sid)
    };
    if !in_set {
        return false;
    }

    let now = std::time::Instant::now();
    let expired = {
        let mut meta = SESSION_METADATA
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(timing) = meta.get_mut(sid) {
            if now.duration_since(timing.created_at) >= SESSION_ABSOLUTE_TTL
                || now.duration_since(timing.last_active) >= SESSION_IDLE_TTL
            {
                meta.remove(sid);
                true
            } else {
                timing.last_active = now;
                false
            }
        } else {
            false
        }
    };

    if expired {
        {
            let mut sessions = AUTHENTICATED_SESSIONS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            sessions.remove(sid);
        }
        if let Ok(mut clients) = CONNECTED_CLIENTS.lock() {
            clients.remove(sid);
        }
        return false;
    }

    maybe_prune_security_caches();
    true
}
pub(crate) static TOKIO_RT: Lazy<tokio::runtime::Runtime> = Lazy::new(|| {
    tokio::runtime::Runtime::new().expect("Failed to create tokio runtime for sharing")
});

// Broadcast channel for lock state changes (WebSocket push)
// Increased capacity from 64 to 256 to reduce message lag and drops
pub(crate) static LOCK_BROADCAST: Lazy<tokio::sync::broadcast::Sender<String>> = Lazy::new(|| {
    let (tx, _) = tokio::sync::broadcast::channel(256);
    tx
});

// Broadcast channel for terminal state changes (WebSocket push)
// Increased capacity from 64 to 256 to reduce message lag and drops
pub(crate) static TERMINAL_STATE_BROADCAST: Lazy<tokio::sync::broadcast::Sender<String>> =
    Lazy::new(|| {
        let (tx, _) = tokio::sync::broadcast::channel(256);
        tx
    });

// Terminal state cache: (workspace_path, worktree_name) -> TerminalState
pub(crate) static TERMINAL_STATES: Lazy<Mutex<HashMap<(String, String), TerminalState>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

// Global AppHandle for emitting events from anywhere
pub(crate) static APP_HANDLE: Lazy<Mutex<Option<tauri::AppHandle>>> =
    Lazy::new(|| Mutex::new(None));

/// Borrow the global `AppHandle` without cloning it.
///
/// Windows stability rule (tauri-apps/tauri#15408): on Windows tao keeps the event-loop
/// runner in a non-atomic `Rc` that lives inside every `AppHandle` / `Window` / `Webview`.
/// Cloning or dropping such a handle on a non-main thread races the main thread's refcount
/// updates and has produced ILLEGAL_INSTRUCTION / ACCESS_VIOLATION crashes in production.
/// Worker threads, tokio tasks and HTTP handlers must therefore never do
/// `APP_HANDLE.lock()...clone()`; they borrow through this helper instead. Emitting through
/// `&AppHandle` is safe: the emit path only posts messages through the thread-safe
/// `EventLoopProxy`. Never hold the returned borrow across an `.await` or a blocking
/// main-thread round-trip (window creation etc.).
///
/// TODO(tauri>=2.12): re-evaluate once tauri-apps/tauri#15411 ships upstream.
pub(crate) fn with_app_handle<R>(f: impl FnOnce(&tauri::AppHandle) -> R) -> Option<R> {
    APP_HANDLE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .map(f)
}

/// Run `f` on the UI thread and wait for the result.
///
/// Must be called from a worker/tokio thread. On the main thread `run_on_main_thread`
/// runs `f` inline while `APP_HANDLE` is still locked.
/// Keep `f` short: window create/destroy/devtools only — never git or disk I/O.
pub(crate) fn run_on_main_thread_blocking<T, F>(f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::channel();
    let posted = with_app_handle(|handle| {
        handle.run_on_main_thread(move || {
            let _ = tx.send(f());
        })
    });
    match posted {
        Some(Ok(())) => rx
            .recv()
            .map_err(|_| "main thread did not return a result".to_string()),
        Some(Err(e)) => Err(format!("failed to post to main thread: {e}")),
        None => Err("App handle unavailable".to_string()),
    }
}

// Auth rate limiter
pub(crate) static AUTH_RATE_LIMITER: Lazy<Mutex<AuthRateLimiter>> =
    Lazy::new(|| Mutex::new(AuthRateLimiter::new()));

// Nonce cache for challenge-response authentication
pub(crate) static NONCE_CACHE: Lazy<Mutex<NonceCache>> =
    Lazy::new(|| Mutex::new(NonceCache::new()));

// Broadcast channel for voice events (WebSocket push to browser clients)
pub(crate) static VOICE_BROADCAST: Lazy<tokio::sync::broadcast::Sender<String>> = Lazy::new(|| {
    let (tx, _) = tokio::sync::broadcast::channel(64);
    tx
});

// Broadcast channel for per-client notifications (kick events, etc.)
// Messages are JSON strings with a "session_id" field for filtering.
pub(crate) static CLIENT_NOTIFICATION_BROADCAST: Lazy<tokio::sync::broadcast::Sender<String>> =
    Lazy::new(|| {
        let (tx, _) = tokio::sync::broadcast::channel(64);
        tx
    });

// ==================== 全局配置缓存 ====================

pub(crate) static GLOBAL_CONFIG_CACHE: Lazy<Mutex<Option<GlobalConfig>>> =
    Lazy::new(|| Mutex::new(None));
pub(crate) static WORKSPACE_CONFIG_CACHE: Lazy<Mutex<Option<(String, WorkspaceConfig)>>> =
    Lazy::new(|| Mutex::new(None));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{ConnectedClient, TerminalState, WorkspaceConfig};
    use serial_test::serial;
    use std::path::PathBuf;
    use std::time::Duration;

    struct NamedTestLock {
        path: PathBuf,
    }

    impl NamedTestLock {
        fn acquire(name: &str) -> Self {
            let path = std::env::temp_dir().join(name);
            loop {
                match std::fs::create_dir(&path) {
                    Ok(()) => return Self { path },
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(err) => panic!("failed to acquire state test lock {:?}: {}", path, err),
                }
            }
        }
    }

    impl Drop for NamedTestLock {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir(&self.path);
        }
    }

    struct StateGuard {
        _command_lock: NamedTestLock,
        _config_lock: NamedTestLock,
        previous_windows: HashMap<String, String>,
        previous_worktree_locks: HashMap<(String, String), String>,
        previous_terminal_states: HashMap<(String, String), TerminalState>,
        previous_app_handle: Option<tauri::AppHandle>,
        previous_global_config: Option<GlobalConfig>,
        previous_workspace_config: Option<(String, WorkspaceConfig)>,
    }

    impl StateGuard {
        fn isolated() -> Self {
            let command_lock = NamedTestLock::acquire("worktree-manager-command-test-global-lock");
            let config_lock = NamedTestLock::acquire("worktree-manager-global-config-cache.lock");

            let previous_windows = std::mem::take(
                &mut *WINDOW_WORKSPACES
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
            );
            let previous_worktree_locks = std::mem::take(
                &mut *WORKTREE_LOCKS
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
            );
            let previous_terminal_states = std::mem::take(
                &mut *TERMINAL_STATES
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
            );
            let previous_app_handle = APP_HANDLE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            let previous_global_config = std::mem::take(
                &mut *GLOBAL_CONFIG_CACHE
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
            );
            let previous_workspace_config = std::mem::take(
                &mut *WORKSPACE_CONFIG_CACHE
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
            );

            Self {
                _command_lock: command_lock,
                _config_lock: config_lock,
                previous_windows,
                previous_worktree_locks,
                previous_terminal_states,
                previous_app_handle,
                previous_global_config,
                previous_workspace_config,
            }
        }
    }

    impl Drop for StateGuard {
        fn drop(&mut self) {
            *WORKSPACE_CONFIG_CACHE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                self.previous_workspace_config.take();
            *GLOBAL_CONFIG_CACHE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                self.previous_global_config.take();
            *APP_HANDLE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = self.previous_app_handle.take();
            *TERMINAL_STATES
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                std::mem::take(&mut self.previous_terminal_states);
            *WORKTREE_LOCKS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                std::mem::take(&mut self.previous_worktree_locks);
            *WINDOW_WORKSPACES
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                std::mem::take(&mut self.previous_windows);
        }
    }

    #[serial]
    #[test]
    fn global_maps_and_config_caches_store_and_return_exact_values() {
        let _guard = StateGuard::isolated();

        WINDOW_WORKSPACES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert("window-a".to_string(), "/workspace/a".to_string());
        WORKTREE_LOCKS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(
                ("/workspace/a".to_string(), "feature-a".to_string()),
                "window-a".to_string(),
            );
        TERMINAL_STATES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(
                ("/workspace/a".to_string(), "feature-a".to_string()),
                TerminalState {
                    activated_terminals: vec!["shell".to_string()],
                    active_terminal_tab: Some("shell".to_string()),
                    terminal_visible: true,
                    client_id: Some("client-a".to_string()),
                    session_id: Some("pty-a".to_string()),
                },
            );
        let mut global = GlobalConfig::default();
        global.current_workspace = Some("/workspace/a".to_string());
        *GLOBAL_CONFIG_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(global);
        *WORKSPACE_CONFIG_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((
            "/workspace/a".to_string(),
            WorkspaceConfig {
                name: "Workspace A".to_string(),
                ..WorkspaceConfig::default()
            },
        ));

        assert_eq!(
            WINDOW_WORKSPACES
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get("window-a"),
            Some(&"/workspace/a".to_string())
        );
        assert_eq!(
            WORKTREE_LOCKS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(&("/workspace/a".to_string(), "feature-a".to_string())),
            Some(&"window-a".to_string())
        );
        assert_eq!(
            TERMINAL_STATES
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(&("/workspace/a".to_string(), "feature-a".to_string()))
                .expect("terminal state")
                .session_id
                .as_deref(),
            Some("pty-a")
        );
        {
            let mut sessions = AUTHENTICATED_SESSIONS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let had_session = sessions.insert("state-test-session-a".to_string());
            assert!(sessions.contains("state-test-session-a"));
            if !had_session {
                sessions.remove("state-test-session-a");
            }
        }
        {
            let mut clients = CONNECTED_CLIENTS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let previous = clients.insert(
                "state-test-session-a".to_string(),
                ConnectedClient {
                    session_id: "state-test-session-a".to_string(),
                    ip: "127.0.0.1".to_string(),
                    user_agent: "unit-test".to_string(),
                    authenticated_at: "2026-06-11T00:00:00Z".to_string(),
                    last_active: "2026-06-11T00:01:00Z".to_string(),
                    ws_connected: true,
                },
            );
            assert!(
                clients
                    .get("state-test-session-a")
                    .expect("connected client")
                    .ws_connected
            );
            match previous {
                Some(client) => {
                    clients.insert("state-test-session-a".to_string(), client);
                }
                None => {
                    clients.remove("state-test-session-a");
                }
            }
        }
        assert_eq!(
            GLOBAL_CONFIG_CACHE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .as_ref()
                .and_then(|config| config.current_workspace.as_deref()),
            Some("/workspace/a")
        );
        assert_eq!(
            WORKSPACE_CONFIG_CACHE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .as_ref()
                .map(|(_, config)| config.name.as_str()),
            Some("Workspace A")
        );
    }

    #[serial]
    #[test]
    fn share_auth_nonce_runtime_and_broadcast_state_are_accessible() {
        let _guard = StateGuard::isolated();
        let (shutdown_tx, _) = tokio::sync::watch::channel(false);
        {
            let mut share = SHARE_STATE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut previous = std::mem::take(&mut *share);
            share.active = true;
            share.workspace_path = Some("/workspace/a".to_string());
            share.port = 42819;
            share.auth_key = Some(vec![1; 32]);
            share.auth_salt = Some(vec![2; 16]);
            share.shutdown_tx = Some(shutdown_tx);
            share.ngrok_url = Some("https://example.ngrok-free.app".to_string());
            assert!(share.active);
            assert_eq!(share.workspace_path.as_deref(), Some("/workspace/a"));
            assert_eq!(share.port, 42819);
            assert_eq!(share.auth_key.as_ref().map(Vec::len), Some(32));
            assert_eq!(share.auth_salt.as_ref().map(Vec::len), Some(16));
            assert!(share.shutdown_tx.is_some());
            assert_eq!(
                share.ngrok_url.as_deref(),
                Some("https://example.ngrok-free.app")
            );
            *share = std::mem::take(&mut previous);
        }

        {
            let mut limiter = AUTH_RATE_LIMITER
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut previous = std::mem::replace(&mut *limiter, AuthRateLimiter::new());
            for attempt in 1..=6 {
                assert_eq!(limiter.check_and_record("127.0.0.1"), attempt <= 5);
            }
            *limiter = std::mem::replace(&mut previous, AuthRateLimiter::new());
        }

        {
            let mut cache = NONCE_CACHE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut previous = std::mem::replace(&mut *cache, NonceCache::new());
            let nonce = cache.generate().expect("generate nonce");
            let consumed = cache.consume(&nonce);
            assert_eq!(consumed.as_ref().map(Vec::len), Some(32));
            *cache = std::mem::replace(&mut previous, NonceCache::new());
        }

        let runtime_value = TOKIO_RT.block_on(async { 42_u8 });
        assert_eq!(runtime_value, 42);
        assert_eq!(
            PTY_MANAGER
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .session_count(),
            0
        );

        let mut lock_rx = LOCK_BROADCAST.subscribe();
        let mut terminal_rx = TERMINAL_STATE_BROADCAST.subscribe();
        let mut voice_rx = VOICE_BROADCAST.subscribe();
        let mut client_rx = CLIENT_NOTIFICATION_BROADCAST.subscribe();

        assert_eq!(LOCK_BROADCAST.send("lock".to_string()).unwrap(), 1);
        assert_eq!(
            TERMINAL_STATE_BROADCAST
                .send("terminal".to_string())
                .unwrap(),
            1
        );
        assert_eq!(VOICE_BROADCAST.send("voice".to_string()).unwrap(), 1);
        assert_eq!(
            CLIENT_NOTIFICATION_BROADCAST
                .send("{\"session_id\":\"session-a\"}".to_string())
                .unwrap(),
            1
        );

        assert_eq!(lock_rx.try_recv().unwrap(), "lock");
        assert_eq!(terminal_rx.try_recv().unwrap(), "terminal");
        assert_eq!(voice_rx.try_recv().unwrap(), "voice");
        assert_eq!(
            client_rx.try_recv().unwrap(),
            "{\"session_id\":\"session-a\"}"
        );
    }

    #[serial]
    #[test]
    fn lifecycle_lock_is_per_workspace_same_handle_and_distinct_across_workspaces() {
        // 同一 workspace 必须返回指向同一把锁的句柄（两个调用者会互斥），
        // 不同 workspace 必须是不同的锁（彼此不阻塞）。
        let a1 = workspace_lifecycle_lock("/workspace/a");
        let a2 = workspace_lifecycle_lock("/workspace/a");
        let b = workspace_lifecycle_lock("/workspace/b");

        assert!(
            std::sync::Arc::ptr_eq(&a1, &a2),
            "same workspace must share one lock"
        );
        assert!(
            !std::sync::Arc::ptr_eq(&a1, &b),
            "different workspaces must have distinct locks"
        );

        // 不同 workspace 的锁不互斥：持有 a 的锁时仍能拿到 b 的锁。
        let _a_guard = a1.lock().unwrap_or_else(|p| p.into_inner());
        assert!(
            b.try_lock().is_ok(),
            "holding workspace A lock must not block workspace B"
        );
    }

    #[serial]
    #[test]
    fn lifecycle_lock_with_timeout_fails_fast_while_held_and_succeeds_after_release() {
        use std::sync::Arc;

        let lock = workspace_lifecycle_lock("/workspace/lock-timeout-test");
        let (held_tx, held_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let holder = {
            let lock = Arc::clone(&lock);
            std::thread::spawn(move || {
                let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());
                held_tx.send(()).expect("signal held");
                release_rx.recv().expect("wait for release");
            })
        };
        held_rx.recv().expect("holder acquired the lock");

        // 锁被占用：300ms 后必须超时并返回用户可读的错误，而不是一直阻塞。
        let started = std::time::Instant::now();
        let err = match lock_lifecycle_with_timeout(&lock, Duration::from_millis(300)) {
            Ok(_) => panic!("must not acquire a held lock"),
            Err(err) => err,
        };
        assert_eq!(
            err,
            "另一个 Worktree 操作正在进行中（创建/归档/恢复/删除），请稍后重试"
        );
        assert!(
            started.elapsed() >= Duration::from_millis(300),
            "returned too early: {:?}",
            started.elapsed()
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "returned too late: {:?}",
            started.elapsed()
        );

        // 释放后必须能立即拿到锁。
        release_tx.send(()).expect("release holder");
        holder.join().expect("holder thread");
        let guard = lock_lifecycle_with_timeout(&lock, Duration::from_millis(300))
            .expect("lock acquired after release");
        drop(guard);
    }

    #[serial]
    #[test]
    fn lifecycle_lock_serializes_concurrent_critical_sections() {
        // 证明：多个线程在同一 workspace 锁下对共享计数器做 read-modify-write，
        // 串行化后不丢更新（这正是修复要解决的配置文件 lost-update 竞态的缩影）。
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let workspace = "/workspace/race-test";
        let counter = Arc::new(AtomicUsize::new(0));
        let max_seen = Arc::new(AtomicUsize::new(0));
        let in_section = Arc::new(AtomicUsize::new(0));

        let mut handles = Vec::new();
        for _ in 0..8 {
            let counter = counter.clone();
            let max_seen = max_seen.clone();
            let in_section = in_section.clone();
            handles.push(std::thread::spawn(move || {
                for _ in 0..50 {
                    let lock = workspace_lifecycle_lock(workspace);
                    let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());
                    // 进入临界区的并发数必须始终为 1（证明真正串行）。
                    let now = in_section.fetch_add(1, Ordering::SeqCst) + 1;
                    max_seen.fetch_max(now, Ordering::SeqCst);
                    // 非原子的 read-modify-write，无锁会丢更新。
                    let v = counter.load(Ordering::Relaxed);
                    std::thread::yield_now();
                    counter.store(v + 1, Ordering::Relaxed);
                    in_section.fetch_sub(1, Ordering::SeqCst);
                }
            }));
        }
        for h in handles {
            h.join().expect("thread panicked");
        }

        assert_eq!(
            counter.load(Ordering::Relaxed),
            8 * 50,
            "lost update: lock did not serialize critical sections"
        );
        assert_eq!(
            max_seen.load(Ordering::SeqCst),
            1,
            "more than one thread was in the critical section at once"
        );
    }

    #[serial]
    #[test]
    fn prune_expired_sessions_evicts_expired_entries_and_bounds_capacity() {
        let _guard = StateGuard::isolated();
        let prev_sessions = std::mem::take(
            &mut *AUTHENTICATED_SESSIONS
                .lock()
                .unwrap_or_else(|p| p.into_inner()),
        );
        let prev_meta =
            std::mem::take(&mut *SESSION_METADATA.lock().unwrap_or_else(|p| p.into_inner()));
        let prev_clients =
            std::mem::take(&mut *CONNECTED_CLIENTS.lock().unwrap_or_else(|p| p.into_inner()));

        register_authenticated_session("expired-idle");
        register_authenticated_session("active-session");
        {
            let mut clients = CONNECTED_CLIENTS.lock().unwrap();
            for sid in ["expired-idle", "active-session"] {
                clients.insert(
                    sid.to_string(),
                    ConnectedClient {
                        session_id: sid.to_string(),
                        ip: "127.0.0.1".to_string(),
                        user_agent: "test".to_string(),
                        authenticated_at: "2026-06-11T00:00:00Z".to_string(),
                        last_active: "2026-06-11T00:00:00Z".to_string(),
                        ws_connected: false,
                    },
                );
            }
        }
        {
            let mut meta = SESSION_METADATA.lock().unwrap();
            meta.get_mut("expired-idle").unwrap().last_active =
                Instant::now() - SESSION_IDLE_TTL - Duration::from_secs(1);
        }

        let pruned = prune_expired_sessions();
        assert_eq!(pruned, 1);
        assert!(!AUTHENTICATED_SESSIONS
            .lock()
            .unwrap()
            .contains("expired-idle"));
        assert!(!CONNECTED_CLIENTS
            .lock()
            .unwrap()
            .contains_key("expired-idle"));
        assert!(AUTHENTICATED_SESSIONS
            .lock()
            .unwrap()
            .contains("active-session"));

        // Capacity enforcement evicts oldest session when over limit
        register_authenticated_session("newer-session");
        {
            let mut meta = SESSION_METADATA.lock().unwrap();
            meta.get_mut("active-session").unwrap().last_active =
                Instant::now() - Duration::from_secs(10);
        }
        enforce_session_capacity_with_limit(2);
        assert!(!AUTHENTICATED_SESSIONS
            .lock()
            .unwrap()
            .contains("active-session"));
        assert!(AUTHENTICATED_SESSIONS
            .lock()
            .unwrap()
            .contains("newer-session"));

        *AUTHENTICATED_SESSIONS.lock().unwrap() = prev_sessions;
        *SESSION_METADATA.lock().unwrap() = prev_meta;
        *CONNECTED_CLIENTS.lock().unwrap() = prev_clients;
    }

    #[serial]
    #[test]
    fn prune_security_caches_prunes_nonces_and_rate_limiter_on_call() {
        let _guard = StateGuard::isolated();
        let prev_limiter = std::mem::replace(
            &mut *AUTH_RATE_LIMITER.lock().unwrap(),
            AuthRateLimiter::new(),
        );
        let prev_nonces = std::mem::replace(&mut *NONCE_CACHE.lock().unwrap(), NonceCache::new());

        let nonce = generate_auth_nonce().expect("generate nonce");
        assert!(NONCE_CACHE.lock().unwrap().consume(&nonce).is_some());
        assert!(check_auth_rate_limit("203.0.113.10"));
        prune_security_caches_now();

        *AUTH_RATE_LIMITER.lock().unwrap() = prev_limiter;
        *NONCE_CACHE.lock().unwrap() = prev_nonces;
    }
}
