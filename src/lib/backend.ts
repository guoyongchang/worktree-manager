// Environment detection
import { getRouteToken, getRoutedApiBase } from './tunnelRoute';

export function getPlatform(): 'mac' | 'windows' | 'linux' {
  const ua = navigator.userAgent;
  if (/Mac|iPhone|iPad|iPod/i.test(ua)) return 'mac';
  if (/Win/i.test(ua)) return 'windows';
  return 'linux';
}

export const isTauri = (): boolean => {
  if (!('__TAURI_INTERNALS__' in window)) return false;
  // On iOS Tauri, the backend is an empty shell — force HTTP mode
  // so all commands go through the tunnel to the desktop backend.
  if (/iPhone|iPad|iPod/i.test(navigator.userAgent)) return false;
  return true;
};

export async function openLink(url: string): Promise<void> {
  if (isTauri()) {
    const { openUrl } = await import('@tauri-apps/plugin-opener');
    await openUrl(url);
  } else {
    window.open(url, '_blank');
  }
}

// ---------------------------------------------------------------------------
// Session management (browser mode)
// ---------------------------------------------------------------------------

/**
 * Get the current session ID.
 * Always reads from sessionStorage to avoid stale in-memory cache
 * (e.g., after HMR reload or race conditions with auth flow).
 */
export function getSessionId(): string {
  return sessionStorage.getItem('wm_session_id') || '';
}

/** Store the server-generated session ID (called after successful authentication). */
function setSessionId(sid: string): void {
  sessionStorage.setItem('wm_session_id', sid);
}

/** Clear the stored session ID (e.g., on session expiration). */
export function clearSessionId(): void {
  sessionStorage.removeItem('wm_session_id');
}

// ---------------------------------------------------------------------------
// HTTP base URL (browser mode)
// ---------------------------------------------------------------------------

/**
 * Get the path prefix when running behind a tunnel proxy (e.g., "/t/guo").
 * Returns empty string for direct access.
 */
function getBasePath(): string {
  const match = window.location.pathname.match(/^(\/t\/[^/]+)/);
  return match ? match[1] : '';
}

/** In dev mode Vite proxies /api to the Rust server; in prod the same origin serves both. */
function getApiBase(): string {
  return getRoutedApiBase() ?? `${getBasePath()}/api`;
}

function getCenterApiBase(): string {
  return `${getBasePath()}/api`;
}

// ---------------------------------------------------------------------------
// Core invoke adapter
// ---------------------------------------------------------------------------

// Commands that may legitimately take a long time (git clone, worktree create, etc.)
const LONG_RUNNING_COMMANDS = new Set([
  'create_worktree', 'archive_worktree', 'restore_worktree', 'delete_archived_worktree',
  'add_project_to_worktree', 'clone_project', 'deploy_to_main', 'start_sharing', 'start_ngrok_tunnel', 'start_wms_tunnel',
  'fetch_project_remote', 'sync_with_base_branch', 'sync_all_projects_to_base',
  'push_to_remote', 'pull_current_branch', 'push_sync_to_base_branch',
  'merge_to_test_branch', 'merge_to_base_branch', 'commit_all', 'switch_branch',
  'download_update_via_mirror',
]);
const GET_COMMANDS = new Set(['get_crash_report']);
const SCAN_COMMANDS = new Set(['list_worktrees', 'get_main_workspace_status']);
export const IPC_TIMEOUT_SECONDS_KEY = 'ipc_timeout_seconds';
export const DEFAULT_IPC_TIMEOUT_SECONDS = 60;
export const MIN_IPC_TIMEOUT_SECONDS = 30;
export const MAX_IPC_TIMEOUT_SECONDS = 3600;
const LONG_TIMEOUT_MS = 600_000; // 10 min floor for clone/create_worktree

function clampIpcTimeoutSeconds(value: number): number {
  return Math.min(MAX_IPC_TIMEOUT_SECONDS, Math.max(MIN_IPC_TIMEOUT_SECONDS, Math.round(value)));
}

export function readIpcTimeoutMs(): number {
  const raw = localStorage.getItem(IPC_TIMEOUT_SECONDS_KEY);
  if (raw == null) return DEFAULT_IPC_TIMEOUT_SECONDS * 1000;
  const n = Number(raw);
  if (!Number.isFinite(n)) return DEFAULT_IPC_TIMEOUT_SECONDS * 1000;
  if (n < MIN_IPC_TIMEOUT_SECONDS) {
    localStorage.setItem(IPC_TIMEOUT_SECONDS_KEY, String(DEFAULT_IPC_TIMEOUT_SECONDS));
    return DEFAULT_IPC_TIMEOUT_SECONDS * 1000;
  }
  return clampIpcTimeoutSeconds(n) * 1000;
}

