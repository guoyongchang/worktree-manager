use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::Duration;

use serde::Serialize;
use wait_timeout::ChildExt;

use crate::types::OpenEditorRequest;
use crate::utils::{friendly_io_error, normalize_path};
use crate::{pending_crash_report, CrashReport};

const TOOL_DETECTION_TIMEOUT_SECS: u64 = 10;

// ==================== Tauri 命令：工具 ====================

#[tauri::command]
pub(crate) fn get_crash_report() -> Option<CrashReport> {
    match pending_crash_report().lock() {
        Ok(mut pending) => pending.take(),
        Err(e) => {
            log::error!("[crash] failed to lock pending crash report: {}", e);
            None
        }
    }
}

fn command_for_log(cmd: &Command) -> String {
    let mut parts = Vec::new();
    parts.push(cmd.get_program().to_string_lossy().to_string());
    parts.extend(cmd.get_args().map(|arg| arg.to_string_lossy().to_string()));
    parts.join(" ")
}

#[cfg(target_os = "windows")]
fn hide_command_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x08000000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

fn output_with_timeout(cmd: &mut Command, timeout_secs: u64) -> Option<Output> {
    use std::io::Read;

    let command = command_for_log(cmd);
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            log::warn!("[system] Failed to spawn '{}': {}", command, e);
            return None;
        }
    };

    match child.wait_timeout(Duration::from_secs(timeout_secs)) {
        Ok(Some(status)) => {
            let mut stdout = Vec::new();
            if let Some(mut pipe) = child.stdout.take() {
                if let Err(e) = pipe.read_to_end(&mut stdout) {
                    log::warn!("[system] Failed to read stdout from '{}': {}", command, e);
                    return None;
                }
            }

            let mut stderr = Vec::new();
            if let Some(mut pipe) = child.stderr.take() {
                if let Err(e) = pipe.read_to_end(&mut stderr) {
                    log::warn!("[system] Failed to read stderr from '{}': {}", command, e);
                    return None;
                }
            }

            Some(Output {
                status,
                stdout,
                stderr,
            })
        }
        Ok(None) => {
            log::warn!(
                "[system] Command timed out after {}s: {}",
                timeout_secs,
                command
            );
            let _ = child.kill();
            let _ = child.wait();
            None
        }
        Err(e) => {
            log::warn!("[system] Failed while waiting for '{}': {}", command, e);
            let _ = child.kill();
            let _ = child.wait();
            None
        }
    }
}

#[cfg(any(target_os = "windows", test))]
const WINDOWS_CREATE_NEW_CONSOLE: u32 = 0x0000_0010;

#[cfg(any(target_os = "windows", test))]
#[derive(Debug, PartialEq, Eq)]
struct WindowsTerminalLaunch {
    program: String,
    args: Vec<String>,
    current_dir: PathBuf,
    creation_flags: u32,
}

#[cfg(any(target_os = "windows", test))]
fn is_windows_or_native_absolute(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return false;
    }
    let bytes = trimmed.as_bytes();
    let is_drive_abs = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    let is_unc_abs = trimmed.starts_with(r"\\") || trimmed.starts_with("//");
    is_drive_abs || is_unc_abs || std::path::Path::new(trimmed).is_absolute()
}

#[cfg(any(target_os = "windows", test))]
fn is_existing_windows_exe(path: &std::path::Path) -> bool {
    // Use symlink_metadata so WindowsApps App Execution Aliases (reparse points) are recognized.
    std::fs::symlink_metadata(path)
        .map(|meta| !meta.is_dir())
        .unwrap_or(false)
}

#[cfg(any(target_os = "windows", test))]
fn windows_system_root() -> PathBuf {
    for var in ["SystemRoot", "WINDIR"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if is_windows_or_native_absolute(trimmed) {
                return PathBuf::from(trimmed);
            }
        }
    }
    PathBuf::from(r"C:\Windows")
}

#[cfg(any(target_os = "windows", test))]
fn resolve_windows_system_binary(name: &str) -> PathBuf {
    let root = windows_system_root();
    let lower = name.trim().to_ascii_lowercase();
    let candidates: Vec<PathBuf> = match lower.as_str() {
        "explorer" | "explorer.exe" => vec![
            root.join("explorer.exe"),
            root.join("System32").join("explorer.exe"),
        ],
        "powershell" | "powershell.exe" => vec![
            root.join("System32")
                .join("WindowsPowerShell")
                .join("v1.0")
                .join("powershell.exe"),
            root.join("System32").join("powershell.exe"),
        ],
        "cmd" | "cmd.exe" => vec![root.join("System32").join("cmd.exe"), root.join("cmd.exe")],
        "taskkill" | "taskkill.exe" => vec![root.join("System32").join("taskkill.exe")],
        "where" | "where.exe" => vec![root.join("System32").join("where.exe")],
        _ => vec![root.join("System32").join(name)],
    };

    for candidate in &candidates {
        if is_existing_windows_exe(candidate) {
            return candidate.clone();
        }
    }
    candidates
        .into_iter()
        .next()
        .unwrap_or_else(|| root.join("System32").join(name))
}

#[cfg(any(target_os = "windows", test))]
fn windows_env_abs_dir(var: &str, fallback: Option<&str>) -> Option<PathBuf> {
    if let Ok(val) = std::env::var(var) {
        let trimmed = val.trim();
        if is_windows_or_native_absolute(trimmed) {
            return Some(PathBuf::from(trimmed));
        }
    }
    fallback.map(PathBuf::from)
}

