import { useState, useEffect, useRef, useCallback, useImperativeHandle, forwardRef, useSyncExternalStore } from 'react';
import { useTranslation } from 'react-i18next';
import { addLog } from '@/lib/operationLog';
import { Button } from '@/components/ui/button';
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogFooter,
  DialogTitle,
  DialogDescription,
} from '@/components/ui/dialog';
import {
  Tooltip,
  TooltipContent,
  TooltipProvider,
  TooltipTrigger,
} from '@/components/ui/tooltip';

import {
  RefreshIcon,
  SyncIcon,
  GitMergeIcon,
  UploadIcon,
  WarningIcon,
  CloseIcon,
  TerminalIcon,
  DownloadIcon,
} from './Icons';
import { Pencil, HelpCircle } from 'lucide-react';
import {
  syncWithBaseBranch,
  pushToRemote,
  pullCurrentBranch,
  mergeToTestBranch,
  mergeToBaseBranch,
  getBranchDiffStats,
  checkRemoteBranchExists,
  fetchProjectRemote,
  cancelGitOperation,
  getGitDiff,
  commitAll,
  generateCommitMessage,
  checkCommitAiApiKey,
  getCommitAiEnabled,
  getCommitPrefixConfig,
  getGitUserGlobalConfig,
  setGitUserConfig,
  getSkipGitHooks,
  readIpcTimeoutSeconds,
  isTauri,
  type BranchDiffStats,
} from '@/lib/backend';
import {
  enqueueProjectGitAction,
  getProjectGitQueueState,
  isProjectGitBusy,
  markProjectGitCancelling,
  normalizeGitProjectKey,
  subscribeProjectGitQueue,
} from '@/lib/gitActionQueue';
import type { WorkspaceConfig } from '@/types';
import { renderCommitPrefix } from '@/lib/commit-prefix';
import { basename } from '@/lib/utils';

const AUTO_REFRESH_INTERVAL_MS = 60_000;
const AUTO_REFRESH_STAGGER_MS = 15_000;
const AUTO_REFRESH_SLOTS = 4;
const POST_OP_REFRESH_TIMEOUT_MS = 10_000;
const OP_STEP_I18N: Record<string, string> = {
  queued: 'git.opQueued',
  cancelling: 'git.opCancelling',
  fetch: 'git.opFetch',
  syncFetch: 'git.opFetch',
  checkout: 'git.opCheckout',
  merge: 'git.opMerge',
  push: 'git.opPush',
  pushRemote: 'git.opPush',
  restore: 'git.opRestore',
  syncMerge: 'git.opSyncMerge',
  pull: 'git.opPull',
  commitStage: 'git.opCommitStage',
  commitWrite: 'git.opCommit',
  commitGenerate: 'git.opGenerate',
  status: 'git.opStatus',
  syncLocal: 'git.opSyncLocal',
};
// Heuristic: detect merge conflict errors from git output
function isConflictError(msg: string): boolean {
  const lower = msg.toLowerCase();
  return lower.includes('conflict') || lower.includes('merge_conflict') || lower.includes('fix conflicts');
}

function truncateConflictMessage(msg: string, maxFiles = 5): string {
  // Guard against invalid input
  if (maxFiles <= 0) return msg;
  // Git conflict output: "file1.ts\nfile2.ts\nfile3.ts..." with <<<<<<<, =======, >>>>>>> markers
  // Filter out empty lines and conflict markers (<<<<<<<, =======, >>>>>>>)
  const lines = msg.split('\n').filter(l => {
    const trimmed = l.trim();
    return trimmed.length > 0 && !trimmed.startsWith('<<<<<<<') && !trimmed.startsWith('=======') && !trimmed.startsWith('>>>>>>>');
  });
  if (lines.length <= maxFiles) {
    return `Conflict in ${lines.length} file${lines.length === 1 ? '' : 's'}: ${lines.join(', ')}.`;
  }
  const shown = lines.slice(0, maxFiles).join(', ');
  const remaining = lines.length - maxFiles;
  return `Conflict in ${lines.length} files: ${shown}, and ${remaining} more. Resolve in editor or terminal.`;
}

const PROTECTED_MERGE_SOURCE_BRANCHES = new Set(['main', 'master', 'uat', 'test']);

type MergeBranchBlockReason = 'detached' | 'same' | 'protected' | null;

function getMergeSourceBranchBlock(
  currentBranch: string,
  targetBranch: string,
  baseBranch: string,
  testBranch: string,
): MergeBranchBlockReason {
  const cur = currentBranch.trim();
  if (!cur || cur === 'HEAD' || cur === 'unknown') return 'detached';
  const curLower = cur.toLowerCase();
  if (curLower === targetBranch.trim().toLowerCase()) return 'same';
  if (
    PROTECTED_MERGE_SOURCE_BRANCHES.has(curLower) ||
    (baseBranch.trim() && curLower === baseBranch.trim().toLowerCase()) ||
    (testBranch.trim() && curLower === testBranch.trim().toLowerCase())
  ) {
    return 'protected';
  }
  return null;
}

interface GitOperationsProps {
  projectPath: string;
  projectName: string;
  baseBranch: string;
  testBranch: string;
  currentBranch: string;
  worktreeDisplayName?: string;
  workspaceConfig?: WorkspaceConfig;
  onSilentRefresh?: () => void | Promise<unknown>;
  onOpenTerminal?: (path: string) => void;
  autoRefreshSlot?: number;
  initialStats?: BranchDiffStats;
  onStatsChanged?: (stats: BranchDiffStats) => void;
}

export interface GitBatchTriggerOptions {
  skipParentRefresh?: boolean;
}

export interface GitOperationsHandle {
  triggerSync: (options?: GitBatchTriggerOptions) => Promise<void>;
  triggerPull: (options?: GitBatchTriggerOptions) => Promise<void>;
  triggerRefresh: (options?: GitBatchTriggerOptions) => Promise<void>;
}