export function readIpcTimeoutSeconds(): number {
  return Math.round(readIpcTimeoutMs() / 1000);
}

export function writeIpcTimeoutSeconds(seconds: number): number {
  const clamped = clampIpcTimeoutSeconds(seconds);
  localStorage.setItem(IPC_TIMEOUT_SECONDS_KEY, String(clamped));
  return clamped;
}

export function readLongCommandTimeoutMs(): number {
  return Math.max(LONG_TIMEOUT_MS, readIpcTimeoutMs());
}

export async function callBackend<T = unknown>(
  command: string,
  args?: Record<string, unknown>,
): Promise<T> {
  const t0 = performance.now();
  const QUIET_COMMANDS = new Set(['pty_read', 'pty_write']);
  const SOFT_FAIL_COMMANDS = new Set(['fetch_project_remote']);
  const timeoutMs = LONG_RUNNING_COMMANDS.has(command)
    ? readLongCommandTimeoutMs()
    : SCAN_COMMANDS.has(command)
      ? Math.max(readIpcTimeoutMs(), DEFAULT_IPC_TIMEOUT_SECONDS * 1000)
      : readIpcTimeoutMs();
  const logResult = (result: T) => {
    const elapsed = performance.now() - t0;
    const waitMs = command === 'pty_read' && typeof args?.waitMs === 'number' ? args.waitMs : 0;
    if (!QUIET_COMMANDS.has(command) || elapsed > waitMs + 150) {
      console.log(`[ipc] ${command}: ${elapsed.toFixed(1)}ms`);
    }
    return result;
  };
  const logError = (err: unknown) => {
    const elapsed = (performance.now() - t0).toFixed(1);
    if (SOFT_FAIL_COMMANDS.has(command)) {
      console.debug(`[ipc] ${command} failed (${elapsed}ms):`, err);
    } else {
      console.error(`[ipc] ${command} FAILED (${elapsed}ms):`, err);
    }
    throw err;
  };

  if (isTauri()) {
    const { invoke } = await import('@tauri-apps/api/core');
    const { getCurrentWindow } = await import('@tauri-apps/api/window');
    const windowLabel = getCurrentWindow().label || 'main';
    const payload = { ...(args ?? {}), windowLabel };
    const result = invoke<T>(command, payload);
    // Tauri IPC timeout guard: reject if backend doesn't respond
    let timerId: ReturnType<typeof setTimeout>;
    const timer = new Promise<never>((_, reject) => {
      timerId = setTimeout(() => reject(new Error(`[ipc] ${command} timed out after ${timeoutMs}ms`)), timeoutMs);
    });
    return Promise.race([result, timer]).then(logResult, logError).finally(() => clearTimeout(timerId));
  }

  const controller = new AbortController();
  const timerId = setTimeout(() => controller.abort(), timeoutMs);
  const useGet = GET_COMMANDS.has(command);
  const routeToken = getRouteToken();
  const res = await fetch(`${getApiBase()}/${command}`, {
    method: useGet ? 'GET' : 'POST',
    headers: {
      ...(useGet ? {} : { 'Content-Type': 'application/json' }),
      'X-Session-Id': getSessionId(),
      ...(routeToken ? { Authorization: `Bearer ${routeToken}` } : {}),
    },
    body: useGet ? undefined : JSON.stringify(args ?? {}),
    signal: controller.signal,
  }).finally(() => clearTimeout(timerId));

  if (!res.ok) {
    if (res.status === 401) {
      const hadSession = !!getSessionId();
      clearSessionId();
      if (hadSession) {
        // Only reload if we had a valid session that expired
        window.location.replace(window.location.pathname || '/');
      }
      throw new Error('Session expired');
    }
    const text = await res.text();
    logError(new Error(text || `HTTP ${res.status}`));
  }

  // Some commands return empty 204
  if (res.status === 204 || res.headers.get('content-length') === '0') {
    return logResult(undefined as T);
  }

  const data = await res.json() as T;
  return logResult(data);
}

// ---------------------------------------------------------------------------
// Tauri plugin shims for browser mode
// ---------------------------------------------------------------------------

/** Open a directory picker – falls back to a prompt in browser mode. */
export async function openDirectoryDialog(title: string): Promise<string | null> {
  if (isTauri()) {
    const { open } = await import('@tauri-apps/plugin-dialog');
    const selected = await open({ directory: true, multiple: false, title });
    if (selected && typeof selected === 'string') return selected;
    return null;
  }
  // Browser fallback: prompt for path
  const path = window.prompt(title);
  return path || null;
}

