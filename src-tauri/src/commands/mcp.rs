use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::Emitter;
use tokio::sync::oneshot;

use crate::http_server::{load_mcp_config, save_mcp_config, McpConfig};

static MCP_CONFIRMS: LazyLock<Mutex<HashMap<String, oneshot::Sender<bool>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

const MCP_APPROVAL_TTL: Duration = Duration::from_secs(90);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeTargetKind {
    Test,
    Base,
    Uat,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "intent", rename_all = "snake_case", deny_unknown_fields)]
pub enum McpConfirmIntent {
    CommitAndPush {
        project_path: String,
        message: String,
    },
    Merge {
        project_path: String,
        sync_base_branch: String,
        target_branch: String,
        target_kind: MergeTargetKind,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpApprovalStep {
    CommitAll {
        project_path: String,
    },
    PushToRemote {
        project_path: String,
    },
    SyncWithBase {
        project_path: String,
        base_branch: String,
    },
    FetchRemote {
        project_path: String,
    },
    MergeTarget {
        project_path: String,
        target_branch: String,
        is_test_target: bool,
    },
}

#[derive(Debug)]
pub enum McpConfirmError {
    Forbidden(String),
    ConfirmFailed(String),
}

#[derive(Debug, Clone)]
enum McpGrantKind {
    CommitAndPush {
        project_path: String,
        commit_remaining: bool,
        push_remaining: bool,
    },
    Merge {
        project_path: String,
        sync_base_branch: String,
        target_branch: String,
        is_test_target: bool,
        sync_remaining: bool,
        fetch_remaining: bool,
        merge_remaining: bool,
    },
}

impl McpGrantKind {
    fn is_exhausted(&self) -> bool {
        match self {
            Self::CommitAndPush {
                commit_remaining,
                push_remaining,
                ..
            } => !*commit_remaining && !*push_remaining,
            Self::Merge {
                sync_remaining,
                fetch_remaining,
                merge_remaining,
                ..
            } => !*sync_remaining && !*fetch_remaining && !*merge_remaining,
        }
    }
}

#[derive(Debug, Clone)]
struct McpApprovalGrant {
    expires_at: Instant,
    kind: McpGrantKind,
}

/// Short-lived (90s), scope-bound, single-use-per-step approval grants issued after a
/// server-rendered desktop confirmation for `commit_and_push` or `merge`.
static MCP_APPROVAL_GRANTS: LazyLock<Mutex<HashMap<String, McpApprovalGrant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn confirms() -> &'static Mutex<HashMap<String, oneshot::Sender<bool>>> {
    &MCP_CONFIRMS
}

fn grants() -> &'static Mutex<HashMap<String, McpApprovalGrant>> {
    &MCP_APPROVAL_GRANTS
}

fn prune_expired_grants(map: &mut HashMap<String, McpApprovalGrant>) {
    let now = Instant::now();
    map.retain(|_, grant| grant.expires_at > now && !grant.kind.is_exhausted());
}

fn normalize_grant_path(path: &str) -> String {
    let normalized = crate::normalize_path(path.trim()).replace('\\', "/");
    let trimmed = normalized.trim_end_matches('/');
    #[cfg(target_os = "windows")]
    {
        trimmed.to_ascii_lowercase()
    }
    #[cfg(not(target_os = "windows"))]
    {
        trimmed.to_string()
    }
}

