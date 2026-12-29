use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};
use wait_timeout::ChildExt;

use crate::types::ScannedFolder;

// Custom git path set by user (empty = auto-detect)
static CUSTOM_GIT_PATH: Mutex<String> = Mutex::new(String::new());
// Last auto-detected git executable. Re-validated before every command so a
// removed/moved git installation triggers a fresh discovery.
static RESOLVED_GIT_PATH: Mutex<Option<String>> = Mutex::new(None);

pub(crate) const GIT_CANCELLED: &str = "已取消";
pub(crate) const GIT_CANCEL_POLL: Duration = Duration::from_millis(200);

/// Monotonically increasing cancellation generation per canonical repo/worktree path.
/// Each queued/running operation snapshots the generation at entry (`start_gen`); requesting
/// cancellation increments the counter so only already-queued/in-flight operations abort,
/// never a subsequent operation started after the cancel click.
static GIT_CANCEL_GEN: LazyLock<Mutex<HashMap<PathBuf, u64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(crate) fn canonical_repo_key(path: &Path) -> PathBuf {
    let normalized = normalize_path(&path.to_string_lossy());
    let normalized_path = PathBuf::from(&normalized);
    std::fs::canonicalize(&normalized_path).unwrap_or(normalized_path)
}

pub(crate) fn git_cancel_generation(path: &Path) -> u64 {
    let key = canonical_repo_key(path);
    *GIT_CANCEL_GEN
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&key)
        .unwrap_or(&0)
}

pub(crate) fn request_git_cancel(path: &Path) -> u64 {
    let key = canonical_repo_key(path);
    let mut guard = GIT_CANCEL_GEN.lock().unwrap_or_else(|p| p.into_inner());
    let entry = guard.entry(key.clone()).or_insert(0);
    *entry = entry.saturating_add(1);
    let next_gen = *entry;
    log::info!(
        "[git:cancel] requested for path='{}', gen={}",
        key.display(),
        next_gen
    );
    next_gen
}

pub(crate) fn is_git_cancelled_since(path: &Path, start_gen: u64) -> bool {
    git_cancel_generation(path) > start_gen
}

/// Set a custom git executable path. Empty string reverts to auto-detect.
pub(crate) fn set_custom_git_path(path: &str) {
    if let Ok(mut p) = CUSTOM_GIT_PATH.lock() {
        *p = path.to_string();
        log::info!("[git] Custom git path set to: '{}'", path);
    }
    if let Ok(mut cached) = RESOLVED_GIT_PATH.lock() {
        *cached = None;
    }
}

fn is_executable_git_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn git_exe_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "git.exe"
    } else {
        "git"
    }
}

fn is_windows_drive_abs(path: &str) -> bool {
    let bytes = path.as_bytes();
    (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/'))
        || path.starts_with(r"\\")
}

fn is_safe_search_dir(dir: &Path) -> bool {
    let raw = dir.as_os_str().to_string_lossy();
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == "./"
        || trimmed == r".\"
        || dir
            .components()
            .any(|c| matches!(c, Component::CurDir | Component::ParentDir))
    {
        return false;
    }
    dir.is_absolute() || is_windows_drive_abs(trimmed)
}

fn push_sanitized_path_list(dirs: &mut Vec<PathBuf>, value: Option<&OsStr>) {
    let Some(value) = value else { return };
    for dir in std::env::split_paths(value) {
        if is_safe_search_dir(&dir) && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
}

#[cfg(any(target_os = "windows", test))]
fn join_windows_path(base: &str, suffix: &str) -> PathBuf {
    let clean_base = base.trim().trim_end_matches(['\\', '/']);
    let clean_suffix = suffix.trim_start_matches(['\\', '/']);
    if cfg!(target_os = "windows") {
        PathBuf::from(clean_base).join(clean_suffix)
    } else {
        PathBuf::from(format!(r"{}\{}", clean_base, clean_suffix))
    }
}

#[cfg(any(target_os = "windows", test))]
fn build_windows_git_search_dirs(
    program_files: Option<&OsStr>,
    program_files_x86: Option<&OsStr>,
    local_app_data: Option<&OsStr>,
    path_env: Option<&OsStr>,
) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut push_unique = |dir: PathBuf| {
        if is_safe_search_dir(&dir) && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    };

    let pf = program_files
        .and_then(|v| v.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && is_windows_drive_abs(s))
        .unwrap_or(r"C:\Program Files");
    push_unique(join_windows_path(pf, r"Git\cmd"));
    push_unique(join_windows_path(pf, r"Git\bin"));

    let pf86 = program_files_x86
        .and_then(|v| v.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && is_windows_drive_abs(s))
        .unwrap_or(r"C:\Program Files (x86)");
    push_unique(join_windows_path(pf86, r"Git\cmd"));
    push_unique(join_windows_path(pf86, r"Git\bin"));

    if let Some(local) = local_app_data
        .and_then(|v| v.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && is_windows_drive_abs(s))
    {
        push_unique(join_windows_path(local, r"Programs\Git\cmd"));
    }

    if cfg!(target_os = "windows") {
        push_sanitized_path_list(&mut dirs, path_env);
    } else if let Some(path_str) = path_env.and_then(|v| v.to_str()) {
        for raw_entry in path_str.split(';') {
            let trimmed = raw_entry.trim().trim_matches('"');
            if trimmed.is_empty() {
                continue;
            }
            let dir = PathBuf::from(trimmed);
            if is_safe_search_dir(&dir) && !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }

    dirs
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn resolve_windows_system_binary_with_root(
    binary: &str,
    system_root: Option<&OsStr>,
) -> PathBuf {
    let trimmed = binary.trim();
    let base_name = trimmed
        .rsplit(['/', '\\'])
        .next()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or(trimmed);
    let exe_name = if base_name.contains('.') {
        base_name.to_string()
    } else {
        format!("{base_name}.exe")
    };
    let root = system_root
        .and_then(|v| v.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && is_windows_drive_abs(s))
        .unwrap_or(r"C:\Windows");
    let clean_root = root.trim_end_matches(['\\', '/']);
    if cfg!(target_os = "windows") {
        PathBuf::from(clean_root).join("System32").join(exe_name)
    } else {
        PathBuf::from(format!(r"{}\System32\{}", clean_root, exe_name))
    }
}

#[cfg(target_os = "windows")]
#[allow(dead_code)]
pub(crate) fn resolve_windows_system_binary(binary: &str) -> PathBuf {
    let system_root = std::env::var_os("SystemRoot").or_else(|| std::env::var_os("WINDIR"));
    resolve_windows_system_binary_with_root(binary, system_root.as_deref())
}

/// Directories searched for git, in priority order.
fn git_search_dirs() -> Vec<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        let pf = std::env::var_os("ProgramFiles").or_else(|| std::env::var_os("PROGRAMFILES"));
        let pf86 =
            std::env::var_os("ProgramFiles(x86)").or_else(|| std::env::var_os("PROGRAMFILES(X86)"));
        let local = std::env::var_os("LocalAppData").or_else(|| std::env::var_os("LOCALAPPDATA"));
        let path_env = std::env::var_os("PATH");
        build_windows_git_search_dirs(
            pf.as_deref(),
            pf86.as_deref(),
            local.as_deref(),
            path_env.as_deref(),
        )
    }
    #[cfg(not(target_os = "windows"))]
    {
        let mut dirs: Vec<PathBuf> = Vec::new();
        push_sanitized_path_list(&mut dirs, std::env::var_os("PATH").as_deref());
        let user_env = get_user_env();
        push_sanitized_path_list(
            &mut dirs,
            user_env.get("PATH").map(|s| OsStr::new(s.as_str())),
        );

        let common = [
            // Prefer real package-manager installs over the macOS xcrun shim.
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/opt/local/bin"),
            PathBuf::from("/usr/local/bin"),
            PathBuf::from("/usr/bin"),
            PathBuf::from("/bin"),
        ];
        for dir in common {
            if dir.exists() && !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
        dirs
    }
}

/// System git candidates found in PATH and common install locations.
/// Used by settings detection; does not include the user's custom path.
pub(crate) fn discover_git_executable_paths() -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let exe = git_exe_name();
    for dir in git_search_dirs() {
        let candidate = dir.join(exe);
        if is_executable_git_file(&candidate) {
            let value = candidate.to_string_lossy().into_owned();
            if !found.contains(&value) {
                found.push(value);
            }
        }
    }
    found
}

fn resolve_custom_git(custom: &str) -> Option<String> {
    let trimmed = custom.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = Path::new(trimmed);
    let looks_like_path = trimmed.contains('/')
        || trimmed.contains('\\')
        || path.is_absolute()
        || (cfg!(target_os = "windows") && trimmed.len() >= 2 && trimmed.as_bytes()[1] == b':');
    if looks_like_path {
        return is_executable_git_file(path).then(|| trimmed.to_string());
    }
    for dir in git_search_dirs() {
        let candidate = dir.join(trimmed);
        if is_executable_git_file(&candidate) {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

/// Get the resolved git executable path.
///
/// A configured custom path is validated on every call; if it is missing or not
/// executable we fall back to the auto-detected path. The auto-detected path is
/// also re-validated and re-discovered on every call when the cached binary is gone.
fn resolve_git_path() -> String {
    if let Ok(custom) = CUSTOM_GIT_PATH.lock() {
        let custom = custom.clone();
        if !custom.trim().is_empty() {
            if let Some(path) = resolve_custom_git(&custom) {
                return path;
            }
            log::debug!(
                "[git] Configured git path '{}' is not executable; re-detecting",
                custom
            );
        }
    }

    if let Ok(cached) = RESOLVED_GIT_PATH.lock() {
        if let Some(path) = cached.as_ref() {
            if is_executable_git_file(Path::new(path)) {
                return path.clone();
            }
        }
    }

    if let Some(found) = discover_git_executable_paths().into_iter().next() {
        if let Ok(mut cached) = RESOLVED_GIT_PATH.lock() {
            if cached.as_deref() != Some(found.as_str()) {
                log::info!("[git] Using git executable: {}", found);
                *cached = Some(found.clone());
            }
        }
        return found;
    }

    if let Ok(mut cached) = RESOLVED_GIT_PATH.lock() {
        *cached = None;
    }
    "git".to_string()
}

/// Get the user's login shell path.
#[allow(dead_code)]
fn get_login_shell() -> String {
    std::env::var("SHELL").unwrap_or_else(|_| {
        if Path::new("/bin/zsh").exists() {
            "/bin/zsh".to_string()
        } else if Path::new("/bin/bash").exists() {
            "/bin/bash".to_string()
        } else {
            "/bin/sh".to_string()
        }
    })
}

/// Cache of environment variables loaded from the user's login shell.
/// Only populated on Unix systems where the app may not inherit the user's shell env.
#[allow(dead_code)]
static USER_ENV_CACHE: OnceLock<HashMap<String, String>> = OnceLock::new();

/// Load environment variables by running the user's login shell with `-l -c env`.
/// This captures PATH and other variables set in ~/.zshrc, ~/.bash_profile, etc.
#[allow(dead_code)]
fn load_user_env_from_shell() -> HashMap<String, String> {
    let shell = get_login_shell();
    let output = Command::new(&shell)
        .args(["-l", "-c", "env -0"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .output();

    let mut env = HashMap::new();

    match output {
        Ok(out) if out.status.success() => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            for entry in stdout.split('\0') {
                if let Some((key, value)) = entry.split_once('=') {
                    env.insert(key.to_string(), value.to_string());
                }
            }
            log::info!(
                "[git] Loaded {} env vars from login shell {}",
                env.len(),
                shell
            );
        }
        Ok(out) => {
            log::warn!(
                "[git] Login shell env dump failed (status: {:?})",
                out.status.code()
            );
        }
        Err(e) => {
            log::warn!("[git] Failed to spawn login shell for env: {}", e);
        }
    }

    env
}

/// Get the full user environment from the login shell (cached).
#[allow(dead_code)]
pub(crate) fn get_user_env() -> &'static HashMap<String, String> {
    USER_ENV_CACHE.get_or_init(load_user_env_from_shell)
}

/// Create a `Command` for git that:
/// - Uses custom path if set, otherwise auto-detects
/// - On Unix: merges user's login shell PATH so hooks can find tools like cargo
/// - Hides the console window on Windows (CREATE_NO_WINDOW)
/// - Never waits on a terminal: stdin is closed and `GIT_TERMINAL_PROMPT=0` makes terminal
///   credential/passphrase prompts fail fast instead of hanging a GUI app (GUI credential
///   helpers such as Git Credential Manager / osxkeychain keep working).
pub(crate) fn git_command() -> Command {
    let git = resolve_git_path();
    #[cfg(target_os = "windows")]
    let mut cmd = {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let mut cmd = Command::new(&git);
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd
    };
    #[cfg(not(target_os = "windows"))]
    let mut cmd = {
        let mut cmd = Command::new(&git);
        // Merge user's shell PATH so git hooks can find tools (cargo, node, etc.)
        let user_env = get_user_env();
        if let Some(shell_path) = user_env.get("PATH") {
            let current_path = std::env::var("PATH").unwrap_or_default();
            if !shell_path.is_empty() && shell_path != &current_path {
                cmd.env("PATH", format!("{}:{}", shell_path, current_path));
            }
        }
        cmd
    };
    cmd.stdin(Stdio::null());
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    // Do not set GIT_LFS_SKIP_SMUDGE here: clone, checkout, pull, merge, and
    // `worktree add` populate the working tree and must materialize LFS files.
    // Deterministic (English) git messages: several callers match on git's stderr text
    // ("couldn't find remote ref", "CONFLICT", ...) and Git for Windows otherwise follows the
    // Windows UI language. Only the message catalogue is pinned (not LC_ALL/LC_CTYPE), so
    // paths and hook scripts keep the user's locale.
    cmd.env("LC_MESSAGES", "C");
    cmd.env("LANGUAGE", "C");
    cmd
}

#[cfg(any(windows, test))]
fn format_git_safe_directory_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_prefix = if let Some(rest) = trimmed.strip_prefix(r"\\?\UNC\") {
        format!("//{rest}")
    } else if let Some(rest) = trimmed.strip_prefix(r"\\?\unc\") {
        format!("//{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("//?/UNC/") {
        format!("//{rest}")
    } else if let Some(rest) = trimmed.strip_prefix(r"\\?\") {
        rest.to_string()
    } else if let Some(rest) = trimmed.strip_prefix("//?/") {
        rest.to_string()
    } else {
        trimmed.to_string()
    };
    let mut normalized = without_prefix.replace('\\', "/");
    while normalized.ends_with('/') {
        let bytes = normalized.as_bytes();
        let is_drive_root = bytes.len() == 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && bytes[2] == b'/';
        if is_drive_root || normalized == "/" || normalized == "//" {
            break;
        }
        normalized.pop();
    }
    if normalized.is_empty() {
        None
    } else {
        Some(normalized)
    }
}

#[cfg(any(windows, test))]
fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else if !matches!(
                    out.components().next_back(),
                    Some(Component::RootDir | Component::Prefix(_))
                ) {
                    out.push(comp);
                }
            }
            other => out.push(other),
        }
    }
    out
}

