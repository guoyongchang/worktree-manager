import { useState, useEffect, useCallback, useRef, useMemo } from 'react';
import i18next from 'i18next';
import type { TerminalTab, MainWorkspaceStatus, WorktreeListItem } from '../types';
import { TERMINAL, clampTerminalHeight } from '../constants';
import { callBackend, closePtySessionsByPath, isTauri, broadcastTerminalState as broadcastTerminalStateBackend, getTerminalState } from '../lib/backend';
import { readUiRestoreSnapshot, updateUiRestoreSnapshot } from '../lib/uiRestore';
import { getWebSocketManager } from '../lib/websocket';
import { listen } from '@tauri-apps/api/event';
import { basename } from '@/lib/utils';
import {
  applyTabOrder,
  defaultDuplicateName,
  loadTabUi,
  nextDuplicateSuffix,
  saveTabUi,
  type TabUiState,
} from '../lib/terminalTabs';

export interface UseTerminalReturn {
  terminalVisible: boolean;
  terminalHeight: number;
  isResizing: boolean;
  startResize: (y: number) => void;
  activatedTerminals: Set<string>;
  mountedTerminals: Set<string>;
  activeTerminalTab: string | null;
  terminalTabs: TerminalTab[];
  setTerminalVisible: (visible: boolean) => void;
  setTerminalHeight: (height: number) => void;
  setIsResizing: (resizing: boolean) => void;
  handleTerminalTabClick: (path: string) => void;
  handleCloseTerminalTab: (path: string) => void;
  handleCloseOtherTerminalTabs: (keepPath: string) => void;
  handleCloseAllTerminalTabs: () => void;
  handleDuplicateTerminal: (path: string, name?: string) => void;
  handleRenameTerminalTab: (path: string, name: string) => void;
  reorderTerminalTabs: (orderedPaths: string[]) => void;
  previewDuplicateName: (path: string) => string;
  handleToggleTerminal: () => void;
  cleanupTerminalsForPath: (pathPrefix: string) => Promise<void>;
  cleanupTerminalUIForPath: (pathPrefix: string) => void;
  clientId: string;
  markShellIntegrationActive: (path: string) => void;
  updateTerminalCwd: (sessionPath: string, cwd: string) => void;
  shellIntegrationMap: Map<string, boolean>;
}

/** Close a single PTY session by path */
function closePtySession(path: string): void {
  const sessionId = `pty-${path.replace(/[/\\/#]/g, '-')}`;
  callBackend('pty_close', { sessionId }).catch(() => { });
}

