use axum::{
    extract::{Json, Request},
    http::{header, HeaderMap, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    routing::post,
    Router,
};
use serde_json::Value;
use tower_http::limit::RequestBodyLimitLayer;

use super::{
    get_param, h_check_worktree_status, h_commit_all, h_fetch_project_remote,
    h_get_branch_diff_stats, h_get_changed_files, h_get_current_workspace,
    h_get_main_workspace_status, h_get_remote_branches, h_list_workspaces, h_list_worktrees,
    h_mcp_archive_worktree, h_mcp_delete_archived_worktree, h_mcp_restore_worktree,
    h_merge_to_test_branch, h_pull_current_branch, h_push_to_remote, h_request_mcp_confirm,
    h_switch_workspace, h_sync_with_base_branch,
    middleware::{security_headers_middleware, session_id},
    normalize_path, result_json, result_ok,
    routing::h_mcp_config,
};
use crate::commands::mcp::{McpApprovalStep, McpConfirmError};

const MCP_APPROVAL_HEADER: &str = "x-wtm-mcp-approval";
const MCP_TOKEN_HEADER: &str = "x-mcp-token";

fn approval_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(MCP_APPROVAL_HEADER)
        .and_then(|value| value.to_str().ok())
}

fn step_confirm_error_response(err: McpConfirmError) -> Response {
    match err {
        McpConfirmError::Forbidden(msg) => (StatusCode::FORBIDDEN, msg).into_response(),
        McpConfirmError::ConfirmFailed(msg) => (StatusCode::BAD_REQUEST, msg).into_response(),
    }
}

#[allow(deprecated)]
fn constant_time_token_matches(provided: &[u8], expected: &[u8]) -> bool {
    ring::constant_time::verify_slices_are_equal(provided, expected).is_ok()
}

fn is_mcp_read_route(path: &str) -> bool {
    matches!(
        path,
        "/api/mcp/config"
            | "/api/list_workspaces"
            | "/api/get_current_workspace"
            | "/api/list_worktrees"
            | "/api/get_main_workspace_status"
            | "/api/check_worktree_status"
            | "/api/get_branch_diff_stats"
            | "/api/get_changed_files"
            | "/api/get_remote_branches"
    )
}

fn is_loopback_host_header(host: &str) -> bool {
    let host = host.trim();
    if host.is_empty() {
        return false;
    }

    // Handle bracketed IPv6 host `[::1]` or `[::1]:port`
    if let Some(rest) = host.strip_prefix("[::1]") {
        return rest.is_empty()
            || rest
                .strip_prefix(':')
                .is_some_and(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
    }

    let (hostname, port_opt) = match host.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') => (h, Some(p)),
        _ => (host, None),
    };

    if let Some(port) = port_opt {
        if port.is_empty() || !port.chars().all(|c| c.is_ascii_digit()) {
            return false;
        }
    }

    hostname.eq_ignore_ascii_case("localhost") || hostname == "127.0.0.1"
}

/// Guard middleware for the always-on local MCP HTTP server (`127.0.0.1:<port>`).
///
/// Defends against:
/// - DNS Rebinding (strict loopback `Host` header check)
/// - Browser cross-origin CSRF / fetch (rejects `Origin`, `Referer`, `Sec-Fetch-Site`,
///   and requires `application/json` on `POST`)
///
/// Read/query operations remain frictionless for local MCP clients; every mutating endpoint
/// (including merge_to_test, commit/push/pull/fetch/sync/switch and create/delete/archive/
/// restore/deploy) enforces an interactive desktop confirmation on the server side.
pub(super) async fn mcp_guard_middleware(request: Request, next: Next) -> Response {
    let headers = request.headers();

    // 1. Strict Host header check (prevents DNS rebinding from evil.com -> 127.0.0.1)
    let host_ok = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .is_some_and(is_loopback_host_header);
    if !host_ok {
        return (StatusCode::FORBIDDEN, "Invalid Host header").into_response();
    }

    // 2. Reject browser-originated requests (MCP transport is Node axios, never sends these)
    if headers.contains_key(header::ORIGIN)
        || headers.contains_key(header::REFERER)
        || headers.contains_key("sec-fetch-site")
    {
        return (StatusCode::FORBIDDEN, "Browser requests are not allowed").into_response();
    }

    // 3. Require JSON Content-Type on POST (blocks simple-request CSRF even if headers stripped)
    if request.method() == Method::POST {
        let is_json = headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| {
                ct.split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .eq_ignore_ascii_case("application/json")
            });
        if !is_json {
            return (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "Content-Type must be application/json",
            )
                .into_response();
        }
    }

    // 4. Require shared auth_token via X-Mcp-Token (constant-time verification)
    let config = super::load_mcp_config();
    let expected_token = config.as_ref().map(|c| c.auth_token.as_str()).unwrap_or("");
    let provided_token = headers
        .get(MCP_TOKEN_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if expected_token.trim().is_empty()
        || provided_token.is_empty()
        || !constant_time_token_matches(provided_token.as_bytes(), expected_token.as_bytes())
    {
        return (StatusCode::UNAUTHORIZED, "Invalid or missing X-Mcp-Token").into_response();
    }

    // 5. Enforce capability_level server-side (fail closed to "read")
    let capability = config
        .as_ref()
        .and_then(|c| crate::commands::mcp::normalize_capability(&c.capability_level))
        .unwrap_or("read");
    if !is_mcp_read_route(request.uri().path()) && capability != "operate" {
        return (
            StatusCode::FORBIDDEN,
            "MCP capability level 'read' does not allow mutating operations",
        )
            .into_response();
    }

    next.run(request).await
}