/** Get the current window label. */
export async function getWindowLabel(): Promise<string> {
  if (isTauri()) {
    const { getCurrentWindow } = await import('@tauri-apps/api/window');
    return getCurrentWindow().label;
  }
  return getSessionId();
}

/** Set the native window title (no-op in browser). */
export async function setWindowTitle(title: string): Promise<void> {
  document.title = title;
  if (isTauri()) {
    try {
      const { getCurrentWindow } = await import('@tauri-apps/api/window');
      await getCurrentWindow().setTitle(title);
    } catch {
      // ignore
    }
  }
}

/** Get the app version. */
export async function getAppVersion(): Promise<string> {
  if (isTauri()) {
    const { getVersion } = await import('@tauri-apps/api/app');
    return getVersion();
  }
  try {
    return await callBackend<string>('get_app_version');
  } catch {
    return 'web';
  }
}

/** Current process resident set size in MiB. */
export async function getProcessMemory(): Promise<{ rss_mb: number }> {
  return callBackend<{ rss_mb: number }>('get_process_memory');
}

/** Extract the icon of an app / exe as a base64 data URL. Returns null if not available. */
export async function getAppIcon(path: string): Promise<string | null> {
  return callBackend<string | null>('get_app_icon', { path });
}

/** Return and clear the pending crash report, if the previous session exited abnormally. */
export async function getCrashReport(): Promise<import('../types').CrashReport | null> {
  return callBackend<import('../types').CrashReport | null>('get_crash_report');
}

/** Check if this is the "main" window. */
export async function isMainWindow(): Promise<boolean> {
  if (isTauri()) {
    const { getCurrentWindow } = await import('@tauri-apps/api/window');
    return getCurrentWindow().label === 'main';
  }
  // In browser mode, treat first session as main
  return true;
}

// ---------------------------------------------------------------------------
// Sharing API (desktop controls the HTTP server lifecycle)
// ---------------------------------------------------------------------------

export interface ShareState {
  active: boolean;
  urls: string[];
  ngrok_url?: string;
  workspace_path?: string;
  wms_url?: string;
  wms_connected: boolean;
  wms_reconnecting: boolean;
  wms_reconnect_attempt: number;
  wms_next_retry_secs: number;
}

export interface ShareInfo {
  workspace_name: string;
  workspace_path: string;
  current_worktree: string | null;
}

/** Start sharing the current workspace with a password. Returns the share URL. */
export async function startSharing(port: number, password: string): Promise<string> {
  return callBackend<string>('start_sharing', { port, password });
}

/** Start ngrok tunnel for the current sharing session. Returns the ngrok URL. */
export async function startNgrokTunnel(): Promise<string> {
  return callBackend<string>('start_ngrok_tunnel');
}

/** Stop ngrok tunnel (LAN sharing continues). */
export async function stopNgrokTunnel(): Promise<void> {
  return callBackend<void>('stop_ngrok_tunnel');
}

/** Start WMS tunnel for the current sharing session. Returns the public URL. */
export async function startWmsTunnel(): Promise<string> {
  return callBackend<string>('start_wms_tunnel');
}

/** Stop WMS tunnel (LAN sharing continues). */
export async function stopWmsTunnel(): Promise<void> {
  return callBackend<void>('stop_wms_tunnel');
}

/** Trigger a manual reconnect of the WMS tunnel. */
export async function wmsManualReconnect(): Promise<void> {
  return callBackend<void>('wms_manual_reconnect');
}

/** Stop sharing (shuts down the HTTP server). */
export async function stopSharing(): Promise<void> {
  return callBackend<void>('stop_sharing');
}

/** Get the current share state. */
export async function getShareState(): Promise<ShareState> {
  return callBackend<ShareState>('get_share_state');
}

/** Update the share password while sharing is active. */
export async function updateSharePassword(password: string): Promise<void> {
  return callBackend<void>('update_share_password', { password });
}

/** Get the configured ngrok token. */
export async function getNgrokToken(): Promise<string | null> {
  return callBackend<string | null>('get_ngrok_token');
}

/** Set the ngrok token. */
export async function setNgrokToken(token: string): Promise<void> {
  return callBackend<void>('set_ngrok_token', { token });
}

/** Get the last used share port. */
export async function getLastSharePort(): Promise<number | null> {
  return callBackend<number | null>('get_last_share_port');
}