#[cfg(any(windows, test))]
fn collect_worktree_and_commondir_candidates(repo_path: &Path) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    let mut push_unique = |path: PathBuf| {
        if !candidates.contains(&path) {
            candidates.push(path);
        }
    };

    push_unique(repo_path.to_path_buf());
    let dot_git = repo_path.join(".git");
    push_unique(dot_git.clone());

    if dot_git.is_file() {
        if let Ok(bytes) = std::fs::read(&dot_git) {
            let stripped = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
            let content = String::from_utf8_lossy(stripped);
            if let Some(raw_gitdir) = content.lines().find_map(|line| {
                line.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
                    .strip_prefix("gitdir:")
            }) {
                let gitdir_str =
                    raw_gitdir.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
                if !gitdir_str.is_empty() {
                    let parsed = PathBuf::from(gitdir_str);
                    let gitdir = if parsed.is_absolute() {
                        normalize_lexical_path(&parsed)
                    } else {
                        normalize_lexical_path(&repo_path.join(parsed))
                    };
                    push_unique(gitdir.clone());

                    let commondir_file = gitdir.join("commondir");
                    let common_dir = if commondir_file.is_file() {
                        std::fs::read(&commondir_file).ok().and_then(|cb| {
                            let cb_stripped = cb.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&cb);
                            let raw_common = String::from_utf8_lossy(cb_stripped);
                            let trimmed = raw_common
                                .trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
                            if trimmed.is_empty() {
                                None
                            } else {
                                let p = PathBuf::from(trimmed);
                                let raw = if p.is_absolute() { p } else { gitdir.join(p) };
                                Some(normalize_lexical_path(&raw))
                            }
                        })
                    } else if gitdir
                        .parent()
                        .and_then(|p| p.file_name())
                        .and_then(|n| n.to_str())
                        == Some("worktrees")
                    {
                        gitdir
                            .parent()
                            .and_then(|p| p.parent())
                            .map(Path::to_path_buf)
                    } else {
                        None
                    };

                    if let Some(common_dir) = common_dir {
                        if let Some(main_repo) = common_dir.parent() {
                            push_unique(main_repo.to_path_buf());
                        }
                        push_unique(common_dir.clone());
                        if let Ok(canon_common) = std::fs::canonicalize(&common_dir) {
                            if let Some(canon_main) = canon_common.parent() {
                                push_unique(canon_main.to_path_buf());
                            }
                            push_unique(canon_common);
                        }
                    }
                }
            }
        }
    }

    candidates
}

#[cfg(any(windows, test))]
fn get_cmd_or_process_env(cmd: &Command, key: &str) -> Option<String> {
    let mut found_override: Option<Option<String>> = None;
    for (k, v) in cmd.get_envs() {
        if k == OsStr::new(key) {
            found_override = Some(v.map(|s| s.to_string_lossy().into_owned()));
        }
    }
    match found_override {
        Some(val) => val,
        None => std::env::var(key).ok(),
    }
}

#[cfg(any(windows, test))]
fn append_git_safe_directory_envs(cmd: &mut Command, safe_dirs: &[String]) {
    if safe_dirs.is_empty() {
        return;
    }
    let initial_count = get_cmd_or_process_env(cmd, "GIT_CONFIG_COUNT")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(0);

    let mut existing_safe_dirs = std::collections::HashSet::new();
    for i in 0..initial_count {
        let key_name = format!("GIT_CONFIG_KEY_{i}");
        let val_name = format!("GIT_CONFIG_VALUE_{i}");
        if get_cmd_or_process_env(cmd, &key_name).as_deref() == Some("safe.directory") {
            if let Some(val) = get_cmd_or_process_env(cmd, &val_name) {
                existing_safe_dirs.insert(val);
            }
        }
    }

    let mut next_count = initial_count;
    for dir in safe_dirs {
        if dir.is_empty() || !existing_safe_dirs.insert(dir.clone()) {
            continue;
        }
        cmd.env(format!("GIT_CONFIG_KEY_{next_count}"), "safe.directory");
        cmd.env(format!("GIT_CONFIG_VALUE_{next_count}"), dir);
        next_count += 1;
    }

    if next_count != initial_count {
        cmd.env("GIT_CONFIG_COUNT", next_count.to_string());
    }
}

#[cfg(windows)]
fn builtin_administrators_sid() -> Option<[u64; 9]> {
    use windows_sys::Win32::Security::{
        CreateWellKnownSid, WinBuiltinAdministratorsSid, PSID, SECURITY_MAX_SID_SIZE,
    };
    let mut buf = [0u64; 9];
    let mut size: u32 = SECURITY_MAX_SID_SIZE;
    let ok = unsafe {
        CreateWellKnownSid(
            WinBuiltinAdministratorsSid,
            std::ptr::null_mut(),
            buf.as_mut_ptr() as PSID,
            &mut size,
        )
    };
    if ok != 0 {
        Some(buf)
    } else {
        None
    }
}