async fn h_mcp_create_worktree(headers: HeaderMap, Json(args): Json<Value>) -> Response {
    let raw_req = args.get("request").cloned().unwrap_or(args);
    let request: crate::CreateWorktreeRequest = match serde_json::from_value(raw_req) {
        Ok(r) => r,
        Err(e) => {
            return (StatusCode::BAD_REQUEST, format!("Invalid request: {}", e)).into_response()
        }
    };

    let summary = format!(
        "将创建需求工作区 {}（包含 {} 个项目）。",
        request.name,
        request.projects.len()
    );
    if let Err(error) =
        crate::commands::mcp::request_mcp_confirm("创建需求工作区".to_string(), summary).await
    {
        return (StatusCode::BAD_REQUEST, error).into_response();
    }

    let sid = session_id(&headers);
    result_json(crate::create_worktree_impl(&sid, request))
}

async fn h_mcp_create_workspace(Json(args): Json<Value>) -> Response {
    let name = args["name"].as_str().unwrap_or("").trim().to_string();
    let path = args["path"].as_str().unwrap_or("").trim().to_string();
    if name.is_empty() || path.is_empty() {
        return (StatusCode::BAD_REQUEST, "name and path are required").into_response();
    }

    let summary = format!("将创建工作区 {}（路径：{}）。", name, path);
    if let Err(error) =
        crate::commands::mcp::request_mcp_confirm("创建工作区".to_string(), summary).await
    {
        return (StatusCode::BAD_REQUEST, error).into_response();
    }

    result_ok(crate::create_workspace_internal(&name, &path))
}

async fn h_mcp_remove_workspace(Json(args): Json<Value>) -> Response {
    let path = args["path"].as_str().unwrap_or("").trim().to_string();
    if path.is_empty() {
        return (StatusCode::BAD_REQUEST, "path is required").into_response();
    }

    let summary = format!("将从应用中移除工作区 {}。这不删除磁盘上的仓库。", path);
    if let Err(error) =
        crate::commands::mcp::request_mcp_confirm("移除工作区".to_string(), summary).await
    {
        return (StatusCode::BAD_REQUEST, error).into_response();
    }

    result_ok(crate::remove_workspace_internal(&path))
}
async fn h_mcp_deploy_to_main(headers: HeaderMap, Json(args): Json<Value>) -> Response {
    let worktree_name = get_param(&args, "worktree_name").trim().to_string();
    if worktree_name.is_empty() {
        return (StatusCode::BAD_REQUEST, "worktree_name is required").into_response();
    }

    let summary = format!("将把需求工作区 {} 部署到主工作区。", worktree_name);
    if let Err(error) =
        crate::commands::mcp::request_mcp_confirm("部署到主工作区".to_string(), summary).await
    {
        return (StatusCode::BAD_REQUEST, error).into_response();
    }

    let sid = session_id(&headers);
    result_json(crate::deploy_to_main_impl(&sid, worktree_name))
}