async fn prepare_confirm_intent(
    intent: &McpConfirmIntent,
) -> Result<(String, String, McpGrantKind), String> {
    match intent {
        McpConfirmIntent::CommitAndPush {
            project_path,
            message,
        } => {
            let trimmed_path = project_path.trim();
            if trimmed_path.is_empty() {
                return Err("project_path is required".to_string());
            }
            let trimmed_msg = message.trim();
            if trimmed_msg.is_empty() {
                return Err("message is required".to_string());
            }
            let display_path = crate::normalize_path(trimmed_path);
            let preview: String = trimmed_msg.chars().take(80).collect();
            let action = "提交并推送".to_string();
            let summary = format!(
                "将提交 {} 的全部改动并推送到远程：{}",
                display_path, preview
            );
            let grant = McpGrantKind::CommitAndPush {
                project_path: normalize_grant_path(trimmed_path),
                commit_remaining: true,
                push_remaining: true,
            };
            Ok((action, summary, grant))
        }
        McpConfirmIntent::Merge {
            project_path,
            sync_base_branch,
            target_branch,
            target_kind,
        } => {
            let trimmed_path = project_path.trim();
            if trimmed_path.is_empty() {
                return Err("project_path is required".to_string());
            }
            let sync_base = sync_base_branch.trim();
            let target = target_branch.trim();
            crate::utils::validate_git_ref_name(sync_base)?;
            crate::utils::validate_git_ref_name(target)?;

            let display_path = crate::normalize_path(trimmed_path);
            let probe_path = display_path.clone();
            let current_branch = tokio::task::spawn_blocking(move || {
                crate::git_ops::current_branch_for_merge(Path::new(&probe_path)).ok()
            })
            .await
            .ok()
            .flatten();

            if let Some(ref branch) = current_branch {
                crate::git_ops::validate_merge_source_branch(
                    Path::new(&display_path),
                    branch,
                    target,
                )?;
            }

            let action = match target_kind {
                MergeTargetKind::Test => "合并到测试分支".to_string(),
                MergeTargetKind::Uat => "合并到 UAT".to_string(),
                MergeTargetKind::Base => format!("合并到基线 {}", target),
            };
            let branch_text = current_branch.as_deref().unwrap_or("当前分支");
            let summary = format!(
                "将把 {} 的分支 {} 合并到 {}（合并前同步基线 {}）。",
                display_path, branch_text, target, sync_base
            );
            let grant = McpGrantKind::Merge {
                project_path: normalize_grant_path(trimmed_path),
                sync_base_branch: sync_base.to_string(),
                target_branch: target.to_string(),
                is_test_target: matches!(target_kind, MergeTargetKind::Test),
                sync_remaining: true,
                fetch_remaining: true,
                merge_remaining: true,
            };
            Ok((action, summary, grant))
        }
    }
}

pub async fn request_mcp_confirm(action: String, summary: String) -> Result<(), String> {
    let id = uuid::Uuid::new_v4().to_string();
    let (tx, rx) = oneshot::channel();
    confirms()
        .lock()
        .map_err(|e| e.to_string())?
        .insert(id.clone(), tx);
    let emitted = crate::state::with_app_handle(|app| {
        app.emit(
            "mcp-confirm-required",
            serde_json::json!({ "id": id, "action": action, "summary": summary }),
        )
    });
    if emitted.is_none() {
        confirms().lock().ok().and_then(|mut map| map.remove(&id));
        return Err("桌面端未打开，无法向用户确认".to_string());
    }
    match tokio::time::timeout(Duration::from_secs(120), rx).await {
        Ok(Ok(true)) => Ok(()),
        Ok(Ok(false)) | Ok(Err(_)) => Err("用户取消了这次操作".to_string()),
        Err(_) => {
            confirms().lock().ok().and_then(|mut map| map.remove(&id));
            Err("等待用户确认超时".to_string())
        }
    }
}

fn insert_grant(kind: McpGrantKind) -> String {
    let token = uuid::Uuid::new_v4().to_string();
    let mut map = grants()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    prune_expired_grants(&mut map);
    map.insert(
        token.clone(),
        McpApprovalGrant {
            expires_at: Instant::now() + MCP_APPROVAL_TTL,
            kind,
        },
    );
    token
}

pub async fn request_mcp_confirm_intent(intent: McpConfirmIntent) -> Result<String, String> {
    let (action, summary, grant_kind) = prepare_confirm_intent(&intent).await?;
    request_mcp_confirm(action, summary).await?;
    Ok(insert_grant(grant_kind))
}

