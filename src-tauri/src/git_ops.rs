use git2::{Repository, StatusOptions};
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

use crate::config::get_effective_ipc_timeout_seconds;
use crate::utils::{
    canonical_repo_key, git_cancel_generation, git_command, git_command_in, is_git_cancelled_since,
    mask_url_credentials, request_git_cancel, run_command_with_timeout_opts,
    run_command_with_timeout_quiet, run_git_logged, truncate_log_text, validate_git_ref_name,
    validate_relative_normal_path, GIT_CANCELLED, GIT_CANCEL_POLL,
};
fn is_cancelled_error(err: &str) -> bool {
    err == GIT_CANCELLED
}

// ==================== Per-Worktree FIFO Queue & Common-Dir Fetch Gate ====================
//
// Strict lock hierarchy — NEVER invert, NEVER nest two blocking worktree queues:
// 1. `WORKTREE_QUEUES` map mutex (short lookup/insert, released immediately)
// 2. Per-worktree `WorktreeQueue` FIFO slot (held across an entire mutating git operation,
//    including mandatory branch restoration in merge flows)
// 3. `FETCH_GATES` map mutex (short lookup/insert, released immediately)
// 4. Per-common-dir `FetchGate` FIFO slot (held only around `git fetch`)
//
// Cross-worktree best-effort updates (e.g. `sync_local_target_branch`) MUST use
// non-blocking `try_acquire_worktree_git_queue` so deadlock is impossible.

struct FifoSlotState {
    active: bool,
    active_label: Option<String>,
    waiters: VecDeque<u64>,
    next_ticket: u64,
}

impl FifoSlotState {
    fn new() -> Self {
        Self {
            active: false,
            active_label: None,
            waiters: VecDeque::new(),
            next_ticket: 1,
        }
    }
}

struct FifoSlot {
    state: Mutex<FifoSlotState>,
    cv: Condvar,
}

impl FifoSlot {
    fn new() -> Self {
        Self {
            state: Mutex::new(FifoSlotState::new()),
            cv: Condvar::new(),
        }
    }
}

struct WaiterTicket<'a> {
    slot: &'a FifoSlot,
    ticket: u64,
    acquired: bool,
}

impl Drop for WaiterTicket<'_> {
    fn drop(&mut self) {
        if !self.acquired {
            let mut state = self
                .slot
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(pos) = state.waiters.iter().position(|t| *t == self.ticket) {
                state.waiters.remove(pos);
                self.slot.cv.notify_all();
            }
        }
    }
}

pub(crate) struct WorktreeGitGuard {
    slot: Arc<FifoSlot>,
    cancel_gen: u64,
}

impl WorktreeGitGuard {
    fn cancel_gen(&self) -> u64 {
        self.cancel_gen
    }
}

impl Drop for WorktreeGitGuard {
    fn drop(&mut self) {
        let mut state = self
            .slot
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.active = false;
        state.active_label = None;
        self.slot.cv.notify_all();
    }
}

struct FetchGateGuard {
    slot: Arc<FifoSlot>,
}

impl Drop for FetchGateGuard {
    fn drop(&mut self) {
        let mut state = self
            .slot
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.active = false;
        state.active_label = None;
        self.slot.cv.notify_all();
    }
}

static WORKTREE_QUEUES: LazyLock<Mutex<HashMap<PathBuf, Arc<FifoSlot>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

static FETCH_GATES: LazyLock<Mutex<HashMap<PathBuf, Arc<FifoSlot>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Bounded cache of immutable commit-graph `(ahead, behind)` distances keyed by `(local_oid, upstream_oid)`.
/// Commit objects are content-addressed and immutable, so cached distances never go stale.
const GRAPH_CACHE_MAX_ENTRIES: usize = 8192;
const GRAPH_CACHE_FILENAME: &str = "graph-distance-cache.v1";
type GraphDistanceCache = HashMap<(git2::Oid, git2::Oid), (usize, usize)>;
static GRAPH_CACHE_DIRTY: AtomicBool = AtomicBool::new(false);
static GRAPH_CACHE_TMP_SEQ: AtomicU64 = AtomicU64::new(0);
static GRAPH_AHEAD_BEHIND_CACHE: LazyLock<Mutex<GraphDistanceCache>> = LazyLock::new(|| {
    #[cfg(not(test))]
    let initial = graph_distance_cache_path()
        .map(|path| load_graph_cache_from_path(&path))
        .unwrap_or_default();
    #[cfg(test)]
    let initial = HashMap::new();
    Mutex::new(initial)
});

#[cfg_attr(test, allow(dead_code))]
fn graph_distance_cache_path() -> Option<PathBuf> {
    crate::config::get_global_config_path()
        .parent()
        .map(|dir| dir.join(GRAPH_CACHE_FILENAME))
}

fn load_graph_cache_from_path(path: &Path) -> GraphDistanceCache {
    let Ok(content) = std::fs::read_to_string(path) else {
        return HashMap::new();
    };
    let mut cache = HashMap::new();
    for line in content.lines() {
        if cache.len() >= GRAPH_CACHE_MAX_ENTRIES {
            break;
        }
        let mut parts = line.split_whitespace();
        let (Some(a), Some(b), Some(ahead), Some(behind), None) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            continue;
        };
        let (Ok(oid_a), Ok(oid_b), Ok(ahead), Ok(behind)) = (
            git2::Oid::from_str(a),
            git2::Oid::from_str(b),
            ahead.parse::<usize>(),
            behind.parse::<usize>(),
        ) else {
            continue;
        };
        cache.insert((oid_a, oid_b), (ahead, behind));
    }
    cache
}

fn save_graph_cache_to_path(path: &Path, cache: &GraphDistanceCache) -> std::io::Result<()> {
    use std::io::Write;

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let seq = GRAPH_CACHE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        "{}.{}.{}.tmp",
        GRAPH_CACHE_FILENAME,
        std::process::id(),
        seq
    );
    let tmp_path = path.with_file_name(tmp_name);

    let mut file = std::fs::File::create(&tmp_path)?;
    for ((oid_a, oid_b), (ahead, behind)) in cache.iter().take(GRAPH_CACHE_MAX_ENTRIES) {
        writeln!(file, "{oid_a} {oid_b} {ahead} {behind}")?;
    }
    file.flush()?;
    drop(file);

    if std::fs::rename(&tmp_path, path).is_err() {
        #[cfg(target_os = "windows")]
        {
            let _ = std::fs::remove_file(path);
            if std::fs::rename(&tmp_path, path).is_err() {
                let _ = std::fs::remove_file(&tmp_path);
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = std::fs::remove_file(&tmp_path);
        }
    }
    Ok(())
}

/// Persist newly computed commit-graph distances if the in-memory cache changed.
/// Strictly best-effort: disk or rename failures are ignored so read-only scans never fail.
pub(crate) fn flush_graph_distance_cache() {
    #[cfg(not(test))]
    {
        if !GRAPH_CACHE_DIRTY.swap(false, Ordering::AcqRel) {
            return;
        }
        let Some(path) = graph_distance_cache_path() else {
            return;
        };
        let snapshot = match GRAPH_AHEAD_BEHIND_CACHE.lock() {
            Ok(cache) => cache.clone(),
            Err(_) => return,
        };
        let _ = save_graph_cache_to_path(&path, &snapshot);
    }
}

fn ref_commit_oid(reference: &git2::Reference<'_>) -> Option<git2::Oid> {
    reference
        .target()
        .or_else(|| reference.peel_to_commit().ok().map(|c| c.id()))
}

fn graph_ahead_behind_cached(
    repo: &Repository,
    local: git2::Oid,
    upstream: git2::Oid,
) -> Result<(usize, usize), git2::Error> {
    if local == upstream {
        return Ok((0, 0));
    }
    if let Ok(cache) = GRAPH_AHEAD_BEHIND_CACHE.lock() {
        if let Some(&result) = cache.get(&(local, upstream)) {
            return Ok(result);
        }
        if let Some(&(rev_ahead, rev_behind)) = cache.get(&(upstream, local)) {
            return Ok((rev_behind, rev_ahead));
        }
    }
    let result = repo.graph_ahead_behind(local, upstream)?;
    if let Ok(mut cache) = GRAPH_AHEAD_BEHIND_CACHE.lock() {
        if cache.len() >= GRAPH_CACHE_MAX_ENTRIES {
            cache.clear();
        }
        cache.insert((local, upstream), result);
        GRAPH_CACHE_DIRTY.store(true, Ordering::Relaxed);
    }
    Ok(result)
}

static GIT2_INIT: std::sync::Once = std::sync::Once::new();

pub(crate) fn ensure_git2_initialized() {
    GIT2_INIT.call_once(|| {
        // SAFETY: `set_verify_owner_validation` initializes libgit2 if needed and sets the
        // process-global owner-validation option once. libgit2 is strictly an in-process
        // parser and never executes hooks or external commands; git CLI calls still enforce git rules.
        if let Err(e) = unsafe { git2::opts::set_verify_owner_validation(false) } {
            log::warn!("[git2] Failed to disable libgit2 owner validation: {}", e);
        }
    });
}

pub(crate) fn open_repo(path: &Path) -> Result<Repository, git2::Error> {
    ensure_git2_initialized();
    Repository::open(path)
}

fn log_open_repo_fallback(path: &Path, err: &git2::Error) {
    log::warn!(
        "[git2] open_repo failed at '{}' (code={:?}, class={:?}): {}; falling back to git CLI",
        path.display(),
        err.code(),
        err.class(),
        err.message()
    );
}

fn is_named_branch(branch: &str) -> bool {
    branch != "HEAD" && branch != "unknown" && validate_git_ref_name(branch).is_ok()
}

/// Lightweight branch + dirty count reader for deploy/exit checks (skips commit-graph walks).
pub(crate) fn get_branch_and_dirty_count(path: &Path) -> (String, usize) {
    let repo = match open_repo(path) {
        Ok(r) => r,
        Err(e) => {
            if path.join(".git").exists() {
                log_open_repo_fallback(path, &e);
                return (
                    resolve_current_branch(path, None),
                    count_uncommitted_via_git(path, true).unwrap_or(0),
                );
            }
            return ("unknown".to_string(), 0);
        }
    };
    let branch = resolve_current_branch(path, Some(&repo));
    let dirty = count_uncommitted_changes(path, &repo, true);
    (branch, dirty)
}

/// Check whether `rel_folder` (or any entry beneath it) is tracked in the git index.
/// Returns `true` conservatively if the index cannot be opened.
pub(crate) fn is_path_tracked_in_index(repo_path: &Path, rel_folder: &str) -> bool {
    let normalized = rel_folder.replace('\\', "/").trim_matches('/').to_string();
    if normalized.is_empty() {
        return false;
    }
    let Ok(repo) = open_repo(repo_path) else {
        return true;
    };
    let Ok(index) = repo.index() else {
        return true;
    };
    let prefix = format!("{normalized}/");
    index.iter().any(|entry| {
        let p = String::from_utf8_lossy(&entry.path);
        p == normalized || p.starts_with(&prefix)
    })
}

/// Return `false` only when we can confirm HEAD has zero commits ahead of `origin/<branch>`.
/// Conservatively returns `true` when the remote branch is missing or the repo cannot be inspected.
pub(crate) fn is_branch_ahead_of_remote(path: &Path) -> bool {
    let Ok(repo) = open_repo(path) else {
        return true;
    };
    let Ok(head) = repo.head() else {
        return true;
    };
    let Some(branch) = head.shorthand() else {
        return true;
    };
    let Some(head_oid) = ref_commit_oid(&head) else {
        return true;
    };
    let Ok(remote_ref) = repo.find_reference(&format!("refs/remotes/origin/{branch}")) else {
        return true;
    };
    let Some(remote_oid) = ref_commit_oid(&remote_ref) else {
        return true;
    };
    if head_oid == remote_oid {
        return false;
    }
    match graph_ahead_behind_cached(&repo, head_oid, remote_oid) {
        Ok((ahead, _)) => ahead > 0,
        Err(_) => true,
    }
}

/// Fetch a single branch ref using protocol v2 and `--no-tags`, serialized on the repo's fetch gate.
/// Returns `Ok(true)` if fetched, `Ok(false)` if `allow_missing_remote_ref` is true and the remote
/// branch does not exist, or `Err(...)` for other failures.
pub(crate) fn fetch_single_branch_for_worktree(
    path: &Path,
    branch: &str,
    allow_missing_remote_ref: bool,
) -> Result<bool, String> {
    crate::utils::validate_git_ref_name(branch)?;
    let timeout_secs = get_effective_ipc_timeout_seconds();
    let cancel_gen = git_cancel_generation(path);
    let _fetch_gate = acquire_fetch_gate_with_timeout(
        resolve_git_common_dir(path),
        path,
        cancel_gen,
        Duration::from_secs(timeout_secs),
    )?;
    let refspec = format!("+refs/heads/{branch}:refs/remotes/origin/{branch}");
    let mut fetch_cmd = git_command();
    fetch_cmd
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .arg("-C")
        .arg(path)
        .args(["-c", "protocol.version=2", "fetch", "--no-tags", "origin"])
        .arg(&refspec);
    let output = run_command_with_timeout_opts(
        &mut fetch_cmd,
        "fetch single branch",
        Duration::from_secs(timeout_secs),
        Some((path, cancel_gen)),
    )?;
    if output.status.success() {
        return Ok(true);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let lower = stderr.to_lowercase();
    if allow_missing_remote_ref
        && (lower.contains("couldn't find remote ref")
            || lower.contains("not found")
            || lower.contains("does not match any"))
    {
        return Ok(false);
    }
    Err(format!(
        "Git fetch failed: {}",
        mask_url_credentials(stderr.trim())
    ))
}

/// Fast pure-filesystem HEAD branch lookup (no git subprocess, no libgit2 repository initialization).
pub(crate) fn read_head_branch_fast(repo_path: &Path) -> String {
    let dot_git = repo_path.join(".git");
    let head_path = if dot_git.is_dir() {
        dot_git.join("HEAD")
    } else if dot_git.is_file() {
        let Ok(bytes) = std::fs::read(&dot_git) else {
            return "unknown".to_string();
        };
        let stripped = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
        let content = String::from_utf8_lossy(stripped);
        let Some(raw_gitdir) = content.lines().find_map(|line| {
            line.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
                .strip_prefix("gitdir:")
        }) else {
            return "unknown".to_string();
        };
        let gitdir_str = raw_gitdir.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
        if gitdir_str.is_empty() {
            return "unknown".to_string();
        }
        let gitdir = PathBuf::from(gitdir_str);
        let resolved = if gitdir.is_absolute() {
            gitdir
        } else {
            repo_path.join(gitdir)
        };
        resolved.join("HEAD")
    } else {
        return "unknown".to_string();
    };
    let Ok(head_bytes) = std::fs::read(&head_path) else {
        return "unknown".to_string();
    };
    let head_stripped = head_bytes
        .strip_prefix(&[0xEF, 0xBB, 0xBF])
        .unwrap_or(&head_bytes);
    let head_text = String::from_utf8_lossy(head_stripped);
    let trimmed = head_text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    if trimmed.is_empty() {
        return "unknown".to_string();
    }
    if let Some(rest) = trimmed.strip_prefix("ref:") {
        let target = rest.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
        if target.is_empty() {
            return "unknown".to_string();
        }
        if let Some(branch) = target.strip_prefix("refs/heads/") {
            let branch = branch.trim();
            return if branch.is_empty() {
                "unknown".to_string()
            } else {
                branch.to_string()
            };
        }
        return "HEAD".to_string();
    }
    if (40..=64).contains(&trimmed.len()) && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        "HEAD".to_string()
    } else {
        "unknown".to_string()
    }
}

pub(crate) fn resolve_current_branch(path: &Path, repo: Option<&Repository>) -> String {
    if let Some(repo) = repo {
        if let Ok(head) = repo.head() {
            if head.is_branch() {
                let branch = head
                    .name()
                    .and_then(|n| n.strip_prefix("refs/heads/"))
                    .map(str::to_string)
                    .or_else(|| {
                        head.name_bytes()
                            .strip_prefix(b"refs/heads/")
                            .map(|b| String::from_utf8_lossy(b).into_owned())
                    })
                    .or_else(|| head.shorthand().map(str::to_string));
                if let Some(branch) = branch.filter(|b| !b.is_empty()) {
                    return branch;
                }
            } else {
                return "HEAD".to_string();
            }
        } else if let Ok(head_ref) = repo.find_reference("HEAD") {
            let sym_branch = head_ref
                .symbolic_target()
                .and_then(|t| t.strip_prefix("refs/heads/"))
                .map(str::to_string)
                .or_else(|| {
                    head_ref
                        .symbolic_target_bytes()
                        .and_then(|b| b.strip_prefix(b"refs/heads/"))
                        .map(|b| String::from_utf8_lossy(b).into_owned())
                });
            if let Some(branch) = sym_branch.filter(|b| !b.is_empty()) {
                return branch;
            }
            if head_ref.target().is_some() {
                return "HEAD".to_string();
            }
        }
    }

    let fast = read_head_branch_fast(path);
    if fast != "unknown" {
        return fast;
    }

    if path.join(".git").exists() {
        let mut sym_cmd = git_command();
        sym_cmd
            .arg("--no-optional-locks")
            .arg("-C")
            .arg(path)
            .args(["symbolic-ref", "--quiet", "HEAD"]);
        if let Ok(output) = run_command_with_timeout_quiet(
            &mut sym_cmd,
            "resolve branch symbolic-ref",
            Duration::from_secs(5),
        ) {
            if output.status.success() {
                let raw = String::from_utf8_lossy(&output.stdout);
                if let Some(branch) = raw.trim().strip_prefix("refs/heads/") {
                    if !branch.is_empty() {
                        return branch.to_string();
                    }
                }
            }
        }

        let mut rev_cmd = git_command();
        rev_cmd
            .arg("--no-optional-locks")
            .arg("-C")
            .arg(path)
            .args(["rev-parse", "--verify", "--quiet", "HEAD"]);
        if let Ok(output) = run_command_with_timeout_quiet(
            &mut rev_cmd,
            "resolve detached HEAD",
            Duration::from_secs(5),
        ) {
            if output.status.success() {
                return "HEAD".to_string();
            }
        }
    }

    "unknown".to_string()
}

fn git_ref_oid(path: &Path, rev: &str) -> Option<String> {
    let mut cmd = git_command();
    cmd.arg("--no-optional-locks").arg("-C").arg(path).args([
        "rev-parse",
        "--verify",
        "--quiet",
        &format!("{rev}^{{commit}}"),
    ]);
    let output =
        run_command_with_timeout_quiet(&mut cmd, "git rev-parse oid", Duration::from_secs(5))
            .ok()?;
    if !output.status.success() {
        return None;
    }
    let oid = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if oid.is_empty() {
        None
    } else {
        Some(oid)
    }
}

fn git_rev_list_ahead_behind(
    path: &Path,
    local_rev: &str,
    upstream_rev: &str,
) -> Option<(usize, usize)> {
    if local_rev == upstream_rev {
        return Some((0, 0));
    }
    let mut cmd = git_command();
    cmd.arg("--no-optional-locks").arg("-C").arg(path).args([
        "rev-list",
        "--left-right",
        "--count",
        &format!("{local_rev}...{upstream_rev}"),
        "--",
    ]);
    let output = run_command_with_timeout_quiet(
        &mut cmd,
        "git rev-list ahead/behind",
        Duration::from_secs(10),
    )
    .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut parts = text.split_whitespace();
    let ahead = parts.next()?.parse::<usize>().ok()?;
    let behind = parts.next()?.parse::<usize>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((ahead, behind))
}

fn git_remote_origin_url_quiet(path: &Path) -> Option<String> {
    let mut cmd = git_command();
    cmd.arg("--no-optional-locks")
        .arg("-C")
        .arg(path)
        .args(["remote", "get-url", "origin"]);
    if let Ok(output) =
        run_command_with_timeout_quiet(&mut cmd, "git remote get-url", Duration::from_secs(5))
    {
        if output.status.success() {
            let url = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !url.is_empty() {
                return Some(url);
            }
        }
    }

    let mut fallback = git_command();
    fallback
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(path)
        .args(["config", "--get", "remote.origin.url"]);
    let output = run_command_with_timeout_quiet(
        &mut fallback,
        "git config remote.origin.url",
        Duration::from_secs(5),
    )
    .ok()?;
    if !output.status.success() {
        return None;
    }
    let url = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if url.is_empty() {
        None
    } else {
        Some(url)
    }
}

fn worktree_queue_for(path: &Path) -> Arc<FifoSlot> {
    let key = canonical_repo_key(path);
    let mut map = WORKTREE_QUEUES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    map.entry(key)
        .or_insert_with(|| Arc::new(FifoSlot::new()))
        .clone()
}

fn fetch_gate_for(common_dir: PathBuf) -> Arc<FifoSlot> {
    let mut map = FETCH_GATES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    map.entry(common_dir)
        .or_insert_with(|| Arc::new(FifoSlot::new()))
        .clone()
}

/// Request cancellation of any queued or in-flight git operation for `path`.
/// Wakes queued waiters immediately without spawning any subprocesses.
pub fn cancel_git_operation(path: &Path) {
    request_git_cancel(path);
    let wt_slot = worktree_queue_for(path);
    wt_slot.cv.notify_all();
    let gates: Vec<Arc<FifoSlot>> = FETCH_GATES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .values()
        .cloned()
        .collect();
    for gate in gates {
        gate.cv.notify_all();
    }
}

fn acquire_worktree_git_queue(
    path: &Path,
    label: &str,
    target: &str,
) -> Result<WorktreeGitGuard, String> {
    acquire_worktree_git_queue_with_timeout(
        path,
        label,
        target,
        Duration::from_secs(get_effective_ipc_timeout_seconds()),
    )
}

fn acquire_worktree_git_queue_with_timeout(
    path: &Path,
    label: &str,
    target: &str,
    timeout: Duration,
) -> Result<WorktreeGitGuard, String> {
    let start_gen = git_cancel_generation(path);
    let slot = worktree_queue_for(path);

    let (ticket, already_busy, blocking_label) = {
        let mut state = slot
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let ticket = state.next_ticket;
        state.next_ticket = state.next_ticket.wrapping_add(1);
        if !state.active && state.waiters.is_empty() {
            state.active = true;
            state.active_label = Some(label.to_string());
            drop(state);
            return Ok(WorktreeGitGuard {
                slot,
                cancel_gen: start_gen,
            });
        }
        state.waiters.push_back(ticket);
        (ticket, true, state.active_label.clone())
    };

    let mut waiter_guard = WaiterTicket {
        slot: &slot,
        ticket,
        acquired: false,
    };

    if already_busy {
        log::info!(
            "[git:queue] '{}' queued for path={} (waiting on '{}')",
            label,
            path.display(),
            blocking_label.as_deref().unwrap_or("active op")
        );
        emit_git_progress(path, target, "", "queued");
    }

    let deadline = Instant::now() + timeout;
    let mut state = slot
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    loop {
        if is_git_cancelled_since(path, start_gen) {
            return Err(GIT_CANCELLED.to_string());
        }
        if !state.active && state.waiters.front() == Some(&ticket) {
            state.waiters.pop_front();
            state.active = true;
            state.active_label = Some(label.to_string());
            waiter_guard.acquired = true;
            drop(state);
            return Ok(WorktreeGitGuard {
                slot: Arc::clone(&slot),
                cancel_gen: start_gen,
            });
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            let blocking = state
                .active_label
                .clone()
                .unwrap_or_else(|| "其他 Git 操作".to_string());
            log::warn!(
                "[git:queue] '{}' timed out after {}s waiting on '{}' at {}",
                label,
                timeout.as_secs(),
                blocking,
                path.display()
            );
            return Err(format!(
                "等待前一个 Git 操作（{}）完成超时（已等待 {}s），请稍后重试或取消卡住的操作",
                blocking,
                timeout.as_secs()
            ));
        }
        let wait_slice = remaining.min(GIT_CANCEL_POLL);
        let (next_state, _) = slot
            .cv
            .wait_timeout(state, wait_slice)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state = next_state;
    }
}

fn try_acquire_worktree_git_queue(path: &Path, label: &str) -> Option<WorktreeGitGuard> {
    let start_gen = git_cancel_generation(path);
    let slot = worktree_queue_for(path);
    let mut state = slot
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !state.active && state.waiters.is_empty() {
        state.active = true;
        state.active_label = Some(label.to_string());
        drop(state);
        Some(WorktreeGitGuard {
            slot,
            cancel_gen: start_gen,
        })
    } else {
        None
    }
}