/** Get the last used share password. */
export async function getLastSharePassword(): Promise<string | null> {
  return callBackend<string | null>('get_last_share_password');
}

// ---------------------------------------------------------------------------
// Connected clients API
// ---------------------------------------------------------------------------

export interface ConnectedClient {
  session_id: string;
  ip: string;
  user_agent: string;
  authenticated_at: string;
  last_active: string;
  ws_connected: boolean;
}

export async function getConnectedClients(): Promise<ConnectedClient[]> {
  return callBackend<ConnectedClient[]>('get_connected_clients');
}

export async function kickClient(sessionId: string): Promise<void> {
  return callBackend('kick_client', { sessionId });
}

/** Browser mode: fetch info about the shared workspace from the HTTP server. */
export async function getShareInfo(): Promise<ShareInfo> {
  const sid = getSessionId();
  const res = await fetch(`${getCenterApiBase()}/get_share_info`, {
    headers: sid ? { 'X-Session-Id': sid } : undefined,
  });
  if (!res.ok) {
    const text = await res.text();
    throw new Error(text || `HTTP ${res.status}`);
  }
  return res.json() as Promise<ShareInfo>;
}
/** Browser mode: authenticate with challenge-response protocol. */
export async function authenticate(password: string): Promise<void> {
  // Step 1: Request challenge (nonce + salt)
  const challengeRes = await fetch(`${getCenterApiBase()}/auth/challenge`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
  });
  if (!challengeRes.ok) {
    const text = await challengeRes.text();
    throw new Error(text || 'Challenge request failed');
  }
  const { nonce, salt } = await challengeRes.json();

  // Step 2: Derive key using PBKDF2 (Web Crypto API)
  const encoder = new TextEncoder();
  const passwordKey = await crypto.subtle.importKey(
    'raw',
    encoder.encode(password),
    'PBKDF2',
    false,
    ['deriveBits']
  );

  const derivedKeyBits = await crypto.subtle.deriveBits(
    {
      name: 'PBKDF2',
      salt: hexToBytes(salt),
      iterations: 100_000,
      hash: 'SHA-256',
    },
    passwordKey,
    256 // 32 bytes
  );

  // Step 3: Compute HMAC proof
  const hmacKey = await crypto.subtle.importKey(
    'raw',
    derivedKeyBits,
    { name: 'HMAC', hash: 'SHA-256' },
    false,
    ['sign']
  );

  const proofBytes = await crypto.subtle.sign(
    'HMAC',
    hmacKey,
    hexToBytes(nonce)
  );

  // Step 4: Send proof for verification
  const verifyRes = await fetch(`${getCenterApiBase()}/auth/verify`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({
      proof: bytesToHex(new Uint8Array(proofBytes)),
      nonce,
    }),
  });

  if (!verifyRes.ok) {
    const text = await verifyRes.text();
    throw new Error(text || 'Authentication failed');
  }

  // Server returns session ID
  const data = await verifyRes.json();
  if (data.sessionId) {
    clearSessionId();
    setSessionId(data.sessionId);
  }
}

// Hex encoding/decoding helpers
function hexToBytes(hex: string): Uint8Array {
  const bytes = new Uint8Array(hex.length / 2);
  for (let i = 0; i < hex.length; i += 2) {
    bytes[i / 2] = parseInt(hex.substr(i, 2), 16);
  }
  return bytes;
}

function bytesToHex(bytes: Uint8Array): string {
  return Array.from(bytes)
    .map((b) => b.toString(16).padStart(2, '0'))
    .join('');
}

/** Get cached terminal state for a worktree (used for initial sync) */
export async function getTerminalState(
  workspacePath: string,
  worktreeName: string,
): Promise<{
  activated_terminals: string[];
  active_terminal_tab: string | null;
  terminal_visible: boolean;
  client_id?: string;
} | null> {
  return callBackend('get_terminal_state', { workspacePath, worktreeName });
}

/** Broadcast terminal state (desktop only) */
export async function broadcastTerminalState(
  workspacePath: string,
  worktreeName: string,
  activatedTerminals: string[],
  activeTerminalTab: string | null,
  terminalVisible: boolean,
  clientId?: string,
  sessionId?: string | null
): Promise<void> {
  return callBackend('broadcast_terminal_state', {
    workspacePath,
    worktreeName,
    activatedTerminals,
    activeTerminalTab,
    terminalVisible,
    clientId,
    sessionId,
  });
}

// ---------------------------------------------------------------------------
// Git Operations API
// ---------------------------------------------------------------------------