pub fn consume_mcp_approval_step(token: &str, step: &McpApprovalStep) -> Result<(), String> {
    let mut map = grants()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    prune_expired_grants(&mut map);

    let Some(grant) = map.get_mut(token) else {
        return Err("审批令牌无效或已过期，请重新确认".to_string());
    };

    let matched = match (&mut grant.kind, step) {
        (
            McpGrantKind::CommitAndPush {
                project_path: grant_path,
                commit_remaining,
                ..
            },
            McpApprovalStep::CommitAll { project_path },
        ) if *commit_remaining && normalize_grant_path(project_path) == *grant_path => {
            *commit_remaining = false;
            true
        }
        (
            McpGrantKind::CommitAndPush {
                project_path: grant_path,
                push_remaining,
                ..
            },
            McpApprovalStep::PushToRemote { project_path },
        ) if *push_remaining && normalize_grant_path(project_path) == *grant_path => {
            *push_remaining = false;
            true
        }
        (
            McpGrantKind::Merge {
                project_path: grant_path,
                sync_base_branch,
                sync_remaining,
                ..
            },
            McpApprovalStep::SyncWithBase {
                project_path,
                base_branch,
            },
        ) if *sync_remaining
            && normalize_grant_path(project_path) == *grant_path
            && base_branch.trim() == sync_base_branch =>
        {
            *sync_remaining = false;
            true
        }
        (
            McpGrantKind::Merge {
                project_path: grant_path,
                fetch_remaining,
                ..
            },
            McpApprovalStep::FetchRemote { project_path },
        ) if *fetch_remaining && normalize_grant_path(project_path) == *grant_path => {
            *fetch_remaining = false;
            true
        }
        (
            McpGrantKind::Merge {
                project_path: grant_path,
                target_branch: grant_target,
                is_test_target: grant_is_test,
                sync_remaining,
                fetch_remaining,
                merge_remaining,
                ..
            },
            McpApprovalStep::MergeTarget {
                project_path,
                target_branch,
                is_test_target,
            },
        ) if *merge_remaining
            && normalize_grant_path(project_path) == *grant_path
            && target_branch.trim() == grant_target
            && *is_test_target == *grant_is_test =>
        {
            // MergeTarget is the terminal step of the merge flow; mark any skipped
            // optional steps (e.g. FetchRemote when sync_base == target) exhausted.
            *sync_remaining = false;
            *fetch_remaining = false;
            *merge_remaining = false;
            true
        }
        _ => false,
    };

    if grant.kind.is_exhausted() {
        map.remove(token);
    }

    if matched {
        Ok(())
    } else {
        Err("审批令牌不适用于当前操作或步骤已被使用".to_string())
    }
}

/// Require either a valid single-use step from a short-lived scoped grant or a fresh
/// interactive desktop confirmation (when no token header was supplied).
pub async fn ensure_mcp_step_confirmed(
    token: Option<&str>,
    step: McpApprovalStep,
    action: String,
    summary: String,
) -> Result<(), McpConfirmError> {
    if let Some(tok) = token.map(str::trim).filter(|s| !s.is_empty()) {
        return consume_mcp_approval_step(tok, &step).map_err(McpConfirmError::Forbidden);
    }
    request_mcp_confirm(action, summary)
        .await
        .map_err(McpConfirmError::ConfirmFailed)
}

#[cfg(test)]
pub(crate) async fn insert_test_grant_for_intent(
    intent: McpConfirmIntent,
) -> Result<String, String> {
    let (_, _, grant_kind) = prepare_confirm_intent(&intent).await?;
    Ok(insert_grant(grant_kind))
}

#[cfg(test)]
pub(crate) fn clear_test_grants() {
    grants()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clear();
}

#[cfg(test)]
mod tests {
    use super::*;
    use serial_test::serial;

    #[test]
    fn intent_deserialization_rejects_arbitrary_action_and_summary() {
        let raw = serde_json::json!({
            "action": "任意标题",
            "summary": "伪造摘要"
        });
        assert!(serde_json::from_value::<McpConfirmIntent>(raw).is_err());

        let extra = serde_json::json!({
            "intent": "commit_and_push",
            "project_path": "/ws/api",
            "message": "feat: test",
            "action": "spoof"
        });
        assert!(serde_json::from_value::<McpConfirmIntent>(extra).is_err());
    }

