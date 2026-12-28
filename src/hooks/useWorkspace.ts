import { useState, useEffect, useCallback, useRef } from 'react';
import { callBackend, isTauri, updateWorktreeColor as updateWorktreeColorBackend } from '../lib/backend';
import { useCellContext } from '../contexts/CellContext';
import { getPreferredExternalTerminal, getShellForTerminalLaunch, logTerminalPreferenceDebugInfo } from '../lib/terminalPreferences';
import { recordWorkspaceSwitch, recordBranchSwitch } from '../lib/timeSaved';
import { recordActivity } from '../lib/timeSaved';
import type {
  WorkspaceRef,
  WorkspaceConfig,
  WorktreeListItem,
  MainWorkspaceStatus,
  CreateProjectRequest,
  WorktreeArchiveStatus,
  EditorType,
  ScannedFolder,
  AddProjectToWorktreeRequest,
} from '../types';

export interface UseWorkspaceReturn {
  workspaces: WorkspaceRef[];
  currentWorkspace: WorkspaceRef | null;
  config: WorkspaceConfig | null;
  worktrees: WorktreeListItem[];
  mainWorkspace: MainWorkspaceStatus | null;
  configPath: string;
  loading: boolean;
  refreshing: boolean;
  error: string | null;
  setError: (error: string | null) => void;
  loadWorkspaces: () => Promise<void>;
  loadData: (options?: { silent?: boolean }) => Promise<WorkspaceConfig | undefined>;
  refreshWithFetch: () => Promise<void>;
  switchWorkspace: (path: string) => Promise<void>;
  addWorkspace: (name: string, path: string) => Promise<void>;
  createWorkspace: (name: string, path: string) => Promise<void>;
  removeWorkspace: (path: string) => Promise<void>;
  createWorktree: (name: string, projects: CreateProjectRequest[], folderName?: string, options?: { skipBaseFetch?: boolean }) => Promise<void>;
  cloneProject: (project: {
    name: string;
    repo_url: string;
    base_branch: string;
    test_branch: string;
    merge_strategy: string;
    linked_folders: string[];
  }) => Promise<void>;
  archiveWorktree: (name: string) => Promise<void>;
  restoreWorktree: (name: string) => Promise<void>;
  deleteArchivedWorktree: (name: string, options?: { reload?: boolean; silentReload?: boolean; throwOnError?: boolean; workspacePath?: string }) => Promise<void>;
  checkWorktreeStatus: (name: string) => Promise<WorktreeArchiveStatus>;
  terminateWorktreeLockingProcess: (name: string, pid: number, processStartTime: string) => Promise<void>;
  openInEditor: (path: string, editor: EditorType) => Promise<void>;
  openInTerminal: (path: string, terminal?: string) => Promise<void>;
  revealInFinder: (path: string) => Promise<void>;
  switchBranch: (projectPath: string, branch: string, options?: { reload?: boolean }) => Promise<void>;
  saveConfig: (config: WorkspaceConfig) => Promise<void>;
  scanLinkedFolders: (projectPath: string) => Promise<ScannedFolder[]>;
  addProjectToWorktree: (request: AddProjectToWorktreeRequest, options?: { reload?: boolean }) => Promise<void>;
  openWorkspaceInNewWindow: (workspacePath: string) => Promise<void>;
  lockWorktree: (workspacePath: string, worktreeName: string) => Promise<void>;
  unlockWorktree: (workspacePath: string, worktreeName: string) => Promise<void>;
  getLockedWorktrees: (workspacePath: string) => Promise<Record<string, string>>;
  updateWorktreeColor: (worktreeName: string, color: import('../types').WorktreeColor | null) => Promise<void>;
}