fn acquire_fetch_gate_with_timeout(
    common_dir: PathBuf,
    cancel_path: &Path,
    cancel_gen: u64,
    timeout: Duration,
) -> Result<FetchGateGuard, String> {
    let slot = fetch_gate_for(common_dir);
    let ticket = {
        let mut state = slot
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !state.active && state.waiters.is_empty() {
            state.active = true;
            state.active_label = Some("fetch".to_string());
            drop(state);
            return Ok(FetchGateGuard { slot });
        }
        let ticket = state.next_ticket;
        state.next_ticket = state.next_ticket.wrapping_add(1);
        state.waiters.push_back(ticket);
        ticket
    };

    let mut waiter_guard = WaiterTicket {
        slot: &slot,
        ticket,
        acquired: false,
    };
    let deadline = Instant::now() + timeout;
    let mut state = slot
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    loop {
        if is_git_cancelled_since(cancel_path, cancel_gen) {
            return Err(GIT_CANCELLED.to_string());
        }
        if !state.active && state.waiters.front() == Some(&ticket) {
            state.waiters.pop_front();
            state.active = true;
            state.active_label = Some("fetch".to_string());
            waiter_guard.acquired = true;
            drop(state);
            return Ok(FetchGateGuard {
                slot: Arc::clone(&slot),
            });
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(format!(
                "等待同仓库其他 fetch 操作完成超时（已等待 {}s），请稍后重试",
                timeout.as_secs()
            ));
        }
        let wait_slice = remaining.min(GIT_CANCEL_POLL);
        let (next_state, _) = slot
            .cv
            .wait_timeout(state, wait_slice)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state = next_state;
    }
}

fn emit_git_progress(path: &Path, target: &str, current_branch: &str, step: &str) {
    let payload = serde_json::json!({
        "path": path.to_string_lossy(),
        "target": target,
        "currentBranch": current_branch,
        "step": step,
    });
    let _ = crate::state::with_app_handle(|app| {
        use tauri::Emitter;
        app.emit("git-progress", &payload)
    });
}
fn command_without_window(program: &str) -> std::process::Command {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;

        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let mut command = std::process::Command::new(program);
        command.creation_flags(CREATE_NO_WINDOW);
        command
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::process::Command::new(program)
    }
}

#[derive(Debug, Serialize, Clone)]
pub struct WorktreeInfo {
    pub current_branch: String,
    pub uncommitted_count: usize,
    pub is_merged_to_test: bool,
    pub is_merged_to_base: bool,
    pub ahead_of_base: usize,
    pub behind_base: usize,
    pub ahead_of_test: usize,
    pub unpushed_commits: usize,
    pub remote_url: String,
}

#[derive(Debug, Serialize, Clone)]
pub struct BranchStatus {
    pub project_name: String,
    pub branch_name: String,
    pub has_uncommitted: bool,
    pub uncommitted_count: usize,
    pub is_pushed: bool,
    pub unpushed_commits: usize,
    pub has_merge_request: bool,
    pub remote_url: String,
}

impl Default for WorktreeInfo {
    fn default() -> Self {
        Self {
            current_branch: "unknown".to_string(),
            uncommitted_count: 0,
            is_merged_to_test: false,
            is_merged_to_base: false,
            ahead_of_base: 0,
            behind_base: 0,
            ahead_of_test: 0,
            unpushed_commits: 0,
            remote_url: String::new(),
        }
    }
}

#[cfg(test)]
pub fn get_worktree_info(path: &Path) -> WorktreeInfo {
    get_worktree_info_for_branches(
        path,
        get_base_branch_for_path(path),
        get_test_branch_for_path(path),
    )
}

#[cfg(test)]
pub fn get_worktree_info_for_branches(
    path: &Path,
    base_branch: &str,
    test_branch: &str,
) -> WorktreeInfo {
    get_worktree_info_for_branches_with(path, base_branch, test_branch, true)
}

/// Listing path: skip untracked walk (the expensive part on large Java trees).
pub(crate) fn get_worktree_info_for_list(
    path: &Path,
    base_branch: &str,
    test_branch: &str,
) -> WorktreeInfo {
    get_worktree_info_for_branches_with(path, base_branch, test_branch, false)
}

/// Count worktree changes with the git executable.
///
/// libgit2's `git_status_list` is significantly slower than `git status` on large
/// repositories and slows down further when many repositories are scanned in parallel
/// (libgit2/libgit2#4230, zed-industries/zed#12444). `--no-optional-locks` keeps this
/// read-only call from fighting other git processes over the index lock.
fn count_uncommitted_via_git(path: &Path, include_untracked: bool) -> Option<usize> {
    let mut cmd = git_command();
    cmd.arg("--no-optional-locks")
        .arg("-C")
        .arg(path)
        .arg("status")
        .arg("--porcelain=v1")
        .arg("--ignore-submodules=all")
        .arg(if include_untracked {
            "--untracked-files=normal"
        } else {
            "--untracked-files=no"
        });
    let output = run_command_with_timeout_quiet(
        &mut cmd,
        "status list",
        Duration::from_secs(get_effective_ipc_timeout_seconds()),
    )
    .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|line| !line.is_empty())
            .count(),
    )
}

fn count_uncommitted_changes(path: &Path, repo: &Repository, include_untracked: bool) -> usize {
    if let Some(count) = count_uncommitted_via_git(path, include_untracked) {
        return count;
    }
    let mut opts = StatusOptions::new();
    opts.include_untracked(include_untracked)
        .recurse_untracked_dirs(false)
        .exclude_submodules(true);
    repo.statuses(Some(&mut opts)).map(|s| s.len()).unwrap_or(0)
}

fn get_worktree_info_via_cli(
    path: &Path,
    base_branch: &str,
    test_branch: &str,
    include_untracked: bool,
) -> WorktreeInfo {
    let mut info = WorktreeInfo {
        current_branch: resolve_current_branch(path, None),
        remote_url: git_remote_origin_url_quiet(path).unwrap_or_default(),
        uncommitted_count: count_uncommitted_via_git(path, include_untracked).unwrap_or(0),
        ..WorktreeInfo::default()
    };

    if let Some(head_oid) = git_ref_oid(path, "HEAD") {
        if validate_git_ref_name(test_branch).is_ok() {
            let test_ref = format!("refs/remotes/origin/{}", test_branch);
            if let Some(test_oid) = git_ref_oid(path, &test_ref) {
                if let Some((ahead, _)) = git_rev_list_ahead_behind(path, &head_oid, &test_oid) {
                    info.ahead_of_test = ahead;
                    info.is_merged_to_test = head_oid != test_oid && ahead == 0;
                }
            }
        }

        if validate_git_ref_name(base_branch).is_ok() {
            let base_ref = format!("refs/remotes/origin/{}", base_branch);
            if let Some(base_oid) = git_ref_oid(path, &base_ref) {
                if let Some((ahead, behind)) = git_rev_list_ahead_behind(path, &head_oid, &base_oid)
                {
                    info.ahead_of_base = ahead;
                    info.behind_base = behind;
                    info.is_merged_to_base = head_oid != base_oid && ahead == 0;
                }
            }
        }

        if is_named_branch(&info.current_branch) {
            let remote_branch = format!("refs/remotes/origin/{}", info.current_branch);
            if let Some(remote_oid) = git_ref_oid(path, &remote_branch) {
                if let Some((ahead, _)) = git_rev_list_ahead_behind(path, &head_oid, &remote_oid) {
                    info.unpushed_commits = ahead;
                }
            } else {
                info.unpushed_commits = info.ahead_of_base;
            }
        }
    }

    info
}

fn get_worktree_info_for_branches_with(
    path: &Path,
    base_branch: &str,
    test_branch: &str,
    include_untracked: bool,
) -> WorktreeInfo {
    let repo = match open_repo(path) {
        Ok(r) => r,
        Err(e) => {
            if path.join(".git").exists() {
                log_open_repo_fallback(path, &e);
                return get_worktree_info_via_cli(
                    path,
                    base_branch,
                    test_branch,
                    include_untracked,
                );
            }
            return WorktreeInfo::default();
        }
    };

    let mut info = WorktreeInfo::default();
    let head = repo.head().ok();
    let head_oid = head.as_ref().and_then(ref_commit_oid);

    // Get current branch
    info.current_branch = resolve_current_branch(path, Some(&repo));

    // Get remote URL
    if let Ok(remote) = repo.find_remote("origin") {
        if let Some(url) = remote.url() {
            info.remote_url = url.to_string();
        }
    }

    info.uncommitted_count = count_uncommitted_changes(path, &repo, include_untracked);

    // Compute test/base/remote commit-graph stats via cached immutable (Oid, Oid) lookups.
    // Strict descendant check `graph_descendant_of(target, head)` equals `head != target && ahead == 0`.
    if let Some(head_oid) = head_oid {
        if validate_git_ref_name(test_branch).is_ok() {
            if let Ok(test_ref) =
                repo.find_reference(&format!("refs/remotes/origin/{}", test_branch))
            {
                if let Some(test_oid) = ref_commit_oid(&test_ref) {
                    if let Ok((ahead, _)) = graph_ahead_behind_cached(&repo, head_oid, test_oid) {
                        info.ahead_of_test = ahead;
                        info.is_merged_to_test = head_oid != test_oid && ahead == 0;
                    }
                }
            }
        }

        if validate_git_ref_name(base_branch).is_ok() {
            if let Ok(base_ref) =
                repo.find_reference(&format!("refs/remotes/origin/{}", base_branch))
            {
                if let Some(base_oid) = ref_commit_oid(&base_ref) {
                    if let Ok((ahead, behind)) =
                        graph_ahead_behind_cached(&repo, head_oid, base_oid)
                    {
                        info.ahead_of_base = ahead;
                        info.behind_base = behind;
                        info.is_merged_to_base = head_oid != base_oid && ahead == 0;
                    }
                }
            }
        }

        if is_named_branch(&info.current_branch) {
            let remote_branch = format!("refs/remotes/origin/{}", info.current_branch);
            if let Ok(remote_ref) = repo.find_reference(&remote_branch) {
                if let Some(remote_oid) = ref_commit_oid(&remote_ref) {
                    if let Ok((ahead, _)) = graph_ahead_behind_cached(&repo, head_oid, remote_oid) {
                        info.unpushed_commits = ahead;
                    }
                }
            } else {
                // Remote branch doesn't exist — reuse base ahead count instead of re-walking the graph.
                info.unpushed_commits = info.ahead_of_base;
            }
        }
    }

    info
}

#[cfg(test)]
fn get_base_branch_for_path(_path: &Path) -> &str {
    "uat"
}

#[cfg(test)]
fn get_test_branch_for_path(_path: &Path) -> &str {
    "test"
}

fn get_branch_status_via_cli(path: &Path, project_name: &str, base_branch: &str) -> BranchStatus {
    let uncommitted_count = count_uncommitted_via_git(path, true).unwrap_or(0);
    let mut status = BranchStatus {
        project_name: project_name.to_string(),
        branch_name: resolve_current_branch(path, None),
        has_uncommitted: uncommitted_count > 0,
        uncommitted_count,
        is_pushed: false,
        unpushed_commits: 0,
        has_merge_request: false,
        remote_url: git_remote_origin_url_quiet(path).unwrap_or_default(),
    };

    let head_oid = git_ref_oid(path, "HEAD");

    if is_named_branch(&status.branch_name) {
        if let Some(ref head_oid) = head_oid {
            let remote_branch = format!("refs/remotes/origin/{}", status.branch_name);
            if let Some(remote_oid) = git_ref_oid(path, &remote_branch) {
                if let Some((ahead, _)) = git_rev_list_ahead_behind(path, head_oid, &remote_oid) {
                    status.unpushed_commits = ahead;
                    status.is_pushed = ahead == 0;
                }
            } else if validate_git_ref_name(base_branch).is_ok() {
                status.is_pushed = false;
                let base_ref = format!("refs/remotes/origin/{}", base_branch);
                if let Some(base_oid) = git_ref_oid(path, &base_ref) {
                    if let Some((ahead, _)) = git_rev_list_ahead_behind(path, head_oid, &base_oid) {
                        status.unpushed_commits = ahead;
                    }
                }
            }
        }
    }

    if let Some(ref head_oid) = head_oid {
        let mut mr_cmd = git_command();
        mr_cmd.arg("--no-optional-locks").arg("-C").arg(path).args([
            "for-each-ref",
            "--points-at",
            head_oid,
            "--count=1",
            "--format=%(refname)",
            "refs/merge-requests",
            "refs/pull",
        ]);
        if let Ok(output) =
            run_command_with_timeout_quiet(&mut mr_cmd, "git check mr refs", Duration::from_secs(5))
        {
            if output.status.success() && !String::from_utf8_lossy(&output.stdout).trim().is_empty()
            {
                status.has_merge_request = true;
            }
        }
    }

    status
}

pub fn get_branch_status(path: &Path, project_name: &str, base_branch: &str) -> BranchStatus {
    let mut status = BranchStatus {
        project_name: project_name.to_string(),
        branch_name: "unknown".to_string(),
        has_uncommitted: false,
        uncommitted_count: 0,
        is_pushed: false,
        unpushed_commits: 0,
        has_merge_request: false,
        remote_url: String::new(),
    };

    let repo = match open_repo(path) {
        Ok(r) => r,
        Err(e) => {
            if path.join(".git").exists() {
                log_open_repo_fallback(path, &e);
                return get_branch_status_via_cli(path, project_name, base_branch);
            }
            return status;
        }
    };

    // Get current branch name
    status.branch_name = resolve_current_branch(path, Some(&repo));

    // Get uncommitted changes
    status.uncommitted_count = count_uncommitted_changes(path, &repo, true);
    status.has_uncommitted = status.uncommitted_count > 0;

    // Get remote URL
    if let Ok(remote) = repo.find_remote("origin") {
        if let Some(url) = remote.url() {
            status.remote_url = url.to_string();
        }
    }

    // Check if branch is pushed to remote (compare with origin/branch)
    if is_named_branch(&status.branch_name) {
        let remote_branch = format!("refs/remotes/origin/{}", status.branch_name);
        if let Ok(head) = repo.head() {
            if let Some(head_oid) = ref_commit_oid(&head) {
                if let Ok(remote_ref) = repo.find_reference(&remote_branch) {
                    if let Some(remote_oid) = ref_commit_oid(&remote_ref) {
                        // Branch exists on remote, check how many commits ahead
                        if let Ok((ahead, _)) =
                            graph_ahead_behind_cached(&repo, head_oid, remote_oid)
                        {
                            status.unpushed_commits = ahead;
                            status.is_pushed = ahead == 0;
                        }
                    }
                } else if validate_git_ref_name(base_branch).is_ok() {
                    // Remote branch doesn't exist, not pushed
                    status.is_pushed = false;
                    // Count commits from merge-base with origin/uat or origin/master
                    let base_ref = format!("refs/remotes/origin/{}", base_branch);
                    if let Ok(base_ref) = repo.find_reference(&base_ref) {
                        if let Some(base_oid) = ref_commit_oid(&base_ref) {
                            if let Ok((ahead, _)) =
                                graph_ahead_behind_cached(&repo, head_oid, base_oid)
                            {
                                status.unpushed_commits = ahead;
                            }
                        }
                    }
                }
            }
        }
    }

    // Check for merge request by looking at remote refs
    // GitLab creates refs/merge-requests/X/head for open MRs
    // GitHub creates refs/pull/X/head
    // We check if there's a remote ref pointing to our branch
    let branch_name = &status.branch_name;

    // Try to detect MR by checking only GitLab MR / GitHub PR refs instead of all refs.
    if let Ok(head_commit) = repo.head().and_then(|head| head.peel_to_commit()) {
        let head_id = head_commit.id();
        'mr_scan: for pattern in ["refs/merge-requests/*", "refs/pull/*"] {
            if let Ok(refs) = repo.references_glob(pattern) {
                for reference in refs.flatten() {
                    if let Ok(ref_commit) = reference.peel_to_commit() {
                        if ref_commit.id() == head_id {
                            status.has_merge_request = true;
                            break 'mr_scan;
                        }
                    }
                }
            }
        }
    }

    // Alternative: if branch is pushed and remote branch exists, assume MR might exist
    // (This is a heuristic since we can't query GitLab/GitHub API directly without auth)
    if status.is_pushed
        && !status.branch_name.starts_with("uat")
        && !status.branch_name.starts_with("master")
        && !status.branch_name.starts_with("test")
        && !status.branch_name.starts_with("staging")
    {
        // Check if the remote branch exists
        let remote_branch = format!("refs/remotes/origin/{}", branch_name);
        if repo.find_reference(&remote_branch).is_ok() {
            // Branch is pushed to remote - we mark has_merge_request as "unknown"
            // by keeping it false, user should verify manually
        }
    }

    status
}

#[derive(Debug, Serialize, Clone)]
pub struct BranchDiffStats {
    pub ahead: usize,
    pub behind: usize,
    pub changed_files: usize,
    pub unpushed_commits: usize,
    pub ahead_of_test: usize,
}

/// Sync with base branch (pull from base branch)
pub fn sync_with_base_branch(path: &Path, base_branch: &str) -> Result<String, String> {
    crate::utils::validate_git_ref_name(base_branch)?;
    let queue_guard =
        acquire_worktree_git_queue(path, &format!("同步 {}", base_branch), base_branch)?;
    let cancel_gen = queue_guard.cancel_gen();

    log::info!(
        "[git] Syncing with base branch: path={}, base_branch={}",
        path.display(),
        base_branch
    );

    emit_git_progress(path, base_branch, "", "syncFetch");
    log::info!("[git] Step 1/2: git fetch origin {}", base_branch);
    let fetch_refspec = format!("+refs/heads/{0}:refs/remotes/origin/{0}", base_branch);
    let fetch_output = {
        let timeout_secs = get_effective_ipc_timeout_seconds();
        let _fetch_gate = acquire_fetch_gate_with_timeout(
            resolve_git_common_dir(path),
            path,
            cancel_gen,
            Duration::from_secs(timeout_secs),
        )?;
        let mut fetch_cmd = git_command();
        fetch_cmd
            .env("GIT_LFS_SKIP_SMUDGE", "1")
            .arg("-c")
            .arg("protocol.version=2")
            .arg("-C")
            .arg(path)
            .arg("fetch")
            .arg("--no-tags")
            .arg("origin")
            .arg(&fetch_refspec);
        run_command_with_timeout_opts(
            &mut fetch_cmd,
            "sync fetch base branch",
            Duration::from_secs(timeout_secs),
            Some((path, cancel_gen)),
        )
        .map_err(|e| {
            if is_cancelled_error(&e) {
                e
            } else {
                format!("Failed to execute git fetch: {}", e)
            }
        })?
    };

    if !fetch_output.status.success() {
        let stderr = String::from_utf8_lossy(&fetch_output.stderr);
        log::error!(
            "[git] Step 1/2 FAILED: git fetch origin {}: {}",
            base_branch,
            stderr
        );
        return Err(format!("Git fetch failed: {}", stderr));
    }
    log::info!("[git] Step 1/2: git fetch succeeded");

    emit_git_progress(path, base_branch, "", "syncMerge");
    log::info!("[git] Step 2/2: git merge --no-edit origin/{}", base_branch);
    let mut merge_cmd = git_command();
    merge_cmd.arg("-C").arg(path).args([
        "merge",
        "--no-edit",
        "--",
        &format!("origin/{}", base_branch),
    ]);
    let merge_output = run_command_with_timeout_opts(
        &mut merge_cmd,
        "sync merge base branch",
        Duration::from_secs(get_effective_ipc_timeout_seconds()),
        Some((path, cancel_gen)),
    )
    .map_err(|e| {
        if is_cancelled_error(&e) {
            e
        } else {
            format!("Failed to execute git merge: {}", e)
        }
    })?;

    if !merge_output.status.success() {
        let stderr = String::from_utf8_lossy(&merge_output.stderr);
        log::error!(
            "[git] Step 2/2 FAILED: git merge origin/{}: {}",
            base_branch,
            stderr
        );
        return Err(format!("Git merge failed: {}", stderr));
    }

    log::info!(
        "[git] Successfully synced with base branch '{}'",
        base_branch
    );
    Ok(format!("Successfully synced with {}", base_branch))
}

/// Push current branch to remote
pub fn push_to_remote(path: &Path) -> Result<String, String> {
    let queue_guard = acquire_worktree_git_queue(path, "推送分支", "")?;
    let cancel_gen = queue_guard.cancel_gen();

    log::info!("[git] Pushing to remote: path={}", path.display());

    // Step 1: Get current branch
    let timeout_secs = get_effective_ipc_timeout_seconds();
    let branch_output = run_git_in_cancellable(
        path,
        &["rev-parse", "--abbrev-ref", "HEAD"],
        "push rev-parse head",
        timeout_secs,
        cancel_gen,
    )
    .map_err(|e| {
        if is_cancelled_error(&e) {
            e
        } else {
            format!("Failed to get current branch: {}", e)
        }
    })?;

    if !branch_output.status.success() {
        log::error!("[git] Failed to get current branch at {}", path.display());
        return Err("Failed to get current branch".to_string());
    }

    let current_branch = String::from_utf8_lossy(&branch_output.stdout)
        .trim()
        .to_string();
    validate_git_ref_name(&current_branch)?;

    emit_git_progress(path, &current_branch, &current_branch, "pushRemote");
    let mut push_cmd = git_command();
    push_cmd.arg("-C").arg(path).args([
        "push",
        "-u",
        "origin",
        "--no-verify",
        "--",
        &current_branch,
    ]);
    let push_output = run_command_with_timeout_opts(
        &mut push_cmd,
        "push current branch",
        Duration::from_secs(timeout_secs),
        Some((path, cancel_gen)),
    )
    .map_err(|e| {
        if is_cancelled_error(&e) {
            e
        } else {
            format!("Failed to execute git push: {}", e)
        }
    })?;

    if !push_output.status.success() {
        let stderr = String::from_utf8_lossy(&push_output.stderr);
        log::error!(
            "[git] Push failed for branch '{}': {}",
            current_branch,
            stderr
        );
        return Err(format!("Git push failed: {}", stderr));
    }

    log::info!("[git] Successfully pushed '{}' to origin", current_branch);
    Ok(format!("Successfully pushed {} to origin", current_branch))
}

/// Pull current branch from remote
pub fn pull_current_branch(path: &Path) -> Result<String, String> {
    let queue_guard = acquire_worktree_git_queue(path, "拉取分支", "")?;
    let cancel_gen = queue_guard.cancel_gen();

    log::info!("[git] Pulling current branch: path={}", path.display());

    let timeout_secs = get_effective_ipc_timeout_seconds();
    let branch_output = run_git_in_cancellable(
        path,
        &["rev-parse", "--abbrev-ref", "HEAD"],
        "pull rev-parse head",
        timeout_secs,
        cancel_gen,
    )
    .map_err(|e| {
        if is_cancelled_error(&e) {
            e
        } else {
            format!("Failed to get current branch: {}", e)
        }
    })?;

    if !branch_output.status.success() {
        log::error!("[git] Failed to get current branch at {}", path.display());
        return Err("Failed to get current branch".to_string());
    }

    let current_branch = String::from_utf8_lossy(&branch_output.stdout)
        .trim()
        .to_string();
    validate_git_ref_name(&current_branch)?;

    emit_git_progress(path, &current_branch, &current_branch, "pull");
    log::info!("[git] Pulling branch '{}' from origin", current_branch);
    let mut pull_cmd = git_command();
    pull_cmd
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .arg("-C")
        .arg(path)
        .args([
            "-c",
            "protocol.version=2",
            "pull",
            "--no-rebase",
            "--ff",
            "--no-edit",
            "origin",
            "--",
            &current_branch,
        ]);
    let pull_output = run_command_with_timeout_opts(
        &mut pull_cmd,
        "pull current branch",
        Duration::from_secs(timeout_secs),
        Some((path, cancel_gen)),
    )
    .map_err(|e| {
        if is_cancelled_error(&e) {
            e
        } else {
            format!("Failed to execute git pull: {}", e)
        }
    })?;

    if !pull_output.status.success() {
        let stderr = String::from_utf8_lossy(&pull_output.stderr);
        log::error!(
            "[git] Pull failed for branch '{}': {}",
            current_branch,
            stderr
        );
        if stderr.contains("couldn't find remote ref") {
            return Err(format!(
                "远程 origin 不存在分支 {}，无法拉取",
                current_branch
            ));
        }
        return Err(format!("Git pull failed: {}", stderr));
    }

    log::info!("[git] Successfully pulled '{}' from origin", current_branch);
    Ok(format!(
        "Successfully pulled {} from origin",
        current_branch
    ))
}