    #[tokio::test]
    async fn prepare_confirm_intent_validates_refs_and_renders_server_side_text() {
        let bad_ref = McpConfirmIntent::Merge {
            project_path: "/ws/api".to_string(),
            sync_base_branch: "--upload-pack=evil".to_string(),
            target_branch: "test".to_string(),
            target_kind: MergeTargetKind::Test,
        };
        assert!(prepare_confirm_intent(&bad_ref).await.is_err());

        let valid_merge = McpConfirmIntent::Merge {
            project_path: "/ws/api/".to_string(),
            sync_base_branch: "uat".to_string(),
            target_branch: "test".to_string(),
            target_kind: MergeTargetKind::Test,
        };
        let (action, summary, _) = prepare_confirm_intent(&valid_merge).await.unwrap();
        assert_eq!(action, "合并到测试分支");
        assert!(summary.contains("/ws/api/"));
        assert!(summary.contains("合并到 test"));
        assert!(summary.contains("同步基线 uat"));

        let valid_commit = McpConfirmIntent::CommitAndPush {
            project_path: "/ws/api".to_string(),
            message: "feat: add guard".to_string(),
        };
        let (action, summary, _) = prepare_confirm_intent(&valid_commit).await.unwrap();
        assert_eq!(action, "提交并推送");
        assert!(summary.contains("/ws/api"));
        assert!(summary.contains("feat: add guard"));
    }

    #[serial]
    #[test]
    fn commit_and_push_grant_is_scoped_single_use_per_step_and_prunes_expired() {
        grants().lock().unwrap().clear();

        let token = insert_grant(McpGrantKind::CommitAndPush {
            project_path: normalize_grant_path("/ws/projects/api"),
            commit_remaining: true,
            push_remaining: true,
        });
        let expired_token = "expired-grant".to_string();
        grants().lock().unwrap().insert(
            expired_token.clone(),
            McpApprovalGrant {
                expires_at: Instant::now() - Duration::from_secs(1),
                kind: McpGrantKind::CommitAndPush {
                    project_path: normalize_grant_path("/ws/projects/api"),
                    commit_remaining: true,
                    push_remaining: true,
                },
            },
        );

        // Wrong path or wrong operation must be rejected
        assert!(consume_mcp_approval_step(
            &token,
            &McpApprovalStep::CommitAll {
                project_path: "/ws/projects/other".to_string(),
            }
        )
        .is_err());
        assert!(consume_mcp_approval_step(
            &token,
            &McpApprovalStep::MergeTarget {
                project_path: "/ws/projects/api".to_string(),
                target_branch: "main".to_string(),
                is_test_target: false,
            }
        )
        .is_err());
        assert!(consume_mcp_approval_step(
            &expired_token,
            &McpApprovalStep::CommitAll {
                project_path: "/ws/projects/api".to_string(),
            }
        )
        .is_err());

        // CommitAll succeeds once (with trailing slash normalization), then replay fails
        assert!(consume_mcp_approval_step(
            &token,
            &McpApprovalStep::CommitAll {
                project_path: "/ws/projects/api/".to_string(),
            }
        )
        .is_ok());
        assert!(consume_mcp_approval_step(
            &token,
            &McpApprovalStep::CommitAll {
                project_path: "/ws/projects/api".to_string(),
            }
        )
        .is_err());

        // PushToRemote succeeds once, then grant is exhausted and removed
        assert!(consume_mcp_approval_step(
            &token,
            &McpApprovalStep::PushToRemote {
                project_path: "/ws/projects/api".to_string(),
            }
        )
        .is_ok());
        assert!(consume_mcp_approval_step(
            &token,
            &McpApprovalStep::PushToRemote {
                project_path: "/ws/projects/api".to_string(),
            }
        )
        .is_err());
        assert!(grants().lock().unwrap().is_empty());
    }