export interface BranchDiffStats {
  ahead: number;
  behind: number;
  changed_files: number;
  unpushed_commits: number;
  ahead_of_test: number;
}

/** Sync with base branch (pull from base branch) */
export async function syncWithBaseBranch(path: string, baseBranch: string): Promise<string> {
  return callBackend<string>('sync_with_base_branch', { path, baseBranch });
}

/** Push current branch to remote */
export async function pushToRemote(path: string): Promise<string> {
  return callBackend<string>('push_to_remote', { path });
}

/** Pull current branch from remote */
export async function pullCurrentBranch(path: string): Promise<string> {
  return callBackend<string>('pull_current_branch', { path });
}

/** Merge current branch to test branch */
export async function mergeToTestBranch(path: string, testBranch: string): Promise<string> {
  return callBackend<string>('merge_to_test_branch', { path, testBranch });
}

/** Merge current branch to base branch */
export async function mergeToBaseBranch(path: string, baseBranch: string): Promise<string> {
  return callBackend<string>('merge_to_base_branch', { path, baseBranch });
}

const diffStatsInFlight = new Map<string, Promise<BranchDiffStats>>();
const remoteBranchCheckInFlight = new Map<string, Promise<boolean>>();
const diffStatsQueue: Array<() => void> = [];
let diffStatsActive = 0;

function runWithDiffStatsLimit<T>(fn: () => Promise<T>): Promise<T> {
  const limit = getPlatform() === 'windows' ? 2 : 4;
  return new Promise<T>((resolve, reject) => {
    const start = () => {
      diffStatsActive += 1;
      fn()
        .then(resolve, reject)
        .finally(() => {
          diffStatsActive -= 1;
          const next = diffStatsQueue.shift();
          if (next) next();
        });
    };
    if (diffStatsActive < limit) {
      start();
    } else {
      diffStatsQueue.push(start);
    }
  });
}

/** Get branch diff statistics (in-flight deduplicated and concurrency-limited) */
export async function getBranchDiffStats(path: string, baseBranch: string, testBranch?: string): Promise<BranchDiffStats> {
  const key = `${path}\0${baseBranch}\0${testBranch ?? ''}`;
  const existing = diffStatsInFlight.get(key);
  if (existing) return existing;

  const promise = runWithDiffStatsLimit(() =>
    callBackend<BranchDiffStats>('get_branch_diff_stats', { path, baseBranch, testBranch }),
  ).finally(() => {
    diffStatsInFlight.delete(key);
  });
  diffStatsInFlight.set(key, promise);
  return promise;
}

/** Create a pull request using gh CLI */
export async function createPullRequest(
  path: string,
  baseBranch: string,
  title: string,
  body: string
): Promise<string> {
  return callBackend<string>('create_pull_request', { path, baseBranch, title, body });
}

/** Fetch from remote origin (updates remote-tracking branches) */
export async function fetchProjectRemote(path: string): Promise<void> {
  return callBackend<void>('fetch_project_remote', { path });
}

/** Cancel any queued or in-flight git operation on the given worktree/project path */
export async function cancelGitOperation(path: string): Promise<void> {
  return callBackend<void>('cancel_git_operation', { path });
}

/** Close all PTY sessions whose working directory matches the given path prefix. */
export async function closePtySessionsByPath(pathPrefix: string): Promise<string[]> {
  return callBackend<string[]>('pty_close_by_path', { pathPrefix });
}

/** Check if a remote branch exists (in-flight deduplicated) */
export async function checkRemoteBranchExists(
  path: string,
  branchName: string
): Promise<boolean> {
  const key = `${path}\0${branchName}`;
  const existing = remoteBranchCheckInFlight.get(key);
  if (existing) return existing;

  const promise = callBackend<boolean>('check_remote_branch_exists', { path, branchName }).finally(() => {
    remoteBranchCheckInFlight.delete(key);
  });
  remoteBranchCheckInFlight.set(key, promise);
  return promise;
}

/** Get list of remote branches */
export async function getRemoteBranches(path: string): Promise<string[]> {
  return callBackend<string[]>('get_remote_branches', { path });
}

/** Get git diff for AI commit message generation */
export async function getGitDiff(path: string): Promise<string> {
  return callBackend<string>('get_git_diff', { path });
}

export interface SyncBaseResult {
  path: string;
  project_name: string;
  status: string; // "success" | "skipped" | "failed"
  message: string;
}

/** Sync all projects to UAT branch (concurrent) */
export async function syncAllProjectsToBase(projectPaths: string[]): Promise<SyncBaseResult[]> {
  return callBackend<SyncBaseResult[]>('sync_all_projects_to_base', { projectPaths });
}