fn has_merge_in_progress(path: &Path) -> bool {
    if let Ok(repo) = open_repo(path) {
        return matches!(repo.state(), git2::RepositoryState::Merge)
            || repo.path().join("MERGE_HEAD").exists();
    }
    run_git_cleanup(
        path,
        &["rev-parse", "--verify", "--quiet", "MERGE_HEAD"],
        "check merge head",
    )
    .map(|out| out.status.success())
    .unwrap_or(false)
}

fn abort_in_progress_merge_if_needed(path: &Path, label: &str) {
    if !has_merge_in_progress(path) {
        return;
    }
    match run_git_cleanup(path, &["merge", "--abort"], label) {
        Ok(out) if out.status.success() => {
            log::info!("[git] {}: git merge --abort succeeded", label);
        }
        Ok(out) => {
            log::warn!(
                "[git] {}: git merge --abort failed: {}",
                label,
                mask_url_credentials(&String::from_utf8_lossy(&out.stderr))
            );
        }
        Err(e) => {
            log::warn!("[git] {}: git merge --abort error: {}", label, e);
        }
    }
}

/// Switch branch on a worktree/repo cleanly through the per-worktree FIFO queue with bounded timeouts.
/// Fetch failures are logged as non-critical warnings (preserving existing offline checkout behavior);
/// post-checkout merge conflicts safely abort any in-progress merge and return an error.
/// `branch == "HEAD"` detaches HEAD directly without fetching or merging.
pub fn switch_branch(path: &Path, branch: &str) -> Result<(), String> {
    validate_git_ref_name(branch)?;
    if !path.exists() {
        log::error!("[git] Project path does not exist: {}", path.display());
        return Err(format!("Project path does not exist: {}", path.display()));
    }
    let queue_guard = acquire_worktree_git_queue(path, &format!("切换分支 {}", branch), branch)?;
    let cancel_gen = queue_guard.cancel_gen();

    log::info!(
        "[git] Switching branch: path='{}', target='{}'",
        path.display(),
        branch
    );

    if branch == "HEAD" {
        emit_git_progress(path, branch, "", "checkout");
        log::info!("[git] Detaching HEAD directly: git checkout --detach HEAD");
        let checkout_output = run_git_in_cancellable(
            path,
            &["checkout", "--detach", "HEAD"],
            "switch branch detach head",
            get_effective_ipc_timeout_seconds(),
            cancel_gen,
        )
        .map_err(|e| {
            if is_cancelled_error(&e) {
                e
            } else {
                format!("Failed to checkout HEAD: {}", e)
            }
        })?;

        if !checkout_output.status.success() {
            let stderr = String::from_utf8_lossy(&checkout_output.stderr);
            let stderr_for_log = mask_url_credentials(&stderr);
            log::error!(
                "[git] FAILED: git checkout --detach HEAD: {}",
                stderr_for_log
            );
            return Err(format!("Failed to checkout HEAD: {}", stderr));
        }

        log::info!("[git] Successfully detached HEAD at '{}'", path.display());
        return Ok(());
    }

    // Step 1: Fetch only the target branch to avoid fetching hundreds of unrelated refs/tags.
    emit_git_progress(path, branch, "", "fetch");
    log::info!("[git] Step 1/3: git fetch origin {}", branch);
    {
        let timeout_secs = get_effective_ipc_timeout_seconds();
        let refspec = format!("+refs/heads/{branch}:refs/remotes/origin/{branch}");
        match acquire_fetch_gate_with_timeout(
            resolve_git_common_dir(path),
            path,
            cancel_gen,
            Duration::from_secs(timeout_secs),
        ) {
            Ok(_fetch_gate) => {
                let mut fetch_cmd = git_command();
                fetch_cmd
                    .env("GIT_LFS_SKIP_SMUDGE", "1")
                    .arg("-C")
                    .arg(path)
                    .args(["-c", "protocol.version=2", "fetch", "--no-tags", "origin"])
                    .arg(&refspec);
                match run_command_with_timeout_opts(
                    &mut fetch_cmd,
                    "switch branch fetch",
                    Duration::from_secs(timeout_secs),
                    Some((path, cancel_gen)),
                ) {
                    Ok(out) if out.status.success() => {
                        log::info!("[git] Step 1/3: git fetch origin {} succeeded", branch);
                    }
                    Ok(out) => {
                        let stderr_for_log =
                            mask_url_credentials(&String::from_utf8_lossy(&out.stderr));
                        log::warn!(
                            "[git] Step 1/3: git fetch failed (non-critical), continuing: {}",
                            stderr_for_log
                        );
                    }
                    Err(e) if is_cancelled_error(&e) => return Err(e),
                    Err(e) => {
                        log::warn!(
                            "[git] Step 1/3: git fetch error (non-critical), continuing: {}",
                            mask_url_credentials(&e)
                        );
                    }
                }
            }
            Err(e) if is_cancelled_error(&e) => return Err(e),
            Err(e) => {
                log::warn!(
                    "[git] Step 1/3: fetch gate skipped (non-critical), continuing: {}",
                    e
                );
            }
        }
    }

    // Step 2: Checkout the branch
    emit_git_progress(path, branch, "", "checkout");
    log::info!("[git] Step 2/3: git checkout {}", branch);
    let checkout_output = run_git_in_cancellable(
        path,
        &["checkout", branch, "--"],
        "switch branch checkout",
        get_effective_ipc_timeout_seconds(),
        cancel_gen,
    )
    .map_err(|e| {
        if is_cancelled_error(&e) {
            e
        } else {
            format!("Failed to checkout: {}", e)
        }
    })?;

    if !checkout_output.status.success() {
        let stderr = String::from_utf8_lossy(&checkout_output.stderr);
        let stderr_for_log = mask_url_credentials(&stderr);
        log::error!(
            "[git] Step 2/3 FAILED: git checkout {}: {}",
            branch,
            stderr_for_log
        );
        return Err(format!("Failed to checkout {}: {}", branch, stderr));
    }
    log::info!("[git] Step 2/3: git checkout {} succeeded", branch);

    // Step 3: Merge the remote-tracking branch locally instead of running a second network fetch.
    if check_remote_branch_exists(path, branch).unwrap_or(false) {
        let remote_ref = format!("refs/remotes/origin/{branch}");
        emit_git_progress(path, branch, branch, "pull");
        log::info!("[git] Step 3/3: git merge --ff --no-edit {}", remote_ref);
        let mut merge_cmd = git_command();
        merge_cmd
            .arg("-C")
            .arg(path)
            .args(["merge", "--ff", "--no-edit", "--", &remote_ref]);
        match run_command_with_timeout_opts(
            &mut merge_cmd,
            "switch branch merge",
            Duration::from_secs(get_effective_ipc_timeout_seconds()),
            Some((path, cancel_gen)),
        ) {
            Ok(out) if out.status.success() => {
                log::info!("[git] Step 3/3: git merge {} succeeded", remote_ref);
            }
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr);
                let stdout = String::from_utf8_lossy(&out.stdout);
                let stderr_for_log = mask_url_credentials(&stderr);
                log::error!(
                    "[git] Step 3/3 FAILED: git merge {}: {}",
                    remote_ref,
                    stderr_for_log
                );
                abort_in_progress_merge_if_needed(path, "switch branch merge abort");
                let details = if stderr.trim().is_empty() {
                    stdout.trim().to_string()
                } else if stdout.trim().is_empty() {
                    stderr.trim().to_string()
                } else {
                    format!("{}\n{}", stderr.trim(), stdout.trim())
                };
                return Err(format!("Failed to merge {}: {}", remote_ref, details));
            }
            Err(e) => {
                abort_in_progress_merge_if_needed(path, "switch branch merge abort");
                if is_cancelled_error(&e) {
                    return Err(e);
                }
                log::error!(
                    "[git] Step 3/3 FAILED: git merge error: {}",
                    mask_url_credentials(&e)
                );
                return Err(format!("Failed to merge {}: {}", remote_ref, e));
            }
        }
    } else {
        log::info!(
            "[git] Step 3/3: no remote-tracking ref for '{}', skipping local merge",
            branch
        );
    }

    log::info!(
        "[git] Successfully switched to branch '{}' at '{}'",
        branch,
        path.display()
    );
    Ok(())
}

/// Run `git -C <path> <args>` with a bounded timeout and generation-scoped cancellation.
fn run_git_in_cancellable(
    path: &Path,
    args: &[&str],
    label: &str,
    timeout_secs: u64,
    cancel_gen: u64,
) -> Result<std::process::Output, String> {
    let mut cmd = git_command();
    cmd.arg("-C").arg(path).args(args);
    run_command_with_timeout_opts(
        &mut cmd,
        label,
        Duration::from_secs(timeout_secs),
        Some((path, cancel_gen)),
    )
}

/// Run mandatory cleanup `git -C <path> <args>` (`merge --abort`, `checkout <branch>`)
/// bounded by the configured command timeout, NEVER aborted by user cancellation so branch recovery always completes.
fn run_git_cleanup(
    path: &Path,
    args: &[&str],
    label: &str,
) -> Result<std::process::Output, String> {
    let mut cmd = git_command();
    cmd.arg("-C").arg(path).args(args);
    run_command_with_timeout_opts(
        &mut cmd,
        label,
        Duration::from_secs(get_effective_ipc_timeout_seconds()),
        None,
    )
}
fn output_stderr(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).trim().to_string()
}

/// `git push` was rejected because the remote ref moved between our fetch and our push
/// (someone else pushed in between). These are worth exactly one fetch/merge/push retry;
/// anything else (auth, network, hooks, `[remote rejected]`) is not.
fn is_push_rejected_non_fast_forward(stderr: &str) -> bool {
    const MARKERS: [&str; 4] = [
        "[rejected]",
        "non-fast-forward",
        "fetch first",
        "stale info",
    ];
    MARKERS.iter().any(|marker| stderr.contains(marker))
}

/// Parse `git worktree list --porcelain` into `(worktree path, checked-out full branch ref)`.
/// Detached / bare worktrees have `None` as branch; prunable entries (directory gone) are skipped.
fn parse_worktree_list_porcelain(output: &str) -> Vec<(std::path::PathBuf, Option<String>)> {
    let mut worktrees = Vec::new();
    let mut path: Option<std::path::PathBuf> = None;
    let mut branch: Option<String> = None;
    let mut prunable = false;

    let mut flush = |path: &mut Option<std::path::PathBuf>,
                     branch: &mut Option<String>,
                     prunable: &mut bool| {
        if let Some(path) = path.take() {
            if !*prunable {
                worktrees.push((path, branch.take()));
            }
        }
        *branch = None;
        *prunable = false;
    };

    for line in output.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            flush(&mut path, &mut branch, &mut prunable);
        } else if let Some(wt_path) = line.strip_prefix("worktree ") {
            flush(&mut path, &mut branch, &mut prunable);
            path = Some(std::path::PathBuf::from(wt_path));
        } else if let Some(wt_branch) = line.strip_prefix("branch ") {
            branch = Some(wt_branch.to_string());
        } else if line == "prunable" || line.starts_with("prunable ") {
            prunable = true;
        }
    }
    flush(&mut path, &mut branch, &mut prunable);
    worktrees
}

/// Read the current branch via git2 (with CLI fallback); detached HEAD is an error because there is nothing to merge.
pub(crate) fn current_branch_for_merge(path: &Path) -> Result<String, String> {
    const DETACHED_ERR: &str = "无法获取当前分支名 (HEAD 可能处于 detached 状态)";
    match open_repo(path) {
        Ok(repo) => {
            let branch = resolve_current_branch(path, Some(&repo));
            if branch == "HEAD" || branch == "unknown" {
                return Err(DETACHED_ERR.to_string());
            }
            Ok(branch)
        }
        Err(e) => {
            if path.join(".git").exists() {
                log_open_repo_fallback(path, &e);
                let branch = resolve_current_branch(path, None);
                if branch == "HEAD" {
                    return Err(DETACHED_ERR.to_string());
                }
                if branch != "unknown" {
                    return Ok(branch);
                }
            }
            Err(format!("无法打开仓库 ({}): {}", path.display(), e))
        }
    }
}
const PROTECTED_MERGE_SOURCE_BRANCHES: &[&str] = &["main", "master", "uat", "test"];

/// Inspect up to 5 ancestor directories for `.worktree-manager.json` and collect
/// workspace/project-configured protected branches (`uat_branch`, `base_branch`, `test_branch`).
fn collect_configured_protected_branches(path: &Path) -> Vec<String> {
    let project_name = path.file_name().and_then(|n| n.to_str());
    let mut cursor = path.parent();
    for _ in 0..5 {
        let Some(dir) = cursor else { break };
        let cfg_path = dir.join(".worktree-manager.json");
        if cfg_path.is_file() {
            if let Ok(content) = std::fs::read_to_string(&cfg_path) {
                if let Ok(ws_cfg) = serde_json::from_str::<crate::types::WorkspaceConfig>(&content)
                {
                    let mut branches = Vec::new();
                    if !ws_cfg.uat_branch.trim().is_empty() {
                        branches.push(ws_cfg.uat_branch.trim().to_string());
                    }
                    if let Some(name) = project_name {
                        if let Some(proj) = ws_cfg.projects.iter().find(|p| p.name == name) {
                            if !proj.base_branch.trim().is_empty() {
                                branches.push(proj.base_branch.trim().to_string());
                            }
                            if !proj.test_branch.trim().is_empty() {
                                branches.push(proj.test_branch.trim().to_string());
                            }
                        }
                    }
                    return branches;
                }
            }
            break;
        }
        cursor = dir.parent();
    }
    Vec::new()
}

/// Guard against merging from detached HEAD, target branch itself, or protected trunk/env branches
/// (e.g. preventing merging `test` into `uat`, or `uat` into `test`).
pub(crate) fn validate_merge_source_branch(
    path: &Path,
    current_branch: &str,
    target: &str,
) -> Result<(), String> {
    let cur = current_branch.trim();
    let tgt = target.trim();
    if cur.is_empty() || cur == "HEAD" {
        return Err(
            "当前仓库处于 detached HEAD 状态或无法识别当前分支，请先切换到功能分支后再合并"
                .to_string(),
        );
    }
    if cur.eq_ignore_ascii_case(tgt) {
        return Err(format!(
            "当前分支已经是目标分支 '{}'，无需合并（请切换到功能分支后再操作）",
            tgt
        ));
    }
    let is_builtin_protected = PROTECTED_MERGE_SOURCE_BRANCHES
        .iter()
        .any(|b| cur.eq_ignore_ascii_case(b));
    let is_configured_protected = !is_builtin_protected
        && collect_configured_protected_branches(path)
            .iter()
            .any(|b| cur.eq_ignore_ascii_case(b));
    if is_builtin_protected || is_configured_protected {
        return Err(format!(
            "当前分支 '{}' 是受保护分支，禁止直接合并到 '{}'，请先切换到功能分支",
            cur, tgt
        ));
    }
    Ok(())
}

/// `true` when `git status --porcelain --untracked-files=no` is empty (untracked files are fine).
fn has_clean_tracked_tree(
    path: &Path,
    label: &str,
    cancel_gen: Option<u64>,
) -> Result<bool, String> {
    let status = match cancel_gen {
        Some(gen) => run_git_in_cancellable(
            path,
            &["status", "--porcelain", "--untracked-files=no"],
            &format!("{} status", label),
            get_effective_ipc_timeout_seconds(),
            gen,
        )?,
        None => run_git_cleanup(
            path,
            &["status", "--porcelain", "--untracked-files=no"],
            &format!("{} status", label),
        )?,
    };
    if !status.status.success() {
        return Err(format!("检查工作区状态失败: {}", output_stderr(&status)));
    }
    Ok(status.stdout.is_empty())
}

/// Steps 2–5: fetch `origin/<target>`, detach onto it, merge `current_branch`, push back.
/// Retries the whole sequence once when the push is rejected as non-fast-forward.
/// Leaves the worktree detached (on success) or wherever it stopped (on failure);
/// the caller always restores `current_branch` afterwards.
fn fetch_merge_push_remote_target(
    path: &Path,
    current_branch: &str,
    target: &str,
    label: &str,
    cancel_gen: u64,
) -> Result<(), String> {
    let remote_ref = format!("refs/remotes/origin/{}", target);
    let fetch_refspec = format!("+refs/heads/{}:{}", target, remote_ref);
    let push_refspec = format!("HEAD:refs/heads/{}", target);
    let merge_message = format!("Merge branch '{}' into {}", current_branch, target);
    // Fully qualified: a plain `git merge <name>` resolves a same-named TAG before the branch
    // (refs/tags/ wins over refs/heads/ in rev DWIM) and would silently merge the wrong thing.
    let feature_ref = format!("refs/heads/{}", current_branch);

    for attempt in 1..=2 {
        // Step 2: bring origin/<target> up to date (explicit refspec: works even for
        // single-branch clones and force-reset remote branches).
        emit_git_progress(path, target, current_branch, "fetch");
        log::info!(
            "[{}] Step 2: git fetch origin {} (attempt {}/2)",
            label,
            target,
            attempt
        );
        let timeout_secs = get_effective_ipc_timeout_seconds();
        let fetch = {
            let _fetch_gate = acquire_fetch_gate_with_timeout(
                resolve_git_common_dir(path),
                path,
                cancel_gen,
                Duration::from_secs(timeout_secs),
            )?;
            let mut fetch_cmd = git_command();
            fetch_cmd
                .env("GIT_LFS_SKIP_SMUDGE", "1")
                .arg("-C")
                .arg(path)
                .args(["-c", "protocol.version=2", "fetch", "--no-tags", "origin"])
                .arg(&fetch_refspec);
            run_command_with_timeout_opts(
                &mut fetch_cmd,
                &format!("{} fetch target", label),
                Duration::from_secs(timeout_secs),
                Some((path, cancel_gen)),
            )?
        };
        if !fetch.status.success() {
            let stderr = output_stderr(&fetch);
            log::error!("[{}] Step 2 FAILED: fetch => {}", label, stderr);
            if stderr.contains("couldn't find remote ref") {
                return Err(format!("远程分支 origin/{} 不存在", target));
            }
            return Err(format!("拉取 {} 最新代码失败: {}", target, stderr));
        }
        let verify = run_git_in_cancellable(
            path,
            &["rev-parse", "--verify", "--quiet", &remote_ref],
            &format!("{} verify remote ref", label),
            timeout_secs,
            cancel_gen,
        )?;
        if !verify.status.success() {
            log::error!("[{}] Step 2 FAILED: {} does not exist", label, remote_ref);
            return Err(format!("远程分支 origin/{} 不存在", target));
        }
        log::info!("[{}] Step 2 OK: origin/{} is up to date", label, target);

        emit_git_progress(path, target, current_branch, "checkout");
        log::info!("[{}] Step 3: git checkout --detach {}", label, remote_ref);
        let checkout = run_git_in_cancellable(
            path,
            &["checkout", "--detach", &remote_ref, "--"],
            &format!("{} checkout detach target", label),
            timeout_secs,
            cancel_gen,
        )?;
        if !checkout.status.success() {
            let stderr = output_stderr(&checkout);
            log::error!("[{}] Step 3 FAILED: checkout => {}", label, stderr);
            return Err(format!("切换到 {} 分支失败: {}", target, stderr));
        }
        log::info!("[{}] Step 3 OK: detached at origin/{}", label, target);

        emit_git_progress(path, target, current_branch, "merge");
        log::info!("[{}] Step 4: git merge {}", label, current_branch);
        let merge = match run_git_in_cancellable(
            path,
            // --ff: keep "fast-forward when possible" even if the user set merge.ff=only.
            &[
                "merge",
                "--ff",
                "--no-edit",
                "-m",
                &merge_message,
                "--",
                &feature_ref,
            ],
            &format!("{} merge current", label),
            timeout_secs,
            cancel_gen,
        ) {
            Ok(output) => output,
            Err(err) => {
                let _ = run_git_cleanup(
                    path,
                    &["merge", "--abort"],
                    &format!("{} merge abort", label),
                );
                return Err(err);
            }
        };
        if !merge.status.success() {
            let stderr = output_stderr(&merge);
            let stdout = String::from_utf8_lossy(&merge.stdout).trim().to_string();
            log::error!(
                "[{}] Step 4 FAILED: merge => stderr={}, stdout={}",
                label,
                stderr,
                stdout
            );
            let _ = run_git_cleanup(
                path,
                &["merge", "--abort"],
                &format!("{} merge abort", label),
            );
            return Err(format!(
                "合并 {} 到 {} 失败: {}{}",
                current_branch,
                target,
                stderr,
                if stdout.is_empty() {
                    String::new()
                } else {
                    format!("\n{}", stdout)
                }
            ));
        }
        log::info!(
            "[{}] Step 4 OK: merged {} into origin/{}",
            label,
            current_branch,
            target
        );

        emit_git_progress(path, target, current_branch, "push");
        log::info!("[{}] Step 5: git push origin {}", label, push_refspec);
        let push = run_git_in_cancellable(
            path,
            &["push", "origin", "--no-verify", "--", &push_refspec],
            &format!("{} push target", label),
            timeout_secs,
            cancel_gen,
        )?;
        if push.status.success() {
            log::info!("[{}] Step 5 OK: pushed {}", label, target);
            return Ok(());
        }
        let stderr = output_stderr(&push);
        if attempt == 1 && is_push_rejected_non_fast_forward(&stderr) {
            log::warn!(
                "[{}] Step 5: push rejected (remote {} moved since fetch), retrying once: {}",
                label,
                target,
                stderr
            );
            continue;
        }
        log::error!("[{}] Step 5 FAILED: push => {}", label, stderr);
        return Err(format!("推送 {} 到远程失败: {}", target, stderr));
    }

    Err(format!("推送 {} 到远程失败: 重试后仍被远程拒绝", target))
}