    #[serial]
    #[tokio::test]
    async fn merge_grant_enforces_exact_branches_target_kind_and_single_use_steps() {
        grants().lock().unwrap().clear();

        let token = insert_grant(McpGrantKind::Merge {
            project_path: normalize_grant_path("/ws/projects/api"),
            sync_base_branch: "uat".to_string(),
            target_branch: "test".to_string(),
            is_test_target: true,
            sync_remaining: true,
            fetch_remaining: true,
            merge_remaining: true,
        });

        // Wrong base branch or wrong target kind rejected
        assert!(consume_mcp_approval_step(
            &token,
            &McpApprovalStep::SyncWithBase {
                project_path: "/ws/projects/api".to_string(),
                base_branch: "main".to_string(),
            }
        )
        .is_err());
        assert!(consume_mcp_approval_step(
            &token,
            &McpApprovalStep::MergeTarget {
                project_path: "/ws/projects/api".to_string(),
                target_branch: "test".to_string(),
                is_test_target: false,
            }
        )
        .is_err());

        assert!(ensure_mcp_step_confirmed(
            Some(&token),
            McpApprovalStep::SyncWithBase {
                project_path: "/ws/projects/api".to_string(),
                base_branch: "uat".to_string(),
            },
            String::new(),
            String::new(),
        )
        .await
        .is_ok());
        assert!(ensure_mcp_step_confirmed(
            Some(&token),
            McpApprovalStep::FetchRemote {
                project_path: "/ws/projects/api".to_string(),
            },
            String::new(),
            String::new(),
        )
        .await
        .is_ok());
        assert!(ensure_mcp_step_confirmed(
            Some(&token),
            McpApprovalStep::MergeTarget {
                project_path: "/ws/projects/api".to_string(),
                target_branch: "test".to_string(),
                is_test_target: true,
            },
            String::new(),
            String::new(),
        )
        .await
        .is_ok());

        // Replaying any step fails
        assert!(ensure_mcp_step_confirmed(
            Some(&token),
            McpApprovalStep::MergeTarget {
                project_path: "/ws/projects/api".to_string(),
                target_branch: "test".to_string(),
                is_test_target: true,
            },
            String::new(),
            String::new(),
        )
        .await
        .is_err());
    }
}

#[tauri::command]
pub fn resolve_mcp_confirm(id: String, approved: bool) -> Result<(), String> {
    let tx = confirms()
        .lock()
        .map_err(|e| e.to_string())?
        .remove(&id)
        .ok_or_else(|| "确认请求已失效".to_string())?;
    tx.send(approved).map_err(|_| "确认请求已失效".to_string())
}
const SERVER_NAME: &str = "worktree-manager";

#[derive(Serialize)]
pub struct McpSettings {
    pub capability_level: String,
    pub http_port: u16,
    pub claude_installed: bool,
    pub claude_desktop_installed: bool,
    pub cursor_installed: bool,
    pub codex_installed: bool,
    pub claude_code_path: String,
    pub claude_desktop_path: String,
    pub cursor_path: String,
    pub codex_path: String,
}

fn home_dir() -> Result<PathBuf, String> {
    dirs::home_dir().ok_or_else(|| "home directory not found".to_string())
}

pub fn normalize_capability(level: &str) -> Option<&'static str> {
    match level {
        "read" | "core" | "details" => Some("read"),
        "operate" | "advanced" => Some("operate"),
        _ => None,
    }
}

fn server_entry() -> serde_json::Value {
    serde_json::json!({
        "command": "npx",
        "args": ["-y", "@worktree-manager/mcp", "start"]
    })
}

fn read_json(path: &Path) -> serde_json::Value {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .filter(|value: &serde_json::Value| value.is_object())
        .unwrap_or_else(|| serde_json::json!({}))
}

fn has_json_server(path: &Path) -> bool {
    read_json(path)
        .get("mcpServers")
        .and_then(|servers| servers.get(SERVER_NAME))
        .is_some()
}

fn write_json_server(path: &Path) -> Result<(), String> {
    let mut root = read_json(path);
    let servers = root
        .as_object_mut()
        .ok_or_else(|| "MCP config is not an object".to_string())?
        .entry("mcpServers")
        .or_insert_with(|| serde_json::json!({}));
    if !servers.is_object() {
        *servers = serde_json::json!({});
    }
    servers
        .as_object_mut()
        .ok_or_else(|| "mcpServers is not an object".to_string())?
        .insert(SERVER_NAME.to_string(), server_entry());
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let text = serde_json::to_string_pretty(&root).map_err(|error| error.to_string())?;
    std::fs::write(path, text).map_err(|error| error.to_string())
}

fn codex_block() -> String {
    "[mcp_servers.worktree-manager]\ncommand = \"npx\"\nargs = [\"-y\", \"@worktree-manager/mcp\", \"start\"]\n".to_string()
}