#[cfg(windows)]
fn current_user_in_administrators_group() -> bool {
    static IS_UAC_ADMIN: OnceLock<bool> = OnceLock::new();
    *IS_UAC_ADMIN.get_or_init(|| {
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
        use windows_sys::Win32::Security::{
            EqualSid, GetTokenInformation, TokenGroups, PSID, SID_AND_ATTRIBUTES, TOKEN_GROUPS,
            TOKEN_QUERY,
        };
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

        struct TokenGuard(HANDLE);
        impl Drop for TokenGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe {
                        let _ = CloseHandle(self.0);
                    }
                }
            }
        }

        let Some(mut admin_sid) = builtin_administrators_sid() else {
            return false;
        };

        let mut token: HANDLE = std::ptr::null_mut();
        let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
        if ok == 0 || token.is_null() {
            return false;
        }
        let _guard = TokenGuard(token);

        let mut needed: u32 = 0;
        unsafe {
            GetTokenInformation(token, TokenGroups, std::ptr::null_mut(), 0, &mut needed);
        }
        if needed == 0 {
            return false;
        }

        let min_bytes = (needed as usize).max(std::mem::size_of::<TOKEN_GROUPS>());
        let mut buf = vec![0u64; min_bytes.div_ceil(8)];
        let buf_bytes = buf.len() * std::mem::size_of::<u64>();
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenGroups,
                buf.as_mut_ptr() as *mut core::ffi::c_void,
                buf_bytes as u32,
                &mut needed,
            )
        };
        if ok == 0 {
            return false;
        }

        let groups_ptr = buf.as_ptr() as *const TOKEN_GROUPS;
        unsafe {
            let count = (*groups_ptr).GroupCount as usize;
            let max_entries = buf_bytes.saturating_sub(std::mem::offset_of!(TOKEN_GROUPS, Groups))
                / std::mem::size_of::<SID_AND_ATTRIBUTES>();
            let safe_count = count.min(max_entries);
            let entries = std::slice::from_raw_parts((*groups_ptr).Groups.as_ptr(), safe_count);
            let admin_psid = admin_sid.as_mut_ptr() as PSID;
            entries
                .iter()
                .any(|entry| !entry.Sid.is_null() && EqualSid(entry.Sid, admin_psid) != 0)
        }
    })
}

#[cfg(windows)]
fn is_path_owned_by_builtin_administrators(path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Security::{
        EqualSid, GetFileSecurityW, GetSecurityDescriptorOwner, OWNER_SECURITY_INFORMATION,
        PSECURITY_DESCRIPTOR, PSID,
    };

    let Some(mut admin_sid) = builtin_administrators_sid() else {
        return false;
    };

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let mut needed: u32 = 0;
    unsafe {
        GetFileSecurityW(
            wide.as_ptr(),
            OWNER_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            0,
            &mut needed,
        );
    }
    if needed == 0 {
        return false;
    }

    let mut sd_buf = vec![0u64; (needed as usize).div_ceil(8)];
    let sd_len = (sd_buf.len() * std::mem::size_of::<u64>()) as u32;
    let ok = unsafe {
        GetFileSecurityW(
            wide.as_ptr(),
            OWNER_SECURITY_INFORMATION,
            sd_buf.as_mut_ptr() as PSECURITY_DESCRIPTOR,
            sd_len,
            &mut needed,
        )
    };
    if ok == 0 {
        return false;
    }

    let mut owner_sid: PSID = std::ptr::null_mut();
    let mut defaulted = 0;
    let ok = unsafe {
        GetSecurityDescriptorOwner(
            sd_buf.as_mut_ptr() as PSECURITY_DESCRIPTOR,
            &mut owner_sid,
            &mut defaulted,
        )
    };
    if ok == 0 || owner_sid.is_null() {
        return false;
    }

    unsafe { EqualSid(owner_sid, admin_sid.as_mut_ptr() as PSID) != 0 }
}

pub(crate) fn configure_git_uac_safe_dir(cmd: &mut Command, repo_path: &Path) {
    #[cfg(not(windows))]
    {
        let _ = (cmd, repo_path);
    }
    #[cfg(windows)]
    {
        if !current_user_in_administrators_group() {
            return;
        }
        let candidates = collect_worktree_and_commondir_candidates(repo_path);
        let existing: Vec<PathBuf> = candidates.into_iter().filter(|p| p.exists()).collect();
        if !existing
            .iter()
            .any(|p| is_path_owned_by_builtin_administrators(p))
        {
            return;
        }

        let mut safe_dirs = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for p in existing {
            if let Some(formatted) = format_git_safe_directory_path(&p.to_string_lossy()) {
                if seen.insert(formatted.clone()) {
                    safe_dirs.push(formatted);
                }
            }
            if let Ok(canon) = std::fs::canonicalize(&p) {
                if let Some(formatted) = format_git_safe_directory_path(&canon.to_string_lossy()) {
                    if seen.insert(formatted.clone()) {
                        safe_dirs.push(formatted);
                    }
                }
            }
        }
        append_git_safe_directory_envs(cmd, &safe_dirs);
    }
}

fn extract_git_target_path_from_command(cmd: &Command) -> Option<PathBuf> {
    let mut args = cmd.get_args();
    while let Some(arg) = args.next() {
        if arg == OsStr::new("-C") {
            if let Some(path) = args.next() {
                return Some(PathBuf::from(path));
            }
        }
    }
    cmd.get_current_dir().map(Path::to_path_buf)
}

pub(crate) fn git_command_in(path: &Path) -> Command {
    let mut cmd = git_command();
    cmd.arg("-C").arg(path);
    configure_git_uac_safe_dir(&mut cmd, path);
    cmd
}

pub(crate) fn truncate_log_text(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

pub(crate) fn validate_git_ref_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty()
        || name == "."
        || name == "@"
        || name.starts_with('-')
        || name.starts_with('/')
        || name.ends_with('/')
        || name.contains("..")
        || name.contains("//")
        || name.contains("@{")
        || name.ends_with(".lock")
        || name.chars().any(|ch| ch.is_control() || ch.is_whitespace())
        || name
            .chars()
            .any(|ch| matches!(ch, '~' | '^' | ':' | '?' | '*' | '[' | '\\'))
        || name.split('/').any(|seg| {
            seg.is_empty()
                || seg == "."
                || seg.starts_with('.')
                || seg.ends_with('.')
                || seg.ends_with(".lock")
        })
    {
        return Err("无效的分支名".to_string());
    }

    Ok(())
}

fn has_windows_drive_prefix(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// Validate that `value` is a single normal path component (e.g. project or worktree folder name).
pub(crate) fn validate_single_normal_component(value: &str, label: &str) -> Result<(), String> {
    if value.is_empty()
        || value.trim().is_empty()
        || value == "."
        || value == ".."
        || value.contains('/')
        || value.contains('\\')
        || value.chars().any(|ch| ch.is_control())
        || has_windows_drive_prefix(value)
    {
        return Err(format!("{label}: '{value}'"));
    }
    let mut components = Path::new(value).components();
    if !matches!(components.next(), Some(Component::Normal(_))) || components.next().is_some() {
        return Err(format!("{label}: '{value}'"));
    }
    Ok(())
}

/// Validate that `value` is a relative path composed strictly of normal components.
pub(crate) fn validate_relative_normal_path(value: &str, label: &str) -> Result<(), String> {
    if value.trim().is_empty()
        || value.starts_with('/')
        || value.starts_with('\\')
        || value.chars().any(|ch| ch.is_control())
        || has_windows_drive_prefix(value)
    {
        return Err(format!("{label}: '{value}'"));
    }
    if value
        .split(['/', '\\'])
        .any(|seg| seg == "." || seg == "..")
    {
        return Err(format!("{label}: '{value}'"));
    }
    let mut saw_normal = false;
    for component in Path::new(value).components() {
        match component {
            Component::Normal(_) => saw_normal = true,
            _ => return Err(format!("{label}: '{value}'")),
        }
    }
    if !saw_normal {
        return Err(format!("{label}: '{value}'"));
    }
    Ok(())
}

pub(crate) fn mask_url_credentials(text: &str) -> String {
    let mut masked = String::with_capacity(text.len());
    let mut cursor = 0;

    while let Some(relative_scheme_end) = text[cursor..].find("://") {
        let scheme_end = cursor + relative_scheme_end;
        let authority_start = scheme_end + 3;
        masked.push_str(&text[cursor..authority_start]);

        let authority_and_rest = &text[authority_start..];
        let authority_len = authority_and_rest
            .char_indices()
            .find(|(_, ch)| *ch == '/' || ch.is_whitespace())
            .map(|(idx, _)| idx)
            .unwrap_or(authority_and_rest.len());
        let authority = &authority_and_rest[..authority_len];

        if let Some(at_idx) = authority.rfind('@') {
            masked.push_str("***@");
            masked.push_str(&authority[at_idx + 1..]);
        } else {
            masked.push_str(authority);
        }

        cursor = authority_start + authority_len;
    }

    masked.push_str(&text[cursor..]);
    masked
}

fn stderr_for_log(stderr: &[u8]) -> String {
    truncate_log_text(
        &mask_url_credentials(&String::from_utf8_lossy(stderr)),
        2000,
    )
}

fn command_cwd_for_log(cmd: &Command) -> String {
    cmd.get_current_dir()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| {
            std::env::current_dir()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|_| "<unknown>".to_string())
        })
}

fn exit_code_for_log(status: &std::process::ExitStatus) -> String {
    status
        .code()
        .map(|code| code.to_string())
        .unwrap_or_else(|| "<terminated-by-signal>".to_string())
}