/// Best-effort: bring the *local* `<target>` branch in line with what we just pushed.
/// Never fails the merge; returns human-readable notes for the result message.
fn sync_local_target_branch(path: &Path, target: &str, label: &str) -> Vec<String> {
    let mut notes = Vec::new();
    let target_ref = format!("refs/heads/{}", target);
    let remote_ref = format!("refs/remotes/origin/{}", target);
    let self_key = canonical_repo_key(path);

    let worktrees = match run_git_cleanup(
        path,
        &["worktree", "list", "--porcelain"],
        &format!("{} worktree list", label),
    ) {
        Ok(output) if output.status.success() => {
            parse_worktree_list_porcelain(&String::from_utf8_lossy(&output.stdout))
        }
        Ok(output) => {
            log::warn!(
                "[{}] Step 6: git worktree list failed, skipping local {} sync: {}",
                label,
                target,
                output_stderr(&output)
            );
            return notes;
        }
        Err(e) => {
            log::warn!(
                "[{}] Step 6: git worktree list failed, skipping local {} sync: {}",
                label,
                target,
                e
            );
            return notes;
        }
    };

    let holders: Vec<&std::path::PathBuf> = worktrees
        .iter()
        .filter(|(_, branch)| branch.as_deref() == Some(target_ref.as_str()))
        .map(|(wt_path, _)| wt_path)
        .collect();

    if holders.is_empty() {
        let (exists, is_ancestor, already_synced) = match open_repo(path) {
            Ok(repo) => match repo.find_reference(&target_ref) {
                Ok(local_ref) => match repo.find_reference(&remote_ref) {
                    Ok(rem_ref) => match (ref_commit_oid(&local_ref), ref_commit_oid(&rem_ref)) {
                        (Some(local_oid), Some(remote_oid)) if local_oid == remote_oid => {
                            (true, true, true)
                        }
                        (Some(local_oid), Some(remote_oid)) => {
                            let ancestor = graph_ahead_behind_cached(&repo, local_oid, remote_oid)
                                .map(|(ahead, _)| ahead == 0)
                                .unwrap_or(false);
                            (true, ancestor, false)
                        }
                        _ => (true, false, false),
                    },
                    Err(_) => (true, false, false),
                },
                Err(_) => (false, false, false),
            },
            Err(_) => {
                let exists = run_git_cleanup(
                    path,
                    &["rev-parse", "--verify", "--quiet", &target_ref],
                    &format!("{} verify local target", label),
                )
                .map(|output| output.status.success())
                .unwrap_or(false);
                if !exists {
                    (false, false, false)
                } else {
                    let is_ancestor = run_git_cleanup(
                        path,
                        &["merge-base", "--is-ancestor", &target_ref, &remote_ref],
                        &format!("{} local target is-ancestor", label),
                    )
                    .map(|output| output.status.success())
                    .unwrap_or(false);
                    (true, is_ancestor, false)
                }
            }
        };

        if !exists {
            log::info!(
                "[{}] Step 6: no local {} branch, nothing to sync",
                label,
                target
            );
            return notes;
        }

        if already_synced {
            log::info!(
                "[{}] Step 6 OK: local {} already matches origin/{}",
                label,
                target,
                target
            );
            notes.push(format!("✓ 本地 {} 分支已同步到 origin/{}", target, target));
            return notes;
        }

        if !is_ancestor {
            log::warn!(
                "[{}] Step 6: local {} has commits not on origin/{}, leaving it untouched",
                label,
                target,
                target
            );
            notes.push(format!("⚠ 本地 {} 含有未推送的提交，已保留未动", target));
            return notes;
        }

        match run_git_cleanup(
            path,
            &["branch", "-f", "--", target, &remote_ref],
            &format!("{} force-update local target", label),
        ) {
            Ok(output) if output.status.success() => {
                log::info!(
                    "[{}] Step 6 OK: local {} moved to origin/{}",
                    label,
                    target,
                    target
                );
                notes.push(format!("✓ 本地 {} 分支已同步到 origin/{}", target, target));
            }
            Ok(output) => {
                log::warn!(
                    "[{}] Step 6: git branch -f {} failed: {}",
                    label,
                    target,
                    output_stderr(&output)
                );
                notes.push(format!(
                    "⚠ 本地 {} 分支未能同步到 origin/{}（{}），请手动处理",
                    target,
                    target,
                    output_stderr(&output)
                ));
            }
            Err(e) => {
                log::warn!("[{}] Step 6: git branch -f {} failed: {}", label, target, e);
                notes.push(format!(
                    "⚠ 本地 {} 分支未能同步到 origin/{}（{}），请手动处理",
                    target, target, e
                ));
            }
        }
        return notes;
    }

    for wt_path in holders {
        let ff_label = format!("{} fast-forward worktree target", label);
        let _other_guard = if canonical_repo_key(wt_path) != self_key {
            match try_acquire_worktree_git_queue(wt_path, &ff_label) {
                Some(g) => Some(g),
                None => {
                    log::warn!(
                        "[{}] Step 6: {} is busy with another git op, skipping fast-forward for {}",
                        label,
                        wt_path.display(),
                        target
                    );
                    notes.push(format!(
                        "⚠ {}: 正在执行其他 Git 操作，本地 {} 未更新，请稍后手动同步",
                        wt_path.display(),
                        target
                    ));
                    continue;
                }
            }
        } else {
            None
        };
        let clean = wt_path.exists()
            && matches!(has_clean_tracked_tree(wt_path, &ff_label, None), Ok(true));
        let fast_forwarded = clean
            && run_git_cleanup(
                wt_path,
                &["merge", "--ff-only", "--", &remote_ref],
                &ff_label,
            )
            .map(|output| output.status.success())
            .unwrap_or(false);
        if fast_forwarded {
            log::info!(
                "[{}] Step 6 OK: {} on {} fast-forwarded to origin/{}",
                label,
                target,
                wt_path.display(),
                target
            );
            notes.push(format!(
                "✓ {} 上的 {} 已快进到最新",
                wt_path.display(),
                target
            ));
        } else {
            log::warn!(
                "[{}] Step 6: {} on {} not updated (dirty or not fast-forwardable)",
                label,
                target,
                wt_path.display()
            );
            notes.push(format!(
                "⚠ {}: 本地 {} 未更新（有未提交更改或无法快进），请手动处理",
                wt_path.display(),
                target
            ));
        }
    }
    notes
}

/// `git checkout <branch> --`; returns a warning suffix for the user message when it fails.
/// Always runs uncancellable (with a short hard timeout) so cancellation/timeout never leaves
/// the worktree stranded in detached HEAD.
fn restore_original_branch(path: &Path, branch: &str, label: &str) -> Option<String> {
    log::info!("[{}] Step 7: git checkout {}", label, branch);
    let failure = match run_git_cleanup(
        path,
        &["checkout", branch, "--"],
        &format!("{} restore original branch", label),
    ) {
        Ok(output) if output.status.success() => {
            log::info!("[{}] Step 7 OK: back on {}", label, branch);
            return None;
        }
        Ok(output) => output_stderr(&output),
        Err(e) => e,
    };
    log::error!(
        "[{}] Step 7 FAILED: could not restore {}: {}",
        label,
        branch,
        failure
    );
    Some(format!(
        "\n⚠ 切回 {} 失败: {}，请手动执行 git checkout {}",
        branch, failure, branch
    ))
}

/// Merge the worktree's current branch into `origin/<target>` and push it back.
///
/// The local `<target>` branch is deliberately never checked out: we fetch the remote tip,
/// detach onto it, merge, and push `HEAD:refs/heads/<target>`. That way a stale or diverged
/// local `<target>`, or `<target>` being checked out in the main / another linked worktree,
/// can neither block the merge nor leak junk merge commits into the remote. Afterwards the
/// local `<target>` (wherever it lives) is fast-forwarded on a best-effort basis.
///
/// The per-worktree FIFO queue lock is held across the entire flow (including Step 7 branch
/// restoration) so a subsequent operation (e.g. merge-to-uat after merge-to-test) can never
/// observe the intermediate detached HEAD state.
fn merge_current_branch_into_remote_target(
    path: &Path,
    target: &str,
    label: &str,
) -> Result<String, String> {
    crate::utils::validate_git_ref_name(target)?;
    let queue_guard = acquire_worktree_git_queue(path, &format!("合并到 {}", target), target)?;
    let cancel_gen = queue_guard.cancel_gen();

    log::info!("[{}] ===== START merge into {} =====", label, target);
    log::info!("[{}] path={}, target={}", label, path.display(), target);

    let current_branch = current_branch_for_merge(path)?;
    validate_git_ref_name(&current_branch)?;
    log::info!("[{}] current_branch={}", label, current_branch);
    validate_merge_source_branch(path, &current_branch, target)?;

    // Step 1: refuse to shuffle HEAD around on top of uncommitted tracked changes.
    emit_git_progress(path, target, &current_branch, "status");
    log::info!(
        "[{}] Step 1: checking for uncommitted tracked changes",
        label
    );
    if !has_clean_tracked_tree(path, label, Some(cancel_gen))? {
        log::warn!(
            "[{}] Step 1 FAILED: uncommitted tracked changes on {}",
            label,
            current_branch
        );
        return Err(format!(
            "当前分支有未提交的更改，请先提交或 git stash 贮藏后再合并到 {}",
            target
        ));
    }
    log::info!("[{}] Step 1 OK: tracked working tree is clean", label);

    // Steps 2-5
    let pipeline = fetch_merge_push_remote_target(path, &current_branch, target, label, cancel_gen);

    let notes = if pipeline.is_ok() {
        emit_git_progress(path, target, &current_branch, "syncLocal");
        log::info!("[{}] Step 6: syncing local {} branch", label, target);
        sync_local_target_branch(path, target, label)
    } else {
        Vec::new()
    };

    emit_git_progress(path, target, &current_branch, "restore");
    let restore_warning = restore_original_branch(path, &current_branch, label);

    match pipeline {
        Ok(()) => {
            let mut message = format!("成功将 {} 合并到 {}", current_branch, target);
            if !notes.is_empty() {
                message.push_str("\n\n");
                message.push_str(&notes.join("\n"));
            }
            if let Some(warning) = restore_warning {
                message.push_str(&warning);
            }
            log::info!("[{}] ===== DONE merge into {} =====", label, target);
            Ok(message)
        }
        Err(mut error) => {
            if let Some(warning) = restore_warning {
                error.push_str(&warning);
            }
            log::error!("[{}] ===== FAILED merge into {} =====", label, target);
            Err(error)
        }
    }
}

/// Merge current branch to test branch
pub fn merge_to_test_branch(path: &Path, test_branch: &str) -> Result<String, String> {
    validate_git_ref_name(test_branch)?;
    merge_current_branch_into_remote_target(path, test_branch, "merge-test")
}

/// Merge current branch to base branch
pub fn merge_to_base_branch(path: &Path, base_branch: &str) -> Result<String, String> {
    validate_git_ref_name(base_branch)?;
    merge_current_branch_into_remote_target(path, base_branch, "merge-base")
}

fn get_branch_diff_stats_via_cli(
    path: &Path,
    base_branch: &str,
    test_branch: Option<&str>,
) -> BranchDiffStats {
    let mut stats = BranchDiffStats {
        ahead: 0,
        behind: 0,
        changed_files: 0,
        unpushed_commits: 0,
        ahead_of_test: 0,
    };

    if let Some(head_oid) = git_ref_oid(path, "HEAD") {
        let base_ref = format!("refs/remotes/origin/{}", base_branch);
        if let Some(base_oid) = git_ref_oid(path, &base_ref) {
            if let Some((ahead, behind)) = git_rev_list_ahead_behind(path, &head_oid, &base_oid) {
                stats.ahead = ahead;
                stats.behind = behind;
            }
        }

        let current_branch = resolve_current_branch(path, None);
        if is_named_branch(&current_branch) {
            let remote_ref_name = format!("refs/remotes/origin/{}", current_branch);
            if let Some(remote_oid) = git_ref_oid(path, &remote_ref_name) {
                if let Some((ahead, _)) = git_rev_list_ahead_behind(path, &head_oid, &remote_oid) {
                    stats.unpushed_commits = ahead;
                }
            } else {
                stats.unpushed_commits = stats.ahead;
            }
        }

        if let Some(test) = test_branch {
            let test_ref_name = format!("refs/remotes/origin/{}", test);
            if let Some(test_oid) = git_ref_oid(path, &test_ref_name) {
                if let Some((ahead, _)) = git_rev_list_ahead_behind(path, &head_oid, &test_oid) {
                    stats.ahead_of_test = ahead;
                    log::info!("[diff-stats] ahead_of_test={} (vs {})", ahead, test);
                }
            } else {
                log::warn!(
                    "[diff-stats] Cannot find test branch ref '{}' via CLI",
                    test_ref_name
                );
            }
        } else {
            log::info!("[diff-stats] No test_branch provided, skipping ahead_of_test");
        }
    }

    stats.changed_files = count_uncommitted_via_git(path, true).unwrap_or(0);
    stats
}

/// Get branch diff statistics
pub fn get_branch_diff_stats(
    path: &Path,
    base_branch: &str,
    test_branch: Option<&str>,
) -> BranchDiffStats {
    // Normalize empty string to None
    let test_branch = test_branch.filter(|s| !s.is_empty());
    log::info!(
        "[diff-stats] path={}, base_branch={}, test_branch={:?}",
        path.display(),
        base_branch,
        test_branch
    );
    if validate_git_ref_name(base_branch).is_err()
        || test_branch.is_some_and(|t| validate_git_ref_name(t).is_err())
    {
        return BranchDiffStats {
            ahead: 0,
            behind: 0,
            changed_files: 0,
            unpushed_commits: 0,
            ahead_of_test: 0,
        };
    }
    let repo = match open_repo(path) {
        Ok(r) => r,
        Err(e) => {
            if path.join(".git").exists() {
                log_open_repo_fallback(path, &e);
                return get_branch_diff_stats_via_cli(path, base_branch, test_branch);
            }
            return BranchDiffStats {
                ahead: 0,
                behind: 0,
                changed_files: 0,
                unpushed_commits: 0,
                ahead_of_test: 0,
            };
        }
    };

    let mut stats = BranchDiffStats {
        ahead: 0,
        behind: 0,
        changed_files: 0,
        unpushed_commits: 0,
        ahead_of_test: 0,
    };

    let head = repo.head().ok();
    let head_oid = head.as_ref().and_then(ref_commit_oid);

    // Get ahead/behind count relative to base branch
    if let Some(head_oid) = head_oid {
        if let Ok(base_ref) = repo.find_reference(&format!("refs/remotes/origin/{}", base_branch)) {
            if let Some(base_oid) = ref_commit_oid(&base_ref) {
                if let Ok((ahead, behind)) = graph_ahead_behind_cached(&repo, head_oid, base_oid) {
                    stats.ahead = ahead;
                    stats.behind = behind;
                }
            }
        }

        // Get unpushed commits (HEAD vs origin/<current_branch>)
        let current_branch = resolve_current_branch(path, Some(&repo));
        if is_named_branch(&current_branch) {
            let remote_ref_name = format!("refs/remotes/origin/{}", current_branch);
            if let Ok(remote_ref) = repo.find_reference(&remote_ref_name) {
                if let Some(remote_oid) = ref_commit_oid(&remote_ref) {
                    if let Ok((ahead, _)) = graph_ahead_behind_cached(&repo, head_oid, remote_oid) {
                        stats.unpushed_commits = ahead;
                    }
                }
            } else {
                // Remote branch doesn't exist — all commits ahead of base are unpushed
                stats.unpushed_commits = stats.ahead;
            }
        }

        // Get ahead count relative to test branch
        if let Some(test) = test_branch {
            let test_ref_name = format!("refs/remotes/origin/{}", test);
            match repo.find_reference(&test_ref_name) {
                Ok(test_ref) => {
                    if let Some(test_oid) = ref_commit_oid(&test_ref) {
                        if let Ok((ahead, _)) = graph_ahead_behind_cached(&repo, head_oid, test_oid)
                        {
                            stats.ahead_of_test = ahead;
                            log::info!("[diff-stats] ahead_of_test={} (vs {})", ahead, test);
                        }
                    }
                }
                Err(e) => {
                    log::warn!(
                        "[diff-stats] Cannot find test branch ref '{}': {}",
                        test_ref_name,
                        e
                    );
                }
            }
        } else {
            log::info!("[diff-stats] No test_branch provided, skipping ahead_of_test");
        }
    }

    // Get changed files count (uses fast git CLI with libgit2 fallback)
    stats.changed_files = count_uncommitted_changes(path, &repo, true);

    stats
}

/// Detect git platform (GitHub or GitLab)
#[derive(Debug, PartialEq)]
pub enum GitPlatform {
    GitHub,
    GitLab,
    Unknown,
}