fn replace_codex_block(text: &str, block: &str) -> String {
    let header = "[mcp_servers.worktree-manager]";
    let Some(start) = text.find(header) else {
        return if text.trim().is_empty() {
            block.to_string()
        } else {
            format!("{}\n\n{}", text.trim_end(), block)
        };
    };
    let rest = &text[start + header.len()..];
    let end = rest
        .find("\n[")
        .map(|index| start + header.len() + index)
        .unwrap_or(text.len());
    format!(
        "{}{}\n{}",
        &text[..start],
        block.trim_end(),
        text[end..].trim_start_matches('\n')
    )
}

fn write_codex(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    std::fs::write(path, replace_codex_block(&existing, &codex_block()))
        .map_err(|error| error.to_string())
}

pub fn sync_installed_client_configs() -> Result<(), String> {
    let home = home_dir()?;
    for path in [
        home.join(".claude.json"),
        claude_desktop_config_path(&home),
        home.join(".cursor").join("mcp.json"),
    ] {
        if has_json_server(&path) {
            write_json_server(&path)?;
        }
    }
    let codex = home.join(".codex").join("config.toml");
    if std::fs::read_to_string(&codex)
        .unwrap_or_default()
        .contains("[mcp_servers.worktree-manager]")
    {
        write_codex(&codex)?;
    }
    Ok(())
}

fn claude_desktop_config_path(home: &Path) -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| home.join(".config"))
        .join("Claude")
        .join("claude_desktop_config.json")
}

#[tauri::command]
pub fn get_mcp_settings() -> Result<McpSettings, String> {
    let home = home_dir()?;
    let claude_code_path = home.join(".claude.json");
    let claude_desktop_path = claude_desktop_config_path(&home);
    let cursor_path = home.join(".cursor").join("mcp.json");
    let codex_path = home.join(".codex").join("config.toml");
    let level = load_mcp_config()
        .and_then(|config| normalize_capability(&config.capability_level))
        .unwrap_or("read")
        .to_string();
    Ok(McpSettings {
        capability_level: level,
        http_port: crate::http_server::configured_mcp_port(),
        claude_installed: has_json_server(&claude_code_path),
        claude_desktop_installed: has_json_server(&claude_desktop_path),
        cursor_installed: has_json_server(&cursor_path),
        codex_installed: std::fs::read_to_string(&codex_path)
            .unwrap_or_default()
            .contains("[mcp_servers.worktree-manager]"),
        claude_code_path: claude_code_path.display().to_string(),
        claude_desktop_path: claude_desktop_path.display().to_string(),
        cursor_path: cursor_path.display().to_string(),
        codex_path: codex_path.display().to_string(),
    })
}

#[tauri::command]
pub fn set_mcp_capability(capability_level: String) -> Result<(), String> {
    let level = normalize_capability(&capability_level)
        .ok_or_else(|| "Invalid capability level".to_string())?;
    let mut config = load_mcp_config().unwrap_or(McpConfig {
        version: env!("CARGO_PKG_VERSION").to_string(),
        http_port: crate::http_server::configured_mcp_port(),
        installed_at: chrono::Utc::now().to_rfc3339(),
        capability_level: "read".to_string(),
        auth_token: crate::http_server::generate_mcp_auth_token(),
    });
    config.capability_level = level.to_string();
    save_mcp_config(&config)
}

#[tauri::command]
pub async fn set_mcp_port(port: u16) -> Result<(), String> {
    crate::http_server::set_mcp_listening_port(port).await?;
    sync_installed_client_configs()
}

#[tauri::command]
pub fn install_mcp_client(client: String) -> Result<String, String> {
    let home = home_dir()?;
    match client.as_str() {
        "claude" | "claude-code" => {
            let path = home.join(".claude.json");
            write_json_server(&path)?;
            Ok(path.display().to_string())
        }
        "claude-desktop" => {
            let path = claude_desktop_config_path(&home);
            write_json_server(&path)?;
            Ok(path.display().to_string())
        }
        "cursor" => {
            let path = home.join(".cursor").join("mcp.json");
            write_json_server(&path)?;
            Ok(path.display().to_string())
        }
        "codex" => {
            let path = home.join(".codex").join("config.toml");
            write_codex(&path)?;
            Ok(path.display().to_string())
        }
        _ => Err("Unknown MCP client".to_string()),
    }
}