async fn h_mcp_merge_to_base_branch(headers: HeaderMap, Json(args): Json<Value>) -> Response {
    let path = args["path"].as_str().unwrap_or("").trim().to_string();
    let base_branch = get_param(&args, "base_branch").trim().to_string();
    if path.is_empty() || base_branch.is_empty() {
        return (StatusCode::BAD_REQUEST, "path and base_branch are required").into_response();
    }
    if let Err(error) = crate::utils::validate_git_ref_name(&base_branch) {
        return (StatusCode::BAD_REQUEST, error).into_response();
    }

    let normalized = normalize_path(&path);
    let branch_probe_path = normalized.clone();
    let current_branch = tokio::task::spawn_blocking(move || {
        crate::git_ops::current_branch_for_merge(std::path::Path::new(&branch_probe_path)).ok()
    })
    .await
    .ok()
    .flatten();

    if let Some(ref branch) = current_branch {
        if let Err(error) = crate::git_ops::validate_merge_source_branch(
            std::path::Path::new(&normalized),
            branch,
            &base_branch,
        ) {
            return (StatusCode::BAD_REQUEST, error).into_response();
        }
    }

    let title = if base_branch.eq_ignore_ascii_case("uat") {
        "合并到 UAT"
    } else {
        "合并到基线"
    };
    let summary = match current_branch {
        Some(branch) => format!(
            "将把 {} 的分支 {} 合并到 {}。",
            normalized, branch, base_branch
        ),
        None => format!("将把 {} 的当前分支合并到 {}。", normalized, base_branch),
    };
    if let Err(error) = crate::commands::mcp::ensure_mcp_step_confirmed(
        approval_token(&headers),
        McpApprovalStep::MergeTarget {
            project_path: normalized.clone(),
            target_branch: base_branch.clone(),
            is_test_target: false,
        },
        title.to_string(),
        summary,
    )
    .await
    {
        return step_confirm_error_response(error);
    }

    let result = tokio::task::spawn_blocking(move || {
        crate::git_ops::merge_to_base_branch(std::path::Path::new(&normalized), &base_branch)
    })
    .await
    .map_err(|e| format!("Task join error: {}", e))
    .and_then(|r| r);
    result_json(result)
}