fn get_remote_origin_url(path: &Path) -> Result<String, String> {
    let output = git_command_in(path)
        .arg("remote")
        .arg("get-url")
        .arg("origin")
        .output()
        .map_err(|e| format!("Failed to get remote URL: {}", e))?;
    if !output.status.success() {
        return Err(format!(
            "Failed to get remote URL: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn remote_url_to_web_url(remote_url: &str) -> Option<String> {
    let url = remote_url.trim();
    if let Some(rest) = url.strip_prefix("git@") {
        let parts: Vec<&str> = rest.splitn(2, ':').collect();
        if parts.len() == 2 {
            let host = parts[0];
            let path = parts[1].trim_end_matches(".git");
            return Some(format!("https://{}/{}", host, path));
        }
    }
    if url.starts_with("https://") || url.starts_with("http://") {
        return Some(url.trim_end_matches(".git").to_string());
    }
    None
}

fn get_current_branch_inner(path: &Path) -> Result<String, String> {
    let output = git_command_in(path)
        .arg("rev-parse")
        .arg("--abbrev-ref")
        .arg("HEAD")
        .output()
        .map_err(|e| format!("Failed to get current branch: {}", e))?;
    if !output.status.success() {
        return Err("Failed to get current branch".to_string());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

pub fn detect_git_platform(path: &Path) -> Result<GitPlatform, String> {
    let remote_output = git_command_in(path)
        .arg("remote")
        .arg("-v")
        .output()
        .map_err(|e| format!("Failed to execute git remote: {}", e))?;

    if !remote_output.status.success() {
        return Err(format!(
            "Git remote failed: {}",
            String::from_utf8_lossy(&remote_output.stderr)
        ));
    }

    let output_str = String::from_utf8_lossy(&remote_output.stdout);

    // Check for GitHub
    if output_str.contains("github.com") {
        return Ok(GitPlatform::GitHub);
    }

    // Check for GitLab
    if output_str.contains("gitlab.com") || output_str.contains("gitlab") {
        return Ok(GitPlatform::GitLab);
    }

    Ok(GitPlatform::Unknown)
}

/// Create a pull request using gh CLI (GitHub) or git push options (GitLab)
pub fn create_pull_request(
    path: &Path,
    base_branch: &str,
    title: &str,
    body: &str,
) -> Result<String, String> {
    validate_git_ref_name(base_branch)?;
    let queue_guard = acquire_worktree_git_queue(path, "创建 PR/MR", base_branch)?;
    let cancel_gen = queue_guard.cancel_gen();

    log::info!(
        "[git] Creating pull request: path={}, base_branch={}, title='{}'",
        path.display(),
        base_branch,
        title
    );

    // Detect platform
    let platform = detect_git_platform(path)?;
    log::info!("[git] Detected platform: {:?}", platform);

    let current_branch = get_current_branch_inner(path)?;
    validate_git_ref_name(&current_branch)?;

    match platform {
        GitPlatform::GitHub => {
            // Helper: build compare URL for browser-based PR creation
            let build_compare_url = || -> Option<String> {
                let remote_url = get_remote_origin_url(path).ok()?;
                let web_url = remote_url_to_web_url(&remote_url)?;
                Some(format!(
                    "{}/compare/{}...{}?expand=1&title={}&body={}",
                    web_url,
                    urlencoding::encode(base_branch),
                    urlencoding::encode(&current_branch),
                    urlencoding::encode(title),
                    urlencoding::encode(body)
                ))
            };

            // Check if gh CLI is available
            log::info!("[git] Checking gh CLI availability");
            let mut gh_ver_cmd = command_without_window("gh");
            gh_ver_cmd.arg("--version");
            let gh_available = run_command_with_timeout_opts(
                &mut gh_ver_cmd,
                "gh version",
                Duration::from_secs(10),
                Some((path, cancel_gen)),
            )
            .map(|o| o.status.success())
            .unwrap_or(false);

            if !gh_available {
                log::info!("[git] gh CLI not available, falling back to browser URL");
                return if let Some(url) = build_compare_url() {
                    log::info!("[git] Browser PR URL: {}", url);
                    Ok(url)
                } else {
                    Err(
                        "gh CLI is not installed. Please install it from https://cli.github.com/"
                            .to_string(),
                    )
                };
            }

            // Create PR using gh CLI
            log::info!(
                "[git] Running: gh pr create --base {} --title '{}'",
                base_branch,
                title
            );
            let mut pr_cmd = command_without_window("gh");
            pr_cmd
                .arg("pr")
                .arg("create")
                .arg("--base")
                .arg(base_branch)
                .arg("--title")
                .arg(title)
                .arg("--body")
                .arg(body)
                .current_dir(path);
            let pr_output = run_command_with_timeout_opts(
                &mut pr_cmd,
                "gh pr create",
                Duration::from_secs(get_effective_ipc_timeout_seconds()),
                Some((path, cancel_gen)),
            )
            .map_err(|e| {
                if is_cancelled_error(&e) {
                    e
                } else {
                    format!("Failed to execute gh pr create: {}", e)
                }
            })?;

            if !pr_output.status.success() {
                let stderr = String::from_utf8_lossy(&pr_output.stderr);
                log::error!("[git] gh pr create failed: {}", stderr);
                // Fall back to browser URL (e.g. branch not yet pushed, auth issue)
                if let Some(url) = build_compare_url() {
                    log::info!("[git] Falling back to browser PR URL: {}", url);
                    return Ok(url);
                }
                return Err(format!("Failed to create PR: {}", stderr));
            }

            let pr_url = String::from_utf8_lossy(&pr_output.stdout)
                .trim()
                .to_string();
            log::info!("[git] Successfully created GitHub PR: {}", pr_url);
            Ok(pr_url)
        }
        GitPlatform::GitLab => {
            log::info!("[git] Creating GitLab MR");

            // Helper: build browser URL for GitLab MR creation
            let build_mr_browser_url = || -> Option<String> {
                let remote_url = get_remote_origin_url(path).ok()?;
                let web_url = remote_url_to_web_url(&remote_url)?;
                Some(format!(
                    "{}/-/merge_requests/new?merge_request[source_branch]={}&merge_request[target_branch]={}&merge_request[title]={}&merge_request[description]={}",
                    web_url,
                    urlencoding::encode(&current_branch),
                    urlencoding::encode(base_branch),
                    urlencoding::encode(title),
                    urlencoding::encode(body)
                ))
            };

            // Try: push with merge request creation options (GitLab push options)
            log::info!(
                "[git] Running: git push -u origin {} with MR options (target={})",
                current_branch,
                base_branch
            );
            let mut push_cmd = git_command();
            push_cmd
                .arg("-C")
                .arg(path)
                .args([
                    "push",
                    "-u",
                    "origin",
                    "--no-verify",
                    "-o",
                    "merge_request.create",
                ])
                .arg("-o")
                .arg(format!("merge_request.target={}", base_branch))
                .arg("-o")
                .arg(format!("merge_request.title={}", title))
                .arg("-o")
                .arg(format!("merge_request.description={}", body))
                .arg("--")
                .arg(&current_branch);
            let push_output = run_command_with_timeout_opts(
                &mut push_cmd,
                "create pull request gitlab push",
                Duration::from_secs(get_effective_ipc_timeout_seconds()),
                Some((path, cancel_gen)),
            )
            .map_err(|e| {
                if is_cancelled_error(&e) {
                    e
                } else {
                    format!("Failed to push and create MR: {}", e)
                }
            })?;

            if !push_output.status.success() {
                let stderr = String::from_utf8_lossy(&push_output.stderr);
                log::error!("[git] GitLab push+MR failed: {}", stderr);
                // Fall back to browser URL
                if let Some(url) = build_mr_browser_url() {
                    log::info!("[git] Falling back to browser MR URL: {}", url);
                    return Ok(url);
                }
                return Err(format!("Failed to create MR: {}", stderr));
            }
            // Extract MR URL from push stderr output
            let output_str = String::from_utf8_lossy(&push_output.stderr);
            for line in output_str.lines() {
                if line.contains("merge_request") || line.contains("/merge_requests/") {
                    if let Some(url_start) = line.find("http") {
                        let url_part = &line[url_start..];
                        let url = if let Some(url_end) = url_part.find(char::is_whitespace) {
                            url_part[..url_end].to_string()
                        } else {
                            url_part.to_string()
                        };
                        log::info!("[git] GitLab MR URL extracted: {}", url);
                        return Ok(url);
                    }
                }
            }

            // URL not in push output - return browser URL for user to open
            log::info!(
                "[git] GitLab MR created for branch {} -> {} (URL not extracted, using browser fallback)",
                current_branch,
                base_branch
            );
            if let Some(url) = build_mr_browser_url() {
                Ok(url)
            } else {
                Ok(format!(
                    "MR created successfully for branch {} -> {}",
                    current_branch, base_branch
                ))
            }
        }
        GitPlatform::Unknown => {
            log::error!("[git] Unknown git platform, cannot create PR");
            Err("Unknown git platform. Only GitHub and GitLab are supported.".to_string())
        }
    }
}

fn canonicalize_fetch_key(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

pub(crate) fn resolve_git_common_dir(path: &Path) -> PathBuf {
    if let Ok(repo) = open_repo(path) {
        return canonicalize_fetch_key(repo.commondir());
    }
    let output = crate::utils::run_git_command_with_timeout_secs(
        &["rev-parse", "--git-common-dir"],
        &path.to_string_lossy(),
        10,
    );
    let raw = match output {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).trim().to_string(),
        _ => return canonicalize_fetch_key(path),
    };
    if raw.is_empty() {
        return canonicalize_fetch_key(path);
    }
    let parsed = PathBuf::from(&raw);
    let abs = if parsed.is_absolute() {
        parsed
    } else {
        path.join(parsed)
    };
    canonicalize_fetch_key(&abs)
}

fn compact_git_stderr(stderr: &str) -> String {
    let one_line = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(2)
        .collect::<Vec<_>>()
        .join("; ");
    truncate_log_text(&mask_url_credentials(&one_line), 300)
}

fn is_ref_lock_race(stderr: &str) -> bool {
    stderr.contains("cannot lock ref") || stderr.contains("unable to update local ref")
}

/// Fetch from remote origin (updates remote-tracking branches).
/// Serialized per worktree (FIFO queue) and across sibling worktrees sharing a git common dir
/// so concurrent `git fetch` cannot fight over `refs/remotes/origin/*` or collide with merges.
pub fn fetch_remote(path: &Path) -> Result<(), String> {
    let queue_guard = acquire_worktree_git_queue(path, "刷新远程状态", "")?;
    let cancel_gen = queue_guard.cancel_gen();
    let _fetch_gate = acquire_fetch_gate_with_timeout(
        resolve_git_common_dir(path),
        path,
        cancel_gen,
        Duration::from_secs(get_effective_ipc_timeout_seconds()),
    )?;
    match fetch_remote_unlocked(path, cancel_gen) {
        Ok(()) => Ok(()),
        Err(err) if is_cancelled_error(&err) => Err(err),
        Err(stderr) if is_ref_lock_race(&stderr) => {
            std::thread::sleep(Duration::from_millis(80));
            fetch_remote_unlocked(path, cancel_gen).map_err(|stderr| {
                if is_cancelled_error(&stderr) {
                    return stderr;
                }
                log::warn!(
                    "[git] fetch failed path={} {}",
                    path.display(),
                    compact_git_stderr(&stderr)
                );
                format!("Git fetch failed: {stderr}")
            })
        }
        Err(stderr) => {
            log::warn!(
                "[git] fetch failed path={} {}",
                path.display(),
                compact_git_stderr(&stderr)
            );
            Err(format!("Git fetch failed: {stderr}"))
        }
    }
}

fn fetch_remote_unlocked(path: &Path, cancel_gen: u64) -> Result<(), String> {
    let mut fetch_cmd = git_command();
    fetch_cmd
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .arg("-C")
        .arg(path)
        .args(["-c", "protocol.version=2", "fetch", "origin"]);
    let output = run_command_with_timeout_opts(
        &mut fetch_cmd,
        "fetch remote",
        Duration::from_secs(get_effective_ipc_timeout_seconds()),
        Some((path, cancel_gen)),
    )
    .map_err(|e| {
        if is_cancelled_error(&e) {
            e
        } else {
            format!("Failed to execute git fetch: {e}")
        }
    })?;

    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    log::debug!("[git] fetch ok path={}", path.display());
    Ok(())
}
/// Check if a remote branch exists
pub fn check_remote_branch_exists(path: &Path, branch_name: &str) -> Result<bool, String> {
    validate_git_ref_name(branch_name)?;
    log::debug!(
        "[git] Checking remote branch exists: path={}, branch=origin/{}",
        path.display(),
        branch_name
    );
    // Check locally if the remote-tracking branch exists via libgit2 (no subprocess / network).
    // Remote-tracking branches are updated by git fetch/pull/push operations.
    let ref_name = format!("refs/remotes/origin/{}", branch_name);
    let exists = match open_repo(path) {
        Ok(repo) => repo.find_reference(&ref_name).is_ok(),
        Err(e) => {
            if path.join(".git").exists() {
                log_open_repo_fallback(path, &e);
                let mut check_cmd = git_command();
                check_cmd
                    .arg("--no-optional-locks")
                    .arg("-C")
                    .arg(path)
                    .args(["rev-parse", "--git-dir"]);
                let valid_repo = run_command_with_timeout_quiet(
                    &mut check_cmd,
                    "check git dir",
                    Duration::from_secs(5),
                )
                .map(|out| out.status.success())
                .unwrap_or(false);
                if valid_repo {
                    git_ref_oid(path, &ref_name).is_some()
                } else {
                    log::error!(
                        "[git] Branch check failed for origin/{}: {}",
                        branch_name,
                        e
                    );
                    return Err(format!("Git branch check failed: {}", e));
                }
            } else {
                log::error!(
                    "[git] Branch check failed for origin/{}: {}",
                    branch_name,
                    e
                );
                return Err(format!("Git branch check failed: {}", e));
            }
        }
    };
    log::debug!(
        "[git] Remote branch origin/{} exists: {}",
        branch_name,
        exists
    );
    Ok(exists)
}

/// Get list of remote branches directly via `ls-remote` (no redundant full `git fetch`).
pub fn get_remote_branches(path: &Path) -> Result<Vec<String>, String> {
    log::info!("[git] Getting remote branches: path={}", path.display());
    log::info!("[git] Running git -c protocol.version=2 ls-remote --heads origin");
    let mut ls_remote_cmd = git_command();
    ls_remote_cmd
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .arg("-C")
        .arg(path)
        .args(["-c", "protocol.version=2", "ls-remote", "--heads", "origin"]);
    let ls_remote_output = run_git_logged(&mut ls_remote_cmd, "get remote branches ls-remote")
        .map_err(|e| format!("Failed to execute git ls-remote: {}", e))?;

    if !ls_remote_output.status.success() {
        let stderr = String::from_utf8_lossy(&ls_remote_output.stderr);
        log::error!("[git] FAILED: git ls-remote: {}", stderr);
        return Err(format!("Git ls-remote failed: {}", stderr));
    }

    let output_str = String::from_utf8_lossy(&ls_remote_output.stdout);
    let branches: Vec<String> = output_str
        .lines()
        .filter_map(|line| {
            // Format: <hash>\trefs/heads/<branch-name>
            let parts: Vec<&str> = line.split('\t').collect();
            if parts.len() == 2 {
                parts[1].strip_prefix("refs/heads/").map(|s| s.to_string())
            } else {
                None
            }
        })
        .collect();

    log::info!("[git] Found {} remote branches", branches.len());
    Ok(branches)
}

/// Get combined git diff for AI commit message generation
pub fn get_git_diff(path: &Path) -> Result<String, String> {
    log::info!("[git] Getting diff for: {}", path.display());

    // Get staged diff
    let staged = git_command_in(path)
        .args(["diff", "--cached", "--stat"])
        .output()
        .map_err(|e| format!("Failed to get staged diff: {}", e))?;

    // Get unstaged diff (tracked files)
    let unstaged = git_command_in(path)
        .args(["diff", "--stat"])
        .output()
        .map_err(|e| format!("Failed to get unstaged diff: {}", e))?;

    // Get untracked files
    let untracked = git_command_in(path)
        .args(["ls-files", "--others", "--exclude-standard"])
        .output()
        .map_err(|e| format!("Failed to get untracked files: {}", e))?;

    // Also get a compact diff of actual content changes (limited size for AI)
    let content_diff = git_command_in(path)
        .args(["diff", "HEAD", "--no-color", "-U2"])
        .output()
        .map_err(|e| format!("Failed to get content diff: {}", e))?;

    let mut result = String::new();

    let staged_str = String::from_utf8_lossy(&staged.stdout);
    if !staged_str.trim().is_empty() {
        result.push_str("Staged changes:\n");
        result.push_str(&staged_str);
        result.push('\n');
    }

    let unstaged_str = String::from_utf8_lossy(&unstaged.stdout);
    if !unstaged_str.trim().is_empty() {
        result.push_str("Unstaged changes:\n");
        result.push_str(&unstaged_str);
        result.push('\n');
    }

    let untracked_str = String::from_utf8_lossy(&untracked.stdout);
    if !untracked_str.trim().is_empty() {
        result.push_str("New files:\n");
        result.push_str(&untracked_str);
        result.push('\n');
    }

    let diff_str = String::from_utf8_lossy(&content_diff.stdout);
    if !diff_str.trim().is_empty() {
        // Truncate to ~4000 chars to keep token usage reasonable
        let truncated: String = diff_str.chars().take(4000).collect();
        result.push_str("Diff:\n");
        result.push_str(&truncated);
        if diff_str.len() > 4000 {
            result.push_str("\n... (truncated)");
        }
    }

    if result.trim().is_empty() {
        return Err("No changes to commit".to_string());
    }

    Ok(result)
}

/// Stage all changes and commit with the given message
pub fn commit_all(
    path: &Path,
    message: &str,
    author_name: Option<&str>,
    author_email: Option<&str>,
    skip_hooks: bool,
) -> Result<String, String> {
    let queue_guard = acquire_worktree_git_queue(path, "提交更改", "")?;
    let cancel_gen = queue_guard.cancel_gen();

    log::info!(
        "[git] Committing all changes at: {}, skip_hooks={}",
        path.display(),
        skip_hooks
    );

    emit_git_progress(path, "", "", "commitStage");
    let timeout_secs = get_effective_ipc_timeout_seconds();
    let add_output = run_git_in_cancellable(
        path,
        &["add", "-A"],
        "commit stage all",
        timeout_secs,
        cancel_gen,
    )
    .map_err(|e| {
        if is_cancelled_error(&e) {
            e
        } else {
            format!("Failed to stage changes: {}", e)
        }
    })?;

    if !add_output.status.success() {
        let stderr = String::from_utf8_lossy(&add_output.stderr);
        return Err(format!("git add failed: {}", stderr));
    }

    emit_git_progress(path, "", "", "commitWrite");
    let mut cmd = git_command();
    cmd.arg("-C").arg(path);
    if let Some(name) = author_name {
        cmd.env("GIT_AUTHOR_NAME", name)
            .env("GIT_COMMITTER_NAME", name);
    }
    if let Some(email) = author_email {
        cmd.env("GIT_AUTHOR_EMAIL", email)
            .env("GIT_COMMITTER_EMAIL", email);
    }
    let mut args = vec!["commit", "-m", message];
    if skip_hooks {
        args.push("--no-verify");
    }
    cmd.args(args);
    let commit_output = run_command_with_timeout_opts(
        &mut cmd,
        "commit all",
        Duration::from_secs(timeout_secs),
        Some((path, cancel_gen)),
    )
    .map_err(|e| {
        if is_cancelled_error(&e) {
            e
        } else {
            format!("Failed to commit: {}", e)
        }
    })?;

    if !commit_output.status.success() {
        let stderr = String::from_utf8_lossy(&commit_output.stderr);
        return Err(format!("git commit failed: {}", stderr));
    }

    let stdout = String::from_utf8_lossy(&commit_output.stdout)
        .trim()
        .to_string();
    log::info!("[git] Commit successful: {}", stdout);
    Ok(format!("Committed: {}", message))
}

/// Get local git user.name and user.email config
pub fn get_git_user_config(path: &Path) -> Result<(Option<String>, Option<String>), String> {
    let name_output = git_command_in(path)
        .args(["config", "--local", "user.name"])
        .output()
        .map_err(|e| format!("Failed to get user.name: {}", e))?;
    let name = if name_output.status.success() {
        Some(
            String::from_utf8_lossy(&name_output.stdout)
                .trim()
                .to_string(),
        )
    } else {
        None
    };

    let email_output = git_command_in(path)
        .args(["config", "--local", "user.email"])
        .output()
        .map_err(|e| format!("Failed to get user.email: {}", e))?;
    let email = if email_output.status.success() {
        Some(
            String::from_utf8_lossy(&email_output.stdout)
                .trim()
                .to_string(),
        )
    } else {
        None
    };

    Ok((name, email))
}

/// Set local git user.name and user.email config
pub fn set_git_user_config(
    path: &Path,
    name: Option<&str>,
    email: Option<&str>,
) -> Result<(), String> {
    if let Some(name) = name {
        let output = git_command_in(path)
            .args(["config", "user.name", name])
            .output()
            .map_err(|e| format!("Failed to set user.name: {}", e))?;
        if !output.status.success() {
            return Err(format!(
                "git config user.name failed: {}",
                String::from_utf8_lossy(&output.stderr)
            ));
        }
    }
    if let Some(email) = email {
        let output = git_command_in(path)
            .args(["config", "user.email", email])
            .output()
            .map_err(|e| format!("Failed to set user.email: {}", e))?;
        if !output.status.success() {
            return Err(format!(
                "git config user.email failed: {}",
                String::from_utf8_lossy(&output.stderr)
            ));
        }
    }
    Ok(())
}

// ==================== Changed Files API ====================

#[derive(Debug, Serialize, Clone)]
pub struct ChangedFile {
    pub path: String,
    pub status: String, // "M" | "A" | "D" | "R" | "?" (untracked) | "C" (copied)
    pub staged: bool,
}

/// Get list of changed files in a git repo using `git status --porcelain=v1`.
pub fn get_changed_files(path: &Path) -> Result<Vec<ChangedFile>, String> {
    let output = git_command_in(path)
        .args(["status", "--porcelain=v1"])
        .output()
        .map_err(|e| format!("Failed to get git status: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("git status failed: {}", stderr));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut files = Vec::new();

    for line in stdout.lines() {
        if line.len() < 4 {
            continue;
        }
        let index_status = line.chars().next().unwrap_or(' ');
        let worktree_status = line.chars().nth(1).unwrap_or(' ');
        let file_path = line[3..].to_string();

        // Handle rename: "R  old -> new"
        let file_path = if file_path.contains(" -> ") {
            file_path
                .split(" -> ")
                .last()
                .unwrap_or(&file_path)
                .to_string()
        } else {
            file_path
        };

        // Determine status and staged state
        let (status, staged) = match (index_status, worktree_status) {
            ('?', '?') => ("?".to_string(), false), // untracked
            ('A', _) => ("A".to_string(), true),    // added (staged)
            ('D', _) => ("D".to_string(), true),    // deleted (staged)
            ('R', _) => ("R".to_string(), true),    // renamed (staged)
            ('C', _) => ("C".to_string(), true),    // copied (staged)
            ('M', _) => ("M".to_string(), true),    // modified (staged)
            (_, 'M') => ("M".to_string(), false),   // modified (unstaged)
            (_, 'D') => ("D".to_string(), false),   // deleted (unstaged)
            _ => ("M".to_string(), false),          // fallback
        };

        files.push(ChangedFile {
            path: file_path,
            status,
            staged,
        });
    }

    Ok(files)
}

#[derive(Debug, Serialize, Clone)]
pub struct FileDiff {
    pub file_path: String,
    pub old_content: String,
    pub new_content: String,
    pub is_new: bool,
    pub is_deleted: bool,
    pub is_binary: bool,
}

/// Get old (HEAD) and new (working tree) content for a single file for side-by-side diff.
pub fn get_file_diff(path: &Path, file_path: &str) -> Result<FileDiff, String> {
    // Security: `file_path` is client-controlled and this is reachable over the shared HTTP
    // surface. Constrain the read to within the repository so a remote client cannot exfiltrate
    // arbitrary host files (e.g. /etc/passwd, ~/.ssh/id_rsa, .env) via an absolute path or `..`
    // traversal. Note `Path::join` silently discards the base when the arg is absolute.
    validate_relative_normal_path(file_path, "Invalid file path")
        .map_err(|_| "Invalid file path".to_string())?;

    let full_path = path.join(file_path);

    // Defense-in-depth: if the resolved file exists, ensure it did not escape the repo root
    // through a symlink. Non-existent (deleted) files cannot be canonicalized, so they skip
    // this check but are already covered by the lexical guard above.
    if full_path.exists() {
        match (path.canonicalize(), full_path.canonicalize()) {
            (Ok(root), Ok(resolved)) if resolved.starts_with(&root) => {}
            _ => return Err("Invalid file path".to_string()),
        }
    }

    // Try to get old content from HEAD
    let old_output = git_command_in(path)
        .args(["show", &format!("HEAD:{}", file_path), "--"])
        .output();

    let old_content = match old_output {
        Ok(out) if out.status.success() => {
            // Check if binary
            let raw = &out.stdout;
            if raw.contains(&0u8) {
                return Ok(FileDiff {
                    file_path: file_path.to_string(),
                    old_content: String::new(),
                    new_content: String::new(),
                    is_new: false,
                    is_deleted: false,
                    is_binary: true,
                });
            }
            String::from_utf8_lossy(raw).to_string()
        }
        _ => String::new(), // File doesn't exist in HEAD (new file)
    };

    let is_new = old_content.is_empty();

    // Get new content from working tree
    let new_content = if full_path.exists() {
        match std::fs::read(&full_path) {
            Ok(bytes) => {
                if bytes.contains(&0u8) {
                    return Ok(FileDiff {
                        file_path: file_path.to_string(),
                        old_content: String::new(),
                        new_content: String::new(),
                        is_new,
                        is_deleted: false,
                        is_binary: true,
                    });
                }
                String::from_utf8_lossy(&bytes).to_string()
            }
            Err(_) => String::new(),
        }
    } else {
        String::new() // File deleted
    };

    let is_deleted = new_content.is_empty() && !is_new;

    Ok(FileDiff {
        file_path: file_path.to_string(),
        old_content,
        new_content,
        is_new,
        is_deleted,
        is_binary: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serial_test::serial;
    use std::process::Command;
    use tempfile::TempDir;

    fn run_git(repo: &Path, args: &[&str]) {
        let output = Command::new("git")
            .args(args)
            .current_dir(repo)
            .output()
            .expect("run git command");
        assert!(
            output.status.success(),
            "git {:?} failed\nstdout:\n{}\nstderr:\n{}",
            args,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn git_output(repo: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(repo)
            .output()
            .expect("run git command");
        assert!(
            output.status.success(),
            "git {:?} failed\nstdout:\n{}\nstderr:\n{}",
            args,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn make_test_repo() -> TempDir {
        let temp = tempfile::tempdir().expect("create temp repo");
        let repo = temp.path();

        run_git(repo, &["init"]);
        run_git(repo, &["checkout", "-b", "main"]);
        run_git(repo, &["config", "user.email", "test@example.com"]);
        run_git(repo, &["config", "user.name", "Test User"]);

        std::fs::write(repo.join("README.md"), "initial\n").expect("write initial file");
        run_git(repo, &["add", "README.md"]);
        run_git(repo, &["commit", "-m", "initial commit"]);
        run_git(repo, &["branch", "test"]);

        let origin_path = repo.join(".git").join("origin.git");
        let output = Command::new("git")
            .args(["init", "--bare"])
            .arg(&origin_path)
            .output()
            .expect("init bare origin");
        assert!(
            output.status.success(),
            "git init --bare failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        run_git(
            repo,
            &["remote", "add", "origin", origin_path.to_str().unwrap()],
        );
        run_git(repo, &["push", "origin", "main"]);
        run_git(repo, &["push", "origin", "test"]);
        run_git(repo, &["fetch", "origin"]);

        run_git(repo, &["checkout", "-b", "feature/demo"]);
        std::fs::write(repo.join("feature.txt"), "feature\n").expect("write feature file");
        run_git(repo, &["add", "feature.txt"]);
        run_git(repo, &["commit", "-m", "feature commit"]);

        temp
    }

    #[serial]
    #[test]
    fn get_file_diff_rejects_traversal_and_absolute_paths() {
        let temp = make_test_repo();
        let repo = temp.path();

        // A legitimate repo-relative path still works.
        assert!(
            get_file_diff(repo, "feature.txt").is_ok(),
            "in-repo file should be readable"
        );

        // Absolute paths must be rejected so /etc/passwd etc. cannot be exfiltrated.
        assert!(get_file_diff(repo, "/etc/passwd").is_err());

        // Parent-dir traversal must be rejected, whether or not the target exists.
        assert!(get_file_diff(repo, "../../../../etc/passwd").is_err());
        assert!(get_file_diff(repo, "../feature.txt").is_err());
    }

    fn clone_repo(origin_path: &Path, clone_path: &Path) {
        let output = Command::new("git")
            .arg("clone")
            .arg(origin_path)
            .arg(clone_path)
            .output()
            .expect("clone repo");
        assert!(
            output.status.success(),
            "git clone {} {} failed\nstdout:\n{}\nstderr:\n{}",
            origin_path.display(),
            clone_path.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn changed_file<'a>(files: &'a [ChangedFile], path: &str) -> &'a ChangedFile {
        files
            .iter()
            .find(|file| file.path == path)
            .unwrap_or_else(|| panic!("missing changed file {path}; got {files:?}"))
    }

    #[test]
    fn is_push_rejected_non_fast_forward_matches_real_git_rejections_only() {
        let fetch_first = "To /tmp/origin.git\n \
             ! [rejected]        HEAD -> test (fetch first)\n\
             error: failed to push some refs to '/tmp/origin.git'\n\
             hint: Updates were rejected because the remote contains work that you do not\n\
             hint: have locally. This is usually caused by another repository pushing to\n\
             hint: the same ref. If you want to integrate the remote changes, use\n\
             hint: 'git pull' before pushing again.";
        let non_fast_forward = "To https://github.com/acme/app.git\n \
             ! [rejected]        test -> test (non-fast-forward)\n\
             error: failed to push some refs to 'https://github.com/acme/app.git'\n\
             hint: Updates were rejected because the tip of your current branch is behind\n\
             hint: its remote counterpart.";
        let stale_info = "To https://github.com/acme/app.git\n \
             ! [rejected]        test -> test (stale info)\n\
             error: failed to push some refs to 'https://github.com/acme/app.git'";

        assert!(is_push_rejected_non_fast_forward(fetch_first));
        assert!(is_push_rejected_non_fast_forward(non_fast_forward));
        assert!(is_push_rejected_non_fast_forward(stale_info));
        assert!(is_push_rejected_non_fast_forward(
            "! [rejected] test -> test (non-fast-forward)"
        ));

        // Anything that a second fetch/merge/push cannot fix must not trigger a retry.
        assert!(!is_push_rejected_non_fast_forward(""));
        assert!(!is_push_rejected_non_fast_forward(
            "fatal: unable to access 'https://github.com/acme/app.git/': \
             Could not resolve host: github.com"
        ));
        assert!(!is_push_rejected_non_fast_forward(
            "remote: Permission to acme/app.git denied to bob.\n\
             fatal: unable to access 'https://github.com/acme/app.git/': \
             The requested URL returned error: 403"
        ));
        assert!(!is_push_rejected_non_fast_forward(
            "fatal: Authentication failed for 'https://github.com/acme/app.git/'"
        ));
        assert!(!is_push_rejected_non_fast_forward(
            "To https://github.com/acme/app.git\n \
             ! [remote rejected] test -> test (pre-receive hook declined)\n\
             error: failed to push some refs to 'https://github.com/acme/app.git'"
        ));
        assert!(!is_push_rejected_non_fast_forward("Everything up-to-date"));
    }

    #[test]
    fn parse_worktree_list_porcelain_reads_branches_and_skips_detached_bare_and_prunable() {
        let output = "worktree /work/main\n\
                      HEAD 1111111111111111111111111111111111111111\n\
                      branch refs/heads/test\n\
                      \n\
                      worktree /work/feature\n\
                      HEAD 2222222222222222222222222222222222222222\n\
                      detached\n\
                      \n\
                      worktree /work/locked\n\
                      HEAD 3333333333333333333333333333333333333333\n\
                      branch refs/heads/main\n\
                      locked reason with spaces\n\
                      \n\
                      worktree /work/gone\n\
                      HEAD 4444444444444444444444444444444444444444\n\
                      branch refs/heads/test\n\
                      prunable gitdir file points to non-existent location\n\
                      \n\
                      worktree C:/work/windows\r\n\
                      HEAD 5555555555555555555555555555555555555555\r\n\
                      branch refs/heads/test\r\n\
                      \r\n\
                      worktree /work/bare.git\n\
                      bare\n";

        let parsed = parse_worktree_list_porcelain(output);

        assert_eq!(
            parsed,
            vec![
                (
                    std::path::PathBuf::from("/work/main"),
                    Some("refs/heads/test".to_string())
                ),
                (std::path::PathBuf::from("/work/feature"), None),
                (
                    std::path::PathBuf::from("/work/locked"),
                    Some("refs/heads/main".to_string())
                ),
                (
                    std::path::PathBuf::from("C:/work/windows"),
                    Some("refs/heads/test".to_string())
                ),
                (std::path::PathBuf::from("/work/bare.git"), None),
            ]
        );
        assert!(parse_worktree_list_porcelain("").is_empty());
    }

    #[serial]
    #[test]
    fn get_changed_files_marks_merge_conflict_as_unstaged_modified() {
        let repo = make_test_repo();
        let path = repo.path();

        std::fs::write(path.join("README.md"), "feature side\n").expect("write feature side");
        run_git(path, &["add", "README.md"]);
        run_git(path, &["commit", "-m", "feature readme conflict"]);
        run_git(path, &["checkout", "main"]);
        std::fs::write(path.join("README.md"), "main side\n").expect("write main side");
        run_git(path, &["add", "README.md"]);
        run_git(path, &["commit", "-m", "main readme conflict"]);
        run_git(path, &["checkout", "feature/demo"]);

        let merge = Command::new("git")
            .args(["merge", "main"])
            .current_dir(path)
            .output()
            .expect("run conflicting merge");
        assert!(!merge.status.success(), "merge should conflict");

        let files = get_changed_files(path).expect("get conflict status");
        let conflicted = changed_file(&files, "README.md");
        assert_eq!(conflicted.status, "M");
        assert!(!conflicted.staged);

        run_git(path, &["merge", "--abort"]);
    }

    #[serial]
    #[test]
    fn get_git_user_config_returns_none_for_unset_local_values() {
        let repo = make_test_repo();
        let path = repo.path();
        run_git(path, &["config", "--unset", "user.name"]);
        run_git(path, &["config", "--unset", "user.email"]);

        let (name, email) = get_git_user_config(path).expect("read unset local config");

        assert_eq!(name, None);
        assert_eq!(email, None);
    }

    #[cfg(unix)]
    #[serial]
    #[test]
    fn commit_all_skip_hooks_bypasses_failing_pre_commit_hook() {
        use std::os::unix::fs::PermissionsExt;

        let repo = make_test_repo();
        let path = repo.path();
        let hook = path.join(".git").join("hooks").join("pre-commit");
        std::fs::write(&hook, "#!/bin/sh\nexit 1\n").expect("write failing pre-commit hook");
        let mut permissions = std::fs::metadata(&hook)
            .expect("read hook metadata")
            .permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&hook, permissions).expect("make hook executable");

        std::fs::write(path.join("hooked.txt"), "hooked\n").expect("write hooked file");
        let err = commit_all(path, "hook should fail", None, None, false).unwrap_err();
        assert!(err.contains("git commit failed"), "{err}");

        let committed =
            commit_all(path, "hook skipped", None, None, true).expect("commit bypasses hook");

        assert_eq!(committed, "Committed: hook skipped");
        assert_eq!(
            git_output(path, &["log", "-1", "--format=%s"]),
            "hook skipped"
        );
    }

    #[serial]
    #[test]
    fn remote_url_to_web_url_handles_trimmed_http_and_nested_ssh_forms() {
        assert_eq!(
            remote_url_to_web_url(" https://github.com/owner/repo.git ").as_deref(),
            Some("https://github.com/owner/repo")
        );
        assert_eq!(
            remote_url_to_web_url("http://gitlab.local/group/repo").as_deref(),
            Some("http://gitlab.local/group/repo")
        );
        assert_eq!(
            remote_url_to_web_url("git@gitlab.example.com:group/sub/repo.git").as_deref(),
            Some("https://gitlab.example.com/group/sub/repo")
        );
        assert_eq!(
            remote_url_to_web_url("ssh://git@example.com/group/repo.git"),
            None
        );
    }

    #[serial]
    #[test]
    fn detect_git_platform_errors_for_non_git_directory() {
        let non_git = tempfile::tempdir().expect("create non-git dir");

        let err = detect_git_platform(non_git.path()).unwrap_err();

        assert!(err.contains("Git remote failed"), "{err}");
    }

    #[serial]
    #[test]
    fn get_remote_origin_url_reports_missing_origin_remote() {
        let repo = tempfile::tempdir().expect("create repo without origin");
        run_git(repo.path(), &["init"]);

        let err = get_remote_origin_url(repo.path()).unwrap_err();

        assert!(err.contains("Failed to get remote URL"), "{err}");
    }

    #[serial]
    #[test]
    fn get_branch_status_returns_default_for_non_git_directory() {
        let non_git = tempfile::tempdir().expect("create non-git dir");

        let status = get_branch_status(non_git.path(), "project-a", "main");

        assert_eq!(status.project_name, "project-a");
        assert_eq!(status.branch_name, "unknown");
        assert!(!status.has_uncommitted);
        assert_eq!(status.uncommitted_count, 0);
        assert!(!status.is_pushed);
        assert_eq!(status.unpushed_commits, 0);
        assert!(!status.has_merge_request);
        assert_eq!(status.remote_url, "");
    }

    #[serial]
    #[test]
    fn get_worktree_info_counts_behind_base_after_remote_advances() {
        let repo = make_test_repo();
        let path = repo.path();
        let origin_url = git_output(path, &["remote", "get-url", "origin"]);
        let upstream = tempfile::tempdir().expect("create upstream clone dir");
        clone_repo(Path::new(&origin_url), upstream.path());
        run_git(upstream.path(), &["checkout", "main"]);
        run_git(
            upstream.path(),
            &["config", "user.email", "upstream@example.com"],
        );
        run_git(upstream.path(), &["config", "user.name", "Upstream User"]);
        std::fs::write(upstream.path().join("main-only.txt"), "main only\n")
            .expect("write upstream main file");
        run_git(upstream.path(), &["add", "main-only.txt"]);
        run_git(upstream.path(), &["commit", "-m", "advance main"]);
        run_git(upstream.path(), &["push", "origin", "main"]);
        run_git(path, &["fetch", "origin"]);

        let info = get_worktree_info_for_branches(path, "main", "test");

        assert_eq!(info.current_branch, "feature/demo");
        assert_eq!(info.ahead_of_base, 1);
        assert_eq!(info.behind_base, 1);
        assert!(!info.is_merged_to_base);
    }

    #[serial]
    #[test]
    fn graph_ahead_behind_cached_matches_libgit2_and_strict_descendant_semantics() {
        let repo_dir = make_test_repo();
        let path = repo_dir.path();
        let repo = Repository::open(path).expect("open test repo");

        // Create a diverged commit on main after branching feature/demo.
        let feature_oid = repo
            .revparse_single("refs/heads/feature/demo")
            .unwrap()
            .id();
        let base_oid = repo.revparse_single("refs/heads/main").unwrap().id();
        run_git(path, &["checkout", "main"]);
        std::fs::write(path.join("main-diverge.txt"), "diverge\n").expect("write diverge file");
        run_git(path, &["add", "main-diverge.txt"]);
        run_git(path, &["commit", "-m", "main diverge"]);
        let main_tip_oid = repo.revparse_single("refs/heads/main").unwrap().id();

        let pairs = [
            ("same", base_oid, base_oid),
            ("strict_ancestor", base_oid, feature_oid),
            ("strict_descendant", feature_oid, base_oid),
            ("diverged", feature_oid, main_tip_oid),
        ];

        for (label, local, target) in pairs {
            let expected_ab = repo.graph_ahead_behind(local, target).unwrap();
            let actual_ab = graph_ahead_behind_cached(&repo, local, target).unwrap();
            assert_eq!(actual_ab, expected_ab, "ahead/behind mismatch for {label}");

            let expected_desc = repo.graph_descendant_of(target, local).unwrap();
            let actual_desc = local != target && actual_ab.0 == 0;
            assert_eq!(actual_desc, expected_desc, "is_merged mismatch for {label}");

            // Symmetric lookup (target, local) must swap (ahead, behind) accurately.
            let rev_expected = repo.graph_ahead_behind(target, local).unwrap();
            let rev_actual = graph_ahead_behind_cached(&repo, target, local).unwrap();
            assert_eq!(rev_actual, rev_expected, "reverse mismatch for {label}");
        }
    }

    #[serial]
    #[test]
    fn get_branch_diff_stats_counts_behind_base_after_remote_advances() {
        let repo = make_test_repo();
        let path = repo.path();
        let origin_url = git_output(path, &["remote", "get-url", "origin"]);
        let upstream = tempfile::tempdir().expect("create upstream clone dir");
        clone_repo(Path::new(&origin_url), upstream.path());
        run_git(upstream.path(), &["checkout", "main"]);
        run_git(
            upstream.path(),
            &["config", "user.email", "upstream@example.com"],
        );
        run_git(upstream.path(), &["config", "user.name", "Upstream User"]);
        std::fs::write(upstream.path().join("remote-main.txt"), "remote main\n")
            .expect("write remote main file");
        run_git(upstream.path(), &["add", "remote-main.txt"]);
        run_git(upstream.path(), &["commit", "-m", "remote main commit"]);
        run_git(upstream.path(), &["push", "origin", "main"]);
        run_git(path, &["fetch", "origin"]);

        let stats = get_branch_diff_stats(path, "main", Some("test"));

        assert_eq!(stats.ahead, 1);
        assert_eq!(stats.behind, 1);
        assert_eq!(stats.unpushed_commits, 1);
        assert_eq!(stats.ahead_of_test, 1);
    }

    #[serial]
    #[test]
    fn get_git_diff_includes_staged_sections_for_added_modified_and_deleted_files() {
        let repo = make_test_repo();
        let path = repo.path();
        std::fs::write(path.join("README.md"), "staged readme\n").expect("modify readme");
        std::fs::write(path.join("staged-new.txt"), "staged new\n").expect("write staged file");
        run_git(path, &["rm", "feature.txt"]);
        run_git(path, &["add", "README.md", "staged-new.txt"]);

        let diff = get_git_diff(path).expect("get staged diff");

        assert!(diff.contains("Staged changes:"), "{diff}");
        assert!(diff.contains("README.md"), "{diff}");
        assert!(diff.contains("staged-new.txt"), "{diff}");
        assert!(diff.contains("feature.txt"), "{diff}");
        assert!(diff.contains("Diff:"), "{diff}");
    }

    #[serial]
    #[test]
    fn get_file_diff_reports_absent_never_tracked_file_as_new_empty_file() {
        let repo = make_test_repo();

        let diff = get_file_diff(repo.path(), "missing.txt").expect("missing file diff");

        assert_eq!(diff.file_path, "missing.txt");
        assert_eq!(diff.old_content, "");
        assert_eq!(diff.new_content, "");
        assert!(diff.is_new);
        assert!(!diff.is_deleted);
        assert!(!diff.is_binary);
    }

    #[serial]
    #[test]
    fn set_git_user_config_updates_name_and_email_independently() {
        let repo = make_test_repo();
        let path = repo.path();
        run_git(path, &["config", "--unset", "user.name"]);
        run_git(path, &["config", "--unset", "user.email"]);

        set_git_user_config(path, Some("Only Name"), None).expect("set only name");
        let (name, email) = get_git_user_config(path).expect("get name-only config");
        assert_eq!(name.as_deref(), Some("Only Name"));
        assert_eq!(email, None);

        set_git_user_config(path, None, Some("only-email@example.com")).expect("set only email");
        let (name, email) = get_git_user_config(path).expect("get partial config");
        assert_eq!(name.as_deref(), Some("Only Name"));
        assert_eq!(email.as_deref(), Some("only-email@example.com"));
    }

    #[serial]
    #[test]
    fn check_remote_branch_exists_returns_false_for_missing_tracking_branch() {
        let repo = make_test_repo();

        let exists = check_remote_branch_exists(repo.path(), "does-not-exist")
            .expect("missing tracking branch check succeeds");

        assert!(!exists);
    }

    #[serial]
    #[test]
    fn get_worktree_info_reports_branch_remote_ahead_and_uncommitted_counts() {
        let repo = make_test_repo();
        let path = repo.path();
        std::fs::write(path.join("untracked.txt"), "new\n").expect("write untracked file");

        let info = get_worktree_info_for_branches(path, "main", "test");

        assert_eq!(info.current_branch, "feature/demo");
        assert_eq!(info.uncommitted_count, 1);
        assert_eq!(info.ahead_of_base, 1);
        assert_eq!(info.ahead_of_test, 1);
        assert_eq!(info.unpushed_commits, 1);
        assert!(info.remote_url.ends_with(".git/origin.git"));
        assert!(!info.is_merged_to_base);
        assert!(!info.is_merged_to_test);
    }

    #[serial]
    #[test]
    fn get_worktree_info_returns_default_for_non_git_directory() {
        let dir = tempfile::tempdir().expect("create non-git dir");

        let info = get_worktree_info(dir.path());

        assert_eq!(info.current_branch, "unknown");
        assert_eq!(info.uncommitted_count, 0);
        assert_eq!(info.ahead_of_base, 0);
        assert_eq!(info.remote_url, "");
    }

    #[serial]
    #[test]
    fn get_branch_status_distinguishes_pushed_main_from_unpushed_feature() {
        let repo = make_test_repo();
        let path = repo.path();

        let feature_status = get_branch_status(path, "demo", "main");
        assert_eq!(feature_status.project_name, "demo");
        assert_eq!(feature_status.branch_name, "feature/demo");
        assert!(!feature_status.is_pushed);
        assert_eq!(feature_status.unpushed_commits, 1);
        assert!(!feature_status.has_uncommitted);

        run_git(path, &["checkout", "main"]);
        let main_status = get_branch_status(path, "demo", "main");
        assert_eq!(main_status.branch_name, "main");
        assert!(main_status.is_pushed);
        assert_eq!(main_status.unpushed_commits, 0);
        assert_eq!(main_status.remote_url, feature_status.remote_url);
    }

    #[serial]
    #[test]
    fn get_branch_status_counts_untracked_worktree_changes() {
        let repo = make_test_repo();
        let path = repo.path();
        std::fs::write(path.join("local.txt"), "local\n").expect("write local file");

        let status = get_branch_status(path, "demo", "main");

        assert!(status.has_uncommitted);
        assert_eq!(status.uncommitted_count, 1);
        assert_eq!(status.branch_name, "feature/demo");
    }

    #[serial]
    #[test]
    fn check_remote_branch_exists_uses_local_tracking_refs_and_errors_for_non_git() {
        let repo = make_test_repo();

        assert_eq!(
            check_remote_branch_exists(repo.path(), "main").expect("check main"),
            true
        );
        assert_eq!(
            check_remote_branch_exists(repo.path(), "missing").expect("check missing"),
            false
        );

        let non_git = tempfile::tempdir().expect("create non-git dir");
        let err = check_remote_branch_exists(non_git.path(), "main").unwrap_err();
        assert!(err.contains("Git branch check failed"), "{err}");
    }

    #[serial]
    #[test]
    fn get_current_branch_inner_reads_branch_and_errors_for_non_git() {
        let repo = make_test_repo();

        assert_eq!(
            get_current_branch_inner(repo.path()).expect("read current branch"),
            "feature/demo"
        );

        let non_git = tempfile::tempdir().expect("create non-git dir");
        let err = get_current_branch_inner(non_git.path()).unwrap_err();
        assert_eq!(err, "Failed to get current branch");
    }

    #[serial]
    #[test]
    fn get_changed_files_parses_unstaged_staged_and_untracked_entries() {
        let repo = make_test_repo();
        let path = repo.path();
        std::fs::write(path.join("README.md"), "changed\n").expect("modify readme");
        std::fs::write(path.join("staged.txt"), "staged\n").expect("write staged file");
        run_git(path, &["add", "staged.txt"]);
        std::fs::write(path.join("untracked.txt"), "untracked\n").expect("write untracked file");

        let files = get_changed_files(path).expect("get changed files");

        let modified = changed_file(&files, "README.md");
        assert_eq!(modified.status, "M");
        assert!(!modified.staged);

        let staged = changed_file(&files, "staged.txt");
        assert_eq!(staged.status, "A");
        assert!(staged.staged);

        let untracked = changed_file(&files, "untracked.txt");
        assert_eq!(untracked.status, "?");
        assert!(!untracked.staged);
    }

    #[serial]
    #[test]
    fn get_changed_files_returns_git_status_error_for_non_git_directory() {
        let non_git = tempfile::tempdir().expect("create non-git dir");

        let err = get_changed_files(non_git.path()).unwrap_err();

        assert!(err.contains("git status failed"), "{err}");
        assert!(err.contains("not a git repository"), "{err}");
    }

    #[serial]
    #[test]
    fn get_file_diff_reports_modified_new_deleted_and_binary_files() {
        let repo = make_test_repo();
        let path = repo.path();

        std::fs::write(path.join("README.md"), "changed\n").expect("modify readme");
        let modified = get_file_diff(path, "README.md").expect("modified diff");
        assert_eq!(modified.file_path, "README.md");
        assert_eq!(modified.old_content, "initial\n");
        assert_eq!(modified.new_content, "changed\n");
        assert!(!modified.is_new);
        assert!(!modified.is_deleted);
        assert!(!modified.is_binary);

        std::fs::write(path.join("new.txt"), "new\n").expect("write new file");
        let new_file = get_file_diff(path, "new.txt").expect("new file diff");
        assert_eq!(new_file.old_content, "");
        assert_eq!(new_file.new_content, "new\n");
        assert!(new_file.is_new);
        assert!(!new_file.is_deleted);

        std::fs::remove_file(path.join("README.md")).expect("delete readme");
        let deleted = get_file_diff(path, "README.md").expect("deleted diff");
        assert_eq!(deleted.old_content, "initial\n");
        assert_eq!(deleted.new_content, "");
        assert!(!deleted.is_new);
        assert!(deleted.is_deleted);

        std::fs::write(path.join("binary.bin"), b"a\0b").expect("write binary file");
        let binary = get_file_diff(path, "binary.bin").expect("binary diff");
        assert!(binary.is_binary);
        assert_eq!(binary.file_path, "binary.bin");
    }

    #[serial]
    #[test]
    fn get_git_diff_errors_when_clean_and_summarizes_local_changes() {
        let repo = make_test_repo();
        let path = repo.path();
        assert_eq!(
            get_git_diff(path).unwrap_err(),
            "No changes to commit".to_string()
        );

        std::fs::write(path.join("README.md"), "changed\n").expect("modify readme");
        std::fs::write(path.join("new.txt"), "new\n").expect("write new file");

        let diff = get_git_diff(path).expect("get git diff");

        assert!(diff.contains("Unstaged changes:"), "{diff}");
        assert!(diff.contains("README.md"), "{diff}");
        assert!(diff.contains("New files:"), "{diff}");
        assert!(diff.contains("new.txt"), "{diff}");
        assert!(diff.contains("Diff:"), "{diff}");
    }

    #[serial]
    #[test]
    fn get_branch_diff_stats_counts_local_ahead_and_changed_files() {
        let repo = make_test_repo();
        let path = repo.path();
        std::fs::write(path.join("README.md"), "changed\n").expect("modify readme");

        let stats = get_branch_diff_stats(path, "main", Some("test"));

        assert_eq!(stats.ahead, 1);
        assert_eq!(stats.behind, 0);
        assert_eq!(stats.changed_files, 1);
        assert_eq!(stats.unpushed_commits, 1);
        assert_eq!(stats.ahead_of_test, 1);
    }

    #[serial]
    #[test]
    fn sync_with_base_branch_uses_local_origin_and_reports_success() {
        let repo = make_test_repo();

        let message = sync_with_base_branch(repo.path(), "main").expect("sync with main");

        assert_eq!(message, "Successfully synced with main");
        assert_eq!(
            git_output(repo.path(), &["branch", "--show-current"]),
            "feature/demo"
        );
    }

    #[serial]
    #[test]
    fn merge_to_test_branch_merges_locally_pushes_to_local_origin_and_restores_branch() {
        let repo = make_test_repo();
        let path = repo.path();

        let result = merge_to_test_branch(path, "test").expect("merge to test branch");

        assert!(
            result.contains("成功将 feature/demo 合并到 test"),
            "{result}"
        );
        assert!(
            result.contains("✓ 本地 test 分支已同步到 origin/test"),
            "{result}"
        );
        assert!(!result.contains("⚠"), "{result}");
        assert_eq!(
            git_output(path, &["branch", "--show-current"]),
            "feature/demo"
        );
        run_git(
            path,
            &["merge-base", "--is-ancestor", "feature/demo", "origin/test"],
        );
        // The bare origin really received the merge result.
        let remote_test = git_output(path, &["ls-remote", "origin", "refs/heads/test"]);
        assert!(
            remote_test.starts_with(&git_output(path, &["rev-parse", "origin/test"])),
            "{remote_test}"
        );
        // The idle local test branch (checked out nowhere) was fast-forwarded to origin/test.
        assert_eq!(
            git_output(path, &["rev-parse", "test"]),
            git_output(path, &["rev-parse", "origin/test"])
        );
        // No leftover merge state, no detached HEAD.
        assert_eq!(git_output(path, &["status", "--porcelain"]), "");
    }

    #[serial]
    #[test]
    fn merge_to_base_branch_reports_missing_remote_branch_for_nonexistent_target() {
        let repo = make_test_repo();

        let err = merge_to_base_branch(repo.path(), "does-not-exist").unwrap_err();

        assert_eq!(err, "远程分支 origin/does-not-exist 不存在");
        assert_eq!(
            git_output(repo.path(), &["branch", "--show-current"]),
            "feature/demo"
        );
        assert_eq!(git_output(repo.path(), &["status", "--porcelain"]), "");
    }

    #[serial]
    #[test]
    fn push_pull_fetch_and_remote_branch_listing_use_local_bare_origin() {
        let repo = make_test_repo();
        let path = repo.path();

        let push = push_to_remote(path).expect("push current branch");
        assert_eq!(push, "Successfully pushed feature/demo to origin");
        assert!(check_remote_branch_exists(path, "feature/demo").expect("feature remote exists"));

        let origin_url = git_output(path, &["remote", "get-url", "origin"]);
        let upstream = tempfile::tempdir().expect("create upstream clone dir");
        clone_repo(Path::new(&origin_url), upstream.path());
        run_git(
            upstream.path(),
            &["config", "user.email", "upstream@example.com"],
        );
        run_git(upstream.path(), &["config", "user.name", "Upstream User"]);
        run_git(upstream.path(), &["checkout", "feature/demo"]);
        std::fs::write(upstream.path().join("upstream.txt"), "upstream\n")
            .expect("write upstream file");
        run_git(upstream.path(), &["add", "upstream.txt"]);
        run_git(upstream.path(), &["commit", "-m", "upstream commit"]);
        run_git(upstream.path(), &["push", "origin", "feature/demo"]);

        let pull = pull_current_branch(path).expect("pull current branch");
        assert_eq!(pull, "Successfully pulled feature/demo from origin");
        assert_eq!(
            std::fs::read_to_string(path.join("upstream.txt")).expect("read pulled file"),
            "upstream\n"
        );

        fetch_remote(path).expect("fetch remote");
        let branches = get_remote_branches(path).expect("get remote branches");
        assert!(branches.contains(&"main".to_string()), "{branches:?}");
        assert!(branches.contains(&"test".to_string()), "{branches:?}");
        assert!(
            branches.contains(&"feature/demo".to_string()),
            "{branches:?}"
        );
    }

    #[serial]
    #[test]
    fn sync_with_base_branch_reports_merge_conflict_from_local_origin() {
        let repo = make_test_repo();
        let path = repo.path();

        std::fs::write(path.join("README.md"), "feature side\n").expect("write feature readme");
        run_git(path, &["add", "README.md"]);
        run_git(path, &["commit", "-m", "feature readme change"]);
        run_git(path, &["checkout", "main"]);
        std::fs::write(path.join("README.md"), "main side\n").expect("write main readme");
        run_git(path, &["add", "README.md"]);
        run_git(path, &["commit", "-m", "main readme change"]);
        run_git(path, &["push", "origin", "main"]);
        run_git(path, &["checkout", "feature/demo"]);

        let err = sync_with_base_branch(path, "main").unwrap_err();

        assert!(err.contains("Git merge failed"), "{err}");
        let status = git_output(path, &["status", "--porcelain"]);
        assert!(status.contains("UU README.md"), "{status}");
        run_git(path, &["merge", "--abort"]);
    }

    #[serial]
    #[test]
    fn merge_to_base_branch_merges_pushes_and_restores_feature_branch() {
        let repo = make_test_repo();
        let path = repo.path();

        let result = merge_to_base_branch(path, "main").expect("merge to base");

        assert!(
            result.contains("成功将 feature/demo 合并到 main"),
            "{result}"
        );
        assert!(
            result.contains("✓ 本地 main 分支已同步到 origin/main"),
            "{result}"
        );
        assert_eq!(
            git_output(path, &["branch", "--show-current"]),
            "feature/demo"
        );
        run_git(path, &["fetch", "origin"]);
        run_git(
            path,
            &["merge-base", "--is-ancestor", "feature/demo", "origin/main"],
        );
        assert_eq!(
            git_output(path, &["rev-parse", "main"]),
            git_output(path, &["rev-parse", "origin/main"])
        );
    }

    #[serial]
    #[test]
    fn merge_to_test_branch_aborts_conflict_and_restores_original_branch() {
        let repo = make_test_repo();
        let path = repo.path();

        std::fs::write(path.join("README.md"), "feature side\n").expect("write feature readme");
        run_git(path, &["add", "README.md"]);
        run_git(path, &["commit", "-m", "feature readme change"]);
        run_git(path, &["checkout", "test"]);
        std::fs::write(path.join("README.md"), "test side\n").expect("write test readme");
        run_git(path, &["add", "README.md"]);
        run_git(path, &["commit", "-m", "test readme change"]);
        run_git(path, &["push", "origin", "test"]);
        run_git(path, &["checkout", "feature/demo"]);

        let err = merge_to_test_branch(path, "test").unwrap_err();

        assert!(err.contains("合并 feature/demo 到 test 失败"), "{err}");
        assert_eq!(
            git_output(path, &["branch", "--show-current"]),
            "feature/demo"
        );
        assert_eq!(git_output(path, &["status", "--porcelain"]), "");
    }

    #[serial]
    #[test]
    fn merge_blocks_protected_and_same_source_branches_including_test_to_uat() {
        let repo = make_test_repo();
        let path = repo.path();

        // Checkout `test`: must refuse both merge_to_base_branch("uat") and merge_to_test_branch("test")
        run_git(path, &["checkout", "test"]);
        let err_test_to_uat = merge_to_base_branch(path, "uat").unwrap_err();
        assert!(
            err_test_to_uat.contains("受保护分支") && err_test_to_uat.contains("test"),
            "{err_test_to_uat}"
        );
        let err_test_to_test = merge_to_test_branch(path, "test").unwrap_err();
        assert!(
            err_test_to_test.contains("已经是目标分支"),
            "{err_test_to_test}"
        );

        // Checkout `main`: must refuse merging into `test` or `main`
        run_git(path, &["checkout", "main"]);
        let err_main_to_test = merge_to_test_branch(path, "test").unwrap_err();
        assert!(
            err_main_to_test.contains("受保护分支") && err_main_to_test.contains("main"),
            "{err_main_to_test}"
        );
        let err_main_to_main = merge_to_base_branch(path, "main").unwrap_err();
        assert!(
            err_main_to_main.contains("已经是目标分支"),
            "{err_main_to_main}"
        );

        // Custom configured test_branch (`sit`) in `.worktree-manager.json` is also protected
        let ws_root = tempfile::tempdir().expect("create temp workspace");
        let proj_dir = ws_root.path().join("projects").join("billing-api");
        std::fs::create_dir_all(&proj_dir).expect("create project dir");
        std::fs::write(
            ws_root.path().join(".worktree-manager.json"),
            serde_json::json!({
                "name": "demo-ws",
                "worktrees_dir": "worktrees",
                "uat_branch": "release-uat",
                "projects": [{
                    "name": "billing-api",
                    "base_branch": "release-uat",
                    "test_branch": "sit",
                    "merge_strategy": "merge"
                }]
            })
            .to_string(),
        )
        .expect("write workspace config");
        let err_custom_sit =
            validate_merge_source_branch(&proj_dir, "sit", "release-uat").unwrap_err();
        assert!(err_custom_sit.contains("受保护分支"), "{err_custom_sit}");
        let err_custom_uat =
            validate_merge_source_branch(&proj_dir, "release-uat", "sit").unwrap_err();
        assert!(err_custom_uat.contains("受保护分支"), "{err_custom_uat}");
        assert!(validate_merge_source_branch(&proj_dir, "feat/invoice-1", "release-uat").is_ok());
        assert!(validate_merge_source_branch(&proj_dir, "feat/invoice-1", "sit").is_ok());
    }

    #[serial]
    #[test]
    fn get_changed_files_parses_rename_staged_modified_and_unstaged_delete() {
        let repo = make_test_repo();
        let path = repo.path();

        std::fs::write(path.join("delete-me.txt"), "delete me\n").expect("write tracked file");
        run_git(path, &["add", "delete-me.txt"]);
        run_git(path, &["commit", "-m", "add delete target"]);
        run_git(path, &["mv", "README.md", "RENAMED.md"]);
        std::fs::write(path.join("feature.txt"), "feature changed\n")
            .expect("modify tracked feature");
        run_git(path, &["add", "feature.txt"]);
        std::fs::remove_file(path.join("delete-me.txt")).expect("delete tracked file");

        let files = get_changed_files(path).expect("get changed files");

        let renamed = changed_file(&files, "RENAMED.md");
        assert_eq!(renamed.status, "R");
        assert!(renamed.staged);

        let modified = changed_file(&files, "feature.txt");
        assert_eq!(modified.status, "M");
        assert!(modified.staged);

        let deleted = changed_file(&files, "delete-me.txt");
        assert_eq!(deleted.status, "D");
        assert!(!deleted.staged);
    }

    #[serial]
    #[test]
    fn branch_diff_stats_handles_non_git_empty_test_branch_and_missing_refs() {
        let non_git = tempfile::tempdir().expect("create non git dir");
        let empty = get_branch_diff_stats(non_git.path(), "main", Some("test"));
        assert_eq!(empty.ahead, 0);
        assert_eq!(empty.behind, 0);
        assert_eq!(empty.changed_files, 0);
        assert_eq!(empty.unpushed_commits, 0);
        assert_eq!(empty.ahead_of_test, 0);

        let repo = make_test_repo();
        let no_test = get_branch_diff_stats(repo.path(), "main", Some(""));
        assert_eq!(no_test.ahead, 1);
        assert_eq!(no_test.ahead_of_test, 0);

        let missing_test = get_branch_diff_stats(repo.path(), "main", Some("missing-test"));
        assert_eq!(missing_test.ahead, 1);
        assert_eq!(missing_test.ahead_of_test, 0);
    }

    #[serial]
    #[test]
    fn remote_url_platform_detection_and_pr_unknown_platform_are_pure_local_logic() {
        let repo = make_test_repo();
        let path = repo.path();

        assert_eq!(
            remote_url_to_web_url("git@github.com:owner/repo.git").as_deref(),
            Some("https://github.com/owner/repo")
        );
        assert_eq!(
            remote_url_to_web_url("https://gitlab.com/group/repo.git").as_deref(),
            Some("https://gitlab.com/group/repo")
        );
        assert!(remote_url_to_web_url("/tmp/local.git").is_none());

        run_git(
            path,
            &[
                "remote",
                "set-url",
                "origin",
                "git@github.com:owner/repo.git",
            ],
        );
        assert_eq!(
            detect_git_platform(path).expect("detect github"),
            GitPlatform::GitHub
        );

        run_git(
            path,
            &[
                "remote",
                "set-url",
                "origin",
                "git@gitlab.com:group/repo.git",
            ],
        );
        assert_eq!(
            detect_git_platform(path).expect("detect gitlab"),
            GitPlatform::GitLab
        );

        run_git(path, &["remote", "set-url", "origin", "/tmp/local.git"]);
        assert_eq!(
            detect_git_platform(path).expect("detect unknown"),
            GitPlatform::Unknown
        );
        let err = create_pull_request(path, "main", "Title", "Body").unwrap_err();
        assert_eq!(
            err,
            "Unknown git platform. Only GitHub and GitLab are supported."
        );
    }

    #[serial]
    #[test]
    fn detached_head_paths_report_head_boundary_conditions() {
        let repo = make_test_repo();
        let path = repo.path();
        let head = git_output(path, &["rev-parse", "HEAD"]);
        run_git(path, &["checkout", "--detach", &head]);

        assert_eq!(
            get_current_branch_inner(path).expect("read detached branch"),
            "HEAD"
        );
        let info = get_worktree_info_for_branches(path, "main", "test");
        assert_eq!(info.current_branch, "HEAD");

        let err = merge_to_test_branch(path, "test").unwrap_err();
        assert!(err.contains("detached"), "{err}");
        // Nothing was touched: still detached at the same commit, origin/test unchanged.
        assert_eq!(
            git_output(path, &["rev-parse", "--abbrev-ref", "HEAD"]),
            "HEAD"
        );
        assert_eq!(git_output(path, &["rev-parse", "HEAD"]), head);
        let ancestor = Command::new("git")
            .args(["merge-base", "--is-ancestor", &head, "origin/test"])
            .current_dir(path)
            .status()
            .expect("check detached commit ancestry");
        assert!(
            !ancestor.success(),
            "detached commit must not have been merged into origin/test"
        );
    }

    #[serial]
    #[test]
    fn branch_status_detects_merge_request_ref_matching_head_commit() {
        let repo = make_test_repo();
        let path = repo.path();
        run_git(path, &["update-ref", "refs/pull/7/head", "HEAD"]);

        let status = get_branch_status(path, "demo", "main");

        assert_eq!(status.branch_name, "feature/demo");
        assert!(status.has_merge_request, "{status:?}");
    }

    #[serial]
    #[test]
    fn git_command_error_paths_report_specific_failures() {
        let non_git = tempfile::tempdir().expect("create non-git dir");

        let sync_err = sync_with_base_branch(non_git.path(), "main").unwrap_err();
        assert!(sync_err.contains("Git fetch failed"), "{sync_err}");

        let push_err = push_to_remote(non_git.path()).unwrap_err();
        assert_eq!(push_err, "Failed to get current branch");

        let pull_err = pull_current_branch(non_git.path()).unwrap_err();
        assert_eq!(pull_err, "Failed to get current branch");

        let fetch_err = fetch_remote(non_git.path()).unwrap_err();
        assert!(fetch_err.contains("Git fetch failed"), "{fetch_err}");

        let branches_err = get_remote_branches(non_git.path()).unwrap_err();
        assert!(
            branches_err.contains("Git ls-remote failed"),
            "{branches_err}"
        );
    }

    #[serial]
    #[test]
    fn fetch_remote_serializes_main_and_worktree_sharing_git_dir() {
        let repo = make_test_repo();
        let path = repo.path();
        let wt_root = tempfile::tempdir().expect("worktree parent");
        let wt_path = wt_root.path().join("wt-fetch");
        run_git(
            path,
            &[
                "worktree",
                "add",
                "-b",
                "wt-fetch",
                wt_path.to_str().expect("utf8 worktree path"),
                "main",
            ],
        );

        assert_eq!(
            resolve_git_common_dir(path),
            resolve_git_common_dir(&wt_path)
        );

        std::thread::scope(|s| {
            let main_fetch = s.spawn(|| fetch_remote(path));
            let worktree_fetch = s.spawn(|| fetch_remote(&wt_path));
            main_fetch
                .join()
                .expect("join main fetch")
                .expect("main fetch");
            worktree_fetch
                .join()
                .expect("join worktree fetch")
                .expect("worktree fetch");
        });
    }

    #[serial]
    #[test]
    fn create_pull_request_returns_browser_urls_or_errors_without_network_success() {
        let repo = make_test_repo();
        let path = repo.path();

        run_git(
            path,
            &[
                "remote",
                "set-url",
                "origin",
                "git@github.com:owner/repo.git",
            ],
        );
        let github = create_pull_request(path, "main", "Feature title", "Body text")
            .expect("github should return browser fallback when gh cannot create PR");
        assert!(
            github == "https://github.com/owner/repo/pull/new/feature/demo"
                || github
                    .starts_with("https://github.com/owner/repo/compare/main...feature%2Fdemo?"),
            "{github}"
        );

        let gitlab_origin = path.join(".git").join("gitlab-origin.git");
        let output = Command::new("git")
            .args(["init", "--bare"])
            .arg(&gitlab_origin)
            .output()
            .expect("init gitlab-named bare origin");
        assert!(
            output.status.success(),
            "git init --bare failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        run_git(
            path,
            &[
                "remote",
                "set-url",
                "origin",
                gitlab_origin.to_str().unwrap(),
            ],
        );
        let gitlab = create_pull_request(path, "main", "Feature title", "Body text").unwrap_err();
        assert!(gitlab.contains("Failed to create MR"), "{gitlab}");
    }

    #[serial]
    #[test]
    fn binary_file_diff_detects_binary_content_stored_in_head() {
        let repo = make_test_repo();
        let path = repo.path();
        std::fs::write(path.join("tracked.bin"), b"old\0binary").expect("write binary file");
        run_git(path, &["add", "tracked.bin"]);
        run_git(path, &["commit", "-m", "add binary"]);

        let diff = get_file_diff(path, "tracked.bin").expect("binary diff from HEAD");

        assert_eq!(diff.file_path, "tracked.bin");
        assert!(diff.is_binary);
        assert!(!diff.is_new);
        assert!(!diff.is_deleted);
        assert!(diff.old_content.is_empty());
        assert!(diff.new_content.is_empty());
    }

    #[serial]
    #[test]
    fn commit_all_applies_author_override_and_user_config_round_trips() {
        let repo = make_test_repo();
        let path = repo.path();

        set_git_user_config(path, Some("Local Name"), Some("local@example.com"))
            .expect("set local git user config");
        let (name, email) = get_git_user_config(path).expect("get local git user config");
        assert_eq!(name.as_deref(), Some("Local Name"));
        assert_eq!(email.as_deref(), Some("local@example.com"));

        std::fs::write(path.join("author.txt"), "authored\n").expect("write authored file");
        let message = commit_all(
            path,
            "author override commit",
            Some("Override Name"),
            Some("override@example.com"),
            false,
        )
        .expect("commit with author override");

        assert_eq!(message, "Committed: author override commit");
        assert_eq!(
            git_output(path, &["log", "-1", "--format=%an <%ae>"]),
            "Override Name <override@example.com>"
        );
    }

    /// Second clone of the repo's bare origin, with its own identity, checked out on `branch`.
    fn clone_origin_on_branch(repo: &Path, branch: &str) -> TempDir {
        let origin_url = git_output(repo, &["remote", "get-url", "origin"]);
        let other = tempfile::tempdir().expect("create second clone dir");
        clone_repo(Path::new(&origin_url), other.path());
        run_git(other.path(), &["config", "user.email", "other@example.com"]);
        run_git(other.path(), &["config", "user.name", "Other User"]);
        run_git(other.path(), &["checkout", branch]);
        other
    }

    fn commit_file(repo: &Path, name: &str, content: &str, message: &str) -> String {
        std::fs::write(repo.join(name), content).expect("write file to commit");
        run_git(repo, &["add", name]);
        run_git(repo, &["commit", "-m", message]);
        git_output(repo, &["rev-parse", "HEAD"])
    }

    fn is_ancestor(repo: &Path, ancestor: &str, descendant: &str) -> bool {
        Command::new("git")
            .args(["merge-base", "--is-ancestor", ancestor, descendant])
            .current_dir(repo)
            .status()
            .expect("run git merge-base --is-ancestor")
            .success()
    }

    fn remote_head_of(repo: &Path, branch: &str) -> String {
        let line = git_output(
            repo,
            &["ls-remote", "origin", &format!("refs/heads/{branch}")],
        );
        line.split_whitespace()
            .next()
            .unwrap_or_else(|| panic!("origin has no {branch}: {line:?}"))
            .to_string()
    }

    #[serial]
    #[test]
    fn merge_to_test_branch_succeeds_when_local_test_has_diverged_from_origin() {
        let repo = make_test_repo();
        let path = repo.path();

        // A local-only commit on test (e.g. left behind by an earlier failed push).
        run_git(path, &["checkout", "test"]);
        let local_only = commit_file(path, "local-only.txt", "local\n", "local-only test commit");
        run_git(path, &["checkout", "feature/demo"]);

        // Meanwhile origin/test moved on with a different commit: local test has diverged.
        let other = clone_origin_on_branch(path, "test");
        let origin_side = commit_file(
            other.path(),
            "origin-side.txt",
            "origin\n",
            "origin-side test commit",
        );
        run_git(other.path(), &["push", "origin", "test"]);

        let result =
            merge_to_test_branch(path, "test").expect("merge must not care about local test");

        assert!(
            result.contains("成功将 feature/demo 合并到 test"),
            "{result}"
        );
        assert!(
            result.contains("⚠ 本地 test 含有未推送的提交，已保留未动"),
            "{result}"
        );
        assert_eq!(
            git_output(path, &["branch", "--show-current"]),
            "feature/demo"
        );
        assert_eq!(git_output(path, &["status", "--porcelain"]), "");

        // origin/test = origin's commit + the feature commit, WITHOUT the local-only commit.
        assert_eq!(
            remote_head_of(path, "test"),
            git_output(path, &["rev-parse", "origin/test"])
        );
        assert!(is_ancestor(path, &origin_side, "origin/test"));
        assert!(is_ancestor(path, "feature/demo", "origin/test"));
        assert!(!is_ancestor(path, &local_only, "origin/test"));

        // Local test was left exactly where it was.
        assert_eq!(git_output(path, &["rev-parse", "test"]), local_only);
    }

    #[serial]
    #[test]
    fn merge_to_test_branch_fast_forwards_clean_main_worktree_that_has_test_checked_out() {
        let repo = make_test_repo();
        let main = repo.path();
        run_git(main, &["checkout", "test"]);
        let linked_parent = tempfile::tempdir().expect("create linked worktree parent");
        let linked = linked_parent.path().join("feature-wt");
        run_git(
            main,
            &["worktree", "add", linked.to_str().unwrap(), "feature/demo"],
        );
        let main_before = git_output(main, &["rev-parse", "HEAD"]);

        let result = merge_to_test_branch(&linked, "test").expect("merge from linked worktree");

        assert!(
            result.contains("成功将 feature/demo 合并到 test"),
            "{result}"
        );
        assert!(result.contains("上的 test 已快进到最新"), "{result}");
        assert!(!result.contains("⚠"), "{result}");

        // Main stays on test (never detached) and now points at the pushed merge result.
        assert_eq!(git_output(main, &["branch", "--show-current"]), "test");
        assert_ne!(git_output(main, &["rev-parse", "HEAD"]), main_before);
        assert_eq!(
            git_output(main, &["rev-parse", "HEAD"]),
            git_output(main, &["rev-parse", "origin/test"])
        );
        assert_eq!(
            remote_head_of(main, "test"),
            git_output(main, &["rev-parse", "test"])
        );
        assert!(is_ancestor(main, "feature/demo", "test"));
        assert!(main.join("feature.txt").exists());
        assert_eq!(git_output(main, &["status", "--porcelain"]), "");

        // The feature worktree is back on its own branch.
        assert_eq!(
            git_output(&linked, &["branch", "--show-current"]),
            "feature/demo"
        );
        assert_eq!(git_output(&linked, &["status", "--porcelain"]), "");
    }

    #[serial]
    #[test]
    fn merge_to_test_branch_warns_but_succeeds_when_dirty_linked_worktree_holds_test() {
        let repo = make_test_repo();
        let main = repo.path(); // on feature/demo
        let linked_parent = tempfile::tempdir().expect("create linked worktree parent");
        let linked = linked_parent.path().join("test-wt");
        run_git(main, &["worktree", "add", linked.to_str().unwrap(), "test"]);
        std::fs::write(linked.join("README.md"), "dirty in test worktree\n")
            .expect("dirty a tracked file in the test worktree");
        let linked_before = git_output(&linked, &["rev-parse", "HEAD"]);

        let result = merge_to_test_branch(main, "test")
            .expect("another worktree holding test must not block the merge");

        assert!(
            result.contains("成功将 feature/demo 合并到 test"),
            "{result}"
        );
        assert!(result.contains("⚠"), "{result}");
        assert!(result.contains("本地 test 未更新"), "{result}");
        assert_eq!(
            git_output(main, &["branch", "--show-current"]),
            "feature/demo"
        );
        assert!(is_ancestor(main, "feature/demo", "origin/test"));
        assert_eq!(
            remote_head_of(main, "test"),
            git_output(main, &["rev-parse", "origin/test"])
        );

        // The dirty worktree was left alone: same branch, same commit, same uncommitted change.
        assert_eq!(git_output(&linked, &["branch", "--show-current"]), "test");
        assert_eq!(git_output(&linked, &["rev-parse", "HEAD"]), linked_before);
        assert_eq!(
            std::fs::read_to_string(linked.join("README.md")).expect("read dirty file"),
            "dirty in test worktree\n"
        );
    }

    #[serial]
    #[test]
    fn merge_to_test_branch_from_test_itself_is_blocked() {
        let repo = make_test_repo();
        let path = repo.path();
        run_git(path, &["checkout", "test"]);

        let err = merge_to_test_branch(path, "test").unwrap_err();

        assert!(err.contains("已经是目标分支"), "{err}");
        assert_eq!(git_output(path, &["branch", "--show-current"]), "test");
    }

    #[serial]
    #[test]
    fn merge_to_test_branch_rejects_uncommitted_tracked_changes_but_ignores_untracked_files() {
        let repo = make_test_repo();
        let path = repo.path();
        std::fs::write(path.join("feature.txt"), "work in progress\n")
            .expect("modify tracked file");

        let err = merge_to_test_branch(path, "test").unwrap_err();

        assert!(err.contains("未提交"), "{err}");
        assert!(err.contains("test"), "{err}");
        assert_eq!(
            git_output(path, &["branch", "--show-current"]),
            "feature/demo"
        );
        assert_eq!(
            std::fs::read_to_string(path.join("feature.txt")).expect("read modified file"),
            "work in progress\n"
        );
        assert!(!is_ancestor(path, "feature/demo", "origin/test"));

        // Untracked files are not a reason to refuse.
        run_git(path, &["checkout", "--", "feature.txt"]);
        std::fs::write(path.join("scratch.txt"), "untracked\n").expect("write untracked file");
        let result =
            merge_to_test_branch(path, "test").expect("untracked files do not block the merge");
        assert!(
            result.contains("成功将 feature/demo 合并到 test"),
            "{result}"
        );
        assert!(path.join("scratch.txt").exists());
        assert_eq!(
            git_output(path, &["branch", "--show-current"]),
            "feature/demo"
        );
    }

    #[serial]
    #[test]
    fn merge_to_test_branch_restores_feature_branch_when_fetch_fails() {
        let repo = make_test_repo();
        let path = repo.path();
        let broken_origin = path.join(".git").join("missing-origin.git");
        run_git(
            path,
            &[
                "remote",
                "set-url",
                "origin",
                broken_origin.to_str().unwrap(),
            ],
        );

        let err = merge_to_test_branch(path, "test").unwrap_err();

        assert!(err.contains("拉取 test 最新代码失败"), "{err}");
        assert!(!err.contains("切回"), "{err}");
        assert_eq!(
            git_output(path, &["branch", "--show-current"]),
            "feature/demo"
        );
        assert_eq!(git_output(path, &["status", "--porcelain"]), "");
    }

    #[serial]
    #[test]
    fn pull_current_branch_merges_diverged_remote_and_reports_missing_remote_branch() {
        let repo = make_test_repo();
        let path = repo.path();
        run_git(path, &["push", "origin", "feature/demo"]);

        let other = clone_origin_on_branch(path, "feature/demo");
        let remote_side = commit_file(
            other.path(),
            "remote-side.txt",
            "remote\n",
            "remote side commit",
        );
        run_git(other.path(), &["push", "origin", "feature/demo"]);
        let local_side = commit_file(path, "local-side.txt", "local\n", "local side commit");

        let message = pull_current_branch(path).expect("pull merges the diverged remote branch");

        assert_eq!(message, "Successfully pulled feature/demo from origin");
        let parents = git_output(path, &["rev-list", "--parents", "-n", "1", "HEAD"]);
        assert_eq!(
            parents.split_whitespace().count(),
            3,
            "expected a merge commit, got {parents}"
        );
        assert!(is_ancestor(path, &remote_side, "HEAD"));
        assert!(is_ancestor(path, &local_side, "HEAD"));
        assert!(path.join("remote-side.txt").exists());
        assert!(path.join("local-side.txt").exists());
        assert_eq!(git_output(path, &["status", "--porcelain"]), "");

        run_git(path, &["checkout", "-b", "feature/never-pushed"]);
        let err = pull_current_branch(path).unwrap_err();
        assert_eq!(err, "远程 origin 不存在分支 feature/never-pushed，无法拉取");
    }

    #[serial]
    #[test]
    fn worktree_git_queue_enforces_fifo_and_times_out_when_blocked() {
        let temp = tempfile::tempdir().expect("temp dir");
        let path = temp.path().to_path_buf();

        let holder = acquire_worktree_git_queue_with_timeout(
            &path,
            "合并到 test",
            "test",
            Duration::from_secs(2),
        )
        .expect("holder acquires queue");

        // Timed-out waiter fails cleanly and reports the blocking op label.
        let timeout_err = match acquire_worktree_git_queue_with_timeout(
            &path,
            "合并到 uat",
            "uat",
            Duration::from_millis(120),
        ) {
            Ok(_) => panic!("expected queue wait timeout"),
            Err(err) => err,
        };
        assert!(timeout_err.contains("合并到 test"), "{timeout_err}");
        assert!(timeout_err.contains("超时"), "{timeout_err}");

        // Non-blocking try_acquire sees the busy worktree and returns None.
        assert!(try_acquire_worktree_git_queue(&path, "probe").is_none());

        // Two waiters acquire strictly in FIFO order once holder drops.
        let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let (enq1_tx, enq1_rx) = std::sync::mpsc::channel();
        let (enq2_tx, enq2_rx) = std::sync::mpsc::channel();

        let p1 = path.clone();
        let o1 = Arc::clone(&order);
        let t1 = std::thread::spawn(move || {
            let _ = enq1_tx.send(());
            let _g =
                acquire_worktree_git_queue_with_timeout(&p1, "first", "", Duration::from_secs(5))
                    .expect("first waiter acquires");
            o1.lock().unwrap().push("first");
            std::thread::sleep(Duration::from_millis(60));
        });
        enq1_rx.recv().unwrap();
        std::thread::sleep(Duration::from_millis(80));

        let p2 = path.clone();
        let o2 = Arc::clone(&order);
        let t2 = std::thread::spawn(move || {
            let _ = enq2_tx.send(());
            let _g =
                acquire_worktree_git_queue_with_timeout(&p2, "second", "", Duration::from_secs(5))
                    .expect("second waiter acquires");
            o2.lock().unwrap().push("second");
        });
        enq2_rx.recv().unwrap();
        std::thread::sleep(Duration::from_millis(80));

        drop(holder);
        t1.join().unwrap();
        t2.join().unwrap();

        assert_eq!(*order.lock().unwrap(), vec!["first", "second"]);
    }

    #[serial]
    #[test]
    fn worktree_git_queue_cancel_wakes_queued_waiter_immediately() {
        let temp = tempfile::tempdir().expect("temp dir");
        let path = temp.path().to_path_buf();
        let _holder =
            acquire_worktree_git_queue_with_timeout(&path, "长操作", "", Duration::from_secs(2))
                .expect("holder acquires");

        let waiter_path = path.clone();
        let waiter = std::thread::spawn(move || {
            let started = Instant::now();
            let err = match acquire_worktree_git_queue_with_timeout(
                &waiter_path,
                "queued-op",
                "",
                Duration::from_secs(10),
            ) {
                Ok(_) => panic!("expected queued waiter to cancel"),
                Err(err) => err,
            };
            (err, started.elapsed())
        });

        std::thread::sleep(Duration::from_millis(100));
        cancel_git_operation(&path);

        let (err, elapsed) = waiter.join().unwrap();
        assert_eq!(err, GIT_CANCELLED);
        assert!(elapsed < Duration::from_secs(2), "cancel took {elapsed:?}");
    }

    #[serial]
    #[test]
    fn concurrent_merge_to_test_and_merge_to_base_serialize_without_detached_head_race() {
        let repo = make_test_repo();
        let path = repo.path().to_path_buf();
        commit_file(&path, "queued-feature.txt", "ready\n", "feature work");

        // Spawn merge_to_test and merge_to_base concurrently on the same worktree.
        // Without the per-worktree FIFO queue, the second merge races against the first's
        // detached HEAD window (before Step 7 restores feature/demo) and fails.
        std::thread::scope(|s| {
            let p1 = path.clone();
            let p2 = path.clone();
            let h1 = s.spawn(move || merge_to_test_branch(&p1, "test"));
            let h2 = s.spawn(move || merge_to_base_branch(&p2, "main"));
            let r1 = h1
                .join()
                .expect("join merge test")
                .expect("merge to test succeeds");
            let r2 = h2
                .join()
                .expect("join merge base")
                .expect("merge to main succeeds");
            assert!(r1.contains("成功将 feature/demo 合并到 test"), "{r1}");
            assert!(r2.contains("成功将 feature/demo 合并到 main"), "{r2}");
        });

        assert_eq!(
            git_output(&path, &["branch", "--show-current"]),
            "feature/demo"
        );
        assert!(is_ancestor(&path, "feature/demo", "origin/test"));
        assert!(is_ancestor(&path, "feature/demo", "origin/main"));
    }

    #[test]
    fn graph_distance_cache_round_trips_and_skips_corrupt_lines() {
        let temp = tempfile::tempdir().expect("create temp dir");
        let cache_path = temp.path().join(GRAPH_CACHE_FILENAME);
        let oid_a = git2::Oid::from_str("0123456789abcdef0123456789abcdef01234567").unwrap();
        let oid_b = git2::Oid::from_str("fedcba9876543210fedcba9876543210fedcba98").unwrap();
        let mut cache = HashMap::new();
        cache.insert((oid_a, oid_b), (3, 7));

        save_graph_cache_to_path(&cache_path, &cache).expect("save cache");
        let mut text = std::fs::read_to_string(&cache_path).expect("read cache");
        text.push_str("corrupt line\nnot-an-oid fedcba9876543210fedcba9876543210fedcba98 1 2\n");
        std::fs::write(&cache_path, text).expect("write cache with corrupt lines");

        let loaded = load_graph_cache_from_path(&cache_path);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded.get(&(oid_a, oid_b)), Some(&(3, 7)));
    }

    #[serial]
    #[test]
    fn switch_branch_fetches_and_merges_remote_target_changes() {
        let repo = make_test_repo();
        let path = repo.path();
        let origin_dir = path.join(".git").join("origin.git");

        // Advance `main` on origin via a separate temporary clone.
        let other = tempfile::tempdir().expect("create other clone");
        run_git(
            other.path(),
            &["clone", origin_dir.to_str().unwrap(), "clone"],
        );
        let clone_path = other.path().join("clone");
        run_git(&clone_path, &["config", "user.email", "other@example.com"]);
        run_git(&clone_path, &["config", "user.name", "Other User"]);
        run_git(&clone_path, &["checkout", "main"]);
        std::fs::write(clone_path.join("remote-update.txt"), "from remote\n")
            .expect("write remote update");
        run_git(&clone_path, &["add", "remote-update.txt"]);
        run_git(&clone_path, &["commit", "-m", "remote main update"]);
        run_git(&clone_path, &["push", "origin", "main"]);

        switch_branch(path, "main").expect("switch_branch succeeds");

        assert_eq!(git_output(path, &["branch", "--show-current"]), "main");
        assert!(path.join("remote-update.txt").exists());
    }

    #[serial]
    #[test]
    fn switch_branch_head_detaches_without_fetch_or_merge() {
        let repo = make_test_repo();
        let path = repo.path();
        let feature_sha = git_output(path, &["rev-parse", "HEAD"]);
        // Break origin so any fetch attempt would fail if executed.
        run_git(
            path,
            &[
                "remote",
                "set-url",
                "origin",
                "https://127.0.0.1:1/unreachable.git",
            ],
        );

        switch_branch(path, "HEAD").expect("switch_branch(\"HEAD\") should detach cleanly");

        assert_eq!(
            git_output(path, &["rev-parse", "--abbrev-ref", "HEAD"]),
            "HEAD"
        );
        assert_eq!(git_output(path, &["rev-parse", "HEAD"]), feature_sha);
    }

    #[serial]
    #[test]
    fn switch_branch_conflict_aborts_merge_and_returns_error() {
        let repo = make_test_repo();
        let path = repo.path();
        let origin_dir = path.join(".git").join("origin.git");

        // Advance `main` on origin with a conflicting README edit.
        let other = tempfile::tempdir().expect("create other clone");
        run_git(
            other.path(),
            &["clone", origin_dir.to_str().unwrap(), "clone"],
        );
        let clone_path = other.path().join("clone");
        run_git(&clone_path, &["config", "user.email", "other@example.com"]);
        run_git(&clone_path, &["config", "user.name", "Other User"]);
        run_git(&clone_path, &["checkout", "main"]);
        std::fs::write(clone_path.join("README.md"), "remote conflicting line\n")
            .expect("write remote conflict");
        run_git(&clone_path, &["add", "README.md"]);
        run_git(&clone_path, &["commit", "-m", "remote main conflict"]);
        run_git(&clone_path, &["push", "origin", "main"]);

        // Make a diverging local commit on `main` touching the same file, then return to feature/demo.
        run_git(path, &["checkout", "main"]);
        std::fs::write(path.join("README.md"), "local conflicting line\n")
            .expect("write local conflict");
        run_git(path, &["add", "README.md"]);
        run_git(path, &["commit", "-m", "local main conflict"]);
        run_git(path, &["checkout", "feature/demo"]);

        let err = switch_branch(path, "main").unwrap_err();
        assert!(err.contains("Failed to merge"), "{err}");
        assert!(
            !has_merge_in_progress(path),
            "worktree must not be left in half-merged state"
        );
        assert!(
            git_output(path, &["status", "--porcelain"]).is_empty(),
            "conflicted files must be cleaned up by git merge --abort"
        );
        assert_eq!(git_output(path, &["branch", "--show-current"]), "main");
    }

    #[serial]
    #[test]
    fn resolve_git_common_dir_handles_main_repo_linked_worktree_and_non_git() {
        let repo = make_test_repo();
        let main_path = repo.path();
        let wt_root = tempfile::tempdir().expect("create worktree parent");
        let wt_path = wt_root.path().join("linked-wt");
        run_git(
            main_path,
            &[
                "worktree",
                "add",
                "-b",
                "linked-branch",
                wt_path.to_str().unwrap(),
                "main",
            ],
        );

        let expected = std::fs::canonicalize(main_path.join(".git")).expect("canonical .git");
        assert_eq!(resolve_git_common_dir(main_path), expected);
        assert_eq!(resolve_git_common_dir(&wt_path), expected);

        let non_git = tempfile::tempdir().expect("create non-git dir");
        let expected_non_git =
            std::fs::canonicalize(non_git.path()).expect("canonical non-git dir");
        assert_eq!(resolve_git_common_dir(non_git.path()), expected_non_git);
    }

    #[serial]
    #[test]
    fn git_ops_ref_and_path_validation_rejects_invalid_inputs() {
        let repo = make_test_repo();
        let path = repo.path();

        assert_eq!(
            create_pull_request(path, "-bad", "title", "body").unwrap_err(),
            "无效的分支名"
        );
        assert_eq!(
            check_remote_branch_exists(path, "-bad").unwrap_err(),
            "无效的分支名"
        );
        assert_eq!(
            merge_to_test_branch(path, "-bad").unwrap_err(),
            "无效的分支名"
        );
        assert_eq!(
            merge_to_base_branch(path, "bad..branch").unwrap_err(),
            "无效的分支名"
        );

        let stats = get_branch_diff_stats(path, "-bad", Some("test"));
        assert_eq!(stats.ahead, 0);
        assert_eq!(stats.behind, 0);

        for bad_file in ["", ".", "..", r"..\secret", "C:foo"] {
            assert_eq!(
                get_file_diff(path, bad_file).unwrap_err(),
                "Invalid file path",
                "expected get_file_diff({bad_file:?}) to fail"
            );
        }
    }

    fn setup_aliased_chinese_worktree(branch_name: &str) -> (TempDir, PathBuf) {
        let workspace = tempfile::tempdir().expect("create temp workspace");
        let main_proj = workspace.path().join("projects").join("pms-parent");
        std::fs::create_dir_all(&main_proj).expect("create main project dir");

        run_git(&main_proj, &["init"]);
        run_git(&main_proj, &["checkout", "-b", "uat"]);
        run_git(&main_proj, &["config", "user.email", "test@example.com"]);
        run_git(&main_proj, &["config", "user.name", "Test User"]);

        std::fs::write(main_proj.join("README.md"), "base\n").expect("write README");
        run_git(&main_proj, &["add", "README.md"]);
        run_git(&main_proj, &["commit", "-m", "initial uat commit"]);
        run_git(&main_proj, &["branch", "test"]);

        let origin_path = main_proj.join(".git").join("origin.git");
        let output = Command::new("git")
            .args(["init", "--bare"])
            .arg(&origin_path)
            .output()
            .expect("init bare origin");
        assert!(output.status.success(), "bare init failed");
        run_git(
            &main_proj,
            &["remote", "add", "origin", origin_path.to_str().unwrap()],
        );
        run_git(&main_proj, &["push", "origin", "uat"]);
        run_git(&main_proj, &["push", "origin", "test"]);
        run_git(&main_proj, &["fetch", "origin"]);

        let wt_proj = workspace
            .path()
            .join("worktrees")
            .join("mango-erupt-bomb")
            .join("projects")
            .join("pms-parent");
        std::fs::create_dir_all(wt_proj.parent().unwrap()).expect("create aliased wt parent");
        run_git(
            &main_proj,
            &[
                "worktree",
                "add",
                "-b",
                branch_name,
                wt_proj.to_str().expect("utf8 wt path"),
                "uat",
            ],
        );

        (workspace, wt_proj)
    }

    fn assert_worktree_info_eq(actual: &WorktreeInfo, expected: &WorktreeInfo) {
        assert_eq!(actual.current_branch, expected.current_branch);
        assert_eq!(actual.uncommitted_count, expected.uncommitted_count);
        assert_eq!(actual.is_merged_to_test, expected.is_merged_to_test);
        assert_eq!(actual.is_merged_to_base, expected.is_merged_to_base);
        assert_eq!(actual.ahead_of_base, expected.ahead_of_base);
        assert_eq!(actual.behind_base, expected.behind_base);
        assert_eq!(actual.ahead_of_test, expected.ahead_of_test);
        assert_eq!(actual.unpushed_commits, expected.unpushed_commits);
        assert_eq!(actual.remote_url, expected.remote_url);
    }

    fn assert_branch_diff_stats_eq(actual: &BranchDiffStats, expected: &BranchDiffStats) {
        assert_eq!(actual.ahead, expected.ahead);
        assert_eq!(actual.behind, expected.behind);
        assert_eq!(actual.changed_files, expected.changed_files);
        assert_eq!(actual.unpushed_commits, expected.unpushed_commits);
        assert_eq!(actual.ahead_of_test, expected.ahead_of_test);
    }

    fn assert_branch_status_eq(actual: &BranchStatus, expected: &BranchStatus) {
        assert_eq!(actual.project_name, expected.project_name);
        assert_eq!(actual.branch_name, expected.branch_name);
        assert_eq!(actual.has_uncommitted, expected.has_uncommitted);
        assert_eq!(actual.uncommitted_count, expected.uncommitted_count);
        assert_eq!(actual.is_pushed, expected.is_pushed);
        assert_eq!(actual.unpushed_commits, expected.unpushed_commits);
        assert_eq!(actual.has_merge_request, expected.has_merge_request);
        assert_eq!(actual.remote_url, expected.remote_url);
    }

    #[serial]
    #[test]
    fn linked_worktree_aliased_folder_chinese_branch_resolves_all_queries() {
        let branch = "Web-13774PMS_平台品牌授权导出mq消息长度优化";
        let (_workspace, wt_proj) = setup_aliased_chinese_worktree(branch);

        commit_file(
            &wt_proj,
            "mq.txt",
            "payload\n",
            "feat: chinese branch commit",
        );
        std::fs::write(wt_proj.join("README.md"), "tracked edit\n").expect("modify tracked");
        std::fs::write(wt_proj.join("scratch.txt"), "untracked\n").expect("write untracked");

        let repo = open_repo(&wt_proj).expect("open_repo on linked aliased worktree");
        assert_eq!(resolve_current_branch(&wt_proj, Some(&repo)), branch);
        assert_eq!(read_head_branch_fast(&wt_proj), branch);

        let list_info = get_worktree_info_for_list(&wt_proj, "uat", "test");
        assert_eq!(list_info.current_branch, branch);
        assert_eq!(list_info.ahead_of_base, 1);
        assert_eq!(list_info.behind_base, 0);
        assert_eq!(list_info.ahead_of_test, 1);
        assert_eq!(list_info.unpushed_commits, 1);
        assert_eq!(list_info.uncommitted_count, 1); // list skips untracked
        assert!(!list_info.is_merged_to_base);
        assert!(!list_info.is_merged_to_test);

        let diff_stats = get_branch_diff_stats(&wt_proj, "uat", Some("test"));
        assert_eq!(diff_stats.ahead, 1);
        assert_eq!(diff_stats.behind, 0);
        assert_eq!(diff_stats.changed_files, 2);
        assert_eq!(diff_stats.unpushed_commits, 1);
        assert_eq!(diff_stats.ahead_of_test, 1);

        let status = get_branch_status(&wt_proj, "pms-parent", "uat");
        assert_eq!(status.project_name, "pms-parent");
        assert_eq!(status.branch_name, branch);
        assert!(status.has_uncommitted);
        assert_eq!(status.uncommitted_count, 2);
        assert!(!status.is_pushed);
        assert_eq!(status.unpushed_commits, 1);

        let (dirty_branch, dirty_count) = get_branch_and_dirty_count(&wt_proj);
        assert_eq!(dirty_branch, branch);
        assert_eq!(dirty_count, 2);

        let merge_branch = current_branch_for_merge(&wt_proj).expect("current_branch_for_merge");
        assert_eq!(merge_branch, branch);
    }

    #[serial]
    #[test]
    fn cli_fallback_matches_libgit2_field_by_field_on_chinese_branch_and_detached_head() {
        let branch = "Web-13774PMS_平台品牌授权导出mq消息长度优化";
        let (workspace, wt_proj) = setup_aliased_chinese_worktree(branch);
        let main_proj = workspace.path().join("projects").join("pms-parent");

        // Push first commit on Chinese branch, add second unpushed commit.
        commit_file(&wt_proj, "c1.txt", "c1\n", "first commit");
        run_git(&wt_proj, &["push", "-u", "origin", branch]);
        commit_file(&wt_proj, "c2.txt", "c2\n", "second unpushed commit");

        // Advance `uat` upstream so branch is behind base too.
        let origin_url = git_output(&main_proj, &["remote", "get-url", "origin"]);
        let upstream = tempfile::tempdir().expect("create upstream clone");
        clone_repo(Path::new(&origin_url), upstream.path());
        run_git(upstream.path(), &["checkout", "uat"]);
        run_git(
            upstream.path(),
            &["config", "user.email", "upstream@example.com"],
        );
        run_git(upstream.path(), &["config", "user.name", "Upstream User"]);
        commit_file(upstream.path(), "uat-only.txt", "uat\n", "advance uat");
        run_git(upstream.path(), &["push", "origin", "uat"]);
        run_git(&wt_proj, &["fetch", "origin"]);

        // Add MR ref pointing to HEAD and both tracked + untracked edits.
        run_git(&wt_proj, &["update-ref", "refs/pull/42/head", "HEAD"]);
        std::fs::write(wt_proj.join("README.md"), "tracked dirty\n").expect("modify tracked");
        std::fs::write(wt_proj.join("extra.tmp"), "untracked dirty\n").expect("write untracked");

        let repo = open_repo(&wt_proj).expect("open wt repo");
        assert_eq!(
            resolve_current_branch(&wt_proj, None),
            resolve_current_branch(&wt_proj, Some(&repo))
        );
        assert_eq!(resolve_current_branch(&wt_proj, None), branch);

        let info_full_libgit2 = get_worktree_info_for_branches(&wt_proj, "uat", "test");
        let info_full_cli = get_worktree_info_via_cli(&wt_proj, "uat", "test", true);
        assert_eq!(info_full_libgit2.current_branch, branch);
        assert_eq!(info_full_libgit2.ahead_of_base, 2);
        assert_eq!(info_full_libgit2.behind_base, 1);
        assert_eq!(info_full_libgit2.ahead_of_test, 2);
        assert_eq!(info_full_libgit2.unpushed_commits, 1);
        assert_eq!(info_full_libgit2.uncommitted_count, 2);
        assert_worktree_info_eq(&info_full_cli, &info_full_libgit2);

        let info_list_libgit2 = get_worktree_info_for_list(&wt_proj, "uat", "test");
        let info_list_cli = get_worktree_info_via_cli(&wt_proj, "uat", "test", false);
        assert_eq!(info_list_libgit2.uncommitted_count, 1);
        assert_worktree_info_eq(&info_list_cli, &info_list_libgit2);

        let stats_libgit2 = get_branch_diff_stats(&wt_proj, "uat", Some("test"));
        let stats_cli = get_branch_diff_stats_via_cli(&wt_proj, "uat", Some("test"));
        assert_branch_diff_stats_eq(&stats_cli, &stats_libgit2);

        let status_libgit2 = get_branch_status(&wt_proj, "pms-parent", "uat");
        let status_cli = get_branch_status_via_cli(&wt_proj, "pms-parent", "uat");
        assert!(status_libgit2.has_merge_request);
        assert!(!status_libgit2.is_pushed);
        assert_branch_status_eq(&status_cli, &status_libgit2);

        // Detach HEAD (even with origin/HEAD present) and verify parity.
        run_git(&wt_proj, &["remote", "set-head", "origin", "uat"]);
        run_git(&wt_proj, &["checkout", "--detach", "HEAD"]);

        let detached_repo = open_repo(&wt_proj).expect("open detached wt repo");
        assert_eq!(
            resolve_current_branch(&wt_proj, Some(&detached_repo)),
            "HEAD"
        );
        assert_eq!(resolve_current_branch(&wt_proj, None), "HEAD");

        let d_info_libgit2 = get_worktree_info_for_branches(&wt_proj, "uat", "test");
        let d_info_cli = get_worktree_info_via_cli(&wt_proj, "uat", "test", true);
        assert_eq!(d_info_libgit2.current_branch, "HEAD");
        assert_eq!(d_info_libgit2.unpushed_commits, 0);
        assert_worktree_info_eq(&d_info_cli, &d_info_libgit2);

        let d_stats_libgit2 = get_branch_diff_stats(&wt_proj, "uat", Some("test"));
        let d_stats_cli = get_branch_diff_stats_via_cli(&wt_proj, "uat", Some("test"));
        assert_eq!(d_stats_libgit2.unpushed_commits, 0);
        assert_branch_diff_stats_eq(&d_stats_cli, &d_stats_libgit2);

        let d_status_libgit2 = get_branch_status(&wt_proj, "pms-parent", "uat");
        let d_status_cli = get_branch_status_via_cli(&wt_proj, "pms-parent", "uat");
        assert_eq!(d_status_libgit2.branch_name, "HEAD");
        assert!(!d_status_libgit2.is_pushed);
        assert_eq!(d_status_libgit2.unpushed_commits, 0);
        assert_branch_status_eq(&d_status_cli, &d_status_libgit2);
    }

    #[serial]
    #[test]
    fn unborn_branch_and_utf8_bom_resolve_chinese_branch_not_unknown() {
        let branch = "Web-13774PMS_平台品牌授权导出mq消息长度优化";

        // 1. Unborn repo (0 commits)
        let unborn_dir = tempfile::tempdir().expect("create unborn repo");
        let unborn = unborn_dir.path();
        run_git(unborn, &["init"]);
        run_git(unborn, &["checkout", "-b", branch]);

        let repo = open_repo(unborn).expect("open unborn repo");
        assert_eq!(resolve_current_branch(unborn, Some(&repo)), branch);
        assert_eq!(resolve_current_branch(unborn, None), branch);
        assert_eq!(read_head_branch_fast(unborn), branch);
        let unborn_info = get_worktree_info(unborn);
        assert_eq!(unborn_info.current_branch, branch);

        // 2. UTF-8 BOM in HEAD (direct .git dir)
        let mut bom_head = vec![0xEF, 0xBB, 0xBF];
        bom_head.extend_from_slice(format!("ref: refs/heads/{branch}\r\n").as_bytes());
        std::fs::write(unborn.join(".git").join("HEAD"), &bom_head).expect("write BOM HEAD");
        assert_eq!(read_head_branch_fast(unborn), branch);
        assert_eq!(resolve_current_branch(unborn, None), branch);
        assert_eq!(resolve_current_branch(unborn, Some(&repo)), branch);

        // 3. UTF-8 BOM in `.git` file (relative gitdir) + BOM in linked worktree HEAD
        let fake_root = tempfile::tempdir().expect("create fake worktree root");
        let fake_gitdir = fake_root
            .path()
            .join("common")
            .join("worktrees")
            .join("wt1");
        let fake_wt = fake_root.path().join("wt").join("pms-parent");
        std::fs::create_dir_all(&fake_gitdir).expect("create fake gitdir");
        std::fs::create_dir_all(&fake_wt).expect("create fake wt");
        let mut bom_dot_git = vec![0xEF, 0xBB, 0xBF];
        bom_dot_git.extend_from_slice(b"gitdir: ../../common/worktrees/wt1\r\n");
        std::fs::write(fake_wt.join(".git"), &bom_dot_git).expect("write BOM .git");
        std::fs::write(fake_gitdir.join("HEAD"), &bom_head).expect("write BOM wt HEAD");
        assert_eq!(read_head_branch_fast(&fake_wt), branch);

        // 4. Edge cases in read_head_branch_fast
        std::fs::write(fake_gitdir.join("HEAD"), b"ref: refs/tags/v1.0.0\n")
            .expect("write tag ref HEAD");
        assert_eq!(read_head_branch_fast(&fake_wt), "HEAD");

        std::fs::write(
            fake_gitdir.join("HEAD"),
            b"0123456789abcdef0123456789abcdef01234567\n",
        )
        .expect("write sha1 HEAD");
        assert_eq!(read_head_branch_fast(&fake_wt), "HEAD");

        std::fs::write(
            fake_gitdir.join("HEAD"),
            b"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n",
        )
        .expect("write sha256 HEAD");
        assert_eq!(read_head_branch_fast(&fake_wt), "HEAD");

        std::fs::write(fake_gitdir.join("HEAD"), b"corrupt-head-content\n")
            .expect("write corrupt HEAD");
        assert_eq!(read_head_branch_fast(&fake_wt), "unknown");

        // Non-UTF8 bytes in HEAD branch name must not fail std::fs::read_to_string.
        std::fs::write(fake_gitdir.join("HEAD"), b"ref: refs/heads/feat-\xff\n")
            .expect("write non-utf8 HEAD");
        assert_eq!(read_head_branch_fast(&fake_wt), "feat-\u{FFFD}");
    }
}