export const GitOperations = forwardRef<GitOperationsHandle, GitOperationsProps>(({
  projectPath,
  projectName,
  baseBranch,
  testBranch,
  currentBranch,
  worktreeDisplayName,
  workspaceConfig,
  onSilentRefresh,
  onOpenTerminal,
  autoRefreshSlot,
  initialStats,
  onStatsChanged,
}, ref) => {
  const { t } = useTranslation();
  const queueState = useSyncExternalStore(
    useCallback((listener) => subscribeProjectGitQueue(projectPath, listener), [projectPath]),
    useCallback(() => getProjectGitQueueState(projectPath), [projectPath]),
  );
  const [stats, setStats] = useState<BranchDiffStats | null>(() => initialStats ?? null);
  const [loading, setLoading] = useState(false);
  const [fetchingSyncing, setFetchingSyncing] = useState(false);
  const [activeAction, setActiveAction] = useState<'sync' | 'pull' | 'push' | 'mergeTest' | 'mergeBase' | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [errorPersistent, setErrorPersistent] = useState(false);
  const [success, setSuccess] = useState<string | null>(null);
  const [mergeStep, setMergeStep] = useState<string | null>(null);
  const [mergeStepTarget, setMergeStepTarget] = useState('');
  const [mergeStepCurrentBranch, setMergeStepCurrentBranch] = useState('');
  const [progressDone, setProgressDone] = useState(false);
  const [displayPercent, setDisplayPercent] = useState(10);
  const [elapsedSeconds, setElapsedSeconds] = useState(0);
  const [testBranchExists, setTestBranchExists] = useState<boolean | null>(null);
  const [baseBranchExists, setBaseBranchExists] = useState<boolean | null>(null);
  const [dismissing, setDismissing] = useState<'error' | 'success' | null>(null);
  const [showMergeBaseConfirm, setShowMergeBaseConfirm] = useState(false);
  const [showCommitDialog, setShowCommitDialog] = useState(false);
  const [generatingMessage, setGeneratingMessage] = useState(false);
  const [committing, setCommitting] = useState(false);
  const [prefixConfig, setPrefixConfig] = useState<{ templates: string[]; enabled: boolean; default_index: number }>({
    templates: ['[{{worktree-name}}]'],
    enabled: true,
    default_index: 0,
  });
  const [selectedPrefixIndex, setSelectedPrefixIndex] = useState(0);
  const [prefix, setPrefix] = useState('');
  const [content, setContent] = useState('');
  const errorTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const successTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const fetchingSyncingRef = useRef(fetchingSyncing);
  const activeActionRef = useRef(activeAction);
  const committingRef = useRef(committing);
  const queueBusyRef = useRef(queueState.busy);
  const progressDoneRef = useRef(progressDone);
  const lastExternalQueueStartRef = useRef<number | null>(null);
  const autoRefreshInFlightRef = useRef(false);
  const loadStatsVersionRef = useRef(0);
  const onStatsChangedRef = useRef(onStatsChanged);
  const onSilentRefreshRef = useRef(onSilentRefresh);
  const mergeProgressTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const progressStartedAtRef = useRef<number | null>(null);
  const stepStartedAtRef = useRef<number | null>(null);
  const lastProgressStepRef = useRef<string | null>(null);
  const progressGenRef = useRef(0);
  const acceptProgressRef = useRef(false);
  const hardTimeoutRejectRef = useRef<((err: Error) => void) | null>(null);


  useEffect(() => {
    onStatsChangedRef.current = onStatsChanged;
  }, [onStatsChanged]);

  useEffect(() => {
    onSilentRefreshRef.current = onSilentRefresh;
  }, [onSilentRefresh]);

  useEffect(() => {
    fetchingSyncingRef.current = fetchingSyncing;
  }, [fetchingSyncing]);

  useEffect(() => {
    activeActionRef.current = activeAction;
  }, [activeAction]);

  useEffect(() => {
    committingRef.current = committing;
  }, [committing]);

  useEffect(() => {
    queueBusyRef.current = queueState.busy;
  }, [queueState.busy]);

  useEffect(() => {
    progressDoneRef.current = progressDone;
  }, [progressDone]);

  useEffect(() => {
    if (!isTauri()) return;
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    const stopSafe = (stop?: () => void | Promise<void>) => {
      try {
        const result = stop?.();
        if (result && typeof result.catch === 'function') result.catch(() => {});
      } catch {
        // Tauri already dropped this listener (HMR or worktree switch).
      }
    };
    void import('@tauri-apps/api/event').then(async ({ listen }) => {
      const stop = await listen<{
        path: string;
        target: string;
        currentBranch: string;
        step: string;
      }>('git-progress', (event) => {
        const payload = event.payload;
        const incoming = normalizeGitProjectKey(payload.path);
        const local = normalizeGitProjectKey(projectPath);
        if (incoming !== local) return;
        if (
          !acceptProgressRef.current &&
          !activeActionRef.current &&
          !fetchingSyncingRef.current &&
          !committingRef.current &&
          !queueBusyRef.current &&
          !isProjectGitBusy(projectPath)
        ) return;
        if (
          progressDoneRef.current &&
          !activeActionRef.current &&
          !fetchingSyncingRef.current &&
          !committingRef.current
        ) {
          clearTimeout(mergeProgressTimerRef.current);
          progressGenRef.current += 1;
          setProgressDone(false);
        }
        if (payload.step !== lastProgressStepRef.current) {
          lastProgressStepRef.current = payload.step;
          stepStartedAtRef.current = Date.now();
        }
        setMergeStep(payload.step);
        setMergeStepTarget(payload.target);
        setMergeStepCurrentBranch(payload.currentBranch);
      });
      if (cancelled) stopSafe(stop);
      else unlisten = () => stopSafe(stop);
    });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [projectPath]);

  useEffect(() => {
    clearTimeout(mergeProgressTimerRef.current);
    progressGenRef.current += 1;
    const currentQueue = getProjectGitQueueState(projectPath);
    const startedAt = currentQueue.busy ? (currentQueue.startedAt ?? Date.now()) : null;
    progressStartedAtRef.current = startedAt;
    stepStartedAtRef.current = startedAt;
    lastProgressStepRef.current = null;
    lastExternalQueueStartRef.current = currentQueue.busy ? (currentQueue.startedAt ?? null) : null;
    activeActionRef.current = null;
    acceptProgressRef.current = false;
    setActiveAction(null);
    setMergeStep(null);
    setMergeStepTarget('');
    setMergeStepCurrentBranch('');
    setProgressDone(false);
    setElapsedSeconds(0);
    setDisplayPercent(10);
    setFetchingSyncing(false);
    hardTimeoutRejectRef.current = null;
  }, [projectPath]);

  const canCancelActiveOp =
    !generatingMessage && (activeAction !== null || fetchingSyncing || committing || queueState.busy);
  const isCancelling = queueState.cancelling;
  const progressVisible = Boolean(mergeStep || fetchingSyncing || queueState.busy);

  useEffect(() => {
    if (queueState.busy || activeAction || fetchingSyncing || committing || progressDone) return;
    if (!mergeStep) return;
    acceptProgressRef.current = false;
    setMergeStep(null);
  }, [queueState.busy, activeAction, fetchingSyncing, committing, progressDone, mergeStep]);

  useEffect(() => {
    if (!queueState.busy || activeAction || fetchingSyncing || committing) {
      if (!queueState.busy) {
        lastExternalQueueStartRef.current = null;
      } else if (queueState.startedAt != null) {
        lastExternalQueueStartRef.current = queueState.startedAt;
      }
      return;
    }
    if (queueState.startedAt == null || queueState.startedAt === lastExternalQueueStartRef.current) {
      return;
    }
    const previousTaskWasDone = progressDone;
    lastExternalQueueStartRef.current = queueState.startedAt;
    progressStartedAtRef.current = queueState.startedAt;
    stepStartedAtRef.current = queueState.startedAt;
    setElapsedSeconds(0);
    setDisplayPercent(10);
    if (previousTaskWasDone) {
      clearTimeout(mergeProgressTimerRef.current);
      progressGenRef.current += 1;
      lastProgressStepRef.current = null;
      setProgressDone(false);
      setMergeStep(null);
      setMergeStepTarget('');
      setMergeStepCurrentBranch('');
    }
  }, [queueState.busy, queueState.startedAt, activeAction, fetchingSyncing, committing, progressDone]);

  const handleCancelActiveOp = useCallback(() => {
    if (!canCancelActiveOp || isCancelling) return;
    markProjectGitCancelling(projectPath, true);
    setMergeStep('cancelling');
    void cancelGitOperation(projectPath).catch((err) => {
      console.error('[GitOps] cancelGitOperation failed:', err);
    });
  }, [canCancelActiveOp, isCancelling, projectPath]);

  useEffect(() => {
    if (progressDone) {
      setDisplayPercent(100);
      return;
    }
    if (!progressVisible) {
      acceptProgressRef.current = false;
      progressStartedAtRef.current = null;
      stepStartedAtRef.current = null;
      lastProgressStepRef.current = null;
      setMergeStep(null);
      setMergeStepTarget('');
      setMergeStepCurrentBranch('');
      setElapsedSeconds(0);
      setDisplayPercent(10);
      return;
    }
    if (progressStartedAtRef.current == null) {
      progressStartedAtRef.current = queueState.startedAt ?? Date.now();
    }
    if (stepStartedAtRef.current == null) {
      stepStartedAtRef.current = progressStartedAtRef.current;
    }
    const id = window.setInterval(() => {
      const now = Date.now();
      const startedAt = progressStartedAtRef.current ?? now;
      const stepStartedAt = stepStartedAtRef.current ?? startedAt;
      const elapsed = Math.floor((now - startedAt) / 1000);
      const stepElapsed = Math.floor((now - stepStartedAt) / 1000);
      setElapsedSeconds(elapsed);
      setDisplayPercent((prev) => {
        if (prev >= 90) return 99;
        return prev + 10;
      });
      if (canCancelActiveOp) {
        const timeoutSecs = readIpcTimeoutSeconds();
        if (stepElapsed >= timeoutSecs && hardTimeoutRejectRef.current) {
          const rejectHard = hardTimeoutRejectRef.current;
          hardTimeoutRejectRef.current = null;
          markProjectGitCancelling(projectPath, true);
          void cancelGitOperation(projectPath).catch(() => {});
          rejectHard(new Error(t('git.operationTimedOut', { seconds: timeoutSecs })));
          return;
        }
      }
    }, 400);
    return () => window.clearInterval(id);
  }, [progressVisible, progressDone, queueState.startedAt, canCancelActiveOp, projectPath, t]);

  const setErrorMsg = useCallback((msg: string | null, persistent = false) => {
    clearTimeout(errorTimerRef.current);
    setDismissing(null);
    setError(msg);
    setErrorPersistent(persistent);
    if (msg && !persistent) {
      errorTimerRef.current = setTimeout(() => {
        setDismissing('error');
        setTimeout(() => { setError(null); setDismissing(null); setErrorPersistent(false); }, 200);
      }, 8000);
    }
  }, []);

  const setSuccessWithAutoDismiss = useCallback((msg: string | null) => {
    clearTimeout(successTimerRef.current);
    setDismissing(null);
    setSuccess(msg);
    if (msg) {
      successTimerRef.current = setTimeout(() => {
        setDismissing('success');
        setTimeout(() => { setSuccess(null); setDismissing(null); }, 200);
      }, 5000);
    }
  }, []);
  const startProgress = (step: string, target = '', current = '') => {
    clearTimeout(mergeProgressTimerRef.current);
    const gen = ++progressGenRef.current;
    const now = Date.now();
    progressStartedAtRef.current = now;
    stepStartedAtRef.current = now;
    lastProgressStepRef.current = step;
    acceptProgressRef.current = true;
    setProgressDone(false);
    setDisplayPercent(10);
    setElapsedSeconds(0);
    setMergeStep(step);
    setMergeStepTarget(target);
    setMergeStepCurrentBranch(current);
    return gen;
  };
  const completeProgress = (gen: number) => {
    if (progressGenRef.current !== gen) return;
    acceptProgressRef.current = false;
    setProgressDone(true);
    clearTimeout(mergeProgressTimerRef.current);
    mergeProgressTimerRef.current = setTimeout(() => {
      if (progressGenRef.current !== gen) return;
      setMergeStep(null);
      setProgressDone(false);
    }, 600);
  };
  const dismissError = useCallback(() => {
    clearTimeout(errorTimerRef.current);
    setError(null);
    setDismissing(null);
    setErrorPersistent(false);
  }, []);

  const loadStats = useCallback(async (silent?: boolean) => {
    const version = ++loadStatsVersionRef.current;
    if (!silent) {
      setLoading(true);
      setError(null);
      setErrorPersistent(false);
    }
    try {
      const result = await getBranchDiffStats(projectPath, baseBranch, testBranch);
      if (version !== loadStatsVersionRef.current) {
        console.log('[GitOps] loadStats: discarded stale result (v' + version + ', current v' + loadStatsVersionRef.current + ')');
        return;
      }
      console.log('[GitOps] diff stats:', { projectPath, baseBranch, testBranch, result });
      setStats(result);
      onStatsChangedRef.current?.(result);
    } catch (err) {
      if (version !== loadStatsVersionRef.current) return;
      if (!silent) {
        setError(err instanceof Error ? err.message : String(err));
      } else {
        console.warn('[auto-refresh] loadStats failed silently:', err);
      }
    } finally {
      if (version === loadStatsVersionRef.current && !silent) setLoading(false);
    }
  }, [projectPath, baseBranch, testBranch]);

  const checkBranches = useCallback(async () => {
    if (!currentBranch || currentBranch === 'unknown') {
      setTestBranchExists(null);
      setBaseBranchExists(null);
      return;
    }
    try {
      const [testExists, baseExists] = await Promise.all([
        checkRemoteBranchExists(projectPath, testBranch),
        checkRemoteBranchExists(projectPath, baseBranch),
      ]);
      setTestBranchExists(testExists);
      setBaseBranchExists(baseExists);
    } catch (err) {
      console.error('Failed to check branches:', err);
    }
  }, [projectPath, testBranch, baseBranch, currentBranch]);

  const loadLocalState = useCallback(async () => {
    await Promise.all([loadStats(), checkBranches()]);
  }, [loadStats, checkBranches]);

  const syncRemoteState = useCallback(async () => {
    setFetchingSyncing(true);
    fetchingSyncingRef.current = true;
    try {
      await new Promise<void>((resolve, reject) => {
        hardTimeoutRejectRef.current = reject;
        fetchProjectRemote(projectPath).then(resolve, reject);
      });
      await loadLocalState();
    } finally {
      hardTimeoutRejectRef.current = null;
      setFetchingSyncing(false);
      fetchingSyncingRef.current = false;
    }
  }, [projectPath, loadLocalState]);
  useEffect(() => {
    loadLocalState();

    return () => {
      clearTimeout(errorTimerRef.current);
      clearTimeout(successTimerRef.current);
      clearTimeout(mergeProgressTimerRef.current);
    };
  }, [loadLocalState]);

  useEffect(() => {
    if (autoRefreshSlot == null) return;

    const normalizedSlot = ((autoRefreshSlot % AUTO_REFRESH_SLOTS) + AUTO_REFRESH_SLOTS) % AUTO_REFRESH_SLOTS;
    const staggerDelay = normalizedSlot * AUTO_REFRESH_STAGGER_MS;
    const initialDelay = staggerDelay === 0 ? AUTO_REFRESH_INTERVAL_MS : staggerDelay;
    let intervalId: ReturnType<typeof setInterval> | null = null;

    const runAutoRefresh = async () => {
      if (document.visibilityState === 'hidden') return;
      if (
        autoRefreshInFlightRef.current ||
        fetchingSyncingRef.current ||
        activeActionRef.current ||
        committingRef.current ||
        isProjectGitBusy(projectPath)
      ) {
        return;
      }

      autoRefreshInFlightRef.current = true;
      try {
        // Each project card refreshes its own diff stats. Triggering a
        // workspace-wide reload here ran one full worktree/main scan per
        // card (every 15s in the grid) and was the main source of slow
        // "Loading" periods. Workspace data refreshes on explicit actions.
        await loadStats(true);
      } finally {
        autoRefreshInFlightRef.current = false;
      }
    };

    const timeoutId = setTimeout(() => {
      void runAutoRefresh();
      intervalId = setInterval(() => {
        void runAutoRefresh();
      }, AUTO_REFRESH_INTERVAL_MS);
    }, initialDelay);

    return () => {
      clearTimeout(timeoutId);
      if (intervalId) clearInterval(intervalId);
    };
  }, [autoRefreshSlot, loadStats, projectPath]);

  const awaitParentRefresh = async () => {
    const maybePromise = onSilentRefreshRef.current?.();
    if (maybePromise && typeof (maybePromise as Promise<unknown>).then === 'function') {
      let timerId: ReturnType<typeof setTimeout> | undefined;
      try {
        await Promise.race([
          Promise.resolve(maybePromise).catch(() => {}),
          new Promise<void>((resolve) => {
            timerId = setTimeout(resolve, POST_OP_REFRESH_TIMEOUT_MS);
          }),
        ]);
      } finally {
        clearTimeout(timerId);
      }
    }
  };

  const runWithHardTimeout = <T,>(operation: () => Promise<T>): Promise<T> => {
    let settled = false;
    const opPromise = operation();
    return new Promise<T>((resolve, reject) => {
      const finishResolve = (val: T) => {
        if (settled) return;
        settled = true;
        hardTimeoutRejectRef.current = null;
        resolve(val);
      };
      const finishReject = (err: unknown) => {
        if (settled) return;
        settled = true;
        hardTimeoutRejectRef.current = null;
        reject(err);
      };
      hardTimeoutRejectRef.current = (err: Error) => finishReject(err);
      opPromise.then(finishResolve, finishReject);
    });
  };

  const runGitAction = async (
    action: NonNullable<typeof activeAction>,
    operation: () => Promise<string>,
    options?: GitBatchTriggerOptions,
  ) => {
    const skipParentRefresh = options?.skipParentRefresh ?? false;
    return enqueueProjectGitAction(projectPath, action, async () => {
      setActiveAction(action);
      activeActionRef.current = action;
      setErrorMsg(null);
      setSuccessWithAutoDismiss(null);
      let progressGen = progressGenRef.current;
      if (action === 'sync') progressGen = startProgress('syncFetch', baseBranch, currentBranch);
      else if (action === 'pull') progressGen = startProgress('pull', currentBranch, currentBranch);
      else if (action === 'push') progressGen = startProgress('pushRemote', currentBranch, currentBranch);
      else if (action === 'mergeTest') progressGen = startProgress('status', testBranch, currentBranch);
      else if (action === 'mergeBase') progressGen = startProgress('status', baseBranch, currentBranch);
      const actionName = action ?? 'unknown';
      addLog(projectPath, { level: 'info', operation: actionName, message: `Starting ${actionName}...` });
      try {
        const result = await runWithHardTimeout(operation);
        setSuccessWithAutoDismiss(result);
        addLog(projectPath, { level: 'success', operation: actionName, message: result || `${actionName} completed` });
        await Promise.all(
          skipParentRefresh
            ? [loadStats(), checkBranches()]
            : [loadStats(), checkBranches(), awaitParentRefresh()],
        );
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        addLog(projectPath, { level: 'error', operation: actionName, message: msg, detail: msg });
        setErrorMsg(msg, isConflictError(msg));
        // Silently refresh stats/branch state after failure or cancellation so UI never acts on stale branch info.
        await Promise.all(
          skipParentRefresh
            ? [loadStats(true), checkBranches()]
            : [loadStats(true), checkBranches(), awaitParentRefresh()],
        );
      } finally {
        hardTimeoutRejectRef.current = null;
        setActiveAction(null);
        activeActionRef.current = null;
        completeProgress(progressGen);
      }
    });
  };

  useImperativeHandle(ref, () => ({
    triggerSync: (options?: GitBatchTriggerOptions) =>
      runGitAction('sync', () => syncWithBaseBranch(projectPath, baseBranch), options),
    triggerPull: (options?: GitBatchTriggerOptions) =>
      runGitAction('pull', () => pullCurrentBranch(projectPath), options),
    triggerRefresh: (options?: GitBatchTriggerOptions) => handleRefresh(options),
  }));

  const handleRefresh = async (options?: GitBatchTriggerOptions) => {
    const skipParentRefresh = options?.skipParentRefresh ?? false;
    return enqueueProjectGitAction(projectPath, 'refresh', async () => {
      const progressGen = startProgress('syncFetch', baseBranch, currentBranch);
      try {
        await syncRemoteState();
        addLog(projectPath, { level: 'success', operation: 'refresh', message: 'Remote state synced' });
        if (!skipParentRefresh) {
          await awaitParentRefresh();
        }
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        addLog(projectPath, { level: 'error', operation: 'refresh', message: msg, detail: msg });
        setErrorMsg(msg);
        await Promise.all(
          skipParentRefresh
            ? [loadStats(true)]
            : [loadStats(true), awaitParentRefresh()],
        );
      } finally {
        hardTimeoutRejectRef.current = null;
        completeProgress(progressGen);
      }
    });
  };

  const mergeTestBranchBlock = getMergeSourceBranchBlock(currentBranch, testBranch, baseBranch, testBranch);
  const mergeBaseBranchBlock = getMergeSourceBranchBlock(currentBranch, baseBranch, baseBranch, testBranch);

  const formatBranchBlockTip = (reason: MergeBranchBlockReason, target: string): string => {
    if (reason === 'detached') return t('git.mergeBlockedDetached', { target });
    if (reason === 'same') return t('git.mergeBlockedSameBranch', { target });
    if (reason === 'protected') return t('git.mergeBlockedProtected', { current: currentBranch, target });
    return '';
  };

  const handleMergeTestClick = () => {
    if (mergeTestBranchBlock || isProjectGitBusy(projectPath)) return;
    void runGitAction('mergeTest', () => mergeToTestBranch(projectPath, testBranch));
  };

  const handleMergeBaseClick = () => {
    if (mergeBaseBranchBlock || isProjectGitBusy(projectPath)) return;
    setShowMergeBaseConfirm(true);
  };

  const confirmMergeBase = () => {
    if (mergeBaseBranchBlock || isProjectGitBusy(projectPath)) {
      setShowMergeBaseConfirm(false);
      return;
    }
    setShowMergeBaseConfirm(false);
    void runGitAction('mergeBase', () => mergeToBaseBranch(projectPath, baseBranch));
  };
  const computePrefix = useCallback((
    config: { templates: string[]; enabled: boolean },
    prefixIndex: number,
  ): string => {
    if (!config.enabled || config.templates.length === 0) return '';
    if (prefixIndex >= config.templates.length) return ''; // "无" option
    const template = config.templates[prefixIndex] ?? '';
    if (!template) return '';
    const repoName = basename(projectPath);
    return renderCommitPrefix(template, {
      worktreeName: worktreeDisplayName || repoName,
      projectName,
      branchName: currentBranch,
      repoName,
    });
  }, [projectPath, projectName, currentBranch, worktreeDisplayName]);

  // stripPrefix removed - now prefix and content are separate states

  const handleCommitClick = async () => {
    setShowCommitDialog(true);
    setPrefix('');
    setContent('');
    setGeneratingMessage(true);
    startProgress('commitGenerate');
    try {
      const commitAiEnabled = await getCommitAiEnabled();

      let config: { templates: string[]; enabled: boolean; default_index: number };
      try {
        config = await getCommitPrefixConfig();
        setPrefixConfig(config);
        console.log('[commit] got prefix config:', config);
      } catch {
        config = { templates: ['[{{worktree-name}}]'], enabled: true, default_index: 0 };
        setPrefixConfig(config);
        console.log('[commit] fallback prefix config');
      }

      const projectConfig = workspaceConfig?.projects.find((p: { name: string }) => p.name === projectName);
      console.log('[commit] projectConfig:', projectConfig);
      // 优先使用 project 的 commit_prefix_index，如果没有则使用全局 default_index
      let prefixIndex = projectConfig?.commit_prefix_index;
      console.log('[commit] raw prefixIndex from project:', prefixIndex);
      if (prefixIndex == null) {
        prefixIndex = config.default_index;
      }
      if (prefixIndex < 0 || prefixIndex > config.templates.length) prefixIndex = 0;
      console.log('[commit] final prefixIndex:', prefixIndex, 'templates.length:', config.templates.length, 'default_index:', config.default_index);
      setSelectedPrefixIndex(prefixIndex);

      const computedPrefix = computePrefix(config, prefixIndex);
      console.log('[commit] computedPrefix:', computedPrefix);
      setPrefix(computedPrefix);

      if (commitAiEnabled && (await checkCommitAiApiKey())) {
        const diff = await getGitDiff(projectPath);
        const msg = await generateCommitMessage(diff);
        setContent(msg);
      }
      // If AI is disabled or no key is configured, leave content empty with placeholder.
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      if (msg.includes('No changes')) {
        setShowCommitDialog(false);
        setErrorMsg(t('git.noChanges'));
      } else {
        setPrefix('');
        setContent('');
        setErrorMsg(msg);
      }
    } finally {
      setGeneratingMessage(false);
      setMergeStep(null);
    }
  };

  const handleRegenerateMessage = async () => {
    setGeneratingMessage(true);
    startProgress('commitGenerate');
    try {
      const commitAiEnabled = await getCommitAiEnabled();
      if (!commitAiEnabled) {
        return;
      }
      const hasKey = await checkCommitAiApiKey();
      if (!hasKey) {
        // No API key - nothing to regenerate, just clear generating state
        return;
      }
      const diff = await getGitDiff(projectPath);
      const msg = await generateCommitMessage(diff);
      setContent(msg);
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : String(err));
    } finally {
      setGeneratingMessage(false);
      setMergeStep(null);
    }
  };

  const handlePrefixChange = (index: number) => {
    const newIndex = index;
    setSelectedPrefixIndex(newIndex);
    const newPrefix = computePrefix(prefixConfig, newIndex);
    setPrefix(newPrefix);
  };

  const handlePrefixToContent = () => {
    if (!prefix) return;
    const newContent = prefix + (content ? ' ' + content : '');
    setContent(newContent.trimStart());
    setPrefix('');
    // 切换到"无"选项（索引 = 模板数量，超出范围表示无前缀）
    setSelectedPrefixIndex(prefixConfig.templates.length);
  };

  const handleConfirmCommit = async (withPush: boolean) => {
    const fullMessage = (prefix + content).trim();
    if (!fullMessage || isProjectGitBusy(projectPath)) return;
    await enqueueProjectGitAction(projectPath, 'commit', async () => {
      setCommitting(true);
      committingRef.current = true;
      let progressGen = startProgress('commitStage');
      try {
        const projectConfig = workspaceConfig?.projects.find((p: { name: string }) => p.name === projectName);
        const globalConfig = await getGitUserGlobalConfig();
        const resolvedName = projectConfig?.git_user_name || globalConfig.name;
        const resolvedEmail = projectConfig?.git_user_email || globalConfig.email;
        if (resolvedName || resolvedEmail) {
          await setGitUserConfig(projectPath, { name: resolvedName, email: resolvedEmail });
        }
        const skipHooks = await getSkipGitHooks();
        await runWithHardTimeout(() => commitAll(projectPath, fullMessage, resolvedName, resolvedEmail, skipHooks));
        setShowCommitDialog(false);
        if (withPush) {
          progressGen = startProgress('pushRemote', currentBranch, currentBranch);
          try {
            await runWithHardTimeout(() => pushToRemote(projectPath));
            setSuccessWithAutoDismiss(t('git.commitAndPushSuccess'));
          } catch (pushErr) {
            setSuccessWithAutoDismiss(t('git.commitSuccess'));
            setErrorMsg(pushErr instanceof Error ? pushErr.message : String(pushErr));
          }
        } else {
          setSuccessWithAutoDismiss(t('git.commitSuccess'));
        }
        await Promise.all([loadStats(), checkBranches(), awaitParentRefresh()]);
      } catch (err) {
        setErrorMsg(err instanceof Error ? err.message : String(err));
        await Promise.all([loadStats(true), checkBranches(), awaitParentRefresh()]);
      } finally {
        hardTimeoutRejectRef.current = null;
        setCommitting(false);
        committingRef.current = false;
        completeProgress(progressGen);
      }
    });
  };

  // Smart Commit & Push: if uncommitted changes → commit dialog, else just push
  const handleCommitAndPush = async () => {
    if (isProjectGitBusy(projectPath)) return;
    if (stats && stats.changed_files > 0) {
      // Has uncommitted changes → show commit dialog (will auto-push after commit)
      handleCommitClick();
    } else {
      // No uncommitted changes → just push
      void runGitAction('push', () => pushToRemote(projectPath));
    }
  };


  const actionsDisabled = fetchingSyncing || activeAction !== null || committing || queueState.busy;
  return (
    <div className="space-y-3">
      {error && (
        <div
          className={`p-2 rounded text-xs transition-opacity duration-200 ${errorPersistent
            ? 'bg-[var(--color-error)]/10 border border-[var(--color-error)]/30'
            : 'bg-[var(--color-error)]/10 border border-[var(--color-error)]/20 cursor-pointer'
            } ${dismissing === 'error' ? 'opacity-0' : 'opacity-100'}`}
          onClick={errorPersistent ? undefined : dismissError}
        >
          <div className="flex items-center justify-between gap-2">
            <span className="text-[var(--color-error)] flex-1 whitespace-pre-wrap break-all">
              {isConflictError(error) ? truncateConflictMessage(error) : error}
            </span>
            <button
              onClick={(e) => { e.stopPropagation(); dismissError(); }}
              className="shrink-0 p-0.5 rounded hover:bg-[var(--color-error)]/30 transition-colors"
            >
              <CloseIcon className="w-3 h-3 text-[var(--color-error)]" />
            </button>
          </div>
          {errorPersistent && onOpenTerminal && (
            <button
              onClick={(e) => {
                e.stopPropagation();
                onOpenTerminal(projectPath);
              }}
              className="mt-1.5 flex items-center gap-1.5 text-[var(--color-error)] hover:text-[var(--color-error)] transition-colors text-xs bg-[var(--color-error)]/20 hover:bg-[var(--color-error)]/30 rounded px-2 py-2 min-h-[44px]"
            >
              <TerminalIcon className="w-3 h-3" />
              <span>{t('git.openTerminalToResolve')}</span>
            </button>
          )}
        </div>
      )}
      {success && (
        <div
          className={`p-2 bg-[var(--color-success)]/10 border border-[var(--color-success)]/30 rounded text-[var(--color-success)] text-xs transition-opacity duration-200 cursor-pointer flex items-center justify-between gap-2 ${dismissing === 'success' ? 'opacity-0' : 'opacity-100'}`}
          onClick={() => { clearTimeout(successTimerRef.current); setSuccess(null); setDismissing(null); }}
        >
          <span className="whitespace-pre-wrap">{success}</span>
          <CloseIcon className="w-3 h-3 shrink-0 text-[var(--color-success)]" />
        </div>
      )}
      {progressVisible && (
        <div className="space-y-1.5">
          <div className="h-2.5 w-full rounded-full bg-[var(--color-bg-elevated)] overflow-hidden">
            <div
              className={`h-full rounded-full bg-[var(--color-accent)] ${
                progressDone ? 'transition-[width] duration-200' : 'transition-[width] duration-300 ease-out'
              }`}
              style={{ width: `${displayPercent}%` }}
            />
          </div>
          <div className="flex items-center justify-between gap-2 text-xs font-mono text-[var(--color-accent)]">
            <span className="truncate min-w-0">
              {isCancelling
                ? t('git.opCancelling')
                : mergeStep
                  ? queueState.activeAction === 'switchBranch' && mergeStep === 'checkout'
                    ? t('git.opSwitchCheckout', { branch: mergeStepTarget || currentBranch })
                    : t(OP_STEP_I18N[mergeStep] ?? 'git.merging', {
                        branch: mergeStep === 'restore' ? mergeStepCurrentBranch : (mergeStepTarget || currentBranch),
                      })
                  : queueState.busy
                    ? queueState.activeAction === 'switchBranch'
                      ? t('git.switchingBranch')
                      : t('git.opQueued')
                    : t('git.syncRemote')}
            </span>
            <div className="flex items-center gap-2 shrink-0">
              {queueState.queuedCount > 0 && (
                <span className="text-[11px] font-sans text-[var(--color-text-muted)]">
                  {t('git.queuedCount', { count: queueState.queuedCount })}
                </span>
              )}
              <span className="tabular-nums">{elapsedSeconds}s</span>
              {canCancelActiveOp && !progressDone && (
                <button
                  type="button"
                  onClick={handleCancelActiveOp}
                  disabled={isCancelling}
                  className="px-1.5 py-0.5 rounded text-[11px] font-sans border border-[var(--color-border)] text-[var(--color-text-secondary)] hover:text-[var(--color-error)] hover:border-[var(--color-error)]/40 hover:bg-[var(--color-error)]/10 disabled:opacity-50 transition-colors"
                >
                  {isCancelling ? t('git.cancellingShort') : t('git.cancelOperation')}
                </button>
              )}
            </div>
          </div>
        </div>
      )}

      <div className="flex items-center justify-between gap-2">
        <div className="text-xs text-[var(--color-text-secondary)]">
          {loading ? (
            <span className="flex items-center gap-1">
              <RefreshIcon className="w-3 h-3 animate-spin" />
              {t('common.loading')}
            </span>
          ) : stats ? (
            <div className="flex flex-wrap gap-x-3 gap-y-0.5">
              <span>{t('git.aheadCommits', { count: stats.ahead })}</span>
              <span>{t('git.behindCommits', { count: stats.behind })}</span>
              <span>{t('git.changedFiles', { count: stats.changed_files })}</span>
            </div>
          ) : null}
        </div>
        <Button
          variant="ghost"
          size="sm"
          onClick={() => { if (!isProjectGitBusy(projectPath)) void handleRefresh(); }}
          disabled={loading || actionsDisabled}
          className="h-6 px-2 max-sm:h-8 max-sm:w-8 max-sm:p-0 shrink-0"
        >
          <RefreshIcon className={`w-3 h-3 ${(loading || fetchingSyncing) ? 'animate-spin' : ''}`} />
        </Button>
      </div>
      <div className="flex flex-col gap-2">
        <div className="grid grid-cols-1 min-[360px]:grid-cols-3 gap-2">
          <Button
            variant="secondary"
            size="sm"
            onClick={() => { if (!isProjectGitBusy(projectPath)) void runGitAction('sync', () => syncWithBaseBranch(projectPath, baseBranch)); }}
            disabled={loading || baseBranchExists === false || actionsDisabled}
            className={`text-xs min-w-0 max-sm:h-10${activeAction === 'sync' ? ' disabled:opacity-100' : ''}`}
            title={baseBranchExists === false ? t('git.remoteBranchNotExists', { branch: baseBranch }) : ''}
          >
            <SyncIcon className="w-3 h-3 mr-1 shrink-0" />
            <span className="truncate">{activeAction === 'sync' ? t('git.syncing') : t('git.syncBranch', { branch: baseBranch })}</span>
          </Button>

          <Button
            variant="secondary"
            size="sm"
            onClick={() => { if (!isProjectGitBusy(projectPath)) void runGitAction('pull', () => pullCurrentBranch(projectPath)); }}
            disabled={loading || actionsDisabled}
            className={`text-xs min-w-0 max-sm:h-10${activeAction === 'pull' ? ' disabled:opacity-100' : ''}`}
          >
            <DownloadIcon className="w-3 h-3 mr-1 shrink-0" />
            <span className="truncate">{activeAction === 'pull' ? t('git.pulling') : t('git.pull')}</span>
          </Button>

          <Button
            variant="secondary"
            size="sm"
            onClick={handleCommitAndPush}
            disabled={loading || actionsDisabled || committing}
            className={`text-xs min-w-0 max-sm:h-10${activeAction === 'push' || committing ? ' disabled:opacity-100' : ''}`}
          >
            <UploadIcon className="w-3 h-3 mr-1 shrink-0" />
            <span className="truncate">
              {committing
                ? t('git.committing')
                : activeAction === 'push'
                  ? t('git.pushing')
                  : stats && stats.changed_files > 0
                    ? t('git.commitAndPush')
                    : t('git.pushLabel')}
            </span>
          </Button>
        </div>

        <TooltipProvider delayDuration={300}>
        <div className="grid grid-cols-1 min-[340px]:grid-cols-2 gap-2">
          {(() => {
            const mergeTestTip = formatBranchBlockTip(mergeTestBranchBlock, testBranch)
              || (testBranchExists === false ? t('git.remoteBranchNotExists', { branch: testBranch }) : '')
              || ((stats?.ahead_of_test ?? 0) >= 100 ? t('git.tooManyCommitsToMerge', { branch: testBranch, count: stats?.ahead_of_test ?? 0 }) : '');
            const mergeTestBtn = (
              <Button
                variant="secondary"
                size="sm"
                onClick={handleMergeTestClick}
                disabled={loading || !!mergeTestBranchBlock || testBranchExists === false || actionsDisabled || (stats?.ahead_of_test ?? 0) >= 100}
                className={`text-xs min-w-0 w-full max-sm:h-10${activeAction === 'mergeTest' ? ' disabled:opacity-100' : ''}`}
              >
                <GitMergeIcon className="w-3 h-3 mr-1 shrink-0" />
                <span className="truncate">{activeAction === 'mergeTest' ? t('git.merging') : t('git.mergeToBranch', { branch: testBranch })}</span>
              </Button>
            );
            return mergeTestTip ? (
              <Tooltip>
                <TooltipTrigger asChild><span>{mergeTestBtn}</span></TooltipTrigger>
                <TooltipContent side="bottom"><p>{mergeTestTip}</p></TooltipContent>
              </Tooltip>
            ) : mergeTestBtn;
          })()}

          {(() => {
            const mergeBaseTip = formatBranchBlockTip(mergeBaseBranchBlock, baseBranch)
              || (baseBranchExists === false ? t('git.remoteBranchNotExists', { branch: baseBranch }) : '')
              || ((stats?.ahead ?? 0) >= 100 ? t('git.tooManyCommitsToMerge', { branch: baseBranch, count: stats?.ahead ?? 0 }) : '');
            const mergeBaseBtn = (
              <Button
                variant="secondary"
                size="sm"
                onClick={handleMergeBaseClick}
                disabled={loading || !!mergeBaseBranchBlock || baseBranchExists === false || actionsDisabled || (stats?.ahead ?? 0) >= 100}
                className={`text-xs min-w-0 w-full max-sm:h-10 border-orange-500/40 hover:bg-orange-500/10 hover:border-orange-500/60${activeAction === 'mergeBase' ? ' disabled:opacity-100' : ''}`}
              >
                <GitMergeIcon className="w-3 h-3 mr-1 shrink-0 text-orange-400 [[data-theme$='-light']_&]:text-orange-600" />
                <span className="truncate text-orange-300 [[data-theme$='-light']_&]:text-orange-700">{activeAction === 'mergeBase' ? t('git.merging') : t('git.mergeToBranch', { branch: baseBranch })}</span>
              </Button>
            );
            return mergeBaseTip ? (
              <Tooltip>
                <TooltipTrigger asChild><span>{mergeBaseBtn}</span></TooltipTrigger>
                <TooltipContent side="bottom"><p>{mergeBaseTip}</p></TooltipContent>
              </Tooltip>
            ) : mergeBaseBtn;
          })()}
        </div>
        </TooltipProvider>
      </div>


      {(testBranchExists === false || baseBranchExists === false) && (
        <div className="text-xs text-[var(--color-warning)]/80 flex items-center gap-1">
          <WarningIcon className="w-3.5 h-3.5 text-[var(--color-warning)]" />
          <span>
            {testBranchExists === false && t('git.remoteBranchNotExists', { branch: testBranch })}
            {testBranchExists === false && baseBranchExists === false && ', '}
            {baseBranchExists === false && t('git.remoteBranchNotExists', { branch: baseBranch })}
          </span>
        </div>
      )}

      {/* Merge to Base confirmation dialog */}
      <Dialog open={showMergeBaseConfirm} onOpenChange={setShowMergeBaseConfirm}>
        <DialogContent className="max-w-[420px]">
          <DialogHeader>
            <DialogTitle>{t('git.mergeBaseConfirmTitle')}</DialogTitle>
            <DialogDescription>
              {t('git.mergeBaseConfirmDesc', { current: currentBranch, base: baseBranch, count: stats?.ahead ?? 0 })}
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="secondary" onClick={() => setShowMergeBaseConfirm(false)}>
              {t('common.cancel')}
            </Button>
            <Button
              onClick={confirmMergeBase}
              disabled={actionsDisabled || !!mergeBaseBranchBlock}
              className="bg-orange-600 hover:bg-orange-700 text-white"
            >
              {t('git.confirmMergeBase')}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      {/* Commit dialog */}
      <Dialog open={showCommitDialog} onOpenChange={setShowCommitDialog}>
        <DialogContent className="max-w-[640px]">
          <DialogHeader>
            <DialogTitle>{t('git.commitMessage')}</DialogTitle>
            <DialogDescription>
              {generatingMessage ? t('git.generating') : t('git.commitAll')}
            </DialogDescription>
          </DialogHeader>
          <div className="space-y-3">
            {/* Content area with prefix block + textarea */}
            <div className="bg-[var(--color-bg-surface)] border border-[var(--color-border)] rounded-lg overflow-hidden focus-within:border-[var(--color-accent)]">
              {/* Prefix block */}
              {prefixConfig.enabled && prefix && (
                <div
                  onClick={handlePrefixToContent}
                  className="flex items-center gap-1.5 px-3 py-1.5 bg-[var(--color-accent)]/10 border-b border-[var(--color-border)]/50 text-xs text-[var(--color-accent)] cursor-pointer hover:bg-[var(--color-accent)]/15 transition-colors select-none"
                  title={t('git.clickPrefixToEdit', '点击将前缀转换为可编辑内容')}
                >
                  <Pencil className="w-3 h-3 text-[var(--color-accent)]/70 shrink-0" />
                  <span className="font-mono truncate">{prefix}</span>
                </div>
              )}
              {/* Content textarea */}
              <textarea
                value={content}
                onChange={(e) => {
                  setContent(e.target.value);
                }}
                placeholder={generatingMessage ? t('git.generating') : t('git.commitMessagePlaceholder', '输入 commit 内容...')}
                disabled={generatingMessage}
                className="w-full bg-transparent p-3 text-base sm:text-sm text-[var(--color-text-primary)] placeholder-[var(--color-text-muted)] resize-none focus:outline-none"
                rows={4}
              />
            </div>

            {/* Preview of full message */}
            {(prefix || content) && (
              <div className="text-xs text-[var(--color-text-muted)] bg-[var(--color-bg-base)]/50 rounded px-2 py-1.5 border border-[var(--color-border)]/30">
                <span className="text-[var(--color-text-secondary)]">{t('git.preview', '预览')}:</span>{' '}
                <span className="text-[var(--color-text-secondary)] font-mono">{(prefix + content) || t('git.emptyMessage', '(空)')}</span>
              </div>
            )}

            <div className="flex items-center gap-2">
              {/* Prefix selector + tooltip group */}
              {prefixConfig.enabled && prefixConfig.templates.length > 0 && (
                <div className="flex items-center gap-1 flex-1 min-w-0">
                  {/* Desktop: horizontal pills */}
                  <div className="hidden min-[480px]:flex gap-1 flex-wrap">
                    {prefixConfig.templates.map((tpl, i) => (
                      <button
                        key={i}
                        onClick={() => handlePrefixChange(i)}
                        className={`text-[10px] px-2 py-0.5 rounded transition-colors ${
                          selectedPrefixIndex === i
                            ? 'bg-[var(--color-accent)] text-[var(--color-accent-fg)]'
                            : 'bg-[var(--color-bg-surface)] text-[var(--color-text-secondary)] hover:bg-[var(--color-bg-elevated)]'
                        }`}
                      >
                        {tpl}
                      </button>
                    ))}
                    <button
                      onClick={handlePrefixToContent}
                      className={`text-[10px] px-2 py-0.5 rounded transition-colors ${
                        selectedPrefixIndex === prefixConfig.templates.length
                          ? 'bg-[var(--color-accent)]/80 text-[var(--color-accent-fg)]'
                          : 'bg-[var(--color-bg-surface)] text-[var(--color-text-muted)] hover:bg-[var(--color-bg-elevated)]'
                      }`}
                    >
                      {t('git.noPrefix')}
                    </button>
                  </div>

                  {/* Mobile: native dropdown */}
                  <select
                    className="min-[480px]:hidden w-full bg-[var(--color-bg-surface)] border border-[var(--color-border)] text-[var(--color-text-primary)] rounded-md h-10 px-2.5 text-base focus:outline-none focus:ring-2 focus:ring-[var(--color-accent)]/40 disabled:opacity-50"
                    value={selectedPrefixIndex}
                    onChange={(e) => handlePrefixChange(Number(e.target.value))}
                    disabled={generatingMessage}
                  >
                    {prefixConfig.templates.map((tpl, i) => <option key={i} value={i}>{tpl}</option>)}
                    <option value={prefixConfig.templates.length}>{t('git.noPrefix')}</option>
                  </select>

                  {/* Prefix help tooltip */}
                  <TooltipProvider delayDuration={300}>
                    <Tooltip>
                      <TooltipTrigger asChild>
                        <span className="inline-flex items-center shrink-0">
                          <HelpCircle className="w-3 h-3 text-[var(--color-text-muted)] cursor-help" />
                        </span>
                      </TooltipTrigger>
                      <TooltipContent side="top">
                        <p>{t('git.prefixTip', 'Click prefix to edit as text. A prefix like [feat] or [fix] is prepended to your commit message.')}</p>
                      </TooltipContent>
                    </Tooltip>
                  </TooltipProvider>
                </div>
              )}

              <Button
                variant="ghost"
                size="sm"
                onClick={handleRegenerateMessage}
                disabled={generatingMessage}
                className="text-xs shrink-0 max-sm:h-10"
              >
                <RefreshIcon className={`w-3 h-3 mr-1 ${generatingMessage ? 'animate-spin' : ''}`} />
                {t('git.regenerate')}
              </Button>
            </div>
          </div>

          <DialogFooter className="flex gap-2">
            <Button variant="secondary" onClick={() => setShowCommitDialog(false)}>
              {t('common.cancel')}
            </Button>
            <Button
              variant="secondary"
              onClick={() => handleConfirmCommit(false)}
              disabled={!(prefix + content).trim() || committing || generatingMessage || actionsDisabled}
            >
              {t('git.commitOnly')}
            </Button>
            <Button
              onClick={() => handleConfirmCommit(true)}
              disabled={!(prefix + content).trim() || committing || generatingMessage || actionsDisabled}
            >
              {committing ? t('git.committing') : t('git.commitAndPush')}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

    </div>
  );
});

GitOperations.displayName = 'GitOperations';