export function useWorkspace(ready = true, initialWorkspacePath?: string, shellMode = false): UseWorkspaceReturn {
  const [workspaces, setWorkspaces] = useState<WorkspaceRef[]>([]);
  const [currentWorkspace, setCurrentWorkspace] = useState<WorkspaceRef | null>(null);
  const [config, setConfig] = useState<WorkspaceConfig | null>(null);
  const [worktrees, setWorktrees] = useState<WorktreeListItem[]>([]);
  const [mainWorkspace, setMainWorkspace] = useState<MainWorkspaceStatus | null>(null);
  const [configPath, setConfigPath] = useState<string>('');
  const [loading, setLoading] = useState(!shellMode);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const initialLoadDone = useRef(false);
  const startupStarted = useRef(false);
  const spinnerOwners = useRef(0);
  const acquireSpinner = () => {
    spinnerOwners.current += 1;
    setRefreshing(true);
  };
  const releaseSpinner = () => {
    spinnerOwners.current = Math.max(0, spinnerOwners.current - 1);
    if (spinnerOwners.current === 0) setRefreshing(false);
  };
  const loadVersion = useRef(0);
  const workspaceEpochRef = useRef(0);
  const inFlightLoadRef = useRef<Promise<WorkspaceConfig | undefined> | null>(null);
  const queuedReloadRef = useRef<{ silent: boolean } | null>(null);
  const { isPrimary, cellId } = useCellContext();
  const explicitPath = !isPrimary ? initialWorkspacePath : undefined;

  // 初始化时注册窗口 workspace 绑定（从 URL 参数获取）
  useEffect(() => {
    if (!ready) return;
    if (!isPrimary) return; // Secondary cells don't bind to window
    const params = new URLSearchParams(window.location.search);
    const workspacePath = params.get('workspace');
    if (workspacePath) {
      callBackend('set_window_workspace', { workspacePath }).catch((e) => {
        console.error('Failed to set window workspace:', e);
      });
    }

    // 窗口关闭时的清理由 Rust 层 on_window_event 处理，
    // 不在前端注册 onCloseRequested 以避免阻塞窗口关闭
  }, [ready, isPrimary]);

  const loadWorkspaces = useCallback(async () => {
    const t0 = performance.now();
    try {
      const extra = explicitPath ? { workspacePath: explicitPath } : {};
      const wsList = await callBackend<WorkspaceRef[]>("list_workspaces");
      setWorkspaces(wsList);
      try {
        const current = await callBackend<WorkspaceRef | null>("get_current_workspace", extra);
        setCurrentWorkspace(current);
      } catch (e) {
        console.error('[ws] get_current_workspace failed:', e);
      }
      console.log(`[ws] loadWorkspaces: ${(performance.now() - t0).toFixed(1)}ms (${wsList.length} workspaces)`);
    } catch (e) {
      setError(String(e));
    }
  }, [explicitPath]);

  const runLoadData = useCallback(async (options?: { silent?: boolean }): Promise<WorkspaceConfig | undefined> => {
    const version = ++loadVersion.current;
    const t0 = performance.now();
    const showSpinner = !options?.silent;
    if (!options?.silent) {
      if (!initialLoadDone.current) {
        setLoading(true);
      }
      acquireSpinner();
    }
    setError(null);
    try {
      const extra = explicitPath ? { workspacePath: explicitPath } : {};
      let fullWorktreesResolved = false;

      // On first load (or after workspace switch), emit a directory-only shell listing so
      // large workspaces show all worktree names immediately while full git status hydrates.
      if (!initialLoadDone.current) {
        void callBackend<WorktreeListItem[]>("list_worktrees", {
          includeArchived: true,
          skipGitStatus: true,
          ...extra,
        })
          .then((shellWts) => {
            if (version === loadVersion.current && !fullWorktreesResolved) {
              setWorktrees(shellWts);
            }
          })
          .catch(() => {
            // Best-effort skeleton only; full list_worktrees remains authoritative.
          });
      }

      // Apply each result as soon as it arrives so faster payloads render immediately
      // while slower git scans continue in parallel.
      const cfgPromise = callBackend<WorkspaceConfig>("get_workspace_config", extra).then((cfg) => {
        if (version === loadVersion.current) setConfig(cfg);
        return cfg;
      });
      const wtsPromise = callBackend<WorktreeListItem[]>("list_worktrees", { includeArchived: true, ...extra }).then((wts) => {
        fullWorktreesResolved = true;
        if (version === loadVersion.current) {
          setWorktrees(wts);
          initialLoadDone.current = true;
        }
        return wts;
      });
      const mainPromise = callBackend<MainWorkspaceStatus>("get_main_workspace_status", extra).then((main) => {
        if (version === loadVersion.current) setMainWorkspace(main);
        return main;
      });
      const pathPromise = (
        // get_config_path_info is localhost-only — skip in browser sharing mode
        isTauri() ? callBackend<string>("get_config_path_info", extra).catch(() => '') : Promise.resolve('')
      ).then((path) => {
        if (version === loadVersion.current) setConfigPath(path);
        return path;
      });

      const [cfg, wts] = await Promise.all([cfgPromise, wtsPromise, mainPromise, pathPromise]);
      if (version !== loadVersion.current) {
        console.log(`[ws] loadData: discarded (stale v${version}, current v${loadVersion.current})`);
        return;
      }
      initialLoadDone.current = true;
      console.log(`[ws] loadData: ${(performance.now() - t0).toFixed(1)}ms (${wts.length} worktrees)`);
      return cfg;
    } catch (e) {
      if (version !== loadVersion.current) return;
      setError(String(e));
    } finally {
      if (showSpinner) releaseSpinner();
      if (version === loadVersion.current) {
        setLoading(false);
      }
    }
  }, [explicitPath]);

  // Single-flight loadData with trailing-edge coalescing: overlapping calls never stack
  // concurrent 99-repo scans onto the backend thread pool; at most one follow-up pass runs.
  const loadData = useCallback(async (options?: { silent?: boolean }): Promise<WorkspaceConfig | undefined> => {
    const epoch = workspaceEpochRef.current;
    const isSilent = Boolean(options?.silent);

    if (inFlightLoadRef.current) {
      const prev = queuedReloadRef.current;
      queuedReloadRef.current = {
        silent: (prev?.silent ?? true) && isSilent,
      };
      const firstResult = await inFlightLoadRef.current;
      if (epoch !== workspaceEpochRef.current) {
        return firstResult;
      }
      // If another caller already started draining the trailing pass, wait for it instead.
      if (inFlightLoadRef.current) {
        return inFlightLoadRef.current;
      }
      const next = queuedReloadRef.current;
      if (!next) {
        return firstResult;
      }
      queuedReloadRef.current = null;
      const trailing = runLoadData(next);
      inFlightLoadRef.current = trailing;
      try {
        return await trailing;
      } finally {
        if (inFlightLoadRef.current === trailing) {
          inFlightLoadRef.current = null;
        }
      }
    }

    const active = runLoadData({ silent: isSilent });
    inFlightLoadRef.current = active;
    try {
      return await active;
    } finally {
      if (inFlightLoadRef.current === active) {
        inFlightLoadRef.current = null;
      }
    }
  }, [runLoadData]);

  // Sidebar refresh: rescan local worktree/main status only.
  // Mass `git fetch` of every repo is a per-project sync action, not a list refresh.
  const refreshWithFetch = useCallback(async () => {
    await loadData();
  }, [loadData]);

  useEffect(() => {
    if (!ready) return;
    if (startupStarted.current) return;
    startupStarted.current = true;
    if (shellMode) {
      // Shell mode: only load workspace list (cells handle their own worktree data)
      loadWorkspaces();
    } else {
      loadWorkspaces().then(() => loadData());
    }
  }, [ready, shellMode, loadWorkspaces, loadData]);

  const switchWorkspace = useCallback(async (path: string) => {
    const t0 = performance.now();
    console.log(`[ws] switchWorkspace start → ${path}`);
    // Bump version and epoch to cancel any in-flight or queued loadData
    workspaceEpochRef.current += 1;
    queuedReloadRef.current = null;
    inFlightLoadRef.current = null;
    ++loadVersion.current;
    // Immediately show loading and clear stale data
    initialLoadDone.current = false;
    setLoading(true);
    setConfig(null);
    setWorktrees([]);
    setMainWorkspace(null);
    setError(null);
    try {
      const extra = explicitPath ? { workspacePath: explicitPath } : {};
      const t1 = performance.now();
      await callBackend("switch_workspace", { path, ...extra });
      console.log(`[ws]   backend switch: ${(performance.now() - t1).toFixed(1)}ms`);
      // loadWorkspaces and loadData are independent after switch — run in parallel
      const [, loaded] = await Promise.all([loadWorkspaces(), loadData()]);
      recordWorkspaceSwitch(loaded?.projects.length ?? 0);
      console.log(`[ws] switchWorkspace total: ${(performance.now() - t0).toFixed(1)}ms`);
    } catch (e) {
      setError(String(e));
      setLoading(false);
    }
  }, [explicitPath, loadWorkspaces, loadData]);

  const addWorkspace = useCallback(async (name: string, path: string) => {
    try {
      await callBackend("add_workspace", { name, path });
      await Promise.all([loadWorkspaces(), loadData()]);
    } catch (e) {
      setError(String(e));
    }
  }, [loadWorkspaces, loadData]);

  const createWorkspace = useCallback(async (name: string, path: string) => {
    try {
      await callBackend("create_workspace", { name, path });
      await Promise.all([loadWorkspaces(), loadData()]);
    } catch (e) {
      setError(String(e));
    }
  }, [loadWorkspaces, loadData]);

  const removeWorkspace = useCallback(async (path: string) => {
    try {
      await callBackend("remove_workspace", { path });
      await Promise.all([loadWorkspaces(), loadData()]);
    } catch (e) {
      setError(String(e));
    }
  }, [loadWorkspaces, loadData]);

  const createWorktree = useCallback(async (
    name: string,
    projects: CreateProjectRequest[],
    folderName?: string,
    options?: { skipBaseFetch?: boolean },
  ) => {
    await callBackend("create_worktree", {
      request: { name, folderName: folderName || null, projects },
      skipBaseFetch: options?.skipBaseFetch ?? false,
    });
    recordActivity('create');
    await loadData();
  }, [loadData]);

  const cloneProject = useCallback(async (project: {
    name: string;
    repo_url: string;
    base_branch: string;
    test_branch: string;
    merge_strategy: string;
    linked_folders: string[];
  }) => {
    await callBackend("clone_project", { request: project });
    await loadData();
  }, [loadData]);

  const archiveWorktree = useCallback(async (name: string) => {
    await callBackend("archive_worktree", { name });
    recordActivity('archive');
    await loadData();
  }, [loadData]);

  const restoreWorktree = useCallback(async (name: string) => {
    try {
      await callBackend("restore_worktree", { name });
      await loadData();
    } catch (e) {
      setError(String(e));
    }
  }, [loadData]);

  const deleteArchivedWorktree = useCallback(async (
    name: string,
    options?: { reload?: boolean; silentReload?: boolean; throwOnError?: boolean; workspacePath?: string },
  ) => {
    const reload = options?.reload ?? true;
    const silentReload = options?.silentReload ?? false;
    const throwOnError = options?.throwOnError ?? false;
    const targetWorkspacePath = options?.workspacePath ?? explicitPath;
    const extra = isTauri() && targetWorkspacePath ? { workspacePath: targetWorkspacePath } : {};
    try {
      await callBackend("delete_archived_worktree", { name, ...extra });
      if (reload) {
        await loadData(silentReload ? { silent: true } : undefined);
      }
    } catch (e) {
      if (throwOnError) {
        throw e;
      }
      setError(String(e));
    }
  }, [explicitPath, loadData]);

  const checkWorktreeStatus = useCallback(async (name: string): Promise<WorktreeArchiveStatus> => {
    return callBackend<WorktreeArchiveStatus>("check_worktree_status", { name });
  }, []);

  const terminateWorktreeLockingProcess = useCallback(async (name: string, pid: number, processStartTime: string): Promise<void> => {
    return callBackend<void>("terminate_worktree_locking_process", { name, pid, processStartTime });
  }, []);

  const openInEditor = useCallback(async (path: string, editor: EditorType) => {
    try {
      let customPath: string | undefined;
      try {
        const toolPaths = JSON.parse(localStorage.getItem('tool_paths') || '{}');
        const perEditorKey = `editor_${editor}`;
        if (toolPaths[perEditorKey]) {
          // Escape special characters in editor path to prevent command injection
          customPath = toolPaths[perEditorKey].replace(/[<>"|?*]/g, '_');
        }
      } catch { /* ignore */ }
      await callBackend("open_in_editor", { request: { path, editor }, customPath });
    } catch (e) {
      setError(String(e));
    }
  }, []);

  const openInTerminal = useCallback(async (path: string, terminal?: string) => {
    try {
      const term = terminal || getPreferredExternalTerminal();
      const shell = getShellForTerminalLaunch(term);
      const payload = { path, terminal: term, shell };
      logTerminalPreferenceDebugInfo('open_in_terminal', payload, window.localStorage, term);
      await callBackend("open_in_terminal", payload);
    } catch (e) {
      console.error("Failed to open in Terminal:", e);
    }
  }, []);

  const revealInFinder = useCallback(async (path: string) => {
    try {
      await callBackend("reveal_in_finder", { path });
    } catch (e) {
      setError(String(e));
    }
  }, []);

  const switchBranch = useCallback(async (
    projectPath: string,
    branch: string,
    options?: { reload?: boolean },
  ) => {
    const reload = options?.reload ?? true;
    try {
      await callBackend("switch_branch", { request: { project_path: projectPath, branch } });
      recordBranchSwitch();
      if (reload) {
        await loadData();
      }
    } catch (e) {
      setError(String(e));
      throw e; // Re-throw so caller can handle
    }
  }, [loadData]);

  const saveConfig = useCallback(async (newConfig: WorkspaceConfig) => {
    const extra = explicitPath ? { workspacePath: explicitPath } : {};
    await callBackend("save_workspace_config", { config: newConfig, ...extra });
    setConfig(newConfig);
    await loadData();
  }, [explicitPath, loadData]);

  const scanLinkedFolders = useCallback(async (projectPath: string): Promise<ScannedFolder[]> => {
    return callBackend<ScannedFolder[]>("scan_linked_folders", { projectPath });
  }, []);

  const addProjectToWorktree = useCallback(async (
    request: AddProjectToWorktreeRequest,
    options?: { reload?: boolean },
  ): Promise<void> => {
    const reload = options?.reload ?? true;
    const extra = isTauri() && explicitPath ? { workspacePath: explicitPath } : {};
    await callBackend("add_project_to_worktree", { request, ...extra });
    if (reload) {
      await loadData();
    }
  }, [explicitPath, loadData]);

  const openWorkspaceInNewWindow = useCallback(async (workspacePath: string) => {
    const result = await callBackend<string>("open_workspace_window", { workspacePath });
    if (!isTauri() && result) {
      window.open(result, '_blank');
    }
  }, []);

  const lockWorktree = useCallback(async (workspacePath: string, worktreeName: string): Promise<void> => {
    await callBackend("lock_worktree", { workspacePath, worktreeName, cellId });
  }, [cellId]);

  const unlockWorktree = useCallback(async (workspacePath: string, worktreeName: string): Promise<void> => {
    await callBackend("unlock_worktree", { workspacePath, worktreeName, cellId });
  }, [cellId]);

  const getLockedWorktrees = useCallback(async (workspacePath: string): Promise<Record<string, string>> => {
    return callBackend<Record<string, string>>("get_locked_worktrees", { workspacePath });
  }, []);

  const updateWorktreeColor = useCallback(async (worktreeName: string, color: import('../types').WorktreeColor | null) => {
    try {
      // Optimistic update: immediately update local state for instant UI feedback
      setWorktrees(prev => prev.map(wt =>
        wt.name === worktreeName ? { ...wt, color: color ?? undefined } : wt
      ));
      await updateWorktreeColorBackend(worktreeName, color, explicitPath);
    } catch (e) {
      setError(String(e));
      // Rollback on error by reloading
      await loadData();
      throw e;
    }
  }, [explicitPath, loadData]);

  return {
    workspaces,
    currentWorkspace,
    config,
    worktrees,
    mainWorkspace,
    configPath,
    loading,
    refreshing,
    error,
    setError,
    loadWorkspaces,
    loadData,
    refreshWithFetch,
    switchWorkspace,
    addWorkspace,
    createWorkspace,
    removeWorkspace,
    createWorktree,
    cloneProject,
    archiveWorktree,
    restoreWorktree,
    deleteArchivedWorktree,
    checkWorktreeStatus,
    terminateWorktreeLockingProcess,
    openInEditor,
    openInTerminal,
    revealInFinder,
    switchBranch,
    saveConfig,
    scanLinkedFolders,
    addProjectToWorktree,
    openWorkspaceInNewWindow,
    lockWorktree,
    unlockWorktree,
    getLockedWorktrees,
    updateWorktreeColor,
  };
}