/** Stage all changes and commit with message */
export async function commitAll(
  path: string,
  message: string,
  authorName?: string,
  authorEmail?: string,
  skipHooks?: boolean,
): Promise<string> {
  return callBackend<string>('commit_all', {
    path,
    message,
    authorName,
    authorEmail,
    skipHooks,
  });
}

export async function getSkipGitHooks(): Promise<boolean> {
  return callBackend<boolean>('get_skip_git_hooks');
}

export async function setSkipGitHooks(skip: boolean): Promise<void> {
  return callBackend<void>('set_skip_git_hooks', { skip });
}

export async function getShellIntegrationEnabled(): Promise<boolean> {
  return callBackend<boolean>('get_shell_integration_enabled');
}

export async function setShellIntegrationEnabled(enabled: boolean): Promise<void> {
  return callBackend<void>('set_shell_integration_enabled', { enabled });
}

export async function getIpcTimeoutSeconds(): Promise<number | null> {
  return callBackend<number | null>('get_ipc_timeout_seconds');
}

export async function setIpcTimeoutSeconds(seconds: number): Promise<number> {
  const saved = await callBackend<number>('set_ipc_timeout_seconds', { seconds: clampIpcTimeoutSeconds(seconds) });
  return writeIpcTimeoutSeconds(saved);
}

/**
 * Synchronize command timeout between backend GlobalConfig and frontend localStorage.
 * - If backend has a saved value, it is authoritative and mirrored to localStorage.
 * - If backend is unset (first run after upgrade) and localStorage has a valid custom value,
 *   migrate it up to GlobalConfig so backend Git operations use the same setting.
 */
export async function syncIpcTimeoutFromBackend(): Promise<number> {
  const remote = await getIpcTimeoutSeconds();
  if (typeof remote === 'number' && Number.isFinite(remote) && remote >= MIN_IPC_TIMEOUT_SECONDS) {
    return writeIpcTimeoutSeconds(remote);
  }
  const rawLocal = localStorage.getItem(IPC_TIMEOUT_SECONDS_KEY);
  if (rawLocal != null) {
    const localNum = Number(rawLocal);
    if (Number.isFinite(localNum) && localNum >= MIN_IPC_TIMEOUT_SECONDS) {
      const clamped = writeIpcTimeoutSeconds(localNum);
      try {
        return await setIpcTimeoutSeconds(clamped);
      } catch {
        return clamped;
      }
    }
  }
  return readIpcTimeoutSeconds();
}

/** Generate commit message using AI */
export async function generateCommitMessage(diff: string): Promise<string> {
  return callBackend<string>('generate_commit_message', { diff });
}

// ---------------------------------------------------------------------------
// Project Management API
// ---------------------------------------------------------------------------

export interface ExistingProjectInfo {
  name: string;
  current_branch: string;
  is_registered: boolean;
}

/** Scan projects/ directory for all git repos (with registration status) */
export async function scanExistingProjects(): Promise<ExistingProjectInfo[]> {
  return callBackend<ExistingProjectInfo[]>('scan_existing_projects');
}

/** Add an existing git project to workspace config */
export async function addExistingProject(name: string, baseBranch: string, testBranch: string, mergeStrategy: string = 'merge'): Promise<void> {
  return callBackend<void>('add_existing_project', { name, baseBranch, testBranch, mergeStrategy });
}

/** Import an external git project into workspace projects/ directory */
export async function importExternalProject(sourcePath: string): Promise<ExistingProjectInfo> {
  return callBackend<ExistingProjectInfo>('import_external_project', { sourcePath });
}

/** Remove a project from workspace config (does not delete files) */
export async function removeProjectFromConfig(name: string): Promise<void> {
  return callBackend<void>('remove_project_from_config', { name });
}

// ---------------------------------------------------------------------------
// Voice Recognition API (Dashscope)
// ---------------------------------------------------------------------------

export async function getDashscopeApiKey(): Promise<string | null> {
  return callBackend<string | null>('get_dashscope_api_key');
}

export async function setDashscopeApiKey(key: string): Promise<void> {
  return callBackend<void>('set_dashscope_api_key', { key });
}

export async function getDashscopeBaseUrl(): Promise<string | null> {
  return callBackend<string | null>('get_dashscope_base_url');
}

export async function setDashscopeBaseUrl(url: string): Promise<void> {
  return callBackend<void>('set_dashscope_base_url', { url });
}

export async function voiceStart(sampleRate?: number): Promise<void> {
  return callBackend<void>('voice_start', { sampleRate });
}