#[cfg(any(target_os = "windows", test))]
fn parse_windows_path_entries(raw: &str) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for entry in raw.split(';') {
        let cleaned = entry.trim().trim_matches('"').trim();
        if cleaned.is_empty()
            || cleaned == "."
            || cleaned == ".."
            || cleaned.starts_with(r".\")
            || cleaned.starts_with("./")
            || cleaned.starts_with(r"..\")
            || cleaned.starts_with("../")
            || !is_windows_or_native_absolute(cleaned)
        {
            continue;
        }
        let dir = PathBuf::from(cleaned);
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

#[cfg(any(target_os = "windows", test))]
fn sanitized_windows_path_dirs() -> Vec<PathBuf> {
    let Ok(raw) = std::env::var("PATH") else {
        return Vec::new();
    };
    #[cfg(target_os = "windows")]
    {
        parse_windows_path_entries(&raw)
    }
    #[cfg(not(target_os = "windows"))]
    {
        // Support both ';' (Windows syntax tests) and ':' (Unix test harness PATH) in tests.
        if raw.contains(';') {
            parse_windows_path_entries(&raw)
        } else {
            let mut dirs = Vec::new();
            for dir in std::env::split_paths(&raw) {
                let s = dir.to_string_lossy();
                if !s.is_empty()
                    && s != "."
                    && s != ".."
                    && dir.is_absolute()
                    && !dirs.contains(&dir)
                {
                    dirs.push(dir);
                }
            }
            dirs
        }
    }
}

#[cfg(any(target_os = "windows", test))]
fn resolve_windows_executable(
    standard_candidates: &[PathBuf],
    search_names: &[&str],
) -> Option<PathBuf> {
    for candidate in standard_candidates {
        if is_existing_windows_exe(candidate) {
            return Some(candidate.clone());
        }
    }
    for dir in sanitized_windows_path_dirs() {
        for name in search_names {
            let candidate = dir.join(name);
            if is_existing_windows_exe(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(any(target_os = "windows", test))]
fn windows_program_roots() -> (Option<PathBuf>, Option<PathBuf>, Option<PathBuf>) {
    (
        windows_env_abs_dir("ProgramFiles", Some(r"C:\Program Files")),
        windows_env_abs_dir("ProgramFiles(x86)", Some(r"C:\Program Files (x86)")),
        windows_env_abs_dir("LOCALAPPDATA", None),
    )
}

#[cfg(any(target_os = "windows", test))]
fn windows_git_candidate_paths() -> Vec<PathBuf> {
    let (pf, pf86, local) = windows_program_roots();
    let mut out = Vec::new();
    for base in [pf, pf86].into_iter().flatten() {
        out.push(base.join("Git").join("cmd").join("git.exe"));
        out.push(base.join("Git").join("bin").join("git.exe"));
    }
    if let Some(local) = local {
        out.push(
            local
                .join("Programs")
                .join("Git")
                .join("cmd")
                .join("git.exe"),
        );
        out.push(
            local
                .join("Programs")
                .join("Git")
                .join("bin")
                .join("git.exe"),
        );
    }
    out
}

#[cfg(any(target_os = "windows", test))]
fn windows_git_bash_candidate_paths() -> Vec<PathBuf> {
    let (pf, pf86, local) = windows_program_roots();
    let mut out = Vec::new();
    for base in [pf, pf86].into_iter().flatten() {
        out.push(base.join("Git").join("git-bash.exe"));
    }
    if let Some(local) = local {
        out.push(local.join("Programs").join("Git").join("git-bash.exe"));
    }
    out
}

#[cfg(any(target_os = "windows", test))]
fn windows_bash_candidate_paths() -> Vec<PathBuf> {
    let (pf, pf86, local) = windows_program_roots();
    let mut out = Vec::new();
    for base in [pf, pf86].into_iter().flatten() {
        out.push(base.join("Git").join("bin").join("bash.exe"));
    }
    if let Some(local) = local {
        out.push(
            local
                .join("Programs")
                .join("Git")
                .join("bin")
                .join("bash.exe"),
        );
    }
    out
}

#[cfg(any(target_os = "windows", test))]
fn windows_pwsh_candidate_paths() -> Vec<PathBuf> {
    let (pf, pf86, local) = windows_program_roots();
    let mut out = Vec::new();
    for base in [pf, pf86].into_iter().flatten() {
        out.push(base.join("PowerShell").join("7").join("pwsh.exe"));
    }
    if let Some(local) = local {
        out.push(local.join("Microsoft").join("WindowsApps").join("pwsh.exe"));
    }
    out
}

#[cfg(any(target_os = "windows", test))]
fn windows_wt_candidate_paths() -> Vec<PathBuf> {
    let (_, _, local) = windows_program_roots();
    let mut out = Vec::new();
    if let Some(local) = local {
        out.push(local.join("Microsoft").join("WindowsApps").join("wt.exe"));
    }
    out
}

#[cfg(any(target_os = "windows", test))]
fn windows_nu_candidate_paths() -> Vec<PathBuf> {
    let (pf, _, local) = windows_program_roots();
    let mut out = Vec::new();
    if let Some(pf) = pf {
        out.push(pf.join("nu").join("bin").join("nu.exe"));
    }
    if let Some(local) = local {
        out.push(local.join("Programs").join("nu").join("bin").join("nu.exe"));
    }
    out
}

#[cfg(any(target_os = "windows", test))]
fn resolve_windows_git_bash_path() -> Option<PathBuf> {
    resolve_windows_executable(&windows_git_bash_candidate_paths(), &["git-bash.exe"])
}

#[cfg(any(target_os = "windows", test))]
fn resolve_windows_bash_path() -> Option<PathBuf> {
    resolve_windows_executable(&windows_bash_candidate_paths(), &["bash.exe"])
}

#[cfg(any(target_os = "windows", test))]
fn resolve_windows_pwsh_path() -> Option<PathBuf> {
    resolve_windows_executable(&windows_pwsh_candidate_paths(), &["pwsh.exe"])
}

#[cfg(any(target_os = "windows", test))]
fn resolve_windows_wt_path() -> Option<PathBuf> {
    resolve_windows_executable(&windows_wt_candidate_paths(), &["wt.exe"])
}

#[cfg(any(target_os = "windows", test))]
fn resolve_windows_nu_path() -> Option<PathBuf> {
    resolve_windows_executable(&windows_nu_candidate_paths(), &["nu.exe"])
}

#[cfg(any(target_os = "windows", test))]
fn windows_editor_candidate_paths(editor: &str) -> (Vec<PathBuf>, &'static [&'static str]) {
    let (pf, pf86, local) = windows_program_roots();
    let mut candidates = Vec::new();
    match editor {
        "vscode" => {
            if let Some(ref l) = local {
                candidates.push(
                    l.join("Programs")
                        .join("Microsoft VS Code")
                        .join("Code.exe"),
                );
                candidates.push(
                    l.join("Programs")
                        .join("Microsoft VS Code")
                        .join("bin")
                        .join("code.cmd"),
                );
            }
            for base in [pf, pf86].into_iter().flatten() {
                candidates.push(base.join("Microsoft VS Code").join("Code.exe"));
                candidates.push(base.join("Microsoft VS Code").join("bin").join("code.cmd"));
            }
            (candidates, &["code.cmd", "Code.exe", "code.exe"])
        }
        "cursor" => {
            if let Some(ref l) = local {
                candidates.push(l.join("Programs").join("cursor").join("Cursor.exe"));
                candidates.push(
                    l.join("Programs")
                        .join("cursor")
                        .join("resources")
                        .join("app")
                        .join("bin")
                        .join("cursor.cmd"),
                );
            }
            if let Some(base) = pf {
                candidates.push(base.join("Cursor").join("Cursor.exe"));
            }
            (candidates, &["cursor.cmd", "Cursor.exe", "cursor.exe"])
        }
        "antigravity" => {
            if let Some(ref l) = local {
                candidates.push(
                    l.join("Programs")
                        .join("Antigravity")
                        .join("Antigravity.exe"),
                );
                candidates.push(
                    l.join("Programs")
                        .join("Antigravity")
                        .join("bin")
                        .join("antigravity.cmd"),
                );
            }
            if let Some(base) = pf {
                candidates.push(base.join("Antigravity").join("Antigravity.exe"));
            }
            (
                candidates,
                &["antigravity.cmd", "Antigravity.exe", "antigravity.exe"],
            )
        }
        "idea" => (candidates, &["idea64.exe", "idea.cmd", "idea.exe"]),
        "zed" => {
            if let Some(ref l) = local {
                candidates.push(l.join("Programs").join("Zed").join("zed.exe"));
            }
            if let Some(base) = pf {
                candidates.push(base.join("Zed").join("zed.exe"));
            }
            (candidates, &["zed.exe", "zed.cmd"])
        }
        "sublime" => {
            for base in [pf, pf86].into_iter().flatten() {
                candidates.push(base.join("Sublime Text").join("sublime_text.exe"));
                candidates.push(base.join("Sublime Text 3").join("sublime_text.exe"));
            }
            (candidates, &["subl.exe", "sublime_text.exe"])
        }
        _ => {
            if let Some(ref l) = local {
                candidates.push(
                    l.join("Programs")
                        .join("Microsoft VS Code")
                        .join("Code.exe"),
                );
            }
            for base in [pf, pf86].into_iter().flatten() {
                candidates.push(base.join("Microsoft VS Code").join("Code.exe"));
            }
            (candidates, &["code.cmd", "Code.exe", "code.exe"])
        }
    }
}

#[cfg(any(target_os = "windows", test))]
fn resolve_windows_editor_executable(editor: &str) -> Option<PathBuf> {
    let (candidates, names) = windows_editor_candidate_paths(editor);
    resolve_windows_executable(&candidates, names)
}

#[cfg(any(target_os = "windows", test))]
fn windows_shell_command(shell: Option<&str>) -> Vec<String> {
    let shell = shell
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "auto");
    match shell {
        Some("cmd") => vec![resolve_windows_system_binary("cmd.exe")
            .to_string_lossy()
            .into_owned()],
        Some("powershell") => vec![resolve_windows_system_binary("powershell.exe")
            .to_string_lossy()
            .into_owned()],
        Some("pwsh") => resolve_windows_pwsh_path()
            .map(|p| vec![p.to_string_lossy().into_owned()])
            .unwrap_or_default(),
        Some("gitbash") | Some("bash") => resolve_windows_bash_path()
            .map(|p| {
                vec![
                    p.to_string_lossy().into_owned(),
                    "--login".to_string(),
                    "-i".to_string(),
                ]
            })
            .unwrap_or_default(),
        Some("nu") => resolve_windows_nu_path()
            .map(|p| vec![p.to_string_lossy().into_owned()])
            .unwrap_or_default(),
        Some(other) if is_windows_or_native_absolute(other) => vec![other.to_string()],
        _ => Vec::new(),
    }
}

#[cfg(any(target_os = "windows", test))]
fn build_windows_terminal_launch(
    normalized_path: &str,
    terminal: Option<&str>,
    shell: Option<&str>,
) -> Result<WindowsTerminalLaunch, String> {
    let term = terminal
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("auto");
    let current_dir = PathBuf::from(normalized_path);

    match term {
        "cmd" => Ok(WindowsTerminalLaunch {
            program: resolve_windows_system_binary("cmd.exe")
                .to_string_lossy()
                .into_owned(),
            args: Vec::new(),
            current_dir,
            creation_flags: WINDOWS_CREATE_NEW_CONSOLE,
        }),
        "powershell" => Ok(WindowsTerminalLaunch {
            program: resolve_windows_system_binary("powershell.exe")
                .to_string_lossy()
                .into_owned(),
            args: Vec::new(),
            current_dir,
            creation_flags: WINDOWS_CREATE_NEW_CONSOLE,
        }),
        "pwsh" => {
            let pwsh = resolve_windows_pwsh_path()
                .ok_or_else(|| "未找到 PowerShell 7 (pwsh.exe)".to_string())?;
            Ok(WindowsTerminalLaunch {
                program: pwsh.to_string_lossy().into_owned(),
                args: Vec::new(),
                current_dir,
                creation_flags: WINDOWS_CREATE_NEW_CONSOLE,
            })
        }
        "bash" => {
            let bash = resolve_windows_bash_path()
                .ok_or_else(|| "未找到 Git Bash (bash.exe)".to_string())?;
            Ok(WindowsTerminalLaunch {
                program: bash.to_string_lossy().into_owned(),
                args: vec!["--login".to_string(), "-i".to_string()],
                current_dir,
                creation_flags: WINDOWS_CREATE_NEW_CONSOLE,
            })
        }
        "gitbash" => {
            if let Some(git_bash) = resolve_windows_git_bash_path() {
                Ok(WindowsTerminalLaunch {
                    program: git_bash.to_string_lossy().into_owned(),
                    args: vec![format!("--cd={}", normalized_path)],
                    current_dir,
                    creation_flags: WINDOWS_CREATE_NEW_CONSOLE,
                })
            } else if let Some(bash) = resolve_windows_bash_path() {
                Ok(WindowsTerminalLaunch {
                    program: bash.to_string_lossy().into_owned(),
                    args: vec!["--login".to_string(), "-i".to_string()],
                    current_dir,
                    creation_flags: WINDOWS_CREATE_NEW_CONSOLE,
                })
            } else {
                Err("未找到 Git Bash".to_string())
            }
        }
        "nu" => {
            let nu =
                resolve_windows_nu_path().ok_or_else(|| "未找到 Nushell (nu.exe)".to_string())?;
            Ok(WindowsTerminalLaunch {
                program: nu.to_string_lossy().into_owned(),
                args: Vec::new(),
                current_dir,
                creation_flags: WINDOWS_CREATE_NEW_CONSOLE,
            })
        }
        "windowsterminal" | "auto" => {
            if let Some(wt) = resolve_windows_wt_path() {
                let mut args = vec!["-d".to_string(), normalized_path.to_string()];
                args.extend(windows_shell_command(shell));
                Ok(WindowsTerminalLaunch {
                    program: wt.to_string_lossy().into_owned(),
                    args,
                    current_dir,
                    creation_flags: WINDOWS_CREATE_NEW_CONSOLE,
                })
            } else if term == "auto" {
                let fallback_term = match shell.map(str::trim) {
                    Some("pwsh") => Some("pwsh"),
                    Some("powershell") => Some("powershell"),
                    Some("bash") | Some("gitbash") => Some("bash"),
                    Some("nu") => Some("nu"),
                    _ => Some("cmd"),
                };
                build_windows_terminal_launch(normalized_path, fallback_term, None)
                    .or_else(|_| build_windows_terminal_launch(normalized_path, Some("cmd"), None))
            } else {
                Err("未找到 Windows Terminal (wt.exe)".to_string())
            }
        }
        other => {
            if is_windows_or_native_absolute(other) {
                Ok(WindowsTerminalLaunch {
                    program: other.to_string(),
                    args: Vec::new(),
                    current_dir,
                    creation_flags: WINDOWS_CREATE_NEW_CONSOLE,
                })
            } else if !other.contains('/') && !other.contains('\\') {
                let exe_candidate = format!("{other}.exe");
                let resolved = resolve_windows_executable(&[], &[other, &exe_candidate])
                    .ok_or_else(|| format!("未找到终端可执行文件: {}", other))?;
                Ok(WindowsTerminalLaunch {
                    program: resolved.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    current_dir,
                    creation_flags: WINDOWS_CREATE_NEW_CONSOLE,
                })
            } else {
                Err(format!("终端路径必须是绝对路径: {}", other))
            }
        }
    }
}

#[cfg(target_os = "windows")]
fn spawn_windows_terminal_launch(
    launch: &WindowsTerminalLaunch,
) -> std::io::Result<std::process::Child> {
    use std::os::windows::process::CommandExt;

    let mut command = Command::new(&launch.program);
    command
        .args(&launch.args)
        .current_dir(&launch.current_dir)
        .creation_flags(launch.creation_flags);
    command.spawn()
}

#[tauri::command]
pub(crate) fn open_in_terminal(
    path: String,
    terminal: Option<String>,
    shell: Option<String>,
) -> Result<(), String> {
    let normalized = normalize_path(&path);
    let term = terminal.as_deref().unwrap_or("auto");
    log::info!(
        "[system] Opening terminal at: {} (type: {}, shell: {:?})",
        normalized,
        term,
        shell
    );

    #[cfg(target_os = "macos")]
    {
        let app_name = match term {
            "iterm2" => "iTerm",
            "warp" => "Warp",
            "alacritty" => "Alacritty",
            "kitty" => "kitty",
            "ghostty" => "Ghostty",
            _ => "Terminal", // "terminal", "auto", or unknown
        };
        let mut open_cmd = Command::new("open");
        if term == "ghostty" {
            // Ghostty does not treat a directory operand as cwd; `open -a Ghostty /dir`
            // often starts the app with no visible window.
            open_cmd.args([
                "-na",
                "Ghostty",
                "--args",
                &format!("--working-directory={normalized}"),
            ]);
        } else {
            open_cmd.args(["-a", app_name, &normalized]);
        }
        match open_cmd.spawn() {
            Ok(_) => log::info!("[system] Spawned {} for: {}", app_name, normalized),
            Err(e) => {
                log::error!("[system] Failed to spawn {}: {}", app_name, e);
                return Err(format!(
                    "无法打开终端 {}：{}",
                    app_name,
                    friendly_io_error(&e)
                ));
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        let launch =
            build_windows_terminal_launch(&normalized, terminal.as_deref(), shell.as_deref())?;
        log::info!("[system] Windows terminal launch plan: {:?}", launch);
        let mut result = spawn_windows_terminal_launch(&launch);
        if result.is_err() && term == "auto" {
            let fallback = build_windows_terminal_launch(&normalized, Some("cmd"), None)?;
            log::warn!(
                "[system] Auto terminal launch failed; falling back to: {:?}",
                fallback
            );
            result = spawn_windows_terminal_launch(&fallback);
        }

        match result {
            Ok(_) => log::info!("[system] Spawned terminal '{}' for: {}", term, normalized),
            Err(e) => {
                log::error!("[system] Failed to spawn terminal '{}': {}", term, e);
                return Err(format!("无法打开终端：{}", friendly_io_error(&e)));
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        let terminals = ["x-terminal-emulator", "gnome-terminal", "konsole", "xterm"];
        let mut opened = false;
        for t in &terminals {
            let result = if *t == "gnome-terminal" {
                Command::new(t)
                    .args(["--working-directory", &normalized])
                    .spawn()
            } else {
                Command::new(t).current_dir(&normalized).spawn()
            };
            if result.is_ok() {
                log::info!("[system] Spawned {} for: {}", t, normalized);
                opened = true;
                break;
            }
        }
        if !opened {
            log::error!("[system] No terminal emulator found on Linux");
            return Err("No terminal emulator found".to_string());
        }
    }

    Ok(())
}

fn editor_cli_command(editor: &str) -> &'static str {
    match editor {
        "vscode" => "code",
        "cursor" => "cursor",
        "antigravity" => "antigravity",
        "idea" => "idea",
        "codex" => "codex",
        _ => "code",
    }
}

#[cfg(target_os = "macos")]
fn editor_app_name(editor: &str) -> &'static str {
    match editor {
        "vscode" => "Visual Studio Code",
        "cursor" => "Cursor",
        "antigravity" => "Antigravity",
        "idea" => "IntelliJ IDEA",
        "codex" => "Codex",
        _ => "Visual Studio Code",
    }
}

pub(crate) fn open_editor_at_path(
    request: &OpenEditorRequest,
    custom_path: Option<&str>,
) -> Result<(), String> {
    let path = &request.path;
    log::info!(
        "[system] Opening editor: type={}, path={}, custom={:?}",
        request.editor,
        path,
        custom_path
    );

    // If custom path is provided, use it directly
    if let Some(exe) = custom_path {
        if !exe.is_empty() {
            #[cfg(target_os = "windows")]
            let resolved_custom: String = if is_windows_or_native_absolute(exe) {
                exe.to_string()
            } else if !exe.contains('/') && !exe.contains('\\') {
                let exe_candidate = format!("{exe}.exe");
                let cmd_candidate = format!("{exe}.cmd");
                resolve_windows_executable(&[], &[exe, &exe_candidate, &cmd_candidate])
                    .ok_or_else(|| format!("无法打开编辑器 {}：未在安全路径找到可执行文件", exe))?
                    .to_string_lossy()
                    .into_owned()
            } else {
                return Err(format!("自定义编辑器路径 '{}' 必须是绝对路径", exe));
            };
            #[cfg(not(target_os = "windows"))]
            let resolved_custom: String = exe.to_string();

            // On macOS, .app bundles need to be opened via `open -a`
            #[cfg(target_os = "macos")]
            if resolved_custom.ends_with(".app") {
                match Command::new("open")
                    .args(["-a", &resolved_custom, path])
                    .spawn()
                {
                    Ok(_) => {
                        log::info!(
                            "[system] Spawned custom editor via open -a '{}' for: {}",
                            resolved_custom,
                            path
                        );
                        return Ok(());
                    }
                    Err(e) => {
                        log::error!(
                            "[system] Failed to open editor app '{}': {}",
                            resolved_custom,
                            e
                        );
                        return Err(format!(
                            "无法打开编辑器 {}：{}",
                            resolved_custom,
                            friendly_io_error(&e)
                        ));
                    }
                }
            }
            // Codex uses subcommand: `codex app <path>`
            // First invocation launches the app; after a delay, second invocation opens the path.
            let spawn_result = if request.editor == "codex" {
                Command::new(&resolved_custom).args(["app", path]).spawn()
            } else {
                Command::new(&resolved_custom).arg(path).spawn()
            };
            match spawn_result {
                Ok(_) => {
                    log::info!(
                        "[system] Spawned custom editor '{}' for: {}",
                        resolved_custom,
                        path
                    );
                    if request.editor == "codex" {
                        let exe_owned = resolved_custom;
                        let path_owned = path.to_string();
                        std::thread::spawn(move || {
                            std::thread::sleep(std::time::Duration::from_secs(3));
                            let _ = Command::new(&exe_owned).args(["app", &path_owned]).spawn();
                        });
                    }
                    return Ok(());
                }
                Err(e) => {
                    log::error!(
                        "[system] Failed to spawn custom editor '{}': {}",
                        resolved_custom,
                        e
                    );
                    return Err(format!(
                        "无法打开编辑器 {}：{}",
                        resolved_custom,
                        friendly_io_error(&e)
                    ));
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        // Codex uses subcommand: `codex app <path>`
        // First invocation launches the app; after a delay, second invocation opens the path.
        if request.editor == "codex" {
            let cmd = editor_cli_command(&request.editor);
            match Command::new(cmd).args(["app", path]).spawn() {
                Ok(_) => {
                    log::info!("[system] Spawned {} app (1st, launch) for: {}", cmd, path);
                    // Spawn background thread to send the command again after the app starts
                    let path_owned = path.to_string();
                    let cmd_owned = cmd.to_string();
                    std::thread::spawn(move || {
                        std::thread::sleep(std::time::Duration::from_secs(3));
                        match Command::new(&cmd_owned).args(["app", &path_owned]).spawn() {
                            Ok(_) => log::info!("[system] Spawned {} app (2nd, open path) for: {}", cmd_owned, path_owned),
                            Err(e) => log::warn!("[system] Codex 2nd invocation failed (app may already have the path): {}", e),
                        }
                    });
                    return Ok(());
                }
                Err(e) => {
                    log::error!("[system] Failed to spawn codex: {}", e);
                    return Err(format!(
                        "无法打开 Codex，请确认已安装该编辑器：{}",
                        friendly_io_error(&e)
                    ));
                }
            }
        }
        let app_name = editor_app_name(&request.editor);
        if Command::new("open")
            .args(["-a", app_name, path])
            .spawn()
            .is_ok()
        {
            log::info!("[system] Spawned {} via open -a for: {}", app_name, path);
            return Ok(());
        }
        let cmd = editor_cli_command(&request.editor);
        match Command::new(cmd).arg(path).spawn() {
            Ok(_) => {
                log::info!("[system] Spawned {} CLI for: {}", cmd, path);
            }
            Err(e) => {
                log::error!("[system] Failed to spawn editor process: {}", e);
                return Err(format!("无法打开 {}，请确认已安装该编辑器", app_name));
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        if request.editor == "codex" {
            // Windows: Codex is a UWP app, launch via shell:AppsFolder
            let aumid = r"OpenAI.Codex_2p2nqsd0c76g0!App";
            let explorer = resolve_windows_system_binary("explorer.exe");
            match Command::new(&explorer)
                .arg(format!(r"shell:AppsFolder\{}", aumid))
                .spawn()
            {
                Ok(_) => log::info!("[system] Launched Codex UWP app"),
                Err(e) => {
                    log::error!("[system] Failed to launch Codex UWP: {}", e);
                    return Err(format!("无法打开 Codex：{}", friendly_io_error(&e)));
                }
            }
        } else {
            let exe = resolve_windows_editor_executable(&request.editor).ok_or_else(|| {
                let cmd = editor_cli_command(&request.editor);
                format!("无法打开编辑器 {}：未找到安装路径", cmd)
            })?;
            match Command::new(&exe).arg(path).spawn() {
                Ok(_) => {
                    log::info!("[system] Spawned {} for: {}", exe.display(), path);
                }
                Err(e) => {
                    log::error!("[system] Failed to spawn editor process: {}", e);
                    return Err(format!(
                        "无法打开编辑器 {}：{}",
                        exe.display(),
                        friendly_io_error(&e)
                    ));
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        let cmd = editor_cli_command(&request.editor);
        // Codex uses subcommand: `codex app <path>`
        let spawn_result = if request.editor == "codex" {
            Command::new(cmd).args(["app", path]).spawn()
        } else {
            Command::new(cmd).arg(path).spawn()
        };
        match spawn_result {
            Ok(_) => {
                log::info!("[system] Spawned {} for: {}", cmd, path);
                if request.editor == "codex" {
                    let path_owned = path.to_string();
                    let cmd_owned = cmd.to_string();
                    std::thread::spawn(move || {
                        std::thread::sleep(std::time::Duration::from_secs(3));
                        let _ = Command::new(&cmd_owned).args(["app", &path_owned]).spawn();
                    });
                }
            }
            Err(e) => {
                log::error!("[system] Failed to spawn editor process: {}", e);
                return Err(format!("无法打开编辑器 {}：{}", cmd, friendly_io_error(&e)));
            }
        }
    }

    Ok(())
}

#[tauri::command]
pub(crate) fn open_in_editor(
    request: OpenEditorRequest,
    custom_path: Option<String>,
) -> Result<(), String> {
    open_editor_at_path(&request, custom_path.as_deref())
}

#[tauri::command]
pub(crate) fn reveal_in_finder(path: String) -> Result<(), String> {
    let normalized = normalize_path(&path);
    log::info!("[system] Revealing in file manager: {}", normalized);

    #[cfg(target_os = "macos")]
    {
        match Command::new("open").arg(&normalized).spawn() {
            Ok(_) => log::info!("[system] Spawned Finder for: {}", normalized),
            Err(e) => {
                log::error!("[system] Failed to spawn Finder: {}", e);
                return Err(format!("无法打开文件夹：{}", friendly_io_error(&e)));
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        let explorer = resolve_windows_system_binary("explorer.exe");
        match Command::new(&explorer).arg(&normalized).spawn() {
            Ok(_) => log::info!("[system] Spawned Explorer for: {}", normalized),
            Err(e) => {
                log::error!("[system] Failed to spawn Explorer: {}", e);
                return Err(format!("无法打开文件夹：{}", friendly_io_error(&e)));
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        match Command::new("xdg-open").arg(&normalized).spawn() {
            Ok(_) => log::info!("[system] Spawned xdg-open for: {}", normalized),
            Err(e) => {
                log::error!("[system] Failed to spawn xdg-open: {}", e);
                return Err(format!("无法打开文件夹：{}", friendly_io_error(&e)));
            }
        }
    }

    Ok(())
}

#[tauri::command]
pub(crate) fn open_log_dir() -> Result<(), String> {
    let log_dir = get_platform_log_dir()?;
    log::info!("[system] Opening log directory: {:?}", log_dir);

    if !log_dir.exists() {
        log::info!(
            "[system] Log directory does not exist, creating: {:?}",
            log_dir
        );
        std::fs::create_dir_all(&log_dir)
            .map_err(|e| format!("无法创建日志目录：{}", friendly_io_error(&e)))?;
    }

    let dir_str = log_dir.to_str().unwrap_or("");

    #[cfg(target_os = "macos")]
    {
        match Command::new("open").arg(dir_str).spawn() {
            Ok(_) => log::info!("[system] Spawned Finder for log directory"),
            Err(e) => {
                log::error!("[system] Failed to open log directory: {}", e);
                return Err(format!("无法打开日志目录：{}", friendly_io_error(&e)));
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        let explorer = resolve_windows_system_binary("explorer.exe");
        match Command::new(&explorer).arg(dir_str).spawn() {
            Ok(_) => log::info!("[system] Spawned Explorer for log directory"),
            Err(e) => {
                log::error!("[system] Failed to open log directory: {}", e);
                return Err(format!("无法打开日志目录：{}", friendly_io_error(&e)));
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        match Command::new("xdg-open").arg(dir_str).spawn() {
            Ok(_) => log::info!("[system] Spawned xdg-open for log directory"),
            Err(e) => {
                log::error!("[system] Failed to open log directory: {}", e);
                return Err(format!("无法打开日志目录：{}", friendly_io_error(&e)));
            }
        }
    }

    Ok(())
}

/// Extract the icon of an app/exe as a base64 data URL.
#[tauri::command]
#[allow(unused_variables)]
pub(crate) fn get_app_icon(path: String) -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        return extract_macos_app_icon(&path);
    }
    #[cfg(target_os = "windows")]
    {
        let icon_map = extract_windows_exe_icons_batch(std::slice::from_ref(&path));
        return icon_map
            .get(&path)
            .filter(|s| !s.is_empty())
            .map(|b64| format!("data:image/png;base64,{}", b64));
    }
    #[allow(unreachable_code)]
    None
}

/// Get the platform-appropriate log directory.
fn get_platform_log_dir() -> Result<PathBuf, String> {
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var("HOME").map_err(|_| "无法获取用户目录".to_string())?;
        Ok(PathBuf::from(home).join("Library/Logs/com.guo.worktree-manager"))
    }
    #[cfg(target_os = "windows")]
    {
        // Tauri on Windows logs to %LOCALAPPDATA%/{identifier}/logs
        let appdata = std::env::var("LOCALAPPDATA")
            .or_else(|_| std::env::var("APPDATA"))
            .map_err(|_| "无法获取 LOCALAPPDATA 目录".to_string())?;
        Ok(PathBuf::from(appdata)
            .join("com.guo.worktree-manager")
            .join("logs"))
    }
    #[cfg(target_os = "linux")]
    {
        // Tauri on Linux logs to $XDG_DATA_HOME/{identifier}/logs or ~/.local/share/...
        let data_home = std::env::var("XDG_DATA_HOME").unwrap_or_else(|_| {
            let home = std::env::var("HOME").unwrap_or_default();
            format!("{}/.local/share", home)
        });
        Ok(PathBuf::from(data_home)
            .join("com.guo.worktree-manager")
            .join("logs"))
    }
}

// ==================== App Icon Extraction ====================

/// Extract the app icon from a macOS .app bundle and return as base64 data URL.
/// Reads Info.plist → CFBundleIconFile → converts .icns to 32x32 PNG → base64.
#[cfg(target_os = "macos")]
fn extract_macos_app_icon(app_path: &str) -> Option<String> {
    use std::process::Command;

    let app = std::path::Path::new(app_path);
    if !app.exists() {
        return None;
    }

    // Step 1: Read CFBundleIconFile from Info.plist
    let plist_output = Command::new("/usr/bin/defaults")
        .arg("read")
        .arg(
            app.join("Contents/Info.plist")
                .to_string_lossy()
                .to_string(),
        )
        .arg("CFBundleIconFile")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;

    if !plist_output.status.success() {
        return None;
    }

    let mut icon_file = String::from_utf8_lossy(&plist_output.stdout)
        .trim()
        .to_string();
    if icon_file.is_empty() {
        return None;
    }

    // Ensure .icns extension
    if !icon_file.ends_with(".icns") {
        icon_file.push_str(".icns");
    }

    let icns_path = app.join("Contents/Resources").join(&icon_file);
    if !icns_path.exists() {
        return None;
    }

    // Step 2: Convert .icns to 32x32 PNG using sips
    let tmp_png = format!(
        "/tmp/wm_icon_{}.png",
        app.file_name()?.to_string_lossy().replace(' ', "_")
    );
    let sips_output = Command::new("/usr/bin/sips")
        .args(["-s", "format", "png"])
        .arg(icns_path.to_string_lossy().to_string())
        .args(["--out", &tmp_png])
        .args(["--resampleWidth", "256"])
        .args(["-z", "256", "256"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;

    if !sips_output.status.success() {
        return None;
    }

    // Step 3: Read PNG and base64 encode
    let png_data = std::fs::read(&tmp_png).ok()?;
    // Clean up temp file
    let _ = std::fs::remove_file(&tmp_png);

    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&png_data);
    Some(format!("data:image/png;base64,{}", b64))
}

/// Batch-extract icons from multiple Windows .exe files.
/// Returns a map of exe_path → base64 PNG data.
#[cfg(target_os = "windows")]
fn extract_windows_exe_icons_batch(paths: &[String]) -> std::collections::HashMap<String, String> {
    let mut result = std::collections::HashMap::new();
    for path in paths {
        match windows_icons::get_icon_base64_by_path(path) {
            Ok(b64) if !b64.is_empty() => {
                result.insert(path.clone(), b64);
            }
            Ok(_) => {
                log::warn!("[system] Icon extraction returned empty for: {}", path);
            }
            Err(e) => {
                log::warn!("[system] Icon extraction failed for {}: {}", path, e);
            }
        }
    }
    log::debug!(
        "[system] Icon extraction succeeded for {}/{} paths",
        result.len(),
        paths.len()
    );
    result
}
// ==================== Tool Detection ====================

#[derive(Debug, Clone, Serialize, Default)]
pub struct DetectedTool {
    pub id: String,
    pub name: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct DetectedTools {
    pub git: Vec<DetectedTool>,
    pub terminals: Vec<DetectedTool>,
    pub editors: Vec<DetectedTool>,
    pub shells: Vec<DetectedTool>,
}

fn check_executable(name: &str) -> Option<String> {
    #[cfg(target_os = "windows")]
    {
        let mut names = vec![name.to_string()];
        if !name.contains('.') {
            names.push(format!("{name}.exe"));
            names.push(format!("{name}.cmd"));
            names.push(format!("{name}.bat"));
        }
        let name_refs: Vec<&str> = names.iter().map(String::as_str).collect();
        if let Some(found) = resolve_windows_executable(&[], &name_refs) {
            return Some(found.to_string_lossy().into_owned());
        }

        let safe_dirs = sanitized_windows_path_dirs();
        if safe_dirs.is_empty() {
            return None;
        }
        let sanitized_path = safe_dirs
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(";");
        let where_bin = resolve_windows_system_binary("where.exe");
        let mut command = Command::new(&where_bin);
        command
            .arg(name)
            .current_dir(windows_system_root())
            .env("PATH", sanitized_path)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        hide_command_window(&mut command);
        let output = output_with_timeout(&mut command, TOOL_DETECTION_TIMEOUT_SECS)?;
        if output.status.success() {
            let s = String::from_utf8_lossy(&output.stdout);
            return s
                .lines()
                .map(|l| l.trim())
                .find(|l| is_windows_or_native_absolute(l))
                .map(str::to_string);
        }
        None
    }
    #[cfg(not(target_os = "windows"))]
    {
        let mut command = Command::new("/usr/bin/which");
        command
            .arg(name)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        let output = output_with_timeout(&mut command, TOOL_DETECTION_TIMEOUT_SECS)?;
        if output.status.success() {
            let s = String::from_utf8_lossy(&output.stdout);
            return s.lines().next().map(|l| l.trim().to_string());
        }
        None
    }
}

fn detect_git() -> Vec<DetectedTool> {
    #[cfg(target_os = "windows")]
    {
        let mut ordered_paths: Vec<String> = Vec::new();
        for candidate in windows_git_candidate_paths() {
            if is_existing_windows_exe(&candidate) {
                let s = candidate.to_string_lossy().into_owned();
                if !ordered_paths.contains(&s) {
                    ordered_paths.push(s);
                }
            }
        }
        for dir in sanitized_windows_path_dirs() {
            let candidate = dir.join("git.exe");
            if is_existing_windows_exe(&candidate) {
                let s = candidate.to_string_lossy().into_owned();
                if !ordered_paths.contains(&s) {
                    ordered_paths.push(s);
                }
            }
        }
        for path in crate::utils::discover_git_executable_paths() {
            if is_windows_or_native_absolute(&path) && !ordered_paths.contains(&path) {
                ordered_paths.push(path);
            }
        }
        return ordered_paths
            .into_iter()
            .map(|path| DetectedTool {
                id: "git".into(),
                name: "Git".into(),
                path,
                icon: None,
            })
            .collect();
    }
    #[cfg(not(target_os = "windows"))]
    crate::utils::discover_git_executable_paths()
        .into_iter()
        .map(|path| DetectedTool {
            id: "git".into(),
            name: "Git".into(),
            path,
            icon: None,
        })
        .collect()
}

fn detect_terminals() -> Vec<DetectedTool> {
    let mut results = Vec::new();

    #[cfg(target_os = "macos")]
    {
        results.push(DetectedTool {
            id: "terminal".into(),
            name: "Terminal.app".into(),
            path: "/System/Applications/Utilities/Terminal.app".into(),
            icon: None,
        });
        if std::path::Path::new("/Applications/iTerm.app").exists() {
            results.push(DetectedTool {
                id: "iterm2".into(),
                name: "iTerm2".into(),
                path: "/Applications/iTerm.app".into(),
                icon: None,
            });
        }
        if std::path::Path::new("/Applications/Warp.app").exists() {
            results.push(DetectedTool {
                id: "warp".into(),
                name: "Warp".into(),
                path: "/Applications/Warp.app".into(),
                icon: None,
            });
        }
        if std::path::Path::new("/Applications/Alacritty.app").exists() {
            results.push(DetectedTool {
                id: "alacritty".into(),
                name: "Alacritty".into(),
                path: "/Applications/Alacritty.app".into(),
                icon: None,
            });
        }
        if std::path::Path::new("/Applications/kitty.app").exists() {
            results.push(DetectedTool {
                id: "kitty".into(),
                name: "kitty".into(),
                path: "/Applications/kitty.app".into(),
                icon: None,
            });
        }
        if std::path::Path::new("/Applications/Ghostty.app").exists() {
            results.push(DetectedTool {
                id: "ghostty".into(),
                name: "Ghostty".into(),
                path: "/Applications/Ghostty.app".into(),
                icon: None,
            });
        }
    }

    #[cfg(target_os = "windows")]
    {
        results.push(DetectedTool {
            id: "cmd".into(),
            name: "CMD".into(),
            path: resolve_windows_system_binary("cmd.exe")
                .to_string_lossy()
                .into_owned(),
            icon: None,
        });
        results.push(DetectedTool {
            id: "powershell".into(),
            name: "PowerShell".into(),
            path: resolve_windows_system_binary("powershell.exe")
                .to_string_lossy()
                .into_owned(),
            icon: None,
        });
        if let Some(wt) = resolve_windows_wt_path() {
            results.push(DetectedTool {
                id: "windowsterminal".into(),
                name: "Windows Terminal".into(),
                path: wt.to_string_lossy().into_owned(),
                icon: None,
            });
        }
        if let Some(git_bash) = resolve_windows_git_bash_path() {
            results.push(DetectedTool {
                id: "gitbash".into(),
                name: "Git Bash".into(),
                path: git_bash.to_string_lossy().into_owned(),
                icon: None,
            });
        }
    }

    #[cfg(target_os = "linux")]
    {
        let terminals = [
            ("gnome-terminal", "GNOME Terminal"),
            ("konsole", "Konsole"),
            ("xfce4-terminal", "XFCE Terminal"),
            ("xterm", "XTerm"),
            ("alacritty", "Alacritty"),
            ("kitty", "kitty"),
            ("ghostty", "Ghostty"),
            ("wezterm", "WezTerm"),
            ("tilix", "Tilix"),
        ];
        for (cmd, name) in &terminals {
            if let Some(path) = check_executable(cmd) {
                results.push(DetectedTool {
                    id: cmd.to_string(),
                    name: name.to_string(),
                    path,
                    icon: None,
                });
            }
        }
    }

    // Extract icons — same pattern as detect_editors()
    #[cfg(target_os = "macos")]
    for tool in results.iter_mut() {
        if tool.icon.is_none() && tool.path.ends_with(".app") {
            tool.icon = extract_macos_app_icon(&tool.path);
        }
    }

    #[cfg(target_os = "windows")]
    {
        let exe_paths: Vec<String> = results
            .iter()
            .filter(|t| t.icon.is_none() && t.path.to_ascii_lowercase().ends_with(".exe"))
            .map(|t| t.path.clone())
            .collect();
        if !exe_paths.is_empty() {
            let icon_map = extract_windows_exe_icons_batch(&exe_paths);
            for tool in results.iter_mut() {
                if tool.icon.is_none() {
                    if let Some(b64) = icon_map.get(&tool.path) {
                        if !b64.is_empty() {
                            tool.icon = Some(format!("data:image/png;base64,{}", b64));
                        }
                    }
                }
            }
        }
    }

    results
}

/// Query Windows registry (HKLM + HKCU uninstall keys) for installed editors.
/// Returns actual .exe paths, enabling correct icon extraction.
#[cfg(target_os = "windows")]
fn detect_editors_via_registry() -> Vec<DetectedTool> {
    // Each entry: (display_name_substring, id, friendly_name, exe_relative_to_InstallLocation)
    // Paths use Windows backslash. Pattern matching is case-insensitive (-like).
    let ps_script = r#"
$editors = @(
    [pscustomobject]@{P='Microsoft Visual Studio Code';Id='vscode';N='VS Code';E='Code.exe'},
    [pscustomobject]@{P='Visual Studio Code - Insiders';Id='vscode-insiders';N='VS Code Insiders';E='Code - Insiders.exe'},
    [pscustomobject]@{P='VSCodium';Id='vscodium';N='VSCodium';E='VSCodium.exe'},
    [pscustomobject]@{P='Cursor';Id='cursor';N='Cursor';E='Cursor.exe'},
    [pscustomobject]@{P='Windsurf';Id='windsurf';N='Windsurf';E='Windsurf.exe'},
    [pscustomobject]@{P='Trae';Id='trae';N='Trae';E='Trae.exe'},
    [pscustomobject]@{P='Antigravity';Id='antigravity';N='Antigravity';E='Antigravity.exe'},
    [pscustomobject]@{P='IntelliJ IDEA';Id='idea';N='IntelliJ IDEA';E='bin\idea64.exe'},
    [pscustomobject]@{P='WebStorm';Id='webstorm';N='WebStorm';E='bin\webstorm64.exe'},
    [pscustomobject]@{P='PyCharm';Id='pycharm';N='PyCharm';E='bin\pycharm64.exe'},
    [pscustomobject]@{P='GoLand';Id='goland';N='GoLand';E='bin\goland64.exe'},
    [pscustomobject]@{P='Rider';Id='rider';N='Rider';E='bin\rider64.exe'},
    [pscustomobject]@{P='CLion';Id='clion';N='CLion';E='bin\clion64.exe'},
    [pscustomobject]@{P='RustRover';Id='rustrover';N='RustRover';E='bin\rustrover64.exe'},
    [pscustomobject]@{P='Fleet';Id='fleet';N='Fleet';E='bin\Fleet.exe'},
    [pscustomobject]@{P='DataGrip';Id='datagrip';N='DataGrip';E='bin\datagrip64.exe'},
    [pscustomobject]@{P='PhpStorm';Id='phpstorm';N='PhpStorm';E='bin\phpstorm64.exe'},
    [pscustomobject]@{P='Android Studio';Id='android-studio';N='Android Studio';E='bin\studio64.exe'},
    [pscustomobject]@{P='Sublime Text';Id='sublime';N='Sublime Text';E='sublime_text.exe'},
    [pscustomobject]@{P='Zed';Id='zed';N='Zed';E='zed.exe'}
)
$found = @{}
$regPaths = @(
    'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall',
    'HKCU:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall',
    'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall'
)
foreach ($rp in $regPaths) {
    if (-not (Test-Path $rp)) { continue }
    Get-ChildItem $rp -ErrorAction SilentlyContinue | ForEach-Object {
        $app = Get-ItemProperty $_.PSPath -ErrorAction SilentlyContinue
        if (-not $app -or -not $app.DisplayName -or -not $app.InstallLocation) { return }
        foreach ($ed in $editors) {
            if ($found.ContainsKey($ed.Id)) { continue }
            if ($app.DisplayName -like "*$($ed.P)*") {
                $exePath = Join-Path $app.InstallLocation $ed.E
                if (Test-Path $exePath) {
                    $found[$ed.Id] = [pscustomobject]@{id=$ed.Id;name=$ed.N;path=$exePath}
                }
            }
        }
    }
}
$result = @($found.Values)
if ($result.Count -gt 0) { ConvertTo-Json -InputObject $result -Compress } else { Write-Output '[]' }
"#;

    let ps_bin = resolve_windows_system_binary("powershell.exe");
    let mut command = Command::new(&ps_bin);
    command
        .args(["-NoProfile", "-NonInteractive", "-Command", ps_script])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    hide_command_window(&mut command);
    let output = match output_with_timeout(&mut command, TOOL_DETECTION_TIMEOUT_SECS) {
        Some(output) => output,
        None => {
            log::warn!("[system] Registry editor scan failed or timed out");
            return Vec::new();
        }
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let trimmed = stdout.trim();
    if trimmed.is_empty() || trimmed == "null" || trimmed == "[]" {
        return Vec::new();
    }

    #[derive(serde::Deserialize)]
    struct RegEntry {
        id: String,
        name: String,
        path: String,
    }

    // ConvertTo-Json may emit an object (not array) when count == 1; handle both
    let entries: Vec<RegEntry> = serde_json::from_str(trimmed)
        .or_else(|_| serde_json::from_str::<RegEntry>(trimmed).map(|r| vec![r]))
        .unwrap_or_default();

    entries
        .into_iter()
        .map(|r| DetectedTool {
            id: r.id,
            name: r.name,
            path: r.path,
            icon: None,
        })
        .collect()
}

fn detect_editors() -> Vec<DetectedTool> {
    let mut results = Vec::new();

    #[cfg(not(target_os = "windows"))]
    let editors: &[(&str, &str, &str)] = &[
        ("code", "vscode", "Visual Studio Code"),
        ("cursor", "cursor", "Cursor"),
        ("antigravity", "antigravity", "Antigravity"),
        ("idea", "idea", "IntelliJ IDEA"),
        ("codex", "codex", "Codex"),
        ("zed", "zed", "Zed"),
        ("sublime_text", "sublime", "Sublime Text"),
    ];

    #[cfg(not(target_os = "windows"))]
    for (cmd, id, name) in editors {
        if let Some(path) = check_executable(cmd) {
            results.push(DetectedTool {
                id: id.to_string(),
                name: name.to_string(),
                path,
                icon: None,
            });
        }
    }

    #[cfg(target_os = "macos")]
    {
        // Comprehensive scan of /Applications for all known IDEs/editors
        let mac_apps: &[(&str, &str, &str)] = &[
            // VS Code family
            ("/Applications/Visual Studio Code.app", "vscode", "VS Code"),
            (
                "/Applications/Visual Studio Code - Insiders.app",
                "vscode-insiders",
                "VS Code Insiders",
            ),
            ("/Applications/VSCodium.app", "vscodium", "VSCodium"),
            // AI-powered editors
            ("/Applications/Cursor.app", "cursor", "Cursor"),
            (
                "/Applications/Antigravity.app",
                "antigravity",
                "Antigravity",
            ),
            ("/Applications/Windsurf.app", "windsurf", "Windsurf"),
            ("/Applications/Trae.app", "trae", "Trae"),
            // JetBrains family
            ("/Applications/IntelliJ IDEA.app", "idea", "IntelliJ IDEA"),
            (
                "/Applications/IntelliJ IDEA CE.app",
                "idea-ce",
                "IntelliJ IDEA CE",
            ),
            ("/Applications/WebStorm.app", "webstorm", "WebStorm"),
            ("/Applications/PyCharm.app", "pycharm", "PyCharm"),
            ("/Applications/PyCharm CE.app", "pycharm-ce", "PyCharm CE"),
            ("/Applications/GoLand.app", "goland", "GoLand"),
            ("/Applications/Rider.app", "rider", "Rider"),
            ("/Applications/CLion.app", "clion", "CLion"),
            ("/Applications/RustRover.app", "rustrover", "RustRover"),
            ("/Applications/Fleet.app", "fleet", "Fleet"),
            ("/Applications/DataGrip.app", "datagrip", "DataGrip"),
            ("/Applications/PhpStorm.app", "phpstorm", "PhpStorm"),
            ("/Applications/Aqua.app", "aqua", "Aqua"),
            // Apple
            ("/Applications/Xcode.app", "xcode", "Xcode"),
            // Google
            (
                "/Applications/Android Studio.app",
                "android-studio",
                "Android Studio",
            ),
            // Other editors
            ("/Applications/Zed.app", "zed", "Zed"),
            ("/Applications/Sublime Text.app", "sublime", "Sublime Text"),
            ("/Applications/Nova.app", "nova", "Nova"),
            ("/Applications/BBEdit.app", "bbedit", "BBEdit"),
            ("/Applications/TextMate.app", "textmate", "TextMate"),
            ("/Applications/CotEditor.app", "coteditor", "CotEditor"),
            ("/Applications/Codex.app", "codex", "Codex"),
        ];
        for (app_path, id, name) in mac_apps {
            if std::path::Path::new(app_path).exists() && !results.iter().any(|r| r.id == *id) {
                let icon = extract_macos_app_icon(app_path);
                results.push(DetectedTool {
                    id: id.to_string(),
                    name: name.to_string(),
                    path: app_path.to_string(),
                    icon,
                });
            }
        }
        // Backfill icons for CLI-detected editors using known .app paths
        let app_lookup: std::collections::HashMap<&str, &str> =
            mac_apps.iter().map(|(path, id, _)| (*id, *path)).collect();
        for tool in results.iter_mut() {
            if tool.icon.is_none() {
                if let Some(app_path) = app_lookup.get(tool.id.as_str()) {
                    if std::path::Path::new(app_path).exists() {
                        tool.icon = extract_macos_app_icon(app_path);
                    }
                }
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        // Primary: registry-based detection — handles all install locations (Programs, Toolbox, etc.)
        // and provides actual .exe paths for correct icon extraction.
        for tool in detect_editors_via_registry() {
            if !results.iter().any(|r: &DetectedTool| r.id == tool.id) {
                results.push(tool);
            }
        }

        // Secondary: standard ProgramFiles / LocalAppData paths before sanitized PATH
        let standard_fallbacks: &[(&str, &str)] = &[
            ("vscode", "Visual Studio Code"),
            ("cursor", "Cursor"),
            ("antigravity", "Antigravity"),
            ("idea", "IntelliJ IDEA"),
            ("zed", "Zed"),
            ("sublime", "Sublime Text"),
        ];
        for (id, name) in standard_fallbacks {
            if !results.iter().any(|r| r.id == *id) {
                let (candidates, _) = windows_editor_candidate_paths(id);
                if let Some(found) = resolve_windows_executable(&candidates, &[]) {
                    results.push(DetectedTool {
                        id: (*id).to_string(),
                        name: (*name).to_string(),
                        path: found.to_string_lossy().into_owned(),
                        icon: None,
                    });
                }
            }
        }

        // Tertiary: CLI detection for tools in sanitized PATH but absent from registry/standard dirs
        // (e.g., installed via scoop / winget without standard registry entries)
        let cli_fallback: &[(&str, &str, &str)] = &[
            ("code.cmd", "vscode", "Visual Studio Code"),
            ("cursor.cmd", "cursor", "Cursor"),
            ("antigravity.cmd", "antigravity", "Antigravity"),
            ("idea.cmd", "idea", "IntelliJ IDEA"),
            ("codex.cmd", "codex", "Codex"),
            ("zed.cmd", "zed", "Zed"),
            ("subl.exe", "sublime", "Sublime Text"),
        ];
        for (cmd, id, name) in cli_fallback {
            if !results.iter().any(|r| r.id == *id) {
                if let Some(path) = check_executable(cmd) {
                    results.push(DetectedTool {
                        id: id.to_string(),
                        name: name.to_string(),
                        path,
                        icon: None,
                    });
                }
            }
        }

        // Codex UWP (Windows Store app — not in the standard uninstall registry)
        if !results.iter().any(|r| r.id == "codex") {
            let ps_bin = resolve_windows_system_binary("powershell.exe");
            let mut command = Command::new(&ps_bin);
            command
                .args(["-NoProfile", "-Command", "Get-AppxPackage -Name 'OpenAI.Codex' | Select-Object -ExpandProperty InstallLocation"])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null());
            hide_command_window(&mut command);
            if let Some(output) = output_with_timeout(&mut command, TOOL_DETECTION_TIMEOUT_SECS) {
                if output.status.success() {
                    let location = String::from_utf8_lossy(&output.stdout).trim().to_string();
                    if !location.is_empty() {
                        results.push(DetectedTool {
                            id: "codex".into(),
                            name: "Codex (UWP)".into(),
                            path: location,
                            icon: None,
                        });
                    }
                }
            }
        }

        // Batch icon extraction: single PowerShell process for all .exe paths
        let exe_paths: Vec<String> = results
            .iter()
            .filter(|t| t.icon.is_none() && t.path.to_ascii_lowercase().ends_with(".exe"))
            .map(|t| t.path.clone())
            .collect();
        if !exe_paths.is_empty() {
            let icon_map = extract_windows_exe_icons_batch(&exe_paths);
            for tool in results.iter_mut() {
                if tool.icon.is_none() {
                    if let Some(b64) = icon_map.get(&tool.path) {
                        if !b64.is_empty() {
                            tool.icon = Some(format!("data:image/png;base64,{}", b64));
                        }
                    }
                }
            }
        }
    }

    results
}

fn detect_shells() -> Vec<DetectedTool> {
    let mut results = Vec::new();

    #[cfg(not(target_os = "windows"))]
    {
        let shells = [
            ("zsh", "Zsh"),
            ("bash", "Bash"),
            ("fish", "Fish"),
            ("nu", "Nushell"),
        ];
        for (cmd, name) in &shells {
            if let Some(path) = check_executable(cmd) {
                results.push(DetectedTool {
                    id: cmd.to_string(),
                    name: name.to_string(),
                    path,
                    icon: None,
                });
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        // PowerShell 7+ (pwsh)
        if let Some(path) = resolve_windows_pwsh_path() {
            results.push(DetectedTool {
                id: "pwsh".into(),
                name: "PowerShell 7".into(),
                path: path.to_string_lossy().into_owned(),
                icon: None,
            });
        }
        // Windows PowerShell 5.x
        let ps5 = resolve_windows_system_binary("powershell.exe");
        if is_existing_windows_exe(&ps5) {
            results.push(DetectedTool {
                id: "powershell".into(),
                name: "Windows PowerShell".into(),
                path: ps5.to_string_lossy().into_owned(),
                icon: None,
            });
        }
        // CMD
        results.push(DetectedTool {
            id: "cmd".into(),
            name: "CMD".into(),
            path: resolve_windows_system_binary("cmd.exe")
                .to_string_lossy()
                .into_owned(),
            icon: None,
        });
        // Git Bash
        if let Some(bash) = resolve_windows_bash_path() {
            results.push(DetectedTool {
                id: "bash".into(),
                name: "Git Bash".into(),
                path: bash.to_string_lossy().into_owned(),
                icon: None,
            });
        }
        // Nushell
        if let Some(nu) = resolve_windows_nu_path() {
            results.push(DetectedTool {
                id: "nu".into(),
                name: "Nushell".into(),
                path: nu.to_string_lossy().into_owned(),
                icon: None,
            });
        }
    }

    results
}

fn detect_tools_blocking() -> DetectedTools {
    log::info!("[system] Detecting available tools...");
    let tools = DetectedTools {
        git: detect_git(),
        terminals: detect_terminals(),
        editors: detect_editors(),
        shells: detect_shells(),
    };
    let icons_count = tools.editors.iter().filter(|e| e.icon.is_some()).count();
    log::info!(
        "[system] Detected: {} git, {} terminals, {} editors ({} with icons)",
        tools.git.len(),
        tools.terminals.len(),
        tools.editors.len(),
        icons_count
    );
    tools
}

#[tauri::command]
pub(crate) async fn detect_tools() -> DetectedTools {
    detect_tools_internal().await
}

pub async fn detect_tools_internal() -> DetectedTools {
    tokio::task::spawn_blocking(detect_tools_blocking)
        .await
        .unwrap_or_else(|e| {
            log::warn!("[system] Tool detection task failed: {}", e);
            DetectedTools::default()
        })
}

#[tauri::command]
pub(crate) fn set_git_path(path: String) {
    crate::utils::set_custom_git_path(&path);
}

pub fn set_git_path_internal(path: &str) {
    crate::utils::set_custom_git_path(path);
}

pub fn terminate_process_impl(pid: u32) -> Result<(), String> {
    if pid == 0 || pid > i32::MAX as u32 {
        return Err("Invalid process id".to_string());
    }
    if pid == std::process::id() {
        return Err("Refusing to terminate the current app process".to_string());
    }

    // /T terminates the full process tree. This is intentional: child processes
    // (e.g. language servers, file watchers) spawned by the target process may
    // be the actual holders of file handles, so killing only the parent would
    // leave those handles open and the archive would still be blocked.
    #[cfg(target_os = "windows")]
    let output = {
        let taskkill = resolve_windows_system_binary("taskkill.exe");
        let mut command = Command::new(&taskkill);
        command.args(["/PID", &pid.to_string(), "/T", "/F"]);
        hide_command_window(&mut command);
        command
            .output()
            .map_err(|e| format!("Failed to start taskkill: {}", e))?
    };

    #[cfg(not(target_os = "windows"))]
    let output = Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .output()
        .map_err(|e| format!("Failed to start kill: {}", e))?;

    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(format!(
            "Failed to terminate process {}: {}",
            pid,
            stderr.trim()
        ))
    }
}

#[tauri::command]
pub(crate) fn get_app_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

#[derive(Serialize, Clone, Copy)]
pub struct ProcessMemory {
    pub rss_mb: u64,
}

fn current_rss_bytes() -> u64 {
    #[cfg(target_os = "macos")]
    {
        unsafe {
            let mut info: libc::mach_task_basic_info = std::mem::zeroed();
            let mut count = libc::MACH_TASK_BASIC_INFO_COUNT;
            let kr = libc::task_info(
                mach2::traps::mach_task_self() as libc::mach_port_t,
                libc::MACH_TASK_BASIC_INFO,
                std::ptr::addr_of_mut!(info) as libc::task_info_t,
                &mut count,
            );
            if kr == libc::KERN_SUCCESS {
                // mach_task_basic_info is #[repr(packed(4))]; resident_size is u64.
                std::ptr::addr_of!(info.resident_size).read_unaligned()
            } else {
                0
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        let page_size = {
            let n = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
            if n > 0 {
                n as u64
            } else {
                4096
            }
        };
        std::fs::read_to_string("/proc/self/statm")
            .ok()
            .and_then(|line| line.split_whitespace().nth(1)?.parse::<u64>().ok())
            .map(|pages| pages.saturating_mul(page_size))
            .unwrap_or(0)
    }
    #[cfg(target_os = "windows")]
    {
        #[repr(C)]
        struct ProcessMemoryCounters {
            cb: u32,
            page_fault_count: u32,
            peak_working_set_size: usize,
            working_set_size: usize,
            quota_peak_paged_pool_usage: usize,
            quota_paged_pool_usage: usize,
            quota_peak_non_paged_pool_usage: usize,
            quota_non_paged_pool_usage: usize,
            pagefile_usage: usize,
            peak_pagefile_usage: usize,
        }
        #[link(name = "psapi")]
        unsafe extern "system" {
            fn GetProcessMemoryInfo(
                process: *mut core::ffi::c_void,
                ppsmem_counters: *mut ProcessMemoryCounters,
                cb: u32,
            ) -> i32;
        }
        unsafe {
            let mut counters = std::mem::zeroed::<ProcessMemoryCounters>();
            counters.cb = std::mem::size_of::<ProcessMemoryCounters>() as u32;
            let current_process = usize::MAX as *mut core::ffi::c_void;
            if GetProcessMemoryInfo(current_process, &mut counters, counters.cb) != 0 {
                counters.working_set_size as u64
            } else {
                0
            }
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        0
    }
}

#[tauri::command]
pub(crate) fn get_process_memory() -> ProcessMemory {
    ProcessMemory {
        rss_mb: (current_rss_bytes().saturating_add(descendant_rss_bytes())) / (1024 * 1024),
    }
}

fn descendant_rss_bytes() -> u64 {
    let root = std::process::id();
    let mut children: std::collections::HashMap<u32, Vec<u32>> = std::collections::HashMap::new();
    for (pid, ppid) in process_parents() {
        children.entry(ppid).or_default().push(pid);
    }
    let mut total = 0u64;
    let mut stack = children.remove(&root).unwrap_or_default();
    let mut seen = std::collections::HashSet::new();
    while let Some(pid) = stack.pop() {
        if pid == root || !seen.insert(pid) {
            continue;
        }
        total = total.saturating_add(pid_rss_bytes(pid));
        if let Some(kids) = children.remove(&pid) {
            stack.extend(kids);
        }
    }
    total
}

#[cfg(target_os = "macos")]
fn process_parents() -> Vec<(u32, u32)> {
    unsafe {
        let bytes = libc::proc_listallpids(std::ptr::null_mut(), 0);
        if bytes <= 0 {
            return Vec::new();
        }
        let count = (bytes as usize) / std::mem::size_of::<i32>() + 64;
        let mut pids = vec![0i32; count];
        let wrote = libc::proc_listallpids(
            pids.as_mut_ptr().cast(),
            (pids.len() * std::mem::size_of::<i32>()) as i32,
        );
        if wrote <= 0 {
            return Vec::new();
        }
        let n = (wrote as usize) / std::mem::size_of::<i32>();
        let mut out = Vec::new();
        for pid in pids.into_iter().take(n).filter(|pid| *pid > 0) {
            let mut info = std::mem::zeroed::<libc::proc_bsdinfo>();
            let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
            let got = libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                (&mut info as *mut libc::proc_bsdinfo).cast(),
                size,
            );
            if got == size {
                out.push((info.pbi_pid, info.pbi_ppid));
            }
        }
        out
    }
}

#[cfg(target_os = "macos")]
fn pid_rss_bytes(pid: u32) -> u64 {
    unsafe {
        let mut info = std::mem::zeroed::<libc::proc_taskinfo>();
        let size = std::mem::size_of::<libc::proc_taskinfo>() as i32;
        let got = libc::proc_pidinfo(
            pid as i32,
            libc::PROC_PIDTASKINFO,
            0,
            (&mut info as *mut libc::proc_taskinfo).cast(),
            size,
        );
        if got == size {
            info.pti_resident_size
        } else {
            0
        }
    }
}

#[cfg(target_os = "linux")]
fn process_parents() -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return out;
    };
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        let Some((_, rest)) = stat.rsplit_once(')') else {
            continue;
        };
        let mut fields = rest.split_whitespace();
        let _state = fields.next();
        if let Some(ppid) = fields.next().and_then(|s| s.parse().ok()) {
            out.push((pid, ppid));
        }
    }
    out
}

#[cfg(target_os = "linux")]
fn pid_rss_bytes(pid: u32) -> u64 {
    let page_size = {
        let n = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if n > 0 {
            n as u64
        } else {
            4096
        }
    };
    std::fs::read_to_string(format!("/proc/{pid}/statm"))
        .ok()
        .and_then(|line| line.split_whitespace().nth(1)?.parse::<u64>().ok())
        .map(|pages| pages.saturating_mul(page_size))
        .unwrap_or(0)
}

#[cfg(target_os = "windows")]
fn process_parents() -> Vec<(u32, u32)> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return Vec::new();
        }
        let mut entry = std::mem::zeroed::<PROCESSENTRY32W>();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut out = Vec::new();
        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                out.push((entry.th32ProcessID, entry.th32ParentProcessID));
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
        out
    }
}

#[cfg(target_os = "windows")]
fn pid_rss_bytes(pid: u32) -> u64 {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    #[repr(C)]
    struct Counters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }
    #[link(name = "psapi")]
    unsafe extern "system" {
        fn GetProcessMemoryInfo(
            process: *mut core::ffi::c_void,
            ppsmem_counters: *mut Counters,
            cb: u32,
        ) -> i32;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return 0;
        }
        let mut counters = std::mem::zeroed::<Counters>();
        counters.cb = std::mem::size_of::<Counters>() as u32;
        let ok = GetProcessMemoryInfo(handle.cast(), &mut counters, counters.cb) != 0;
        CloseHandle(handle);
        if ok {
            counters.working_set_size as u64
        } else {
            0
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
fn process_parents() -> Vec<(u32, u32)> {
    Vec::new()
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
fn pid_rss_bytes(_pid: u32) -> u64 {
    0
}

// ==================== 更新镜像检测 ====================

fn parse_and_validate_mirror_manifest(
    manifest: &serde_json::Value,
    current_version: &str,
) -> Result<serde_json::Value, String> {
    let version = manifest
        .get("version")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| "Mirror manifest missing valid 'version' field".to_string())?;

    let is_newer = crate::mirror::is_newer_semver(version, current_version)
        .map_err(|e| format!("Invalid mirror manifest version '{}': {}", version, e))?;
    if !is_newer {
        return Err(format!(
            "Mirror manifest version '{}' is not newer than current version '{}'",
            version, current_version
        ));
    }

    if let Some(platforms) = manifest.get("platforms") {
        let obj = platforms
            .as_object()
            .ok_or_else(|| "Mirror manifest 'platforms' must be an object".to_string())?;
        for (platform, info) in obj {
            let url_str = info
                .get("url")
                .and_then(|v| v.as_str())
                .ok_or_else(|| format!("Platform '{}' missing download url", platform))?;
            crate::mirror::validate_https_public_url(url_str)
                .map_err(|e| format!("Unsafe download URL for {}: {}", platform, e))?;
        }
    }

    let pub_date = manifest
        .get("pub_date")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let notes = manifest
        .get("notes")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    Ok(serde_json::json!({
        "version": version,
        "pub_date": pub_date,
        "notes": notes,
        "current_version": current_version,
    }))
}

fn prepare_mirror_download_manifest(
    mirror_url: &str,
    manifest: &mut serde_json::Value,
    current_version: &str,
    local_port: u16,
) -> Result<std::collections::HashMap<String, String>, String> {
    let version = manifest
        .get("version")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| "Update manifest missing valid 'version' field".to_string())?
        .to_string();

    let is_newer = crate::mirror::is_newer_semver(&version, current_version)
        .map_err(|e| format!("Invalid update manifest version '{}': {}", version, e))?;
    if !is_newer {
        return Err(format!(
            "Update rejected: manifest version '{}' is not newer than current version '{}'",
            version, current_version
        ));
    }

    let mut proxied_urls = std::collections::HashMap::new();
    let platforms_obj = manifest
        .get_mut("platforms")
        .and_then(|p| p.as_object_mut())
        .ok_or_else(|| "Update manifest missing valid 'platforms' object".to_string())?;
    if platforms_obj.is_empty() {
        return Err("Update manifest 'platforms' must not be empty".to_string());
    }

    for (platform, info) in platforms_obj.iter_mut() {
        let url_val = info
            .get_mut("url")
            .ok_or_else(|| format!("Platform '{}' missing download url", platform))?;
        let url_str = url_val
            .as_str()
            .ok_or_else(|| format!("Platform '{}' url must be a string", platform))?;
        crate::mirror::validate_https_public_url(url_str)
            .map_err(|e| format!("Unsafe download URL for {}: {}", platform, e))?;
        let proxied = crate::mirror::build_proxied_url(mirror_url, url_str)
            .map_err(|e| format!("Unsafe proxied URL for {}: {}", platform, e))?;
        log::info!(
            "[system] Validated proxied URL for {}: {}",
            platform,
            proxied
        );
        proxied_urls.insert(platform.clone(), proxied);
        *url_val = serde_json::Value::String(format!(
            "https://127.0.0.1:{}/bundle/{}",
            local_port,
            urlencoding::encode(platform)
        ));
    }

    if let Some(top_url) = manifest.get("url").and_then(|v| v.as_str()) {
        crate::mirror::validate_https_public_url(top_url)
            .map_err(|e| format!("Unsafe manifest download URL: {}", e))?;
    }

    Ok(proxied_urls)
}

/// 通过镜像检测最新版本（仅检测，不下载）
/// 返回 JSON: { "version": "...", "pub_date": "...", "notes": "...", "current_version": "..." }
#[tauri::command]
pub(crate) async fn check_mirror_update(mirror_url: String) -> Result<serde_json::Value, String> {
    log::info!("[system] Checking mirror for updates via {}...", mirror_url);

    let github_url =
        "https://github.com/guoyongchang/worktree-manager/releases/latest/download/latest.json";
    let endpoint = crate::mirror::build_proxied_url(&mirror_url, github_url)
        .map_err(|e| format!("Failed to fetch mirror manifest: {}", e))?;
    let resp = crate::mirror::ssrf_safe_get(&endpoint, Duration::from_secs(15))
        .await
        .map_err(|e| format!("Failed to fetch mirror manifest: {}", e))?;

    if !resp.status().is_success() {
        return Err(format!("Mirror returned HTTP {}", resp.status()));
    }

    let manifest: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("Failed to parse mirror manifest: {}", e))?;

    let summary = parse_and_validate_mirror_manifest(&manifest, env!("CARGO_PKG_VERSION"))?;
    log::info!(
        "[system] Mirror latest version: {} (pub_date: {})",
        summary["version"],
        summary["pub_date"]
    );

    Ok(summary)
}

// ==================== 更新镜像下载 ====================

/// 通过镜像下载更新的内部实现（单个镜像源）
async fn download_with_mirror(mirror_url: &str) -> Result<(), String> {
    use axum::{
        body::Body,
        extract::{Path as AxumPath, State},
        http::{HeaderMap, HeaderValue, StatusCode},
        response::{IntoResponse, Response},
    };
    use std::collections::HashMap;
    use std::sync::Arc;
    use tauri::Emitter;
    use tauri_plugin_updater::UpdaterExt;

    let normalized_mirror = crate::mirror::validate_mirror_url(mirror_url)
        .map_err(|e| format!("Failed to fetch update manifest: {}", e))?;

    // 1. Fetch latest.json from GitHub (via mirror) with full anti-SSRF protection
    let github_manifest =
        "https://github.com/guoyongchang/worktree-manager/releases/latest/download/latest.json";
    let endpoint = crate::mirror::build_proxied_url(normalized_mirror.as_str(), github_manifest)
        .map_err(|e| format!("Failed to fetch update manifest: {}", e))?;
    let resp = crate::mirror::ssrf_safe_get(&endpoint, Duration::from_secs(30))
        .await
        .map_err(|e| format!("Failed to fetch update manifest: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!(
            "Failed to fetch update manifest: HTTP {}",
            resp.status()
        ));
    }
    let mut manifest: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("Failed to parse update manifest: {}", e))?;

    // 2. Bind temporary local HTTPS server and validate SemVer + all platform download URLs
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("Failed to bind local server: {}", e))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();

    let proxied_urls = prepare_mirror_download_manifest(
        normalized_mirror.as_str(),
        &mut manifest,
        env!("CARGO_PKG_VERSION"),
        port,
    )?;
    let manifest_body = serde_json::to_string(&manifest).map_err(|e| e.to_string())?;

    // 3. Configure ephemeral TLS cert & pinned client trust store (no danger_accept_invalid_certs)
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let certs = crate::tls::generate_self_signed(&[])?;
    let cert_chain: Vec<rustls_pki_types::CertificateDer<'static>> = {
        let mut reader = std::io::BufReader::new(certs.cert_pem.as_bytes());
        rustls_pemfile::certs(&mut reader)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Failed to parse local TLS cert: {}", e))?
    };
    let key_der = {
        let mut reader = std::io::BufReader::new(certs.key_pem.as_bytes());
        rustls_pemfile::private_key(&mut reader)
            .map_err(|e| format!("Failed to parse local TLS key: {}", e))?
            .ok_or_else(|| "Missing local TLS private key".to_string())?
    };

    let mut server_tls_config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(cert_chain.clone(), key_der)
        .map_err(|e| format!("Failed to build local TLS server config: {}", e))?;
    server_tls_config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let tls_acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server_tls_config));

    let mut root_store = rustls::RootCertStore::empty();
    for cert in &cert_chain {
        root_store
            .add(cert.clone())
            .map_err(|e| format!("Failed to trust local TLS cert: {}", e))?;
    }
    let mut client_tls_config = rustls::ClientConfig::builder()
        .with_root_certificates(root_store)
        .with_no_client_auth();
    client_tls_config.alpn_protocols = vec![b"http/1.1".to_vec()];

    #[derive(Clone)]
    struct LocalUpdaterProxyState {
        token: String,
        manifest_body: String,
        proxied_urls: Arc<HashMap<String, String>>,
    }

    let local_token = uuid::Uuid::new_v4().to_string();
    let proxy_state = LocalUpdaterProxyState {
        token: local_token.clone(),
        manifest_body,
        proxied_urls: Arc::new(proxied_urls),
    };

    let router = axum::Router::new()
        .route(
            "/latest.json",
            axum::routing::get(
                |headers: HeaderMap, State(state): State<LocalUpdaterProxyState>| async move {
                    let valid = headers
                        .get("x-local-updater-token")
                        .and_then(|v| v.to_str().ok())
                        == Some(state.token.as_str());
                    if !valid {
                        return (StatusCode::FORBIDDEN, "Forbidden").into_response();
                    }
                    Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "application/json")
                        .body(Body::from(state.manifest_body))
                        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
                },
            ),
        )
        .route(
            "/bundle/{platform}",
            axum::routing::get(
                |headers: HeaderMap,
                 AxumPath(platform): AxumPath<String>,
                 State(state): State<LocalUpdaterProxyState>| async move {
                    let valid = headers
                        .get("x-local-updater-token")
                        .and_then(|v| v.to_str().ok())
                        == Some(state.token.as_str());
                    if !valid {
                        return (StatusCode::FORBIDDEN, "Forbidden").into_response();
                    }
                    let Some(target_url) = state.proxied_urls.get(&platform).cloned() else {
                        return (StatusCode::NOT_FOUND, "Unknown platform").into_response();
                    };
                    match crate::mirror::ssrf_safe_get(&target_url, Duration::from_secs(300)).await
                    {
                        Ok(upstream) if upstream.status().is_success() => {
                            let mut builder = Response::builder().status(StatusCode::OK);
                            if let Some(len) = upstream.content_length() {
                                if let Ok(hv) = HeaderValue::from_str(&len.to_string()) {
                                    builder = builder.header("content-length", hv);
                                }
                            }
                            builder
                                .body(Body::from_stream(upstream.bytes_stream()))
                                .unwrap_or_else(|_| {
                                    StatusCode::INTERNAL_SERVER_ERROR.into_response()
                                })
                        }
                        Ok(upstream) => (
                            StatusCode::BAD_GATEWAY,
                            format!("Upstream returned HTTP {}", upstream.status()),
                        )
                            .into_response(),
                        Err(e) => (StatusCode::BAD_GATEWAY, e).into_response(),
                    }
                },
            ),
        )
        .with_state(proxy_state);

    struct AbortServerOnDrop(Option<tokio::task::JoinHandle<()>>);

    impl Drop for AbortServerOnDrop {
        fn drop(&mut self) {
            if let Some(handle) = self.0.take() {
                handle.abort();
            }
        }
    }

    let server_handle = tokio::spawn(async move {
        loop {
            let Ok((tcp_stream, _)) = listener.accept().await else {
                break;
            };
            let acceptor = tls_acceptor.clone();
            let app = router.clone();
            tokio::spawn(async move {
                let Ok(tls_stream) = acceptor.accept(tcp_stream).await else {
                    return;
                };
                let io = hyper_util::rt::TokioIo::new(tls_stream);
                let service = hyper::service::service_fn(
                    move |req: hyper::Request<hyper::body::Incoming>| {
                        let mut app = app.clone();
                        async move {
                            use tower::Service;
                            app.call(req).await
                        }
                    },
                );
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(io, service)
                    .await;
            });
        }
    });
    let mut server_guard = AbortServerOnDrop(Some(server_handle));

    // 4. Create updater pointing to the local HTTPS endpoint with pinned ephemeral cert
    let local_endpoint: url::Url = format!("https://127.0.0.1:{}/latest.json", port)
        .parse()
        .map_err(|e: url::ParseError| e.to_string())?;

    log::info!(
        "[system] Local HTTPS manifest server at: {}",
        local_endpoint
    );

    let updater = crate::state::with_app_handle(|app| {
        let builder = app
            .updater_builder()
            .endpoints(vec![local_endpoint.clone()])
            .map_err(|e| format!("Failed to set endpoints: {}", e))?
            .no_proxy()
            .header("x-local-updater-token", &local_token)
            .map_err(|e| format!("Failed to set updater header: {}", e))?
            .configure_client(move |cb| cb.tls_backend_preconfigured(client_tls_config.clone()));
        builder
            .build()
            .map_err(|e| format!("Failed to build updater: {}", e))
    })
    .ok_or_else(|| "App handle unavailable".to_string())??;

    // 5. Check for update (reads from local HTTPS server → bundles proxied via ssrf_safe_get)
    let update: Option<tauri_plugin_updater::Update> = updater
        .check()
        .await
        .map_err(|e| format!("Mirror update check failed: {}", e))?;

    let update = update.ok_or_else(|| "No update available".to_string())?;
    log::info!("[system] Mirror update found: v{}", update.version);

    // 6. Download and install with progress events emitted to the frontend.
    // The callbacks run on the updater's worker thread: borrow the global handle instead of
    // moving AppHandle clones into them (tauri-apps/tauri#15408).
    let mut first_chunk = true;

    update
        .download_and_install(
            move |chunk_len: usize, content_length: Option<u64>| {
                if first_chunk {
                    first_chunk = false;
                    let _ = crate::state::with_app_handle(|h| {
                        h.emit(
                            "mirror-update-progress",
                            serde_json::json!({
                                "event": "Started",
                                "data": { "contentLength": content_length.unwrap_or(0) }
                            }),
                        )
                    });
                }
                let _ = crate::state::with_app_handle(|h| {
                    h.emit(
                        "mirror-update-progress",
                        serde_json::json!({
                            "event": "Progress",
                            "data": { "chunkLength": chunk_len }
                        }),
                    )
                });
            },
            move || {
                let _ = crate::state::with_app_handle(|h| {
                    h.emit(
                        "mirror-update-progress",
                        serde_json::json!({
                            "event": "Finished",
                            "data": {}
                        }),
                    )
                });
            },
        )
        .await
        .map_err(|e| format!("Mirror download failed: {}", e))?;

    // 7. Clean up local server
    if let Some(handle) = server_guard.0.take() {
        handle.abort();
    }
    log::info!(
        "[system] Mirror update download complete via {}",
        mirror_url
    );

    Ok(())
}

/// 通过镜像下载更新，支持自动 fallback 到其他可用镜像源
#[tauri::command]
pub(crate) async fn download_update_via_mirror(mirror_url: String) -> Result<(), String> {
    use tauri::Emitter;
    log::info!(
        "[system] Starting mirror update download via {}...",
        mirror_url
    );

    crate::mirror::validate_mirror_url(&mirror_url)
        .map_err(|e| format!("Failed to fetch update manifest: {}", e))?;

    // Build fallback list: primary mirror + cached available mirrors (up to 3 total)
    let mut fallback_list = vec![mirror_url.clone()];
    let cached = crate::mirror::get_cached_results();
    for r in &cached {
        if r.available
            && r.url != mirror_url
            && crate::mirror::validate_mirror_url(&r.url).is_ok()
            && fallback_list.len() < 3
        {
            fallback_list.push(r.url.clone());
        }
    }

    log::info!(
        "[system] Fallback mirror list ({} entries): {:?}",
        fallback_list.len(),
        fallback_list
    );

    let mut last_error = String::new();

    for (attempt, url) in fallback_list.iter().enumerate() {
        if attempt > 0 {
            log::info!(
                "[system] Fallback attempt #{}: trying {}...",
                attempt + 1,
                url
            );
            let _ = crate::state::with_app_handle(|h| {
                h.emit(
                    "mirror-update-progress",
                    serde_json::json!({
                        "event": "Fallback",
                        "data": { "mirror": url, "attempt": attempt + 1 }
                    }),
                )
            });
        }

        match download_with_mirror(url).await {
            Ok(()) => return Ok(()),
            Err(e) => {
                log::warn!(
                    "[system] Mirror download failed via {} (attempt {}): {}",
                    url,
                    attempt + 1,
                    e
                );
                last_error = e;
            }
        }
    }

    Err(format!(
        "All {} mirror(s) failed. Last error: {}",
        fallback_list.len(),
        last_error
    ))
}

// ==================== 镜像源管理 ====================

/// 并发 PING 所有镜像源，返回可用性结果（不做吞吐量测速）
#[tauri::command]
pub(crate) async fn test_mirror_speed() -> Result<Vec<crate::mirror::MirrorTestResult>, String> {
    log::info!("[system] Starting mirror PING test...");
    let results = crate::mirror::ping_all_mirrors().await;
    log::info!(
        "[system] Mirror PING test complete, {} results",
        results.len()
    );
    Ok(results)
}

/// 对单个镜像源进行吞吐量测速（10秒）
#[tauri::command]
pub(crate) async fn speed_test_single_mirror(
    mirror_url: String,
) -> Result<crate::mirror::MirrorTestResult, String> {
    log::info!("[system] Speed testing single mirror: {}", mirror_url);
    crate::mirror::validate_mirror_url(&mirror_url)?;
    crate::mirror::speed_test_single(&mirror_url)
        .await
        .ok_or_else(|| format!("Mirror not found: {}", mirror_url))
}

/// 返回所有镜像源（内置 + 自定义）
#[tauri::command]
pub(crate) fn get_mirror_sources() -> Vec<crate::mirror::MirrorSource> {
    crate::mirror::get_all_mirrors()
}

/// 保存用户自定义镜像源到 global.json
#[tauri::command]
pub(crate) fn save_custom_mirrors(mirrors: Vec<crate::types::CustomMirror>) -> Result<(), String> {
    for mirror in &mirrors {
        crate::mirror::validate_mirror_url(&mirror.url)?;
    }
    let mut config = crate::config::load_global_config();
    config.custom_mirrors = mirrors;
    crate::config::save_global_config_internal(&config)?;
    crate::mirror::clear_mirror_cache();
    Ok(())
}

// ==================== HTTP Server 共享接口 ====================

pub fn open_in_terminal_internal(
    path: &str,
    terminal: Option<&str>,
    shell: Option<&str>,
) -> Result<(), String> {
    open_in_terminal(
        path.to_string(),
        terminal.map(|s| s.to_string()),
        shell.map(|s| s.to_string()),
    )
}

pub fn open_in_editor_internal(
    request: &OpenEditorRequest,
    custom_path: Option<&str>,
) -> Result<(), String> {
    open_editor_at_path(request, custom_path)
}

pub fn reveal_in_finder_internal(path: &str) -> Result<(), String> {
    reveal_in_finder(path.to_string())
}

pub fn open_log_dir_internal() -> Result<(), String> {
    open_log_dir()
}

pub fn get_app_icon_internal(path: &str) -> Option<String> {
    get_app_icon(path.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{pending_crash_report, CrashReport};
    use once_cell::sync::Lazy;
    use serde_json::json;
    use serial_test::serial;
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::{Mutex, MutexGuard};
    use std::time::{Duration, Instant};

    static SYSTEM_TEST_LOCK: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));

    fn lock_system_test() -> MutexGuard<'static, ()> {
        SYSTEM_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    struct EnvVarGuard {
        key: &'static str,
        previous: Option<OsString>,
    }

    impl EnvVarGuard {
        fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
            let previous = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, previous }
        }

        #[allow(dead_code)]
        fn remove(key: &'static str) -> Self {
            let previous = std::env::var_os(key);
            std::env::remove_var(key);
            Self { key, previous }
        }

        fn prepend_path(dir: &Path) -> Self {
            let previous = std::env::var_os("PATH");
            let mut paths = vec![dir.to_path_buf()];
            if let Some(old_path) = previous.as_ref() {
                paths.extend(std::env::split_paths(old_path));
            }
            let joined = std::env::join_paths(paths).expect("join PATH entries");
            std::env::set_var("PATH", joined);
            Self {
                key: "PATH",
                previous,
            }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    struct GlobalConfigCacheGuard {
        previous: Option<crate::GlobalConfig>,
    }

    impl GlobalConfigCacheGuard {
        fn clear() -> Self {
            let previous = {
                let mut cache = crate::state::GLOBAL_CONFIG_CACHE
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                std::mem::take(&mut *cache)
            };
            Self { previous }
        }
    }

    impl Drop for GlobalConfigCacheGuard {
        fn drop(&mut self) {
            let mut cache = crate::state::GLOBAL_CONFIG_CACHE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *cache = self.previous.take();
        }
    }

    #[cfg(unix)]
    fn shell_quote(path: &Path) -> String {
        format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
    }

    #[cfg(unix)]
    fn make_fake_command(dir: &Path, name: &str, script_body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;

        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{}\n", script_body)).expect("write fake command");
        let mut permissions = std::fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&path, permissions).expect("chmod fake command");
        path
    }

    #[cfg(windows)]
    fn make_fake_command(dir: &Path, name: &str, script_body: &str) -> PathBuf {
        let path = dir.join(format!("{}.cmd", name));
        std::fs::write(&path, script_body).expect("write fake command");
        path
    }

    fn make_recording_command(dir: &Path, name: &str, record: &Path) -> PathBuf {
        #[cfg(windows)]
        {
            let body = format!(
                "@echo off\r\n(for %%A in (%*) do @echo %%~A) > \"{}\"\r\n",
                record.display()
            );
            make_fake_command(dir, name, &body)
        }
        #[cfg(not(windows))]
        {
            make_fake_command(
                dir,
                name,
                &format!("printf '%s\\n' \"$@\" > {}", shell_quote(record)),
            )
        }
    }

    fn read_recorded_args(record: &Path) -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Ok(content) = std::fs::read_to_string(record) {
                if !content.is_empty() {
                    return content.lines().map(str::to_string).collect();
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("recorded command args were not written to {:?}", record);
    }

    fn command_for_script(script: &str) -> Command {
        #[cfg(target_os = "windows")]
        {
            let cmd = resolve_windows_system_binary("cmd.exe");
            let mut command = Command::new(&cmd);
            command.args(["/C", script]);
            command
        }
        #[cfg(not(target_os = "windows"))]
        {
            let mut command = Command::new("sh");
            command.args(["-c", script]);
            command
        }
    }

    fn create_fake_exe(path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create fake parent dir");
        }
        std::fs::write(path, b"fake").expect("write fake exe");
    }

    #[serial]
    #[test]
    fn windows_terminal_uses_requested_shell_instead_of_default_profile() {
        let _serial = lock_system_test();
        let temp = tempfile::tempdir().expect("temp dir");
        let local_appdata = temp.path().join("LocalAppData");
        let sys_root = temp.path().join("Windows");
        let pf = temp.path().join("ProgramFiles");
        let pf86 = temp.path().join("ProgramFilesX86");
        let wt_exe = local_appdata.join("Microsoft/WindowsApps/wt.exe");
        let cmd_exe = sys_root.join("System32/cmd.exe");
        create_fake_exe(&wt_exe);
        create_fake_exe(&cmd_exe);
        let _local = EnvVarGuard::set("LOCALAPPDATA", &local_appdata);
        let _root = EnvVarGuard::set("SystemRoot", &sys_root);
        let _pf = EnvVarGuard::set("ProgramFiles", &pf);
        let _pf86 = EnvVarGuard::set("ProgramFiles(x86)", &pf86);
        let _path = EnvVarGuard::set("PATH", "");

        let launch =
            build_windows_terminal_launch(r"C:\repo", Some("windowsterminal"), Some("cmd"))
                .expect("build wt launch");

        assert_eq!(
            launch,
            WindowsTerminalLaunch {
                program: wt_exe.to_string_lossy().into_owned(),
                args: vec![
                    "-d".to_string(),
                    r"C:\repo".to_string(),
                    cmd_exe.to_string_lossy().into_owned(),
                ],
                current_dir: PathBuf::from(r"C:\repo"),
                creation_flags: WINDOWS_CREATE_NEW_CONSOLE,
            }
        );
    }

    #[serial]
    #[test]
    fn custom_terminal_path_is_launched_directly() {
        let launch = build_windows_terminal_launch(
            r"C:\repo",
            Some(r"C:\Tools\WezTerm\wezterm-gui.exe"),
            None,
        )
        .expect("custom absolute path");

        assert_eq!(
            launch,
            WindowsTerminalLaunch {
                program: r"C:\Tools\WezTerm\wezterm-gui.exe".to_string(),
                args: Vec::new(),
                current_dir: PathBuf::from(r"C:\repo"),
                creation_flags: WINDOWS_CREATE_NEW_CONSOLE,
            }
        );
    }

    #[serial]
    #[test]
    fn command_for_log_includes_program_and_arguments() {
        let mut command = Command::new("test-program");
        command.args(["--flag", "value with space"]);

        assert_eq!(
            command_for_log(&command),
            "test-program --flag value with space"
        );
    }

    #[serial]
    #[test]
    fn output_with_timeout_captures_fast_success_stdout_and_stderr() {
        #[cfg(target_os = "windows")]
        let mut command = command_for_script("echo stdout-text && echo stderr-text 1>&2");
        #[cfg(not(target_os = "windows"))]
        let mut command = command_for_script("printf stdout-text; printf stderr-text >&2");
        command.stdout(Stdio::piped()).stderr(Stdio::piped());

        let output = output_with_timeout(&mut command, 1).expect("command should exit");

        assert!(output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("stdout-text"),
            "stdout was {:?}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("stderr-text"),
            "stderr was {:?}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[serial]
    #[test]
    fn output_with_timeout_returns_non_success_status_for_fast_failure() {
        #[cfg(target_os = "windows")]
        let mut command = command_for_script("exit /B 7");
        #[cfg(not(target_os = "windows"))]
        let mut command = command_for_script("exit 7");
        command.stdout(Stdio::piped()).stderr(Stdio::piped());

        let output = output_with_timeout(&mut command, 1).expect("command should exit");

        assert!(!output.status.success());
        assert_eq!(output.status.code(), Some(7));
    }

    #[serial]
    #[test]
    fn output_with_timeout_returns_none_for_missing_program() {
        let mut command = Command::new("__worktree_manager_missing_program__");
        command.stdout(Stdio::piped()).stderr(Stdio::piped());

        assert!(output_with_timeout(&mut command, 1).is_none());
    }

    #[serial]
    #[test]
    fn output_with_timeout_kills_process_when_deadline_expires() {
        #[cfg(target_os = "windows")]
        let mut command = command_for_script("ping -n 3 127.0.0.1 > nul");
        #[cfg(not(target_os = "windows"))]
        let mut command = command_for_script("sleep 2");
        command.stdout(Stdio::piped()).stderr(Stdio::piped());

        let started = Instant::now();
        let output = output_with_timeout(&mut command, 0);

        assert!(output.is_none());
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "timeout branch should return promptly"
        );
    }

    #[serial]
    #[test]
    fn windows_shell_command_maps_shell_ids_and_custom_paths() {
        let _serial = lock_system_test();
        let temp = tempfile::tempdir().expect("temp dir");
        let sys_root = temp.path().join("Windows");
        let pf = temp.path().join("ProgramFiles");
        let pf86 = temp.path().join("ProgramFilesX86");
        let local = temp.path().join("LocalAppData");
        let cmd_exe = sys_root.join("System32/cmd.exe");
        let pwsh_exe = pf.join("PowerShell/7/pwsh.exe");
        let bash_exe = pf.join("Git/bin/bash.exe");
        create_fake_exe(&cmd_exe);
        create_fake_exe(&pwsh_exe);
        create_fake_exe(&bash_exe);
        let _root = EnvVarGuard::set("SystemRoot", &sys_root);
        let _pf = EnvVarGuard::set("ProgramFiles", &pf);
        let _pf86 = EnvVarGuard::set("ProgramFiles(x86)", &pf86);
        let _local = EnvVarGuard::set("LOCALAPPDATA", &local);
        let _path = EnvVarGuard::set("PATH", "");

        assert!(windows_shell_command(None).is_empty());
        assert!(windows_shell_command(Some("auto")).is_empty());
        assert_eq!(
            windows_shell_command(Some("cmd")),
            vec![cmd_exe.to_string_lossy().into_owned()]
        );
        assert_eq!(
            windows_shell_command(Some("pwsh")),
            vec![pwsh_exe.to_string_lossy().into_owned()]
        );
        assert_eq!(
            windows_shell_command(Some(r"C:\Tools\nu.exe")),
            vec![r"C:\Tools\nu.exe"]
        );
        assert!(windows_shell_command(Some(r".\relative\nu.exe")).is_empty());

        let bash = windows_shell_command(Some("bash"));
        assert_eq!(bash.len(), 3);
        assert_eq!(bash[0], bash_exe.to_string_lossy());
        assert_eq!(bash[1], "--login");
        assert_eq!(bash[2], "-i");
    }

    #[serial]
    #[test]
    fn resolve_windows_system_binary_never_returns_bare_names() {
        let _serial = lock_system_test();
        let temp = tempfile::tempdir().expect("temp dir");
        let sys_root = temp.path().join("Windows");
        let _root = EnvVarGuard::set("SystemRoot", &sys_root);

        let explorer = resolve_windows_system_binary("explorer.exe");
        let cmd = resolve_windows_system_binary("cmd.exe");
        let ps = resolve_windows_system_binary("powershell.exe");
        let taskkill = resolve_windows_system_binary("taskkill.exe");
        let where_bin = resolve_windows_system_binary("where.exe");

        assert_eq!(explorer, sys_root.join("explorer.exe"));
        assert_eq!(cmd, sys_root.join("System32").join("cmd.exe"));
        assert_eq!(
            ps,
            sys_root
                .join("System32")
                .join("WindowsPowerShell")
                .join("v1.0")
                .join("powershell.exe")
        );
        assert_eq!(taskkill, sys_root.join("System32").join("taskkill.exe"));
        assert_eq!(where_bin, sys_root.join("System32").join("where.exe"));

        // Relative / poisoned SystemRoot is ignored in favor of canonical fallback
        let _bad_root = EnvVarGuard::set("SystemRoot", ".");
        assert_eq!(
            resolve_windows_system_binary("cmd.exe"),
            PathBuf::from(r"C:\Windows")
                .join("System32")
                .join("cmd.exe")
        );
    }

    #[serial]
    #[test]
    fn windows_path_sanitization_skips_empty_and_dot_and_prefers_standard_dirs() {
        let _serial = lock_system_test();
        let parsed = parse_windows_path_entries(
            r#";.;..;.\bin;./bin;relative\dir;C:\Tools\Git\cmd;"C:\Program Files\Git\bin";"#,
        );
        assert_eq!(
            parsed,
            vec![
                PathBuf::from(r"C:\Tools\Git\cmd"),
                PathBuf::from(r"C:\Program Files\Git\bin"),
            ]
        );

        let temp = tempfile::tempdir().expect("temp dir");
        let pf = temp.path().join("ProgramFiles");
        let pf86 = temp.path().join("ProgramFilesX86");
        let local = temp.path().join("LocalAppData");
        let path_dir = temp.path().join("PathDir");
        let std_pwsh = pf.join("PowerShell/7/pwsh.exe");
        let path_pwsh = path_dir.join("pwsh.exe");
        create_fake_exe(&std_pwsh);
        create_fake_exe(&path_pwsh);
        let _pf = EnvVarGuard::set("ProgramFiles", &pf);
        let _pf86 = EnvVarGuard::set("ProgramFiles(x86)", &pf86);
        let _local = EnvVarGuard::set("LOCALAPPDATA", &local);
        let _path = EnvVarGuard::set("PATH", format!(".;;relative;{}", path_dir.display()));

        // Standard ProgramFiles path is preferred over PATH entry
        assert_eq!(resolve_windows_pwsh_path(), Some(std_pwsh));

        // Standard ProgramFiles/LocalAppData git.exe & editor resolution
        let std_git = pf.join("Git").join("cmd").join("git.exe");
        let path_git = path_dir.join("git.exe");
        create_fake_exe(&std_git);
        create_fake_exe(&path_git);
        assert_eq!(
            resolve_windows_executable(&windows_git_candidate_paths(), &["git.exe"]),
            Some(std_git)
        );

        let local_code = local
            .join("Programs")
            .join("Microsoft VS Code")
            .join("Code.exe");
        let path_code = path_dir.join("code.cmd");
        create_fake_exe(&local_code);
        create_fake_exe(&path_code);
        assert_eq!(
            resolve_windows_editor_executable("vscode"),
            Some(local_code)
        );
    }

    #[serial]
    #[test]
    fn editor_cli_command_maps_known_editors_and_defaults_to_vscode() {
        assert_eq!(editor_cli_command("vscode"), "code");
        assert_eq!(editor_cli_command("cursor"), "cursor");
        assert_eq!(editor_cli_command("antigravity"), "antigravity");
        assert_eq!(editor_cli_command("idea"), "idea");
        assert_eq!(editor_cli_command("codex"), "codex");
        assert_eq!(editor_cli_command("unknown"), "code");
    }

    #[serial]
    #[test]
    fn gitbash_terminal_launch_builds_cd_argument_without_spawning() {
        let _serial = lock_system_test();
        let temp = tempfile::tempdir().expect("temp dir");
        let pf = temp.path().join("ProgramFiles");
        let pf86 = temp.path().join("ProgramFilesX86");
        let local = temp.path().join("LocalAppData");
        let gb_exe = pf.join("Git/git-bash.exe");
        create_fake_exe(&gb_exe);
        let _pf = EnvVarGuard::set("ProgramFiles", &pf);
        let _pf86 = EnvVarGuard::set("ProgramFiles(x86)", &pf86);
        let _local = EnvVarGuard::set("LOCALAPPDATA", &local);
        let _path = EnvVarGuard::set("PATH", "");

        let launch = build_windows_terminal_launch(r"C:\repo", Some("gitbash"), None)
            .expect("gitbash launch");

        assert_eq!(launch.program, gb_exe.to_string_lossy());
        assert_eq!(launch.args, vec![r"--cd=C:\repo".to_string()]);
        assert_eq!(launch.current_dir, PathBuf::from(r"C:\repo"));
        assert_eq!(launch.creation_flags, WINDOWS_CREATE_NEW_CONSOLE);
    }

    #[serial]
    #[test]
    fn windows_terminal_cmd_and_powershell_launch_plans_avoid_shell_interpolation() {
        let _serial = lock_system_test();
        let temp = tempfile::tempdir().expect("temp dir");
        let sys_root = temp.path().join("Windows");
        let cmd_exe = sys_root.join("System32/cmd.exe");
        let ps_exe = sys_root.join("System32/WindowsPowerShell/v1.0/powershell.exe");
        create_fake_exe(&cmd_exe);
        create_fake_exe(&ps_exe);
        let _root = EnvVarGuard::set("SystemRoot", &sys_root);

        let evil_dir = r"C:\repo & calc.exe; $(whoami)'";

        let cmd_launch =
            build_windows_terminal_launch(evil_dir, Some("cmd"), None).expect("direct cmd launch");
        assert_eq!(cmd_launch.program, cmd_exe.to_string_lossy());
        assert!(cmd_launch.args.is_empty());
        assert_eq!(cmd_launch.current_dir, PathBuf::from(evil_dir));
        assert_eq!(cmd_launch.creation_flags, WINDOWS_CREATE_NEW_CONSOLE);

        let ps_launch = build_windows_terminal_launch(evil_dir, Some("powershell"), None)
            .expect("direct powershell launch");
        assert_eq!(ps_launch.program, ps_exe.to_string_lossy());
        assert!(ps_launch.args.is_empty());
        assert_eq!(ps_launch.current_dir, PathBuf::from(evil_dir));
        assert_eq!(ps_launch.creation_flags, WINDOWS_CREATE_NEW_CONSOLE);
    }

    #[serial]
    #[test]
    fn windows_terminal_auto_launch_plan_appends_requested_shell_and_falls_back_safely() {
        let _serial = lock_system_test();
        let temp = tempfile::tempdir().expect("temp dir");
        let local_appdata = temp.path().join("LocalAppData");
        let pf = temp.path().join("ProgramFiles");
        let pf86 = temp.path().join("ProgramFilesX86");
        let sys_root = temp.path().join("Windows");
        let wt_exe = local_appdata.join("Microsoft/WindowsApps/wt.exe");
        let pwsh_exe = pf.join("PowerShell/7/pwsh.exe");
        create_fake_exe(&wt_exe);
        create_fake_exe(&pwsh_exe);
        let _local = EnvVarGuard::set("LOCALAPPDATA", &local_appdata);
        let _pf = EnvVarGuard::set("ProgramFiles", &pf);
        let _pf86 = EnvVarGuard::set("ProgramFiles(x86)", &pf86);
        let _root = EnvVarGuard::set("SystemRoot", &sys_root);
        let _path = EnvVarGuard::set("PATH", "");

        let launch =
            build_windows_terminal_launch(r"C:\repo", Some("auto"), Some("pwsh")).expect("wt+pwsh");
        assert_eq!(launch.program, wt_exe.to_string_lossy());
        assert_eq!(
            launch.args,
            vec![
                "-d".to_string(),
                r"C:\repo".to_string(),
                pwsh_exe.to_string_lossy().into_owned(),
            ]
        );
        assert_eq!(launch.current_dir, PathBuf::from(r"C:\repo"));
        assert_eq!(launch.creation_flags, WINDOWS_CREATE_NEW_CONSOLE);

        // When wt.exe does not exist, auto falls back directly to resolved pwsh.exe (or cmd.exe)
        std::fs::remove_file(&wt_exe).unwrap();
        let fallback = build_windows_terminal_launch(r"C:\repo", Some("auto"), Some("pwsh"))
            .expect("fallback to pwsh");
        assert_eq!(fallback.program, pwsh_exe.to_string_lossy());
        assert!(fallback.args.is_empty());
        assert_eq!(fallback.current_dir, PathBuf::from(r"C:\repo"));
        assert_eq!(fallback.creation_flags, WINDOWS_CREATE_NEW_CONSOLE);
    }

    #[serial]
    #[test]
    fn windows_terminal_rejects_relative_and_unresolved_custom_terminal_names() {
        let _serial = lock_system_test();
        let _path = EnvVarGuard::set("PATH", "");
        assert!(build_windows_terminal_launch(r"C:\repo", Some("custom-term"), None).is_err());
        assert!(build_windows_terminal_launch(r"C:\repo", Some(r".\evil.exe"), None).is_err());
    }

    #[serial]
    #[test]
    fn get_app_version_returns_package_version() {
        assert_eq!(get_app_version(), env!("CARGO_PKG_VERSION"));
    }

    #[serial]
    #[test]
    fn detect_tools_blocking_finds_fake_cli_tools_from_path() {
        let _serial = lock_system_test();
        let temp = tempfile::tempdir().expect("fake tool dir");
        for name in [
            "code",
            "cursor",
            "antigravity",
            "idea",
            "codex",
            "zed",
            "sublime_text",
            "zsh",
            "bash",
            "fish",
            "nu",
            "gnome-terminal",
            "konsole",
            "xterm",
            "alacritty",
            "kitty",
            "ghostty",
            "wezterm",
            "tilix",
        ] {
            make_fake_command(temp.path(), name, "exit 0");
        }
        let _path = EnvVarGuard::prepend_path(temp.path());

        let tools = detect_tools_blocking();

        assert!(tools.git.iter().any(|tool| tool.id == "git"));
        for id in [
            "vscode",
            "cursor",
            "antigravity",
            "idea",
            "codex",
            "zed",
            "sublime",
        ] {
            assert!(
                tools.editors.iter().any(|tool| tool.id == id),
                "missing editor {id}: {:?}",
                tools.editors
            );
        }
        for id in ["zsh", "bash", "fish", "nu"] {
            assert!(
                tools.shells.iter().any(|tool| tool.id == id),
                "missing shell {id}: {:?}",
                tools.shells
            );
        }
        #[cfg(target_os = "linux")]
        for id in [
            "gnome-terminal",
            "konsole",
            "xterm",
            "alacritty",
            "kitty",
            "ghostty",
            "wezterm",
            "tilix",
        ] {
            assert!(
                tools.terminals.iter().any(|tool| tool.id == id),
                "missing terminal {id}: {:?}",
                tools.terminals
            );
        }
        #[cfg(target_os = "macos")]
        assert!(tools.terminals.iter().any(|tool| tool.id == "terminal"));
    }

    #[serial]
    #[test]
    fn get_crash_report_takes_pending_report_once() {
        let _serial = lock_system_test();
        let mut pending = pending_crash_report()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let previous = pending.take();
        *pending = Some(CrashReport {
            abnormal_exit: true,
            crash_detail: Some("panic at startup".to_string()),
            previous_session_info: Some("session.running".to_string()),
        });
        drop(pending);

        let first = get_crash_report().expect("pending crash report");
        let second = get_crash_report();

        assert!(first.abnormal_exit);
        assert_eq!(first.crash_detail.as_deref(), Some("panic at startup"));
        assert_eq!(
            first.previous_session_info.as_deref(),
            Some("session.running")
        );
        assert!(second.is_none());

        let mut pending = pending_crash_report()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *pending = previous;
    }

    #[serial]
    #[test]
    fn terminate_process_rejects_invalid_and_current_process_ids() {
        assert_eq!(
            terminate_process_impl(0),
            Err("Invalid process id".to_string())
        );
        assert_eq!(
            terminate_process_impl(u32::MAX),
            Err("Invalid process id".to_string())
        );
        assert_eq!(
            terminate_process_impl(std::process::id()),
            Err("Refusing to terminate the current app process".to_string())
        );
    }

    #[serial]
    #[test]
    fn open_editor_at_path_uses_custom_executable_and_path_argument() {
        let _serial = lock_system_test();
        let temp = tempfile::tempdir().expect("temp dir");
        let record = temp.path().join("editor-args.txt");
        let editor = make_recording_command(temp.path(), "custom-editor", &record);
        let request = crate::types::OpenEditorRequest {
            editor: "cursor".to_string(),
            path: temp.path().join("workspace").to_string_lossy().to_string(),
        };

        open_editor_at_path(&request, Some(editor.to_str().unwrap())).expect("spawn editor");
        std::thread::sleep(Duration::from_millis(50));

        assert_eq!(read_recorded_args(&record), vec![request.path]);
    }

    #[serial]
    #[test]
    fn open_editor_at_path_reports_missing_custom_executable() {
        let request = crate::types::OpenEditorRequest {
            editor: "cursor".to_string(),
            path: "/tmp/workspace".to_string(),
        };
        let missing = tempfile::tempdir().unwrap().path().join("missing-editor");

        let err = open_editor_at_path(&request, Some(missing.to_str().unwrap())).unwrap_err();

        assert!(err.contains("无法打开编辑器"));
        assert!(err.contains("missing-editor"));
    }

    #[serial]
    #[test]
    fn open_editor_at_path_uses_codex_app_subcommand_for_custom_executable() {
        let _serial = lock_system_test();
        let temp = tempfile::tempdir().expect("temp dir");
        let record = temp.path().join("codex-editor-args.txt");
        let editor = make_recording_command(temp.path(), "custom-codex", &record);
        let request = crate::types::OpenEditorRequest {
            editor: "codex".to_string(),
            path: temp.path().join("workspace").to_string_lossy().to_string(),
        };

        open_editor_at_path(&request, Some(editor.to_str().unwrap())).expect("spawn codex");

        assert_eq!(
            read_recorded_args(&record),
            vec!["app".to_string(), request.path]
        );
    }

    #[cfg(target_os = "macos")]
    #[serial]
    #[test]
    fn open_in_terminal_uses_open_with_selected_macos_app() {
        let _serial = lock_system_test();
        let temp = tempfile::tempdir().expect("temp dir");
        let record = temp.path().join("open-args.txt");
        make_recording_command(temp.path(), "open", &record);
        let _path = EnvVarGuard::prepend_path(temp.path());
        let workspace = temp.path().join("space dir");
        std::fs::create_dir_all(&workspace).unwrap();

        open_in_terminal(
            workspace.to_string_lossy().to_string(),
            Some("warp".to_string()),
            Some("bash".to_string()),
        )
        .expect("spawn open");
        std::thread::sleep(Duration::from_millis(50));

        assert_eq!(
            read_recorded_args(&record),
            vec![
                "-a".to_string(),
                "Warp".to_string(),
                workspace.to_string_lossy().to_string()
            ]
        );
    }

    #[cfg(target_os = "linux")]
    #[serial]
    #[test]
    fn open_in_terminal_uses_first_available_linux_terminal_with_cwd() {
        let _serial = lock_system_test();
        let temp = tempfile::tempdir().expect("temp dir");
        let record = temp.path().join("terminal-cwd.txt");
        make_fake_command(
            temp.path(),
            "x-terminal-emulator",
            &format!("pwd > {}", shell_quote(&record)),
        );
        let _path = EnvVarGuard::prepend_path(temp.path());
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();

        open_in_terminal(workspace.to_string_lossy().to_string(), None, None)
            .expect("spawn terminal");
        std::thread::sleep(Duration::from_millis(50));

        assert_eq!(
            std::fs::read_to_string(&record).unwrap().trim(),
            workspace.to_string_lossy()
        );
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[serial]
    #[test]
    fn reveal_in_finder_spawns_platform_file_manager_with_path() {
        let _serial = lock_system_test();
        let temp = tempfile::tempdir().expect("temp dir");
        let record = temp.path().join("reveal-args.txt");
        #[cfg(target_os = "macos")]
        make_recording_command(temp.path(), "open", &record);
        #[cfg(target_os = "linux")]
        make_recording_command(temp.path(), "xdg-open", &record);
        let _path = EnvVarGuard::prepend_path(temp.path());
        let target = temp.path().join("target folder");
        std::fs::create_dir_all(&target).unwrap();

        reveal_in_finder(target.to_string_lossy().to_string()).expect("spawn file manager");
        std::thread::sleep(Duration::from_millis(50));

        assert_eq!(
            read_recorded_args(&record),
            vec![target.to_string_lossy().to_string()]
        );
    }

    #[cfg(target_os = "macos")]
    #[serial]
    #[test]
    fn log_dir_uses_home_library_logs_and_open_launcher() {
        let _serial = lock_system_test();
        let temp = tempfile::tempdir().expect("temp dir");
        let bin = tempfile::tempdir().expect("bin dir");
        let record = temp.path().join("log-open-args.txt");
        make_recording_command(bin.path(), "open", &record);
        let _home = EnvVarGuard::set("HOME", temp.path());
        let _path = EnvVarGuard::prepend_path(bin.path());

        let log_dir = get_platform_log_dir().expect("mac log dir");
        open_log_dir().expect("open log dir");
        std::thread::sleep(Duration::from_millis(50));

        assert_eq!(
            log_dir,
            temp.path().join("Library/Logs/com.guo.worktree-manager")
        );
        assert!(log_dir.exists());
        assert_eq!(
            read_recorded_args(&record),
            vec![log_dir.to_string_lossy().to_string()]
        );
    }

    #[cfg(target_os = "linux")]
    #[serial]
    #[test]
    fn log_dir_uses_xdg_data_home_and_xdg_open_launcher() {
        let _serial = lock_system_test();
        let temp = tempfile::tempdir().expect("temp dir");
        let bin = tempfile::tempdir().expect("bin dir");
        let record = temp.path().join("log-open-args.txt");
        make_recording_command(bin.path(), "xdg-open", &record);
        let data_home = temp.path().join("data");
        let _xdg = EnvVarGuard::set("XDG_DATA_HOME", &data_home);
        let _path = EnvVarGuard::prepend_path(bin.path());

        let log_dir = get_platform_log_dir().expect("linux log dir");
        open_log_dir().expect("open log dir");
        std::thread::sleep(Duration::from_millis(50));

        assert_eq!(log_dir, data_home.join("com.guo.worktree-manager/logs"));
        assert!(log_dir.exists());
        assert_eq!(
            read_recorded_args(&record),
            vec![log_dir.to_string_lossy().to_string()]
        );
    }

    #[cfg(target_os = "macos")]
    #[serial]
    #[test]
    fn get_platform_log_dir_reports_missing_home_on_macos() {
        let _serial = lock_system_test();
        let _home = EnvVarGuard::remove("HOME");

        assert_eq!(get_platform_log_dir(), Err("无法获取用户目录".to_string()));
    }

    #[serial]
    #[test]
    fn get_app_icon_returns_none_for_missing_path_without_extracting() {
        let missing = tempfile::tempdir()
            .unwrap()
            .path()
            .join("missing-app")
            .to_string_lossy()
            .to_string();

        assert!(get_app_icon(missing).is_none());
    }

    #[serial]
    #[test]
    fn mirror_manifest_validation_enforces_semver_anti_downgrade_and_https_urls() {
        let valid = json!({
            "version": "9.8.7",
            "pub_date": "2026-06-11T00:00:00Z",
            "notes": "unit manifest",
            "platforms": {
                "darwin-aarch64": {
                    "url": "https://github.com/guoyongchang/worktree-manager/releases/download/v9.8.7/app.tar.gz",
                    "signature": "sig"
                }
            }
        });
        let parsed = parse_and_validate_mirror_manifest(&valid, env!("CARGO_PKG_VERSION"))
            .expect("newer valid manifest");
        assert_eq!(parsed["version"], "9.8.7");
        assert_eq!(parsed["pub_date"], "2026-06-11T00:00:00Z");
        assert_eq!(parsed["notes"], "unit manifest");
        assert_eq!(parsed["current_version"], env!("CARGO_PKG_VERSION"));

        // Reject missing, malformed, equal, or older SemVer
        for bad_version in [
            json!({}),
            json!({"version": ""}),
            json!({"version": "0.1.2"}),
            json!({"version": "0.1.1"}),
            json!({"version": "not-semver"}),
        ] {
            assert!(
                parse_and_validate_mirror_manifest(&bad_version, "0.1.2").is_err(),
                "expected {:?} to be rejected",
                bad_version
            );
        }

        // Reject non-https or SSRF platform URLs
        for bad_url in [
            "http://github.com/a/b.tar.gz",
            "https://127.0.0.1/app.tar.gz",
            "https://169.254.169.254/latest",
            "https://localhost/app.tar.gz",
            "https://internal.local/app.tar.gz",
            "https://user:pass@github.com/a/b.tar.gz",
        ] {
            let mut m = json!({
                "version": "9.8.7",
                "platforms": {
                    "darwin-aarch64": {
                        "url": bad_url,
                        "signature": "sig"
                    }
                }
            });
            assert!(parse_and_validate_mirror_manifest(&m, "0.1.2").is_err());
            assert!(prepare_mirror_download_manifest(
                "https://gh-proxy.org/",
                &mut m,
                "0.1.2",
                5555
            )
            .is_err());
        }

        let mut dl_manifest = valid.clone();
        let map = prepare_mirror_download_manifest(
            "https://gh-proxy.org/",
            &mut dl_manifest,
            "0.1.2",
            5555,
        )
        .expect("prepare download manifest");
        assert_eq!(
            map.get("darwin-aarch64").map(String::as_str),
            Some("https://gh-proxy.org/https://github.com/guoyongchang/worktree-manager/releases/download/v9.8.7/app.tar.gz")
        );
        assert_eq!(
            dl_manifest["platforms"]["darwin-aarch64"]["url"],
            "https://127.0.0.1:5555/bundle/darwin-aarch64"
        );
    }

    #[serial]
    #[tokio::test]
    async fn mirror_commands_reject_invalid_http_and_ssrf_urls() {
        for bad_mirror in [
            "not a url",
            "http://gh-proxy.org/",
            "http://127.0.0.1:8080/",
            "https://127.0.0.1/",
            "https://localhost/",
            "https://169.254.169.254/",
            "https://[::ffff:10.0.0.1]/",
            "https://foo.local/",
            "https://foo.internal/",
            "https://user:pass@gh-proxy.org/",
        ] {
            let check_err = check_mirror_update(bad_mirror.to_string())
                .await
                .unwrap_err();
            assert!(
                check_err.contains("Failed to fetch mirror manifest"),
                "{bad_mirror}: {check_err}"
            );
            assert!(
                download_update_via_mirror(bad_mirror.to_string())
                    .await
                    .is_err(),
                "{bad_mirror} download should fail"
            );
            assert!(
                speed_test_single_mirror(bad_mirror.to_string())
                    .await
                    .is_err(),
                "{bad_mirror} speed test should fail"
            );
            assert!(
                save_custom_mirrors(vec![crate::types::CustomMirror {
                    name: "bad".to_string(),
                    url: bad_mirror.to_string(),
                }])
                .is_err(),
                "{bad_mirror} save_custom_mirrors should fail"
            );
        }
    }

    #[serial]
    #[test]
    fn save_custom_mirrors_persists_config_and_get_mirror_sources_appends_them() {
        let _serial = lock_system_test();
        let _cache = GlobalConfigCacheGuard::clear();
        let temp = tempfile::tempdir().expect("temp home");
        let _home = EnvVarGuard::set("HOME", temp.path());
        let custom = crate::types::CustomMirror {
            name: "Local Mirror".to_string(),
            url: "https://mirror.example/".to_string(),
        };

        save_custom_mirrors(vec![custom.clone()]).expect("save custom mirror");
        let sources = get_mirror_sources();
        let config_text = std::fs::read_to_string(crate::config::get_global_config_path()).unwrap();
        let config_json: serde_json::Value = serde_json::from_str(&config_text).unwrap();

        let saved = sources
            .iter()
            .find(|source| source.name == custom.name)
            .expect("custom mirror source");
        assert_eq!(saved.url, custom.url);
        assert!(!saved.builtin);
        assert_eq!(config_json["custom_mirrors"][0]["name"], custom.name);
        assert_eq!(config_json["custom_mirrors"][0]["url"], custom.url);
    }

    #[serial]
    #[test]
    fn open_in_editor_wrapper_uses_custom_executable() {
        let _serial = lock_system_test();
        let temp = tempfile::tempdir().expect("temp dir");
        let record = temp.path().join("wrapped-editor-args.txt");
        let editor = make_recording_command(temp.path(), "wrapped-editor", &record);
        let request_path = temp.path().join("workspace").to_string_lossy().to_string();
        let request = crate::types::OpenEditorRequest {
            editor: "vscode".to_string(),
            path: request_path.clone(),
        };

        open_in_editor(request, Some(editor.to_string_lossy().to_string()))
            .expect("open editor through command wrapper");

        assert_eq!(read_recorded_args(&record), vec![request_path]);
    }

    #[cfg(target_os = "macos")]
    #[serial]
    #[test]
    fn macos_editor_app_launch_records_known_app_names() {
        let _serial = lock_system_test();
        let temp = tempfile::tempdir().expect("temp dir");
        let record = temp.path().join("open-editor-args.txt");
        make_recording_command(temp.path(), "open", &record);
        let _path = EnvVarGuard::prepend_path(temp.path());
        let workspace = temp.path().join("space dir");
        std::fs::create_dir_all(&workspace).unwrap();
        let request = crate::types::OpenEditorRequest {
            editor: "idea".to_string(),
            path: workspace.to_string_lossy().to_string(),
        };

        open_editor_at_path(&request, None).expect("open editor app through macOS open");

        assert_eq!(
            read_recorded_args(&record),
            vec![
                "-a".to_string(),
                "IntelliJ IDEA".to_string(),
                workspace.to_string_lossy().to_string()
            ]
        );
        assert_eq!(editor_app_name("vscode"), "Visual Studio Code");
        assert_eq!(editor_app_name("cursor"), "Cursor");
        assert_eq!(editor_app_name("antigravity"), "Antigravity");
        assert_eq!(editor_app_name("codex"), "Codex");
        assert_eq!(editor_app_name("unknown"), "Visual Studio Code");
    }

    #[cfg(target_os = "macos")]
    #[serial]
    #[test]
    fn macos_custom_app_and_icon_failure_paths_return_without_display() {
        let _serial = lock_system_test();
        let temp = tempfile::tempdir().expect("temp dir");
        let record = temp.path().join("custom-app-open-args.txt");
        make_recording_command(temp.path(), "open", &record);
        let _path = EnvVarGuard::prepend_path(temp.path());
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let app_bundle = temp.path().join("Custom Editor.app");
        std::fs::create_dir_all(&app_bundle).expect("create custom app bundle");
        let request = crate::types::OpenEditorRequest {
            editor: "cursor".to_string(),
            path: workspace.to_string_lossy().to_string(),
        };

        open_editor_at_path(&request, Some(app_bundle.to_str().unwrap()))
            .expect("custom .app should be launched through open -a");
        assert_eq!(
            read_recorded_args(&record),
            vec![
                "-a".to_string(),
                app_bundle.to_string_lossy().to_string(),
                workspace.to_string_lossy().to_string()
            ]
        );

        let app_contents = app_bundle.join("Contents");
        let resources = app_contents.join("Resources");
        std::fs::create_dir_all(&resources).expect("create app resources");
        std::fs::write(
            app_contents.join("Info.plist"),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>CFBundleIconFile</key><string>MissingIcon</string></dict></plist>
"#,
        )
        .expect("write plist with missing icon");
        assert!(get_app_icon(app_bundle.to_string_lossy().to_string()).is_none());

        std::fs::write(resources.join("MissingIcon.icns"), b"not an icns").expect("write bad icon");
        assert!(get_app_icon(app_bundle.to_string_lossy().to_string()).is_none());
    }

    #[cfg(target_os = "macos")]
    #[serial]
    #[test]
    fn internal_launcher_wrappers_forward_to_platform_commands() {
        let _serial = lock_system_test();
        let temp = tempfile::tempdir().expect("temp dir");
        let open_record = temp.path().join("internal-open-args.txt");
        make_recording_command(temp.path(), "open", &open_record);
        let _path = EnvVarGuard::prepend_path(temp.path());
        let target = temp.path().join("target folder");
        std::fs::create_dir_all(&target).unwrap();

        open_in_terminal_internal(&target.to_string_lossy(), Some("ghostty"), None)
            .expect("open terminal through internal wrapper");
        assert_eq!(
            read_recorded_args(&open_record),
            vec![
                "-na".to_string(),
                "Ghostty".to_string(),
                "--args".to_string(),
                format!("--working-directory={}", target.to_string_lossy()),
            ]
        );

        let reveal_record = temp.path().join("internal-reveal-args.txt");
        make_recording_command(temp.path(), "open", &reveal_record);
        reveal_in_finder_internal(&target.to_string_lossy())
            .expect("reveal through internal wrapper");
        assert_eq!(
            read_recorded_args(&reveal_record),
            vec![target.to_string_lossy().to_string()]
        );

        assert!(
            get_app_icon_internal(&temp.path().join("missing.app").to_string_lossy()).is_none()
        );
    }

    #[serial]
    #[test]
    fn terminate_process_reports_os_error_for_nonexistent_process() {
        // Use a high-but-valid PID that is extremely unlikely to exist.
        // Do NOT use u32::MAX (4294967295) — on Linux, `kill` interprets it as
        // -1 (i32 overflow), which sends SIGTERM to ALL processes and kills the CI runner.
        let impossible_pid = 4_000_000;
        assert_ne!(impossible_pid, std::process::id());

        let err = terminate_process_impl(impossible_pid).unwrap_err();

        assert!(
            err.contains("Failed to terminate process"),
            "unexpected termination error: {err}"
        );
        assert!(err.contains(&impossible_pid.to_string()), "{err}");
    }

    #[serial]
    #[tokio::test]
    async fn mirror_update_handles_unknown_speed_url() {
        let speed_err = speed_test_single_mirror("https://not-a-configured-mirror.invalid/".into())
            .await
            .unwrap_err();
        assert!(
            speed_err.contains("Mirror not found: https://not-a-configured-mirror.invalid/"),
            "{speed_err}"
        );
    }

    #[serial]
    #[tokio::test]
    async fn detect_tools_internal_and_git_path_commands_are_reachable() {
        set_git_path("".to_string());
        set_git_path_internal("");

        let tools = detect_tools_internal().await;

        assert!(
            tools.git.iter().any(|tool| tool.id == "git"),
            "expected git in detected tools: {:?}",
            tools.git
        );
    }
}

// ==================== 前端日志转发 ====================

#[tauri::command]
pub(crate) async fn frontend_log(level: String, message: String) {
    // Truncate to 4096 chars and strip control characters to prevent log injection
    let sanitized: String = message
        .chars()
        .take(4096)
        .filter(|c| !c.is_control() || *c == '\n')
        .collect();
    match level.as_str() {
        "error" => log::error!("[frontend] {}", sanitized),
        "warn" => log::warn!("[frontend] {}", sanitized),
        "info" => log::info!("[frontend] {}", sanitized),
        "debug" => log::debug!("[frontend] {}", sanitized),
        _ => log::info!("[frontend] {}", sanitized),
    }
}