pub(crate) fn run_git_logged(cmd: &mut Command, label: &str) -> std::io::Result<Output> {
    let timeout_secs = crate::config::get_effective_ipc_timeout_seconds();
    run_command_with_timeout(cmd, label, Duration::from_secs(timeout_secs)).map_err(|e| {
        let kind = if e == GIT_CANCELLED {
            std::io::ErrorKind::Interrupted
        } else if e.contains("timed out") {
            std::io::ErrorKind::TimedOut
        } else {
            std::io::ErrorKind::Other
        };
        std::io::Error::new(kind, e)
    })
}

/// Grace period for the stdout/stderr reader threads to observe EOF after the child has been
/// reaped. Orphaned grandchildren (git-remote-https, credential helpers) may keep the inherited
/// pipe open indefinitely; after this period whatever was collected so far is used.
const PIPE_DRAIN_GRACE: Duration = Duration::from_secs(2);

/// Background reader draining one child pipe to EOF into a shared buffer.
struct PipeReader {
    buffer: Arc<Mutex<Vec<u8>>>,
    done: mpsc::Receiver<()>,
}

impl PipeReader {
    fn spawn<R: Read + Send + 'static>(name: &str, source: Option<R>) -> Self {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let (done_tx, done_rx) = mpsc::channel();
        if let Some(mut source) = source {
            let sink = Arc::clone(&buffer);
            let spawned = std::thread::Builder::new()
                .name(format!("git-pipe-{}", name))
                .spawn(move || {
                    let mut chunk = [0u8; 8192];
                    loop {
                        match source.read(&mut chunk) {
                            Ok(0) => break,
                            Ok(n) => sink
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner())
                                .extend_from_slice(&chunk[..n]),
                            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                            Err(_) => break,
                        }
                    }
                    let _ = done_tx.send(());
                });
            if let Err(e) = spawned {
                // The closure (pipe handle and done_tx included) was dropped: the child gets
                // EPIPE instead of blocking, and `collect` sees a disconnected channel.
                log::warn!("[git:pipe] failed to spawn {} reader thread: {}", name, e);
            }
        }
        Self {
            buffer,
            done: done_rx,
        }
    }

    /// Wait (bounded by `deadline`) for EOF, then return everything collected so far.
    fn collect(self, deadline: Instant) -> Vec<u8> {
        let wait = deadline.saturating_duration_since(Instant::now());
        if let Err(RecvTimeoutError::Timeout) = self.done.recv_timeout(wait) {
            log::warn!(
                "[git:pipe] reader did not reach EOF within {:?}; using partial output (an orphaned child process may still hold the pipe)",
                PIPE_DRAIN_GRACE
            );
        }
        let mut guard = self
            .buffer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::mem::take(&mut *guard)
    }
}

/// Run `cmd` with a wall-clock timeout, draining stdout/stderr concurrently.
///
/// * stdin is closed; stdout/stderr are read to EOF by background threads so a chatty child can
///   never fill the pipe buffer and deadlock against `wait()`.
/// * On timeout the child is killed and reaped. Reader threads are joined with a bounded wait, so
///   an orphaned grandchild that still holds the pipe cannot block the caller; partial output is
///   used in that case.
pub(crate) fn run_command_with_timeout(
    cmd: &mut Command,
    label: &str,
    timeout: Duration,
) -> Result<Output, String> {
    run_command_with_timeout_opts(cmd, label, timeout, None)
}

/// Run `cmd` with a wall-clock timeout and optional generation-scoped cancellation.
/// Pass `cancel_since = None` for mandatory cleanup steps (e.g. `git merge --abort`,
/// `git checkout <orig_branch>`) so user cancellation never skips branch recovery.
pub(crate) fn run_command_with_timeout_opts(
    cmd: &mut Command,
    label: &str,
    timeout: Duration,
    cancel_since: Option<(&Path, u64)>,
) -> Result<Output, String> {
    run_command_with_timeout_inner(cmd, label, timeout, cancel_since, true)
}

/// Same timeout/cancellation handling without the per-command info logs.
/// Used for high-frequency read-only queries such as listing hundreds of repos.
pub(crate) fn run_command_with_timeout_quiet(
    cmd: &mut Command,
    label: &str,
    timeout: Duration,
) -> Result<Output, String> {
    run_command_with_timeout_inner(cmd, label, timeout, None, false)
}

#[cfg(windows)]
struct ChildJobObject {
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl ChildJobObject {
    fn create_and_assign(child: &Child) -> Option<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::JobObjects::{AssignProcessToJobObject, CreateJobObjectW};

        // Do not enable kill-on-close limits on the job object: git background daemons such as
        // `git fsmonitor--daemon` must survive after a normal git invocation exits.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() || job == INVALID_HANDLE_VALUE {
            log::warn!(
                "[git:job] CreateJobObjectW failed: {}",
                std::io::Error::last_os_error()
            );
            return None;
        }
        let guard = Self { handle: job };
        let ok = unsafe { AssignProcessToJobObject(guard.handle, child.as_raw_handle() as _) };
        if ok == 0 {
            log::debug!(
                "[git:job] AssignProcessToJobObject failed: {}",
                std::io::Error::last_os_error()
            );
            return None;
        }
        Some(guard)
    }

    fn terminate(&self) {
        use windows_sys::Win32::System::JobObjects::TerminateJobObject;
        unsafe {
            let _ = TerminateJobObject(self.handle, 1);
        }
    }
}

#[cfg(windows)]
impl Drop for ChildJobObject {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        if !self.handle.is_null() {
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

fn terminate_child_and_job(child: &mut Child, #[cfg(windows)] job: Option<&ChildJobObject>) {
    #[cfg(windows)]
    if let Some(job) = job {
        job.terminate();
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn run_command_with_timeout_inner(
    cmd: &mut Command,
    label: &str,
    timeout: Duration,
    cancel_since: Option<(&Path, u64)>,
    verbose: bool,
) -> Result<Output, String> {
    if let Some(repo_path) = extract_git_target_path_from_command(cmd) {
        configure_git_uac_safe_dir(cmd, &repo_path);
    }
    let start = Instant::now();
    let args_for_log: Vec<String> = cmd
        .get_args()
        .map(|arg| mask_url_credentials(&arg.to_string_lossy()))
        .collect();
    let cwd = command_cwd_for_log(cmd);
    let is_cancelled = || -> bool {
        cancel_since
            .map(|(repo_path, start_gen)| is_git_cancelled_since(repo_path, start_gen))
            .unwrap_or(false)
    };
    if verbose {
        log::info!(
            "[git:{}] starting: args={:?}, cwd='{}'",
            label,
            args_for_log,
            cwd
        );
    }

    if is_cancelled() {
        return Err(GIT_CANCELLED.to_string());
    }

    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            log::error!(
                "[git:{}] spawn failed: args={:?}, cwd='{}', elapsed_ms={}, stderr='<not available: {}>'",
                label,
                args_for_log,
                cwd,
                start.elapsed().as_millis(),
                e
            );
            format!("Failed to spawn git command: {}", e)
        })?;

    #[cfg(windows)]
    let job = ChildJobObject::create_and_assign(&child);

    let stdout_reader = PipeReader::spawn("stdout", child.stdout.take());
    let stderr_reader = PipeReader::spawn("stderr", child.stderr.take());
    let deadline = start + timeout;

    loop {
        if is_cancelled() {
            terminate_child_and_job(
                &mut child,
                #[cfg(windows)]
                job.as_ref(),
            );
            drop(stdout_reader);
            let stderr = stderr_reader.collect(Instant::now() + PIPE_DRAIN_GRACE);
            log::info!(
                "[git:{}] cancelled: args={:?}, cwd='{}', elapsed_ms={}, stderr='{}'",
                label,
                args_for_log,
                cwd,
                start.elapsed().as_millis(),
                stderr_for_log(&stderr)
            );
            return Err(GIT_CANCELLED.to_string());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            terminate_child_and_job(
                &mut child,
                #[cfg(windows)]
                job.as_ref(),
            );
            drop(stdout_reader);
            let stderr = stderr_reader.collect(Instant::now() + PIPE_DRAIN_GRACE);
            log::error!(
                "[git:{}] timed out: args={:?}, cwd='{}', elapsed_ms={}, stderr='{}'",
                label,
                args_for_log,
                cwd,
                start.elapsed().as_millis(),
                stderr_for_log(&stderr)
            );
            return Err(format!(
                "Git command timed out after {} seconds",
                timeout.as_secs()
            ));
        }

        match child.wait_timeout(remaining.min(GIT_CANCEL_POLL)) {
            Ok(Some(status)) => {
                let drain_deadline = Instant::now() + PIPE_DRAIN_GRACE;
                let stdout = stdout_reader.collect(drain_deadline);
                let stderr = stderr_reader.collect(drain_deadline);
                let exit_code = exit_code_for_log(&status);
                let elapsed_ms = start.elapsed().as_millis();
                if verbose {
                    log::info!(
                        "[git:{}] finished: args={:?}, cwd='{}', elapsed_ms={}, exit_code={}",
                        label,
                        args_for_log,
                        cwd,
                        elapsed_ms,
                        exit_code
                    );
                }
                if !status.success() {
                    log::error!(
                        "[git:{}] failed: args={:?}, cwd='{}', elapsed_ms={}, exit_code={}, stderr='{}'",
                        label,
                        args_for_log,
                        cwd,
                        elapsed_ms,
                        exit_code,
                        stderr_for_log(&stderr)
                    );
                }
                return Ok(Output {
                    status,
                    stdout,
                    stderr,
                });
            }
            Ok(None) => continue,
            Err(e) => {
                terminate_child_and_job(
                    &mut child,
                    #[cfg(windows)]
                    job.as_ref(),
                );
                drop(stdout_reader);
                let stderr = stderr_reader.collect(Instant::now() + PIPE_DRAIN_GRACE);
                log::error!(
                    "[git:{}] wait failed: args={:?}, cwd='{}', elapsed_ms={}, stderr='{}', error={}",
                    label,
                    args_for_log,
                    cwd,
                    start.elapsed().as_millis(),
                    stderr_for_log(&stderr),
                    e
                );
                return Err(format!("Failed to wait for git command: {}", e));
            }
        }
    }
}

/// Run a git command in `cwd` with an explicit timeout in seconds.
pub(crate) fn run_git_command_with_timeout_secs(
    args: &[&str],
    cwd: &str,
    timeout_secs: u64,
) -> Result<Output, String> {
    let mut cmd = git_command();
    cmd.args(args).current_dir(cwd);
    run_command_with_timeout(&mut cmd, "timeout", Duration::from_secs(timeout_secs))
}

/// Run a git command in `cwd` using the configured system command timeout.
pub(crate) fn run_git_command_with_timeout(args: &[&str], cwd: &str) -> Result<Output, String> {
    run_git_command_with_timeout_secs(
        args,
        cwd,
        crate::config::get_effective_ipc_timeout_seconds(),
    )
}

/// Normalize path separators for the current platform.
/// On Windows, replaces forward slashes with backslashes and collapses
/// consecutive backslashes (e.g. `D:\\\\Folder` → `D:\Folder`),
/// while preserving UNC prefixes (`\\server\share`).
pub fn normalize_path(path: &str) -> String {
    #[cfg(target_os = "windows")]
    {
        let p = path.replace('/', "\\");
        let is_unc = p.starts_with("\\\\");
        // Collapse all consecutive backslashes into single ones
        let collapsed = collapse_backslashes(&p);
        if is_unc && !collapsed.starts_with("\\\\") {
            // UNC/extended-length path: restore the \\ prefix
            // After collapse, collapsed starts with single '\', add one more
            format!("\\{}", collapsed)
        } else {
            collapsed
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        path.to_string()
    }
}

/// Replace runs of consecutive backslashes with a single backslash.
#[cfg(target_os = "windows")]
fn collapse_backslashes(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let mut prev_backslash = false;
    for ch in s.chars() {
        if ch == '\\' {
            if !prev_backslash {
                result.push(ch);
            }
            prev_backslash = true;
        } else {
            result.push(ch);
            prev_backslash = false;
        }
    }
    result
}

pub(crate) fn format_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;

    if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    } else {
        format!("{} B", bytes)
    }
}

pub(crate) fn calculate_dir_size(path: &Path) -> u64 {
    let mut total: u64 = 0;

    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(_) => return 0,
    };