export async function voiceSendAudio(data: string): Promise<void> {
  return callBackend<void>('voice_send_audio', { data });
}

export async function voiceStop(): Promise<void> {
  return callBackend<void>('voice_stop');
}

export async function voiceIsActive(): Promise<boolean> {
  return callBackend<boolean>('voice_is_active');
}

export async function voiceRefineText(text: string): Promise<string> {
  return callBackend<string>('voice_refine_text', { text });
}

export async function getVoiceRefineEnabled(): Promise<boolean> {
  return callBackend<boolean>('get_voice_refine_enabled');
}

export async function setVoiceRefineEnabled(enabled: boolean): Promise<void> {
  return callBackend<void>('set_voice_refine_enabled', { enabled });
}

export async function getVoiceRefineBaseUrl(): Promise<string | null> {
  return callBackend<string | null>('get_voice_refine_base_url');
}

export async function setVoiceRefineBaseUrl(url: string): Promise<void> {
  return callBackend<void>('set_voice_refine_base_url', { url });
}

export async function getVoiceAsrModel(): Promise<string | null> {
  return callBackend<string | null>('get_voice_asr_model');
}

export async function setVoiceAsrModel(model: string): Promise<void> {
  return callBackend<void>('set_voice_asr_model', { model });
}

export async function getVoiceRefineModel(): Promise<string | null> {
  return callBackend<string | null>('get_voice_refine_model');
}

export async function setVoiceRefineModel(model: string): Promise<void> {
  return callBackend<void>('set_voice_refine_model', { model });
}

export async function listDashscopeModels(purpose?: string): Promise<string[]> {
  return callBackend<string[]>('list_dashscope_models', purpose ? { purpose } : {});
}

export async function checkDashscopeApiKey(): Promise<boolean> {
  return callBackend<boolean>('check_dashscope_api_key');
}

export async function getCommitAiApiKey(): Promise<string> {
  return callBackend<string>('get_commit_ai_api_key') as Promise<string>;
}

export async function setCommitAiApiKey(key: string): Promise<void> {
  return callBackend<void>('set_commit_ai_api_key', { key });
}

export async function setCommitAiEnabled(enabled: boolean): Promise<void> {
  return callBackend<void>('set_commit_ai_enabled', { enabled });
}

export async function getCommitAiEnabled(): Promise<boolean> {
  return callBackend<boolean>('get_commit_ai_enabled', {});
}

export async function checkCommitAiApiKey(): Promise<boolean> {
  return callBackend<boolean>('check_commit_ai_api_key');
}

export async function getCommitAiModel(): Promise<string | null> {
  return callBackend<string | null>('get_commit_ai_model');
}

export async function setCommitAiModel(model: string): Promise<void> {
  return callBackend<void>('set_commit_ai_model', { model });
}

// ---------------------------------------------------------------------------
// Commit Prefix & Git User Config API
// ---------------------------------------------------------------------------

export async function getCommitPrefixConfig(): Promise<CommitPrefixConfig> {
  return callBackend<CommitPrefixConfig>('get_commit_prefix_config');
}

export async function setCommitPrefixConfig(config: CommitPrefixConfig): Promise<void> {
  return callBackend<void>('set_commit_prefix_config', {
    templates: config.templates,
    enabled: config.enabled,
    defaultIndex: config.default_index,
  });
}

export async function getGitUserGlobalConfig(): Promise<GitUserConfig> {
  return callBackend<GitUserConfig>('get_git_user_global_config');
}

export async function setGitUserGlobalConfig(config: GitUserConfig): Promise<void> {
  return callBackend<void>('set_git_user_global_config', { ...config });
}

export async function getGitUserConfig(path: string): Promise<GitUserConfig> {
  return callBackend<GitUserConfig>('get_git_user_config', { path });
}

export async function setGitUserConfig(path: string, config: GitUserConfig): Promise<void> {
  return callBackend<void>('set_git_user_config', { path, ...config });
}

// ---------------------------------------------------------------------------
// Workspace config (by path — for cross-workspace editing)
// ---------------------------------------------------------------------------

export async function loadWorkspaceConfigByPath(path: string): Promise<import('../types').WorkspaceConfig> {
  return callBackend<import('../types').WorkspaceConfig>('load_workspace_config_by_path', { path });
}

export async function saveWorkspaceConfigByPath(path: string, config: import('../types').WorkspaceConfig): Promise<void> {
  return callBackend<void>('save_workspace_config_by_path', { path, config });
}

// ---------------------------------------------------------------------------
// Changed Files
// ---------------------------------------------------------------------------