export function useTerminal(
  selectedWorktree: WorktreeListItem | null,
  mainWorkspace: MainWorkspaceStatus | null,
  workspacePathParam?: string,
  windowId?: string,
  // Only the primary non-shell cell may write the shared UI-restore snapshot;
  // secondary/shell cells would clobber it with their own (or null) state.
  persistSnapshot: boolean = true,
): UseTerminalReturn {
  const [terminalVisible, setTerminalVisible] = useState(false);
  const [terminalHeight, setTerminalHeightState] = useState<number>(() => {
    const viewportHeight = typeof window !== 'undefined' ? window.innerHeight : TERMINAL.MAX_HEIGHT;
    return clampTerminalHeight(TERMINAL.DEFAULT_HEIGHT, viewportHeight);
  });
  const [isResizing, setIsResizing] = useState(false);
  const resizeDragStartRef = useRef<{ y: number; height: number } | null>(null);
  const [activatedTerminals, setActivatedTerminals] = useState<Set<string>>(new Set());
  const [activeTerminalTab, setActiveTerminalTab] = useState<string | null>(null);
  // Global set of all ever-activated terminals — controls Terminal component mounting.
  // Only shrinks when a tab is explicitly closed. Survives worktree switches so PTY sessions stay alive.
  const [mountedTerminals, setMountedTerminals] = useState<Set<string>>(new Set());

  const [shellIntegrationMap, setShellIntegrationMap] = useState<Map<string, boolean>>(new Map());
  const [cwdOverrides, setCwdOverrides] = useState<Map<string, string>>(new Map());
  const [tabOrder, setTabOrder] = useState<string[]>([]);
  const [tabLabels, setTabLabels] = useState<Record<string, string>>({});
  const tabUiRef = useRef<TabUiState>({ order: [], labels: {} });
  const tabUiRootRef = useRef('');
  // Remember active tab, activated terminals & visibility per workspace root, so switching back restores them
  const activeTabPerWorkspace = useRef<Map<string, string>>(new Map());
  const activatedPerWorkspace = useRef<Map<string, Set<string>>>(new Map());
  const visiblePerWorkspace = useRef<Map<string, boolean>>(new Map());
  const prevWorkspaceRoot = useRef<string>('');

  // Unique client ID for self-echo filtering
  const clientIdRef = useRef(
    typeof crypto.randomUUID === 'function'
      ? crypto.randomUUID()
      : Array.from(crypto.getRandomValues(new Uint8Array(16)), b => b.toString(16).padStart(2, '0')).join('')
  );
  const broadcastTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const lastBroadcastTime = useRef<number>(0);
  // Bumped on local terminal UI mutations so a delayed getTerminalState()
  // from a worktree switch cannot overwrite an already-opened panel.
  const terminalStateEpochRef = useRef(0);
  const bumpTerminalStateEpoch = () => {
    terminalStateEpochRef.current += 1;
  };
  // sessionStorage snapshot is frozen until the next persistAndReload.
  // Apply it once for the matching worktree, never on later switches back.
  const uiRestoreConsumedRef = useRef(false);

  const currentWorkspaceRoot = selectedWorktree?.path || mainWorkspace?.path || '';
  const _isTauri = isTauri();

  const workspacePath = workspacePathParam || '';
  const worktreeName = selectedWorktree?.name || '';

  useEffect(() => {
    setMountedTerminals(prev => {
      let changed = false;
      const next = new Set(prev);
      for (const t of activatedTerminals) {
        if (!next.has(t)) { next.add(t); changed = true; }
      }
      return changed ? next : prev;
    });
  }, [activatedTerminals]);

  const activatedTerminalsRef = useRef(activatedTerminals);
  activatedTerminalsRef.current = activatedTerminals;
  const activeTerminalTabRef = useRef(activeTerminalTab);
  activeTerminalTabRef.current = activeTerminalTab;
  const terminalVisibleRef = useRef(terminalVisible);
  terminalVisibleRef.current = terminalVisible;

  const setTerminalHeight = useCallback((next: number | ((prev: number) => number)) => {
    setTerminalHeightState((prev) => {
      const viewportHeight = typeof window !== 'undefined' ? window.innerHeight : TERMINAL.MAX_HEIGHT;
      const resolved = typeof next === 'function' ? next(prev) : next;
      return clampTerminalHeight(resolved, viewportHeight);
    });
  }, []);

  const currentProjects: Array<{ name: string; path: string }> = selectedWorktree?.projects ||
    (mainWorkspace ? mainWorkspace.projects.map(p => ({
      name: p.name,
      path: `${mainWorkspace.path}/projects/${p.name}`
    })) : []);

  const baseTabs: TerminalTab[] = currentWorkspaceRoot ? [
    { name: i18next.t('terminal.workspace'), path: currentWorkspaceRoot, isRoot: true, isDuplicate: false },
    ...currentProjects.map(p => ({
      name: p.name,
      path: p.path,
      isRoot: false,
      isDuplicate: false
    }))
  ] : [];

  const duplicatedTabs: TerminalTab[] = Array.from(activatedTerminals)
    .filter(path => path.includes('#'))
    .map(path => {
      const basePath = path.split('#')[0];
      const suffix = path.split('#')[1];
      const baseTab = baseTabs.find(t => t.path === basePath);
      return {
        name: baseTab ? `${baseTab.name}-${suffix}` : basename(path),
        path,
        isRoot: false,
        isDuplicate: true
      };
    });

  const terminalTabs = [...baseTabs, ...duplicatedTabs];
  const terminalTabsRef = useRef(terminalTabs);
  terminalTabsRef.current = terminalTabs;

  const markShellIntegrationActive = useCallback((path: string) => {
    setShellIntegrationMap(prev => {
      if (prev.get(path)) return prev;
      return new Map(prev).set(path, true);
    });
  }, []);

  const updateTerminalCwd = useCallback((sessionPath: string, cwd: string) => {
    const basePath = sessionPath.split('#')[0];
    // If CWD matches the terminal's original directory, remove any override to restore original tab name
    if (cwd === basePath) {
      setCwdOverrides(prev => {
        if (!prev.has(sessionPath)) return prev;
        const next = new Map(prev);
        next.delete(sessionPath);
        return next;
      });
      return;
    }
    const dirName = cwd.split(/[/\\]/).pop() || cwd;
    if (!dirName) return;
    setCwdOverrides(prev => new Map(prev).set(sessionPath, dirName));
  }, []);

  const displayTabs = useMemo(() => {
    const labeled = terminalTabs.map(tab => {
      const custom = tabLabels[tab.path]?.trim();
      if (custom) return { ...tab, name: custom };
      const cwdName = cwdOverrides.get(tab.path);
      return cwdName ? { ...tab, name: cwdName } : tab;
    });
    return applyTabOrder(labeled, tabOrder);
  }, [terminalTabs, cwdOverrides, tabLabels, tabOrder]);

  const scheduleBroadcast = useCallback(() => {
    if (!workspacePath || !worktreeName) return;

    const doBroadcast = () => {
      const tabs = Array.from(activatedTerminalsRef.current);
      const active = activeTerminalTabRef.current;
      const visible = terminalVisibleRef.current;
      const clientId = clientIdRef.current;
      const sessionId = active ? `pty-${active.replace(/[#/\\]/g, '-')}` : null;

      if (import.meta.env.DEV) {
        console.log('[useTerminal] broadcast:', 'tabs:', tabs, 'active:', active);
      }

      if (_isTauri) {
        broadcastTerminalStateBackend(
          workspacePath, worktreeName, tabs, active, visible, clientId, sessionId
        ).catch(err => {
          console.error('[useTerminal] Failed to broadcast terminal state:', err);
        });
      } else {
        getWebSocketManager().broadcastTerminalState(
          workspacePath, worktreeName, tabs, active, visible, clientId, sessionId
        );
      }
      lastBroadcastTime.current = Date.now();
    };

    if (broadcastTimerRef.current) clearTimeout(broadcastTimerRef.current);

    const elapsed = Date.now() - lastBroadcastTime.current;
    if (elapsed >= TERMINAL.BROADCAST_RATE_LIMIT_MS) {
      doBroadcast();
    } else {
      broadcastTimerRef.current = setTimeout(doBroadcast,
        TERMINAL.BROADCAST_RATE_LIMIT_MS - elapsed);
    }
  }, [workspacePath, worktreeName, _isTauri]);

  // Save/restore terminal state on workspace root change
  useEffect(() => {
    const prev = prevWorkspaceRoot.current;

    if (prev && prev !== currentWorkspaceRoot) {
      if (tabUiRootRef.current === prev) saveTabUi(prev, tabUiRef.current);
      const currentTab = activeTerminalTabRef.current;
      if (currentTab) {
        activeTabPerWorkspace.current.set(prev, currentTab);
      }
      activatedPerWorkspace.current.set(prev, new Set(activatedTerminalsRef.current));
      visiblePerWorkspace.current.set(prev, terminalVisibleRef.current);
    }
    if (currentWorkspaceRoot && currentWorkspaceRoot !== prev) {
      const loaded = loadTabUi(currentWorkspaceRoot);
      tabUiRef.current = loaded;
      tabUiRootRef.current = currentWorkspaceRoot;
      setTabOrder(loaded.order);
      setTabLabels(loaded.labels);
      const snap = readUiRestoreSnapshot();
      const snapMatches = !uiRestoreConsumedRef.current
        && !!snap
        && snap.workspacePath === workspacePath
        && (snap.selectedWorktreeName || '') === (worktreeName || '');

      if (snapMatches) {
        uiRestoreConsumedRef.current = true;
        const restoredActivated = new Set(snap.activatedTerminals);
        const restoredTab = snap.activeTerminalTab && restoredActivated.has(snap.activeTerminalTab)
          ? snap.activeTerminalTab
          : null;
        setActivatedTerminals(restoredActivated);
        setTerminalVisible(snap.terminalVisible);
        setActiveTerminalTab(restoredTab);
        activatedTerminalsRef.current = restoredActivated;
        activeTerminalTabRef.current = restoredTab;
        terminalVisibleRef.current = snap.terminalVisible;
        if (snap.terminalHeight) setTerminalHeight(snap.terminalHeight);
        activatedPerWorkspace.current.set(currentWorkspaceRoot, restoredActivated);
        if (restoredTab) activeTabPerWorkspace.current.set(currentWorkspaceRoot, restoredTab);
        visiblePerWorkspace.current.set(currentWorkspaceRoot, snap.terminalVisible);
      } else {
        const savedActivated = activatedPerWorkspace.current.get(currentWorkspaceRoot);
        const savedTab = activeTabPerWorkspace.current.get(currentWorkspaceRoot);
        const savedVisible = visiblePerWorkspace.current.get(currentWorkspaceRoot);

        const restoredActivated = savedActivated || new Set<string>();
        const restoredTab = (savedTab && savedActivated?.has(savedTab)) ? savedTab : null;
        const restoredVisible = savedVisible ?? false;

        setActivatedTerminals(restoredActivated);
        setTerminalVisible(restoredVisible);
        setActiveTerminalTab(restoredTab);

        activatedTerminalsRef.current = restoredActivated;
        activeTerminalTabRef.current = restoredTab;
        terminalVisibleRef.current = restoredVisible;

        const wsRoot = currentWorkspaceRoot;
        const epochAtSwitch = terminalStateEpochRef.current;
        getTerminalState(workspacePath, worktreeName).then((cached) => {
          if (!cached || prevWorkspaceRoot.current !== wsRoot) return;
          if (epochAtSwitch !== terminalStateEpochRef.current) return;

          const cachedActivated = new Set(cached.activated_terminals);
          const localActivated = activatedTerminalsRef.current;
          const changed =
            cachedActivated.size !== localActivated.size ||
            !Array.from(cachedActivated).every(t => localActivated.has(t)) ||
            cached.active_terminal_tab !== activeTerminalTabRef.current ||
            cached.terminal_visible !== terminalVisibleRef.current;

          if (!changed) return;

          setActivatedTerminals(cachedActivated);
          setActiveTerminalTab(cached.active_terminal_tab);
          setTerminalVisible(cached.terminal_visible);

          activatedTerminalsRef.current = cachedActivated;
          activeTerminalTabRef.current = cached.active_terminal_tab;
          terminalVisibleRef.current = cached.terminal_visible;

          activatedPerWorkspace.current.set(wsRoot, cachedActivated);
          if (cached.active_terminal_tab) {
            activeTabPerWorkspace.current.set(wsRoot, cached.active_terminal_tab);
          }
          visiblePerWorkspace.current.set(wsRoot, cached.terminal_visible);
        }).catch(() => { });
      }
    }

    prevWorkspaceRoot.current = currentWorkspaceRoot;
  }, [currentWorkspaceRoot, workspacePath, worktreeName]);

  useEffect(() => {
    if (!persistSnapshot || !workspacePath) return;
    updateUiRestoreSnapshot({
      workspacePath,
      selectedWorktreeName: worktreeName || null,
      activatedTerminals: Array.from(activatedTerminals),
      activeTerminalTab,
      terminalVisible,
      terminalHeight,
    });
  }, [persistSnapshot, workspacePath, worktreeName, activatedTerminals, activeTerminalTab, terminalVisible, terminalHeight]);

  // Shared handler for incoming terminal state messages
  const handleTerminalStateMessage = useCallback((msg: {
    workspacePath?: string;
    worktreeName?: string;
    activatedTerminals: string[];
    activeTerminalTab: string | null;
    terminalVisible: boolean;
    clientId?: string;
  }) => {
    // Self-echo filter
    if (msg.clientId && msg.clientId === clientIdRef.current) return;

    const currentActivated = activatedTerminalsRef.current;
    const newActivatedTerminals = new Set(msg.activatedTerminals);
    const activatedChanged =
      newActivatedTerminals.size !== currentActivated.size ||
      !Array.from(newActivatedTerminals).every(t => currentActivated.has(t));

    if (activatedChanged ||
      msg.activeTerminalTab !== activeTerminalTabRef.current ||
      msg.terminalVisible !== terminalVisibleRef.current) {
      // Prune terminals the peer closed (present locally, absent in the new set) from the mount
      // set and per-terminal UI state, so a peer's tab-close no longer leaves a zombie Terminal
      // mounted here. UI-only: unmounting a Terminal stops reading but does not pty_close (the
      // peer that closed the tab already closed the backend PTY).
      const removed = [...currentActivated].filter(p => !newActivatedTerminals.has(p));
      if (removed.length > 0) {
        setMountedTerminals(prev => {
          const next = new Set(prev);
          for (const p of removed) next.delete(p);
          return next.size === prev.size ? prev : next;
        });
        setCwdOverrides(prev => {
          const next = new Map(prev);
          for (const p of removed) next.delete(p);
          return next.size === prev.size ? prev : next;
        });
        setShellIntegrationMap(prev => {
          const next = new Map(prev);
          for (const p of removed) next.delete(p);
          return next.size === prev.size ? prev : next;
        });
      }

      setActivatedTerminals(newActivatedTerminals);
      setActiveTerminalTab(msg.activeTerminalTab);
      setTerminalVisible(msg.terminalVisible);
    }
  }, []);

  // Terminal state sync subscription
  useEffect(() => {
    if (!selectedWorktree || !workspacePath || !worktreeName) return;

    let unsubscribe: (() => void) | undefined;

    if (_isTauri) {
      const unlisten = listen<{
        workspacePath: string;
        worktreeName: string;
        activatedTerminals: string[];
        activeTerminalTab: string | null;
        terminalVisible: boolean;
        clientId?: string;
      }>('terminal-state-update', (event) => {
        if (event.payload.workspacePath && event.payload.worktreeName &&
          (event.payload.workspacePath !== workspacePath || event.payload.worktreeName !== worktreeName)) {
          return;
        }
        handleTerminalStateMessage(event.payload);
      });

      unsubscribe = () => { unlisten.then(fn => fn()); };
    } else {
      const wsManager = getWebSocketManager();
      unsubscribe = wsManager.subscribeTerminalState(
        workspacePath,
        worktreeName,
        (msg) => {
          if (msg.workspacePath && msg.worktreeName &&
            (msg.workspacePath !== workspacePath || msg.worktreeName !== worktreeName)) {
            return;
          }
          handleTerminalStateMessage(msg);
        },
      );
    }

    return unsubscribe;
  }, [selectedWorktree, workspacePath, worktreeName, _isTauri, handleTerminalStateMessage]);

  // Terminal resize drag (mouse + touch)
  useEffect(() => {
    if (!isResizing) return;

    const handleMouseMove = (e: MouseEvent) => {
      if (!resizeDragStartRef.current) return;
      const delta = resizeDragStartRef.current.y - e.clientY;
      const newHeight = resizeDragStartRef.current.height + delta;
      setTerminalHeight(newHeight);
    };

    const handleTouchMove = (e: TouchEvent) => {
      e.preventDefault();
      if (!resizeDragStartRef.current) return;
      const delta = resizeDragStartRef.current.y - e.touches[0].clientY;
      const newHeight = resizeDragStartRef.current.height + delta;
      setTerminalHeight(newHeight);
    };

    const handleEnd = () => {
      setIsResizing(false);
    };

    document.addEventListener('mousemove', handleMouseMove);
    document.addEventListener('mouseup', handleEnd);
    document.addEventListener('touchmove', handleTouchMove, { passive: false });
    document.addEventListener('touchend', handleEnd);
    document.addEventListener('touchcancel', handleEnd);
    document.body.style.cursor = 'ns-resize';
    document.body.style.userSelect = 'none';

    return () => {
      document.removeEventListener('mousemove', handleMouseMove);
      document.removeEventListener('mouseup', handleEnd);
      document.removeEventListener('touchmove', handleTouchMove);
      document.removeEventListener('touchend', handleEnd);
      document.removeEventListener('touchcancel', handleEnd);
      document.body.style.cursor = '';
      document.body.style.userSelect = '';
    };
  }, [isResizing]);

  const startResize = useCallback((y: number) => {
    resizeDragStartRef.current = { y, height: terminalHeight };
    setIsResizing(true);
  }, [terminalHeight]);

  useEffect(() => {
    const handleWindowResize = () => {
      setTerminalHeight((prev) => prev);
    };

    window.addEventListener('resize', handleWindowResize);
    return () => window.removeEventListener('resize', handleWindowResize);
  }, [setTerminalHeight]);

  const handleTerminalTabClick = useCallback((projectPath: string) => {
    bumpTerminalStateEpoch();
    if (!terminalVisibleRef.current) setTerminalVisible(true);
    setActiveTerminalTab(projectPath);
    if (!activatedTerminalsRef.current.has(projectPath)) {
      setActivatedTerminals(prev => new Set(prev).add(projectPath));
    }

    terminalVisibleRef.current = true;
    activeTerminalTabRef.current = projectPath;
    if (!activatedTerminalsRef.current.has(projectPath)) {
      activatedTerminalsRef.current = new Set(activatedTerminalsRef.current).add(projectPath);
    }

    scheduleBroadcast();
    // Trigger terminal resize
    setTerminalHeight(prev => prev - TERMINAL.RESIZE_TRIGGER_OFFSET);
    setTimeout(() => {
      setTerminalHeight(prev => prev + TERMINAL.RESIZE_TRIGGER_OFFSET);
    }, TERMINAL.RESIZE_DELAY_MS);
  }, [scheduleBroadcast]);

  const handleCloseTerminalTab = useCallback((path: string) => {
    bumpTerminalStateEpoch();
    const newActivated = new Set(activatedTerminalsRef.current);
    newActivated.delete(path);
    setActivatedTerminals(newActivated);

    // Unmount terminal and close PTY
    setMountedTerminals(prev => { const next = new Set(prev); next.delete(path); return next; });
    closePtySession(path);

    // Clean up shell integration state for closed tab
    setCwdOverrides(prev => { const next = new Map(prev); next.delete(path); return next.size === prev.size ? prev : next; });
    setShellIntegrationMap(prev => { const next = new Map(prev); next.delete(path); return next.size === prev.size ? prev : next; });

    let newActiveTab = activeTerminalTabRef.current;
    if (activeTerminalTabRef.current === path) {
      const tabs = terminalTabsRef.current;
      const closedIndex = tabs.findIndex(t => t.path === path);
      const activatedArr = tabs.filter(t => newActivated.has(t.path));
      if (activatedArr.length > 0) {
        const after = activatedArr.find(t => tabs.indexOf(t) > closedIndex);
        const before = [...activatedArr].reverse().find(t => tabs.indexOf(t) < closedIndex);
        newActiveTab = (after || before)?.path ?? activatedArr[0].path;
      } else {
        newActiveTab = null;
      }
      setActiveTerminalTab(newActiveTab);
    }

    activatedTerminalsRef.current = newActivated;
    activeTerminalTabRef.current = newActiveTab;
    scheduleBroadcast();
  }, [scheduleBroadcast, windowId]);

  const handleCloseOtherTerminalTabs = useCallback((keepPath: string) => {
    bumpTerminalStateEpoch();
    const toClose = Array.from(activatedTerminalsRef.current).filter(p => p !== keepPath);
    if (toClose.length === 0) return;

    const newActivated = new Set([keepPath]);
    setActivatedTerminals(newActivated);

    setMountedTerminals(prev => {
      const next = new Set(prev);
      for (const p of toClose) next.delete(p);
      return next;
    });
    for (const p of toClose) closePtySession(p);

    // Clean up shell integration state for closed tabs
    setCwdOverrides(prev => { const next = new Map(prev); for (const p of toClose) next.delete(p); return next; });
    setShellIntegrationMap(prev => { const next = new Map(prev); for (const p of toClose) next.delete(p); return next; });

    setActiveTerminalTab(keepPath);
    activatedTerminalsRef.current = newActivated;
    activeTerminalTabRef.current = keepPath;
    scheduleBroadcast();
  }, [scheduleBroadcast, windowId]);

  const handleCloseAllTerminalTabs = useCallback(() => {
    bumpTerminalStateEpoch();
    const toClose = Array.from(activatedTerminalsRef.current);
    if (toClose.length === 0) return;

    const newActivated = new Set<string>();
    setActivatedTerminals(newActivated);

    setMountedTerminals(prev => {
      const next = new Set(prev);
      for (const p of toClose) next.delete(p);
      return next;
    });
    for (const p of toClose) closePtySession(p);

    // Clean up shell integration state for closed tabs only (preserve other workspaces' state)
    setCwdOverrides(prev => { const next = new Map(prev); for (const p of toClose) next.delete(p); return next; });
    setShellIntegrationMap(prev => { const next = new Map(prev); for (const p of toClose) next.delete(p); return next; });

    setActiveTerminalTab(null);
    activatedTerminalsRef.current = newActivated;
    activeTerminalTabRef.current = null;
    scheduleBroadcast();
  }, [scheduleBroadcast, windowId]);

  const persistTabUi = useCallback((next: TabUiState) => {
    tabUiRef.current = next;
    if (currentWorkspaceRoot) saveTabUi(currentWorkspaceRoot, next);
  }, [currentWorkspaceRoot]);

  const previewDuplicateName = useCallback((path: string) => {
    const basePath = path.split('#')[0];
    const suffix = nextDuplicateSuffix(basePath, activatedTerminalsRef.current);
    const baseTab = terminalTabsRef.current.find(t => t.path === basePath);
    return defaultDuplicateName(baseTab?.name ?? basename(basePath), suffix);
  }, []);

  const handleRenameTerminalTab = useCallback((path: string, name: string) => {
    const trimmed = name.trim();
    const next = { ...tabUiRef.current.labels };
    if (!trimmed) delete next[path];
    else next[path] = trimmed;
    setTabLabels(next);
    persistTabUi({ order: tabUiRef.current.order, labels: next });
  }, [persistTabUi]);

  const reorderTerminalTabs = useCallback((orderedPaths: string[]) => {
    setTabOrder(orderedPaths);
    persistTabUi({ order: orderedPaths, labels: tabUiRef.current.labels });
  }, [persistTabUi]);

  const handleDuplicateTerminal = useCallback((path: string, name?: string) => {
    bumpTerminalStateEpoch();
    const basePath = path.split('#')[0];
    const existing = activatedTerminalsRef.current;
    const suffix = nextDuplicateSuffix(basePath, existing);
    const duplicatePath = `${basePath}#${suffix}`;
    const baseTab = terminalTabsRef.current.find(t => t.path === basePath);
    const autoName = defaultDuplicateName(baseTab?.name ?? basename(basePath), suffix);
    const trimmed = name?.trim();
    if (trimmed && trimmed !== autoName) {
      const next = { ...tabUiRef.current.labels, [duplicatePath]: trimmed };
      setTabLabels(next);
      persistTabUi({ order: tabUiRef.current.order, labels: next });
    }
    const newActivated = new Set(existing).add(duplicatePath);
    setActivatedTerminals(newActivated);
    setActiveTerminalTab(duplicatePath);
    activatedTerminalsRef.current = newActivated;
    activeTerminalTabRef.current = duplicatePath;
    scheduleBroadcast();
  }, [scheduleBroadcast, persistTabUi]);

  const handleToggleTerminal = useCallback(() => {
    bumpTerminalStateEpoch();
    const newVisible = !terminalVisibleRef.current;
    setTerminalVisible(newVisible);
    terminalVisibleRef.current = newVisible;

    // Opening terminal with no active tab: auto-activate workspace root
    if (newVisible && !activeTerminalTabRef.current && currentWorkspaceRoot) {
      setActiveTerminalTab(currentWorkspaceRoot);
      if (!activatedTerminalsRef.current.has(currentWorkspaceRoot)) {
        const newActivated = new Set(activatedTerminalsRef.current).add(currentWorkspaceRoot);
        setActivatedTerminals(newActivated);
        activatedTerminalsRef.current = newActivated;
      }
      activeTerminalTabRef.current = currentWorkspaceRoot;
    }

    scheduleBroadcast();
  }, [currentWorkspaceRoot, scheduleBroadcast]);

  // Remove all terminals matching a path prefix (e.g. worktree archive)
  const cleanupTerminalsForPath = useCallback(async (pathPrefix: string) => {
    bumpTerminalStateEpoch();
    // Match the exact worktree path or a true child path (prefix + '/'), never a hyphen/name
    // sibling like `<prefix>-extra`. A bare startsWith over-matched siblings, so archiving one
    // worktree wiped a sibling worktree's terminals. Strip any '#<timestamp>' duplicated-tab
    // suffix and normalize Windows backslashes.
    const norm = (s: string) => s.replace(/\\/g, '/').replace(/\/+$/, '');
    const normalizedPrefix = norm(pathPrefix);
    const matches = (p: string) => {
      const base = norm(p.split('#')[0]);
      return base === normalizedPrefix || base.startsWith(`${normalizedPrefix}/`);
    };

    try {
      await closePtySessionsByPath(pathPrefix);
    } catch {
      // Ignore PTY cleanup failures and still clear local UI state.
    }

    setMountedTerminals(prev => {
      const next = new Set(prev);
      for (const p of prev) if (matches(p)) next.delete(p);
      return next.size === prev.size ? prev : next;
    });

    // Clean up shell integration state for archived terminals
    setCwdOverrides(prev => { const next = new Map(prev); for (const [k] of prev) if (matches(k)) next.delete(k); return next.size === prev.size ? prev : next; });
    setShellIntegrationMap(prev => { const next = new Map(prev); for (const [k] of prev) if (matches(k)) next.delete(k); return next.size === prev.size ? prev : next; });

    const newActivated = new Set(activatedTerminalsRef.current);
    for (const p of activatedTerminalsRef.current) {
      if (matches(p)) newActivated.delete(p);
    }
    setActivatedTerminals(newActivated);
    activatedTerminalsRef.current = newActivated;

    const nextActive =
      activeTerminalTabRef.current && matches(activeTerminalTabRef.current)
        ? Array.from(newActivated)[0] ?? null
        : activeTerminalTabRef.current;
    if (nextActive !== activeTerminalTabRef.current) {
      setActiveTerminalTab(nextActive);
      activeTerminalTabRef.current = nextActive;
    }

    if (newActivated.size === 0 && terminalVisibleRef.current) {
      setTerminalVisible(false);
      terminalVisibleRef.current = false;
    }

    for (const [key, set] of activatedPerWorkspace.current) {
      if (matches(key)) {
        activatedPerWorkspace.current.delete(key);
        activeTabPerWorkspace.current.delete(key);
      } else {
        for (const p of set) if (matches(p)) set.delete(p);
      }
    }
    scheduleBroadcast();
  }, [scheduleBroadcast]);

  // UI-only cleanup: clear local terminal state without closing backend PTY sessions.
  // Used when a grid cell is unmounted — other cells may still share the same PTY sessions.
  const cleanupTerminalUIForPath = useCallback((pathPrefix: string) => {
    bumpTerminalStateEpoch();
    // Path-boundary match (exact or `<prefix>/child`), not a bare startsWith that also caught
    // hyphen/name siblings like `<prefix>-extra`. Strip '#<timestamp>' tab suffixes.
    const norm = (s: string) => s.replace(/\\/g, '/').replace(/\/+$/, '');
    const normalizedPrefix = norm(pathPrefix);
    const matches = (p: string) => {
      const base = norm(p.split('#')[0]);
      return base === normalizedPrefix || base.startsWith(`${normalizedPrefix}/`);
    };

    setMountedTerminals(prev => {
      const next = new Set(prev);
      for (const p of prev) if (matches(p)) next.delete(p);
      return next.size === prev.size ? prev : next;
    });

    setCwdOverrides(prev => { const next = new Map(prev); for (const [k] of prev) if (matches(k)) next.delete(k); return next.size === prev.size ? prev : next; });
    setShellIntegrationMap(prev => { const next = new Map(prev); for (const [k] of prev) if (matches(k)) next.delete(k); return next.size === prev.size ? prev : next; });

    const newActivated = new Set(activatedTerminalsRef.current);
    for (const p of activatedTerminalsRef.current) {
      if (matches(p)) newActivated.delete(p);
    }
    setActivatedTerminals(newActivated);
    activatedTerminalsRef.current = newActivated;

    const nextActive =
      activeTerminalTabRef.current && matches(activeTerminalTabRef.current)
        ? Array.from(newActivated)[0] ?? null
        : activeTerminalTabRef.current;
    if (nextActive !== activeTerminalTabRef.current) {
      setActiveTerminalTab(nextActive);
      activeTerminalTabRef.current = nextActive;
    }

    if (newActivated.size === 0 && terminalVisibleRef.current) {
      setTerminalVisible(false);
      terminalVisibleRef.current = false;
    }

    for (const [key, set] of activatedPerWorkspace.current) {
      if (matches(key)) {
        activatedPerWorkspace.current.delete(key);
        activeTabPerWorkspace.current.delete(key);
      } else {
        for (const p of set) if (matches(p)) set.delete(p);
      }
    }
  }, []);

  return {
    terminalVisible,
    terminalHeight,
    isResizing,
    activatedTerminals,
    mountedTerminals,
    activeTerminalTab,
    terminalTabs: displayTabs,
    setTerminalVisible,
    setTerminalHeight,
    setIsResizing,
    startResize,
    handleTerminalTabClick,
    handleCloseTerminalTab,
    handleCloseOtherTerminalTabs,
    handleCloseAllTerminalTabs,
    handleDuplicateTerminal,
    handleRenameTerminalTab,
    reorderTerminalTabs,
    previewDuplicateName,
    handleToggleTerminal,
    cleanupTerminalsForPath,
    cleanupTerminalUIForPath,
    clientId: clientIdRef.current,
    markShellIntegrationActive,
    updateTerminalCwd,
    shellIntegrationMap,
  };
}