    for entry in entries.flatten() {
        let entry_path = entry.path();

        // Skip symlinks
        if entry_path.is_symlink() {
            continue;
        }

        if entry_path.is_file() {
            total += entry.metadata().map(|m| m.len()).unwrap_or(0);
        } else if entry_path.is_dir() {
            total += calculate_dir_size(&entry_path);
        }
    }

    total
}

pub(crate) const KNOWN_LINKABLE_FOLDERS: &[&str] = &[
    // JS/Node
    "node_modules",
    ".next",
    ".nuxt",
    ".yarn",
    ".pnpm-store",
    // Python
    "venv",
    ".venv",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    // Rust
    "target",
    // Go
    "vendor",
    // Java/Kotlin
    ".gradle",
    ".m2",
    "build",
    // General
    "dist",
    ".cache",
    ".parcel-cache",
    ".turbo",
];

pub(crate) const RECOMMENDED_LINKABLE_FOLDERS: &[&str] = &[
    "node_modules",
    ".next",
    ".nuxt",
    ".pnpm-store",
    "venv",
    ".venv",
    "target",
    ".gradle",
];

pub(crate) const SKIP_DIRS: &[&str] = &[".git", ".svn", ".hg"];

pub(crate) fn scan_dir_for_linkable_folders(
    base: &Path,
    current: &Path,
    results: &mut Vec<ScannedFolder>,
) {
    let entries = match fs::read_dir(current) {
        Ok(entries) => entries,
        Err(_) => return,
    };

    for entry in entries.flatten() {
        let entry_path = entry.path();

        // Skip symlinks
        if entry_path.is_symlink() {
            continue;
        }

        // Skip non-directories
        if !entry_path.is_dir() {
            continue;
        }

        let dir_name = match entry_path.file_name().and_then(|n| n.to_str()) {
            Some(name) => name.to_string(),
            None => continue,
        };

        // Check if it's a known linkable folder
        if KNOWN_LINKABLE_FOLDERS.contains(&dir_name.as_str()) {
            let size_bytes = calculate_dir_size(&entry_path);
            let relative_path = entry_path
                .strip_prefix(base)
                .unwrap_or(&entry_path)
                .to_string_lossy()
                .to_string();

            results.push(ScannedFolder {
                relative_path,
                display_name: dir_name.clone(),
                size_bytes,
                size_display: format_size(size_bytes),
                is_recommended: RECOMMENDED_LINKABLE_FOLDERS.contains(&dir_name.as_str()),
            });
            continue; // Don't recurse into matched folders
        }

        // Skip configured skip dirs
        if SKIP_DIRS.contains(&dir_name.as_str()) {
            continue;
        }

        // Skip other hidden directories (those starting with '.' but not in KNOWN list)
        if dir_name.starts_with('.') {
            continue;
        }

        // Only scan depth=1: do not recurse into subdirectories like src/, vendor/, etc.
    }
}

// Parse different repo URL formats
pub(crate) fn parse_repo_url(raw_url: &str) -> Result<String, String> {
    let url = raw_url.trim();
    let reject = || Err(format!("Invalid repository URL format: {}", url));

    if raw_url.chars().any(|ch| ch.is_control())
        || url.is_empty()
        || url.starts_with('-')
        || url.chars().any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return reject();
    }

    let lower = url.to_ascii_lowercase();
    if lower.starts_with("ext::")
        || lower.contains("://ext::")
        || lower.starts_with("file://")
        || lower.starts_with("file:")
    {
        return reject();
    }

    // HTTPS / HTTP / SSH URL format
    if url.contains("://") {
        let rest = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"))
            .or_else(|| url.strip_prefix("ssh://"));
        let Some(after_scheme) = rest else {
            return reject();
        };
        let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
        let host_part = authority
            .rsplit_once('@')
            .map(|(_, h)| h)
            .unwrap_or(authority);
        if authority.is_empty()
            || authority.starts_with('-')
            || host_part.is_empty()
            || host_part.starts_with('-')
        {
            return reject();
        }
        let Ok(parsed) = url::Url::parse(url) else {
            return reject();
        };
        let Some(host) = parsed.host_str() else {
            return reject();
        };
        if host.is_empty() || host.starts_with('-') || parsed.username().starts_with('-') {
            return reject();
        }
        return Ok(url.to_string());
    }

    // SCP-style SSH format: git@github.com:owner/repo.git
    if let Some(after_git_at) = url.strip_prefix("git@") {
        let Some((host, repo_path)) = after_git_at.split_once(':') else {
            return reject();
        };
        if host.is_empty()
            || host.starts_with('-')
            || host.contains('/')
            || host.contains('\\')
            || host.contains('@')
            || host.contains('?')
            || host.contains('#')
            || repo_path.is_empty()
            || repo_path.starts_with('-')
            || repo_path.starts_with('/')
            || repo_path.to_ascii_lowercase().starts_with("ext::")
            || repo_path.split('/').any(|seg| seg == "..")
        {
            return reject();
        }
        return Ok(url.to_string());
    }

    // GitHub shorthand: gh:owner/repo or owner/repo
    let shorthand = url.strip_prefix("gh:").unwrap_or(url);
    let Some((owner, repo)) = shorthand.split_once('/') else {
        return reject();
    };
    if repo.contains('/') {
        return reject();
    }
    let is_valid_segment = |seg: &str| -> bool {
        !seg.is_empty()
            && seg != "."
            && seg != ".."
            && !seg.starts_with('-')
            && seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    };
    if !is_valid_segment(owner) || !is_valid_segment(repo) {
        return reject();
    }

    Ok(format!("https://github.com/{}.git", shorthand))
}

/// Translate a raw `std::io::Error` into a user-friendly message.
///
/// The returned string describes the symptom and suggests a fix when possible.
/// The original OS error detail is appended in parentheses for support/debugging.
pub(crate) fn friendly_io_error(e: &std::io::Error) -> String {
    use std::io::ErrorKind;

    // First try Rust's cross-platform ErrorKind
    match e.kind() {
        ErrorKind::NotFound => {
            return "文件或目录不存在，请检查路径是否正确".to_string();
        }
        ErrorKind::PermissionDenied => {
            return "权限不足，请检查文件/目录的访问权限".to_string();
        }
        ErrorKind::AlreadyExists => {
            return "文件或目录已存在".to_string();
        }
        ErrorKind::DirectoryNotEmpty => {
            return "目录不为空，请先清空目录内容".to_string();
        }
        ErrorKind::StorageFull => {
            return "磁盘空间不足，请清理后重试".to_string();
        }
        ErrorKind::InvalidInput => {
            return "路径包含无效字符".to_string();
        }
        _ => {}
    }

    // Then check platform-specific raw OS error codes
    if let Some(code) = e.raw_os_error() {
        #[cfg(unix)]
        {
            return match code {
                // EACCES (macOS/Linux)
                13 => "权限不足，请检查文件/目录的访问权限".to_string(),
                // EBUSY
                16 => "文件正在被其他程序占用，请关闭相关程序后重试".to_string(),
                // EXDEV — cross-device move
                18 => "无法跨磁盘移动文件，请改用复制操作".to_string(),
                // EISDIR
                21 => "目标是一个目录，而非文件".to_string(),
                // ENOSPC
                28 => "磁盘空间不足，请清理后重试".to_string(),
                // EROFS
                30 => "文件系统为只读，无法写入".to_string(),
                // ENAMETOOLONG (macOS=63, Linux=36)
                36 | 63 => "路径或文件名过长，请将项目移到更短的路径下再试".to_string(),
                // ENOTEMPTY (macOS=66, Linux=39)
                39 | 66 => "目录不为空，请先清空目录内容".to_string(),
                _ => format!("操作失败（错误码 {}），请联系技术支持", code),
            };
        }
        #[cfg(windows)]
        {
            return match code {
                // ERROR_FILE_NOT_FOUND
                2 => "文件不存在，请检查路径是否正确".to_string(),
                // ERROR_PATH_NOT_FOUND
                3 => "路径不存在，请检查目录是否正确".to_string(),
                // ERROR_ACCESS_DENIED
                5 => "权限不足，请尝试以管理员身份运行或检查文件是否为只读".to_string(),
                // ERROR_SHARING_VIOLATION / ERROR_LOCK_VIOLATION
                32 | 33 => "文件正在被其他程序占用，请关闭相关程序后重试".to_string(),
                // ERROR_FILE_EXISTS
                80 => "文件已存在".to_string(),
                // ERROR_DISK_FULL
                112 => "磁盘空间不足，请清理后重试".to_string(),
                // ERROR_INVALID_NAME
                123 => "文件名包含无效字符，请使用合法的文件名".to_string(),
                // ERROR_DIR_NOT_EMPTY
                145 => "目录不为空，请先清空目录内容".to_string(),
                // ERROR_FILENAME_EXCED_RANGE / ERROR_BUFFER_OVERFLOW
                111 | 206 => "路径或文件名过长，请将项目移到更短的路径下再试".to_string(),
                _ => format!("操作失败（错误码 {}），请联系技术支持", code),
            };
        }
    }

    // Fallback: include the original error for debugging
    format!("操作失败（{}），请联系技术支持", e)
}