export async function getChangedFiles(path: string): Promise<import('../types').ChangedFile[]> {
  return callBackend<import('../types').ChangedFile[]>('get_changed_files', { path });
}

export async function getFileDiff(path: string, filePath: string): Promise<import('../types').FileDiff> {
  return callBackend<import('../types').FileDiff>('get_file_diff', { path, filePath });
}

// ── Vault API ────────────────────────────────

import type { VaultStatus, VaultLinkResponse, VaultItemChild, CommitPrefixConfig, GitUserConfig } from '../types';

export async function getVaultStatus(workspacePath?: string): Promise<VaultStatus> {
  return callBackend<VaultStatus>('vault_status', { workspacePath });
}

export async function vaultLink(path: string | null, keepSymlinks?: boolean, workspacePath?: string): Promise<VaultLinkResponse> {
  return callBackend<VaultLinkResponse>('vault_link', { path, keepSymlinks, workspacePath });
}

export async function listVaultItemChildren(
  vaultPath: string,
  relativePath: string,
): Promise<VaultItemChild[]> {
  return callBackend<VaultItemChild[]>('list_vault_item_children', { vaultPath, relativePath });
}

// ---------------------------------------------------------------------------
// Cloud connection
// ---------------------------------------------------------------------------

export interface CloudStatus {
  connected: boolean
  pairing: boolean
  server_url: string | null
  user_email: string | null
  username: string | null
  token_expires_at: string | null  // ISO 8601
}

export interface PairingInfo {
  code: string
  expires_at: string
}

export interface PairingStatus {
  status: string
  user_email: string | null
  username: string | null
}

export async function cloudGetStatus(): Promise<CloudStatus> {
  return callBackend('cloud_get_status')
}

export interface UsageReportResult {
  skipped: boolean;
  request: unknown;
  status: number;
  response: string;
}

export async function reportTimeSaved(report: {
  todayMinutes: number;
  totalMinutes: number;
  counts: Record<string, number>;
}): Promise<UsageReportResult> {
  return callBackend('report_time_saved', { report });
}

export async function getUsageReportEnabled(): Promise<boolean> {
  return callBackend('get_usage_report_enabled');
}

export async function setUsageReportEnabled(enabled: boolean): Promise<void> {
  return callBackend('set_usage_report_enabled', { enabled });
}

export async function getUsageMachineId(): Promise<string> {
  return callBackend('get_usage_machine_id');
}

export async function resetUsageMachineId(): Promise<string> {
  return callBackend('reset_usage_machine_id');
}

export type McpCapability = 'read' | 'operate';
export type McpClientId = 'claude' | 'claude-code' | 'claude-desktop' | 'cursor' | 'codex';

export interface McpSettings {
  capability_level: McpCapability;
  http_port: number;
  claude_installed: boolean;
  claude_desktop_installed: boolean;
  cursor_installed: boolean;
  codex_installed: boolean;
  claude_code_path: string;
  claude_desktop_path: string;
  cursor_path: string;
  codex_path: string;
}

export async function getMcpSettings(): Promise<McpSettings> {
  return callBackend('get_mcp_settings');
}

export async function setMcpCapability(capabilityLevel: McpCapability): Promise<void> {
  return callBackend('set_mcp_capability', { capabilityLevel });
}

export async function setMcpPort(port: number): Promise<void> {
  return callBackend('set_mcp_port', { port });
}

export async function installMcpClient(client: McpClientId): Promise<string> {
  return callBackend('install_mcp_client', { client });
}

export async function resolveMcpConfirm(id: string, approved: boolean): Promise<void> {
  return callBackend('resolve_mcp_confirm', { id, approved });
}
export async function cloudStartPairing(): Promise<PairingInfo> {
  return callBackend('cloud_start_pairing')
}

export async function cloudCheckPairingStatus(): Promise<PairingStatus> {
  return callBackend('cloud_check_pairing_status')
}

export async function cloudApprovePairing(): Promise<void> {
  return callBackend('cloud_approve_pairing')
}

export async function cloudRejectPairing(): Promise<void> {
  return callBackend('cloud_reject_pairing')
}

export async function cloudDisconnect(): Promise<void> {
  return callBackend('cloud_disconnect')
}

export async function updateWorktreeColor(
  worktreeName: string,
  color: import('../types').WorktreeColor | null,
  workspacePath?: string,
): Promise<void> {
  const extra = workspacePath ? { workspacePath } : {};
  return callBackend<void>('update_worktree_color', {
    worktreeName,
    color,
    ...extra,
  });
}