async fn h_mcp_switch_branch(Json(args): Json<Value>) -> Response {
    let request: crate::SwitchBranchRequest = if let Some(nested) = args.get("request") {
        match serde_json::from_value(nested.clone()) {
            Ok(r) => r,
            Err(e) => {
                return (StatusCode::BAD_REQUEST, format!("Invalid request: {}", e)).into_response()
            }
        }
    } else {
        let project_path = args
            .get("project_path")
            .or_else(|| args.get("projectPath"))
            .or_else(|| args.get("path"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let branch = args
            .get("branch")
            .or_else(|| args.get("branch_name"))
            .or_else(|| args.get("branchName"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if project_path.is_empty() || branch.is_empty() {
            return (
                StatusCode::BAD_REQUEST,
                "Invalid request: project_path and branch are required",
            )
                .into_response();
        }
        crate::SwitchBranchRequest {
            project_path,
            branch,
        }
    };
    if let Err(error) = crate::utils::validate_git_ref_name(&request.branch) {
        return (StatusCode::BAD_REQUEST, error).into_response();
    }
    let summary = format!(
        "将把 {} 切换到分支 {}。",
        request.project_path, request.branch
    );
    if let Err(error) =
        crate::commands::mcp::request_mcp_confirm("切换分支".to_string(), summary).await
    {
        return (StatusCode::BAD_REQUEST, error).into_response();
    }
    let result = tokio::task::spawn_blocking(move || crate::switch_branch_internal(&request))
        .await
        .map_err(|e| format!("Task join error: {}", e))
        .and_then(|r| r);
    result_ok(result)
}

async fn h_mcp_switch_workspace(headers: HeaderMap, Json(args): Json<Value>) -> Response {
    let path = args["path"].as_str().unwrap_or("").trim().to_string();
    if path.is_empty() {
        return (StatusCode::BAD_REQUEST, "path is required").into_response();
    }
    let summary = format!("将把当前工作区切换到 {}。", path);
    if let Err(error) =
        crate::commands::mcp::request_mcp_confirm("切换工作区".to_string(), summary).await
    {
        return (StatusCode::BAD_REQUEST, error).into_response();
    }
    h_switch_workspace(headers, Json(args)).await
}

async fn h_mcp_commit_all(headers: HeaderMap, Json(args): Json<Value>) -> Response {
    let path = args["path"].as_str().unwrap_or("").trim().to_string();
    let message = args["message"].as_str().unwrap_or("").trim().to_string();
    if path.is_empty() || message.is_empty() {
        return (StatusCode::BAD_REQUEST, "path and message are required").into_response();
    }
    let normalized = normalize_path(&path);
    let preview: String = message.chars().take(80).collect();
    let summary = format!("将提交 {} 的全部改动：{}", normalized, preview);
    if let Err(error) = crate::commands::mcp::ensure_mcp_step_confirmed(
        approval_token(&headers),
        McpApprovalStep::CommitAll {
            project_path: normalized,
        },
        "提交代码".to_string(),
        summary,
    )
    .await
    {
        return step_confirm_error_response(error);
    }
    h_commit_all(Json(args)).await
}

async fn h_mcp_push_to_remote(headers: HeaderMap, Json(args): Json<Value>) -> Response {
    let path = args["path"].as_str().unwrap_or("").trim().to_string();
    if path.is_empty() {
        return (StatusCode::BAD_REQUEST, "path is required").into_response();
    }
    let normalized = normalize_path(&path);
    let summary = format!("将推送 {} 的当前分支到远程。", normalized);
    if let Err(error) = crate::commands::mcp::ensure_mcp_step_confirmed(
        approval_token(&headers),
        McpApprovalStep::PushToRemote {
            project_path: normalized,
        },
        "推送代码".to_string(),
        summary,
    )
    .await
    {
        return step_confirm_error_response(error);
    }
    h_push_to_remote(Json(args)).await
}

async fn h_mcp_fetch_project_remote(headers: HeaderMap, Json(args): Json<Value>) -> Response {
    let path = args["path"].as_str().unwrap_or("").trim().to_string();
    if path.is_empty() {
        return (StatusCode::BAD_REQUEST, "path is required").into_response();
    }
    let normalized = normalize_path(&path);
    let summary = format!("将从远程获取 {} 的更新。", normalized);
    if let Err(error) = crate::commands::mcp::ensure_mcp_step_confirmed(
        approval_token(&headers),
        McpApprovalStep::FetchRemote {
            project_path: normalized,
        },
        "获取远程更新".to_string(),
        summary,
    )
    .await
    {
        return step_confirm_error_response(error);
    }
    h_fetch_project_remote(Json(args)).await
}

async fn h_mcp_pull_current_branch(Json(args): Json<Value>) -> Response {
    let path = args["path"].as_str().unwrap_or("").trim().to_string();
    if path.is_empty() {
        return (StatusCode::BAD_REQUEST, "path is required").into_response();
    }
    let summary = format!("将拉取 {} 的当前分支。", path);
    if let Err(error) =
        crate::commands::mcp::request_mcp_confirm("拉取当前分支".to_string(), summary).await
    {
        return (StatusCode::BAD_REQUEST, error).into_response();
    }
    h_pull_current_branch(Json(args)).await
}

async fn h_mcp_sync_with_base_branch(headers: HeaderMap, Json(args): Json<Value>) -> Response {
    let path = args["path"].as_str().unwrap_or("").trim().to_string();
    let base_branch = get_param(&args, "base_branch").trim().to_string();
    if path.is_empty() || base_branch.is_empty() {
        return (StatusCode::BAD_REQUEST, "path and base_branch are required").into_response();
    }
    if let Err(error) = crate::utils::validate_git_ref_name(&base_branch) {
        return (StatusCode::BAD_REQUEST, error).into_response();
    }
    let normalized = normalize_path(&path);
    let summary = format!("将把 {} 的 {} 同步到当前分支。", normalized, base_branch);
    if let Err(error) = crate::commands::mcp::ensure_mcp_step_confirmed(
        approval_token(&headers),
        McpApprovalStep::SyncWithBase {
            project_path: normalized,
            base_branch,
        },
        "同步基线分支".to_string(),
        summary,
    )
    .await
    {
        return step_confirm_error_response(error);
    }
    h_sync_with_base_branch(Json(args)).await
}

async fn h_mcp_merge_to_test_branch(headers: HeaderMap, Json(args): Json<Value>) -> Response {
    let path = args["path"].as_str().unwrap_or("").trim().to_string();
    let test_branch = get_param(&args, "test_branch").trim().to_string();
    if path.is_empty() || test_branch.is_empty() {
        return (StatusCode::BAD_REQUEST, "path and test_branch are required").into_response();
    }
    if let Err(error) = crate::utils::validate_git_ref_name(&test_branch) {
        return (StatusCode::BAD_REQUEST, error).into_response();
    }
    let normalized = normalize_path(&path);
    let branch_probe_path = normalized.clone();
    let current_branch = tokio::task::spawn_blocking(move || {
        crate::git_ops::current_branch_for_merge(std::path::Path::new(&branch_probe_path)).ok()
    })
    .await
    .ok()
    .flatten();
    if let Some(ref branch) = current_branch {
        if let Err(error) = crate::git_ops::validate_merge_source_branch(
            std::path::Path::new(&normalized),
            branch,
            &test_branch,
        ) {
            return (StatusCode::BAD_REQUEST, error).into_response();
        }
    }
    let summary = match current_branch {
        Some(branch) => format!(
            "将把 {} 的分支 {} 合并到测试分支 {}。",
            normalized, branch, test_branch
        ),
        None => format!(
            "将把 {} 的当前分支合并到测试分支 {}。",
            normalized, test_branch
        ),
    };
    if let Err(error) = crate::commands::mcp::ensure_mcp_step_confirmed(
        approval_token(&headers),
        McpApprovalStep::MergeTarget {
            project_path: normalized.clone(),
            target_branch: test_branch.clone(),
            is_test_target: true,
        },
        "合并到测试分支".to_string(),
        summary,
    )
    .await
    {
        return step_confirm_error_response(error);
    }
    h_merge_to_test_branch(Json(args)).await
}

/// Minimal router exposed exclusively on `127.0.0.1:<mcp_port>` for `@worktree-manager/mcp`.
///
/// Intentionally omits all PTY/shell, sharing/tunnel control, credential getters/setters,
/// cloud/vault, system-exec (`open_in_*`), MCP config mutation, and WebSocket routes.
/// Read/query endpoints remain frictionless (once authenticated with X-Mcp-Token);
/// when capability_level is "read", all mutating routes return 403 Forbidden. When
/// capability_level is "operate", single-step mutating routes always require fresh desktop
/// confirmation and multi-step routes require a scoped single-use-per-step approval grant
/// or fresh desktop confirmation.
pub(super) fn build_mcp_router() -> Router {
    Router::new()
        .route("/api/mcp/config", post(h_mcp_config))
        .route("/api/list_workspaces", post(h_list_workspaces))
        .route("/api/get_current_workspace", post(h_get_current_workspace))
        .route("/api/switch_workspace", post(h_mcp_switch_workspace))
        .route("/api/create_workspace", post(h_mcp_create_workspace))
        .route("/api/remove_workspace", post(h_mcp_remove_workspace))
        .route("/api/list_worktrees", post(h_list_worktrees))
        .route(
            "/api/get_main_workspace_status",
            post(h_get_main_workspace_status),
        )
        .route("/api/create_worktree", post(h_mcp_create_worktree))
        .route("/api/check_worktree_status", post(h_check_worktree_status))
        .route("/api/deploy_to_main", post(h_mcp_deploy_to_main))
        .route("/api/mcp/archive_worktree", post(h_mcp_archive_worktree))
        .route("/api/mcp/restore_worktree", post(h_mcp_restore_worktree))
        .route(
            "/api/mcp/delete_archived_worktree",
            post(h_mcp_delete_archived_worktree),
        )
        .route("/api/mcp/request_confirm", post(h_request_mcp_confirm))
        .route("/api/get_branch_diff_stats", post(h_get_branch_diff_stats))
        .route("/api/get_changed_files", post(h_get_changed_files))
        .route("/api/get_remote_branches", post(h_get_remote_branches))
        .route("/api/commit_all", post(h_mcp_commit_all))
        .route("/api/push_to_remote", post(h_mcp_push_to_remote))
        .route("/api/switch_branch", post(h_mcp_switch_branch))
        .route(
            "/api/fetch_project_remote",
            post(h_mcp_fetch_project_remote),
        )
        .route("/api/pull_current_branch", post(h_mcp_pull_current_branch))
        .route(
            "/api/sync_with_base_branch",
            post(h_mcp_sync_with_base_branch),
        )
        .route(
            "/api/merge_to_test_branch",
            post(h_mcp_merge_to_test_branch),
        )
        .route(
            "/api/merge_to_base_branch",
            post(h_mcp_merge_to_base_branch),
        )
        .layer(axum::middleware::from_fn(mcp_guard_middleware))
        .layer(axum::middleware::from_fn(security_headers_middleware))
        .layer(RequestBodyLimitLayer::new(1024 * 1024))
}