/// Format a user-facing IO error with context prefix.
///
/// Example: `friendly_fs_error("复制项目失败", &err)` →
/// `"复制项目失败：路径或文件名过长，请将项目移到更短的路径下再试"`
pub(crate) fn friendly_fs_error(context: &str, e: &std::io::Error) -> String {
    format!("{}：{}", context, friendly_io_error(e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serial_test::serial;
    use std::io::{Error, ErrorKind};

    #[serial]
    #[test]
    fn truncate_log_text_limits_by_chars() {
        let text = "好".repeat(2001);

        let truncated = truncate_log_text(&text, 2000);

        assert_eq!(truncated.chars().count(), 2000);
        assert!(truncated.chars().all(|c| c == '好'));
    }

    #[serial]
    #[test]
    fn truncate_log_text_leaves_short_text_unchanged() {
        assert_eq!(truncate_log_text("short stderr", 2000), "short stderr");
    }

    #[serial]
    #[test]
    fn truncate_log_text_handles_zero_limit() {
        assert_eq!(truncate_log_text("anything", 0), "");
    }

    #[serial]
    #[test]
    fn git_path_uses_valid_custom_path_and_falls_back_when_missing() {
        let temp = tempfile::tempdir().expect("temp dir");
        let fake_git = temp.path().join(if cfg!(target_os = "windows") {
            "git.exe"
        } else {
            "git"
        });
        std::fs::write(&fake_git, b"#!/bin/sh\n").expect("write fake git");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake_git, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        set_custom_git_path(&fake_git.to_string_lossy());
        assert_eq!(resolve_git_path(), fake_git.to_string_lossy());

        set_custom_git_path("/definitely/missing/git-binary");
        let fallback = resolve_git_path();
        assert_ne!(fallback, "/definitely/missing/git-binary");
        assert!(
            discover_git_executable_paths().contains(&fallback) || fallback == "git",
            "expected a discovered git executable, got {fallback}"
        );

        // A cached auto-detected path that disappeared must be re-discovered too.
        *RESOLVED_GIT_PATH.lock().unwrap() = Some("/definitely/missing/cached-git".to_string());
        let rediscovered = resolve_git_path();
        assert_ne!(rediscovered, "/definitely/missing/cached-git");
        assert!(
            discover_git_executable_paths().contains(&rediscovered) || rediscovered == "git",
            "expected rediscovery after cached git disappeared, got {rediscovered}"
        );
        set_custom_git_path("");
        *RESOLVED_GIT_PATH.lock().unwrap() = Some(rediscovered);
        set_custom_git_path("");
    }

    #[serial]
    #[test]
    fn validate_git_ref_name_accepts_common_branch_names() {
        assert!(validate_git_ref_name("feature/foo").is_ok());
        assert!(validate_git_ref_name("release/v1.2").is_ok());
        assert!(validate_git_ref_name("bugfix.JIRA-123").is_ok());
        assert!(validate_git_ref_name("unicode/功能").is_ok());
    }

    #[serial]
    #[test]
    fn validate_git_ref_name_rejects_option_like_and_invalid_names() {
        for name in [
            "",
            "   ",
            "-upload-pack=sh",
            "feature/../main",
            "feature branch",
            "feature\nbranch",
            "release.lock",
            "bad~name",
            "bad^name",
            "bad:name",
            "bad?name",
            "bad*name",
            "bad[name",
            r"bad\name",
        ] {
            assert!(validate_git_ref_name(name).is_err(), "{name:?} should fail");
        }
    }

    #[serial]
    #[test]
    fn mask_url_credentials_masks_https_userinfo() {
        assert_eq!(
            mask_url_credentials(
                "fatal: Authentication failed for 'https://user:token@example.com/repo.git'"
            ),
            "fatal: Authentication failed for 'https://***@example.com/repo.git'"
        );
    }

    #[serial]
    #[test]
    fn mask_url_credentials_leaves_urls_without_userinfo_unchanged() {
        let text = "https://github.com/org/repo.git http://example.com/path";
        assert_eq!(mask_url_credentials(text), text);
    }

    #[serial]
    #[test]
    fn mask_url_credentials_masks_multiple_urls_and_skips_ssh_scp() {
        assert_eq!(
            mask_url_credentials(
                "https://u:p@one.example/repo git@git.example:org/repo.git ssh://git@example.com/org/repo"
            ),
            "https://***@one.example/repo git@git.example:org/repo.git ssh://***@example.com/org/repo"
        );
    }

    #[serial]
    #[test]
    fn mask_url_credentials_masks_userinfo_with_ports_and_query_strings() {
        assert_eq!(
            mask_url_credentials("fetch https://user:token@example.com:8443/org/repo.git?x=1"),
            "fetch https://***@example.com:8443/org/repo.git?x=1"
        );
    }

    #[serial]
    #[test]
    fn normalize_path_handles_empty_string() {
        assert_eq!(normalize_path(""), "");
    }

    #[serial]
    #[test]
    fn normalize_path_handles_trailing_separators_for_platform() {
        #[cfg(target_os = "windows")]
        assert_eq!(normalize_path(r"C:/tmp/project/"), r"C:\tmp\project\");

        #[cfg(not(target_os = "windows"))]
        assert_eq!(normalize_path("/tmp/project/"), "/tmp/project/");
    }

    #[serial]
    #[test]
    fn normalize_path_preserves_or_folds_windows_style_paths_for_platform() {
        #[cfg(target_os = "windows")]
        {
            assert_eq!(
                normalize_path(r"\\server\\share\\repo\\"),
                r"\\server\share\repo\"
            );
            assert_eq!(normalize_path(r"C:\\tmp\\\\project"), r"C:\tmp\project");
        }

        #[cfg(not(target_os = "windows"))]
        {
            let unc = r"\\server\\share\\repo\\";
            assert_eq!(normalize_path(unc), unc);
        }
    }

    #[serial]
    #[test]
    fn parse_repo_url_expands_github_shorthand() {
        assert_eq!(
            parse_repo_url("gh:owner/repo").unwrap(),
            "https://github.com/owner/repo.git"
        );
        assert_eq!(
            parse_repo_url(" owner/repo ").unwrap(),
            "https://github.com/owner/repo.git"
        );
    }

    #[serial]
    #[test]
    fn parse_repo_url_preserves_ssh_and_http_urls() {
        for url in [
            "git@github.com:user/repo.git",
            "ssh://git@github.com:2222/user/repo.git",
            "https://github.com/user/repo.git",
            "http://example.com/user/repo.git",
        ] {
            assert_eq!(parse_repo_url(url).unwrap(), url);
        }
    }

    #[serial]
    #[test]
    fn parse_repo_url_rejects_unknown_url_schemes() {
        let error = parse_repo_url("ftp://example.com/user/repo.git").unwrap_err();

        assert_eq!(
            error,
            "Invalid repository URL format: ftp://example.com/user/repo.git"
        );
    }

    #[serial]
    #[test]
    fn format_size_covers_boundaries_and_fractional_values() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(1023), "1023 B");
        assert_eq!(format_size(1024), "1.0 KB");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(1024 * 1024), "1.0 MB");
        assert_eq!(format_size(5 * 1024 * 1024 / 2), "2.5 MB");
        assert_eq!(format_size(1024 * 1024 * 1024), "1.0 GB");
        assert_eq!(format_size(3 * 1024 * 1024 * 1024 / 2), "1.5 GB");
    }

    #[serial]
    #[test]
    fn friendly_io_error_maps_standard_error_kinds() {
        let cases = [
            (ErrorKind::NotFound, "文件或目录不存在，请检查路径是否正确"),
            (
                ErrorKind::PermissionDenied,
                "权限不足，请检查文件/目录的访问权限",
            ),
            (ErrorKind::AlreadyExists, "文件或目录已存在"),
            (ErrorKind::DirectoryNotEmpty, "目录不为空，请先清空目录内容"),
            (ErrorKind::StorageFull, "磁盘空间不足，请清理后重试"),
            (ErrorKind::InvalidInput, "路径包含无效字符"),
        ];

        for (kind, expected) in cases {
            assert_eq!(friendly_io_error(&Error::new(kind, "raw detail")), expected);
        }
    }

    #[serial]
    #[test]
    fn friendly_io_error_maps_unix_os_error_codes() {
        #[cfg(unix)]
        {
            let cases = [
                (16, "文件正在被其他程序占用，请关闭相关程序后重试"),
                (18, "无法跨磁盘移动文件，请改用复制操作"),
                (21, "目标是一个目录，而非文件"),
                (30, "文件系统为只读，无法写入"),
                (36, "路径或文件名过长，请将项目移到更短的路径下再试"),
                (39, "目录不为空，请先清空目录内容"),
                (63, "路径或文件名过长，请将项目移到更短的路径下再试"),
                (66, "目录不为空，请先清空目录内容"),
            ];

            for (code, expected) in cases {
                assert_eq!(
                    friendly_io_error(&Error::from_raw_os_error(code)),
                    expected,
                    "unexpected mapping for errno {code}"
                );
            }
        }
    }

    #[serial]
    #[test]
    fn friendly_io_error_maps_windows_os_error_codes() {
        #[cfg(windows)]
        {
            let cases = [
                (2, "文件不存在，请检查路径是否正确"),
                (3, "路径不存在，请检查目录是否正确"),
                (5, "权限不足，请尝试以管理员身份运行或检查文件是否为只读"),
                (32, "文件正在被其他程序占用，请关闭相关程序后重试"),
                (33, "文件正在被其他程序占用，请关闭相关程序后重试"),
                (80, "文件已存在"),
                (112, "磁盘空间不足，请清理后重试"),
                (123, "文件名包含无效字符，请使用合法的文件名"),
                (145, "目录不为空，请先清空目录内容"),
                (206, "路径或文件名过长，请将项目移到更短的路径下再试"),
            ];

            for (code, expected) in cases {
                assert_eq!(
                    friendly_io_error(&Error::from_raw_os_error(code)),
                    expected,
                    "unexpected mapping for Windows error {code}"
                );
            }
        }
    }

    #[serial]
    #[test]
    fn friendly_io_error_falls_back_for_unknown_errors() {
        assert_eq!(
            friendly_io_error(&Error::new(ErrorKind::Other, "disk went away")),
            "操作失败（disk went away），请联系技术支持"
        );
        assert_eq!(
            friendly_io_error(&Error::from_raw_os_error(987_654)),
            "操作失败（错误码 987654），请联系技术支持"
        );
    }

    #[serial]
    #[test]
    fn friendly_fs_error_prefixes_context() {
        let error = Error::new(ErrorKind::NotFound, "missing");

        assert_eq!(
            friendly_fs_error("复制项目失败", &error),
            "复制项目失败：文件或目录不存在，请检查路径是否正确"
        );
    }

    #[serial]
    #[test]
    fn calculate_dir_size_sums_nested_files_and_skips_symlinks() {
        let temp = tempfile::tempdir().expect("create temp dir");
        let nested = temp.path().join("nested");
        std::fs::create_dir(&nested).expect("create nested dir");

        let root_file = temp.path().join("root.bin");
        std::fs::write(&root_file, [0_u8; 3]).expect("write root file");
        std::fs::write(nested.join("child.bin"), [0_u8; 5]).expect("write child file");

        #[cfg(unix)]
        std::os::unix::fs::symlink(&root_file, temp.path().join("root-link.bin"))
            .expect("create file symlink");

        assert_eq!(calculate_dir_size(temp.path()), 8);
    }

    #[serial]
    #[test]
    fn scan_dir_for_linkable_folders_filters_known_skip_hidden_and_symlink_dirs() {
        let temp = tempfile::tempdir().expect("create temp dir");
        let base = temp.path();

        std::fs::create_dir(base.join("node_modules")).expect("create node_modules");
        std::fs::write(base.join("node_modules").join("dep.bin"), [0_u8; 1024]).expect("write dep");

        std::fs::create_dir(base.join(".venv")).expect("create .venv");
        std::fs::write(base.join(".venv").join("pyvenv.cfg"), [0_u8; 7]).expect("write venv file");

        std::fs::create_dir(base.join(".git")).expect("create .git");
        std::fs::create_dir(base.join(".git").join("target")).expect("create skipped target");
        std::fs::write(
            base.join(".git").join("target").join("ignored.bin"),
            [0_u8; 11],
        )
        .expect("write ignored target file");

        std::fs::create_dir(base.join(".hidden")).expect("create hidden dir");
        std::fs::create_dir(base.join(".hidden").join("node_modules"))
            .expect("create hidden node_modules");

        #[cfg(unix)]
        std::os::unix::fs::symlink(base.join("node_modules"), base.join("linked_node_modules"))
            .expect("create directory symlink");

        let mut results = Vec::new();
        scan_dir_for_linkable_folders(base, base, &mut results);
        results.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));

        assert_eq!(results.len(), 2);
        assert_eq!(results[0].relative_path, ".venv");
        assert_eq!(results[0].display_name, ".venv");
        assert_eq!(results[0].size_bytes, 7);
        assert_eq!(results[0].size_display, "7 B");
        assert!(results[0].is_recommended);

        assert_eq!(results[1].relative_path, "node_modules");
        assert_eq!(results[1].display_name, "node_modules");
        assert_eq!(results[1].size_bytes, 1024);
        assert_eq!(results[1].size_display, "1.0 KB");
        assert!(results[1].is_recommended);
    }
    #[serial]
    #[test]
    fn git_command_disables_terminal_prompts() {
        let cmd = git_command();

        let prompt = cmd
            .get_envs()
            .find(|(key, _)| *key == std::ffi::OsStr::new("GIT_TERMINAL_PROMPT"))
            .map(|(_, value)| value);

        assert_eq!(prompt, Some(Some(std::ffi::OsStr::new("0"))));
        assert!(
            cmd.get_envs()
                .all(|(key, _)| key != std::ffi::OsStr::new("GIT_LFS_SKIP_SMUDGE")),
            "git_command() must not skip LFS smudge; clone/checkout need real file content"
        );
    }

    #[cfg(unix)]
    #[serial]
    #[test]
    fn run_command_with_timeout_drains_large_stderr_without_deadlock() {
        // > 256 KiB on stderr: a wait-then-read implementation deadlocks on the full pipe buffer.
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "head -c 300000 /dev/zero | tr '\\0' x >&2"]);
        let started = Instant::now();

        let output = run_command_with_timeout(&mut cmd, "test", Duration::from_secs(20))
            .expect("command completes");

        assert!(output.status.success(), "{:?}", output.status);
        assert_eq!(output.stderr.len(), 300_000);
        assert!(output.stderr.iter().all(|byte| *byte == b'x'));
        assert!(output.stdout.is_empty());
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "took {:?}",
            started.elapsed()
        );
    }

    #[cfg(unix)]
    #[serial]
    #[test]
    fn run_command_with_timeout_returns_promptly_when_orphan_keeps_pipe_open() {
        // The backgrounded `sleep` inherits our stderr pipe and outlives the killed child, so a
        // read-to-EOF after the kill would block for the full 30 s.
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 30 >&2 & exec sleep 30"]);
        let started = Instant::now();

        let err = run_command_with_timeout(&mut cmd, "test", Duration::from_secs(1)).unwrap_err();

        assert_eq!(err, "Git command timed out after 1 seconds");
        assert!(err.contains("timed out"), "{err}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "took {:?}",
            started.elapsed()
        );
    }

    #[cfg(unix)]
    #[serial]
    #[test]
    fn run_git_command_with_timeout_secs_reports_spawn_failure_and_success() {
        let temp = tempfile::tempdir().expect("create temp dir");
        let cwd = temp.path().to_string_lossy().to_string();

        let output = run_git_command_with_timeout_secs(&["--version"], &cwd, 30)
            .expect("git --version runs");
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).starts_with("git version"));

        let missing_cwd = temp.path().join("missing").to_string_lossy().to_string();
        let err = run_git_command_with_timeout(&["--version"], &missing_cwd).unwrap_err();
        assert!(err.starts_with("Failed to spawn git command"), "{err}");
    }

    #[cfg(unix)]
    #[serial]
    #[test]
    fn run_command_with_timeout_opts_cancels_by_generation_and_allows_cleanup() {
        let temp = tempfile::tempdir().expect("create temp dir");
        let repo_path = temp.path().to_path_buf();
        let start_gen = git_cancel_generation(&repo_path);

        let cancel_target = repo_path.clone();
        let cancel_thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            request_git_cancel(&cancel_target);
        });

        let mut sleep_cmd = Command::new("sh");
        sleep_cmd.args(["-c", "sleep 20"]);
        let started = Instant::now();
        let err = run_command_with_timeout_opts(
            &mut sleep_cmd,
            "cancel-test",
            Duration::from_secs(15),
            Some((&repo_path, start_gen)),
        )
        .unwrap_err();
        cancel_thread.join().expect("cancel thread");

        assert_eq!(err, GIT_CANCELLED);
        assert!(started.elapsed() < Duration::from_secs(3));

        // Uncancellable cleanup command still succeeds immediately after cancel.
        let mut cleanup_cmd = Command::new("sh");
        cleanup_cmd.args(["-c", "echo restored"]);
        let cleanup_out = run_command_with_timeout_opts(
            &mut cleanup_cmd,
            "cleanup-test",
            Duration::from_secs(5),
            None,
        )
        .expect("uncancellable cleanup should succeed");
        assert!(cleanup_out.status.success());

        // A subsequent operation snapshotting the new generation is NOT affected by the old cancel.
        let next_gen = git_cancel_generation(&repo_path);
        assert!(next_gen > start_gen);
        let mut next_cmd = Command::new("sh");
        next_cmd.args(["-c", "echo next-ok"]);
        let next_out = run_command_with_timeout_opts(
            &mut next_cmd,
            "next-op-test",
            Duration::from_secs(5),
            Some((&repo_path, next_gen)),
        )
        .expect("new generation should not be cancelled");
        assert!(next_out.status.success());
    }

    #[test]
    fn parse_repo_url_rejects_option_injection_dangerous_schemes_and_bad_shorthand() {
        for bad in [
            "",
            "   ",
            "owner/repo extra",
            "owner/repo\n",
            "owner/repo\0",
            "-oProxyCommand=calc",
            "--upload-pack=sh",
            "git@-oProxyCommand=sh:owner/repo.git",
            "git@github.com:-oProxyCommand=sh",
            "git@github.com:/abs/repo.git",
            "git@github.com:../escape.git",
            "ssh://-oProxyCommand=sh/owner/repo.git",
            "ssh://git@-oProxyCommand=sh/owner/repo.git",
            "ssh://-u@github.com/owner/repo.git",
            "https://-evil.com/owner/repo.git",
            "https:///missing-host.git",
            "ext::sh -c id",
            "EXT::sh -c id",
            "file:///tmp/repo",
            "FILE:///tmp/repo",
            "gh:../repo",
            "gh:./repo",
            "gh:owner/.",
            "gh:owner/..",
            "gh:-owner/repo",
            "gh:owner/-repo",
            "gh:owner/repo/extra",
            "gh:owner/repo?x=1",
            "../repo",
            "not-a-url",
            "alice@-host:repo",
        ] {
            assert!(
                parse_repo_url(bad).is_err(),
                "expected parse_repo_url({bad:?}) to reject"
            );
        }
    }

    #[test]
    fn validate_git_ref_name_rejects_additional_invalid_ref_forms() {
        for bad in [
            ".",
            "@",
            "/main",
            "main/",
            "feature//foo",
            "main@{1}",
            ".hidden",
            "feature/.hidden",
            "feature/sub.",
        ] {
            assert!(
                validate_git_ref_name(bad).is_err(),
                "expected validate_git_ref_name({bad:?}) to fail"
            );
        }
    }

    #[test]
    fn validate_single_normal_component_and_relative_path_reject_traversal() {
        assert!(validate_single_normal_component("demo", "invalid").is_ok());
        assert!(validate_single_normal_component(".env", "invalid").is_ok());
        for bad in [
            "", "   ", ".", "..", "a/b", r"a\b", "/abs", "C:foo", r"C:\foo", "a\0b",
        ] {
            assert!(
                validate_single_normal_component(bad, "invalid").is_err(),
                "expected single normal component rejection for {bad:?}"
            );
        }

        assert!(validate_relative_normal_path("worktrees", "invalid").is_ok());
        assert!(validate_relative_normal_path("apps/web/node_modules", "invalid").is_ok());
        for bad in [
            "",
            "   ",
            ".",
            "..",
            "../secret",
            r"..\secret",
            "a/../b",
            "/etc",
            r"\\server\share",
            "C:foo",
            r"C:\foo",
            "a\0b",
        ] {
            assert!(
                validate_relative_normal_path(bad, "invalid").is_err(),
                "expected relative normal path rejection for {bad:?}"
            );
        }
    }

    #[test]
    fn windows_binary_resolution_prefers_standard_dirs_and_system32_and_skips_cwd() {
        assert_eq!(
            resolve_windows_system_binary_with_root("taskkill.exe", Some(OsStr::new(r"D:\Win"))),
            PathBuf::from(r"D:\Win\System32\taskkill.exe")
        );
        assert_eq!(
            resolve_windows_system_binary_with_root("where", None),
            PathBuf::from(r"C:\Windows\System32\where.exe")
        );
        assert_eq!(
            resolve_windows_system_binary_with_root(r"..\evil.exe", Some(OsStr::new("relative"))),
            PathBuf::from(r"C:\Windows\System32\evil.exe")
        );

        let dirs = build_windows_git_search_dirs(
            Some(OsStr::new(r"C:\Program Files")),
            Some(OsStr::new(r"C:\Program Files (x86)")),
            Some(OsStr::new(r"C:\Users\dev\AppData\Local")),
            Some(OsStr::new(r".;.\;relative;;D:\CustomGit\bin;C:\Tools")),
        );
        let as_strings: Vec<String> = dirs
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            as_strings,
            vec![
                r"C:\Program Files\Git\cmd",
                r"C:\Program Files\Git\bin",
                r"C:\Program Files (x86)\Git\cmd",
                r"C:\Program Files (x86)\Git\bin",
                r"C:\Users\dev\AppData\Local\Programs\Git\cmd",
                r"D:\CustomGit\bin",
                r"C:\Tools",
            ]
        );
    }

    #[test]
    fn format_git_safe_directory_path_normalizes_unc_device_slashes_and_drive_roots() {
        assert_eq!(
            format_git_safe_directory_path(
                r"\\?\D:\Project2\pms\worktrees\mango-erupt-bomb\projects\pms-parent\"
            )
            .as_deref(),
            Some("D:/Project2/pms/worktrees/mango-erupt-bomb/projects/pms-parent")
        );
        assert_eq!(
            format_git_safe_directory_path(r"D:\").as_deref(),
            Some("D:/")
        );
        assert_eq!(
            format_git_safe_directory_path(r"\\?\D:\").as_deref(),
            Some("D:/")
        );
        assert_eq!(
            format_git_safe_directory_path(r"\\?\UNC\server\share\repo\").as_deref(),
            Some("//server/share/repo")
        );
        assert_eq!(
            format_git_safe_directory_path("  //?/D:/repo/sub/  ").as_deref(),
            Some("D:/repo/sub")
        );
        assert_eq!(format_git_safe_directory_path(""), None);
        assert_eq!(format_git_safe_directory_path("   "), None);
        assert_eq!(format_git_safe_directory_path(r"\\?\"), None);
    }

    #[test]
    fn collect_worktree_and_commondir_candidates_resolves_gitfile_and_main_repo() {
        let root = tempfile::tempdir().expect("create temp workspace");
        let main_repo = root.path().join("projects").join("pms-parent");
        let wt_repo = root
            .path()
            .join("worktrees")
            .join("mango-erupt-bomb")
            .join("projects")
            .join("pms-parent");
        std::fs::create_dir_all(&main_repo).expect("create main repo");
        std::fs::create_dir_all(wt_repo.parent().unwrap()).expect("create wt parent");

        let run_git_ok = |dir: &Path, args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(dir)
                .output()
                .expect("run git");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };

        run_git_ok(&main_repo, &["init"]);
        run_git_ok(&main_repo, &["checkout", "-b", "uat"]);
        run_git_ok(&main_repo, &["config", "user.email", "test@example.com"]);
        run_git_ok(&main_repo, &["config", "user.name", "Test User"]);
        std::fs::write(main_repo.join("README.md"), "init\n").expect("write readme");
        run_git_ok(&main_repo, &["add", "README.md"]);
        run_git_ok(&main_repo, &["commit", "-m", "init"]);
        run_git_ok(
            &main_repo,
            &[
                "worktree",
                "add",
                "-b",
                "feat-wt",
                wt_repo.to_str().unwrap(),
                "uat",
            ],
        );

        let candidates = collect_worktree_and_commondir_candidates(&wt_repo);
        let canon_main = std::fs::canonicalize(&main_repo).expect("canon main repo");
        let canon_main_git = std::fs::canonicalize(main_repo.join(".git")).expect("canon main git");
        let canon_gitdir =
            std::fs::canonicalize(main_repo.join(".git").join("worktrees").join("pms-parent"))
                .expect("canon gitdir");

        assert!(candidates.contains(&wt_repo), "{candidates:?}");
        assert!(candidates.contains(&wt_repo.join(".git")), "{candidates:?}");
        assert!(candidates.contains(&canon_gitdir), "{candidates:?}");
        assert!(candidates.contains(&canon_main_git), "{candidates:?}");
        assert!(candidates.contains(&canon_main), "{candidates:?}");
    }

    #[test]
    fn append_git_safe_directory_envs_preserves_existing_entries_and_is_idempotent() {
        let mut cmd = Command::new("git");
        cmd.env("GIT_CONFIG_COUNT", "1");
        cmd.env("GIT_CONFIG_KEY_0", "core.quotepath");
        cmd.env("GIT_CONFIG_VALUE_0", "false");

        let batch1 = vec!["D:/repo".to_string(), "D:/repo/.git".to_string()];
        append_git_safe_directory_envs(&mut cmd, &batch1);

        assert_eq!(
            get_cmd_or_process_env(&cmd, "GIT_CONFIG_COUNT").as_deref(),
            Some("3")
        );
        assert_eq!(
            get_cmd_or_process_env(&cmd, "GIT_CONFIG_KEY_0").as_deref(),
            Some("core.quotepath")
        );
        assert_eq!(
            get_cmd_or_process_env(&cmd, "GIT_CONFIG_VALUE_0").as_deref(),
            Some("false")
        );
        assert_eq!(
            get_cmd_or_process_env(&cmd, "GIT_CONFIG_KEY_1").as_deref(),
            Some("safe.directory")
        );
        assert_eq!(
            get_cmd_or_process_env(&cmd, "GIT_CONFIG_VALUE_1").as_deref(),
            Some("D:/repo")
        );
        assert_eq!(
            get_cmd_or_process_env(&cmd, "GIT_CONFIG_KEY_2").as_deref(),
            Some("safe.directory")
        );
        assert_eq!(
            get_cmd_or_process_env(&cmd, "GIT_CONFIG_VALUE_2").as_deref(),
            Some("D:/repo/.git")
        );

        // Repeated call with overlapping + duplicate dirs adds only the new unique entry.
        let batch2 = vec![
            "D:/repo".to_string(),
            "D:/main".to_string(),
            "D:/main".to_string(),
        ];
        append_git_safe_directory_envs(&mut cmd, &batch2);

        assert_eq!(
            get_cmd_or_process_env(&cmd, "GIT_CONFIG_COUNT").as_deref(),
            Some("4")
        );
        assert_eq!(
            get_cmd_or_process_env(&cmd, "GIT_CONFIG_KEY_3").as_deref(),
            Some("safe.directory")
        );
        assert_eq!(
            get_cmd_or_process_env(&cmd, "GIT_CONFIG_VALUE_3").as_deref(),
            Some("D:/main")
        );

        // Purely duplicate call leaves count unchanged.
        append_git_safe_directory_envs(&mut cmd, &["D:/repo".to_string(), "D:/main".to_string()]);
        assert_eq!(
            get_cmd_or_process_env(&cmd, "GIT_CONFIG_COUNT").as_deref(),
            Some("4")
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_uac_sid_helpers_execute_cleanly() {
        assert!(builtin_administrators_sid().is_some());
        let _in_admins = current_user_in_administrators_group();
        let temp = tempfile::tempdir().expect("create temp dir");
        let _owned = is_path_owned_by_builtin_administrators(temp.path());
    }
}
