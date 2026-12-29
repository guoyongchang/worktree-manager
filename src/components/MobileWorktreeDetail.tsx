import { useState, useCallback, useRef, useEffect, useMemo, useSyncExternalStore, type FC, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { Button } from '@/components/ui/button';
import { BackIcon } from './Icons';
import { GitOperations } from './GitOperations';
import {
    Terminal as TerminalIcon,
    Plus,
    FolderGit2,
    ChevronDown,
    Check,
    Copy,
    Archive,
    FileDiff,
    MoreHorizontal,
    RefreshCw,
    Rocket,
    LogOut,
    X,
    CornerUpLeft,
} from 'lucide-react';
import { TerminalPanel } from './TerminalPanel';
import { MobileChangedFilesView } from './MobileChangedFilesView';
import { copyText } from '../lib/clipboard';
import {
    enqueueProjectGitAction,
    getBusyGitProjectKeys,
    isProjectGitBusy,
    normalizeGitProjectKey,
    subscribeAnyProjectGitQueue,
} from '../lib/gitActionQueue';
import type {
    WorktreeListItem,
    MainWorkspaceStatus,
    MainWorkspaceOccupation,
    ProjectStatus,
    EditorType,
    TerminalTab,
} from '../types';
import type { VoiceStatus, StagingState } from '../hooks/useVoiceInput';

export type DetailTab = 'projects' | 'changes' | 'terminals';

export interface MobileChangesViewContext {
    projects: ProjectStatus[];
    selectedProjectPath: string | null;
    onSelectProjectPath: (path: string | null) => void;
    onOpenTerminal: (projectPath: string) => void;
}

interface MobileWorktreeDetailProps {
    selectedWorktree: WorktreeListItem | null;
    mainWorkspace: MainWorkspaceStatus | null;
    onBack: () => void;
    onSwitchBranch?: (path: string, branch: string, options?: { reload?: boolean }) => Promise<void>;
    onArchive?: () => void;
    onRestore?: (name: string) => void;
    onDelete?: () => void;
    onOpenInEditor?: (path: string) => void;
    onOpenInTerminal?: (path: string) => void;
    onRevealInFinder?: (path: string) => void;
    onOpenTerminalPanel?: (path: string) => void;
    onAddProjectToWorktree?: () => void;
    onRefresh?: () => void | Promise<unknown>;
    onSilentRefresh?: () => void | Promise<unknown>;
    selectedEditor?: EditorType;
    onSelectEditor?: (e: EditorType) => void;
    error?: string | null;
    onClearError?: () => void;
    restoring?: boolean;
    switching?: boolean;
    occupation?: MainWorkspaceOccupation | null;
    deploying?: boolean;
    exiting?: boolean;
    onDeployToMain?: (name: string) => Promise<unknown>;
    onExitOccupation?: (force?: boolean) => Promise<unknown>;
    onRefreshAfterDeploy?: () => void;
    // Terminal props
    terminalTabs?: TerminalTab[];
    activatedTerminals?: Set<string>;
    mountedTerminals?: Set<string>;
    activeTerminalTab?: string | null;
    onTerminalTabClick?: (path: string) => void;
    onTerminalTabContextMenu?: (e: React.MouseEvent, path: string, name: string) => void;
    onCloseTerminalTab?: (path: string) => void;
    onReorderTerminalTabs?: (orderedPaths: string[]) => void;
    onCloseAllTerminalTabs?: () => void;
    onDuplicateTerminalTab?: (path: string) => void;
    clientId?: string;
    voiceStatus?: VoiceStatus;
    voiceError?: string | null;
    voiceWarning?: string | null;
    isKeyHeld?: boolean;
    analyserNode?: AnalyserNode | null;
    onToggleVoice?: () => void;
    onStartRecording?: () => void;
    onStopRecording?: () => void;
    staging?: StagingState | null;
    keyboardOpen?: boolean;
    defaultTab?: DetailTab;
    renderChangesView?: (ctx: MobileChangesViewContext) => ReactNode;
}

function getProjectStatusBorder(project: ProjectStatus): string {
    if (project.uncommitted_count > 0) return 'border-l-[3px] border-l-[var(--color-warning)]';
    if (project.unpushed_commits > 0) return 'border-l-2 border-l-[var(--color-warning)]';
    if (!project.is_merged_to_test || !project.is_merged_to_base) return 'border-l-2 border-l-[var(--color-accent)]';
    return 'border-l-2 border-l-[var(--color-success)]';
}

export const MobileWorktreeDetail: FC<MobileWorktreeDetailProps> = ({
    selectedWorktree,
    mainWorkspace,
    onBack,
    onSwitchBranch,
    onArchive,
    onRestore,
    onDelete,
    onOpenInEditor: _onOpenInEditor,
    onRevealInFinder: _onRevealInFinder,
    onOpenTerminalPanel,
    onAddProjectToWorktree,
    onRefresh,
    onSilentRefresh,
    selectedEditor: _selectedEditor = 'cursor',
    error,
    onClearError,
    restoring = false,
    occupation,
    deploying = false,
    exiting = false,
    onDeployToMain,
    onExitOccupation,
    onRefreshAfterDeploy,
    // Terminal props
    terminalTabs = [],
    activatedTerminals = new Set<string>(),
    mountedTerminals = new Set<string>(),
    activeTerminalTab = null,
    onTerminalTabClick,
    onTerminalTabContextMenu,
    onCloseTerminalTab,
    onReorderTerminalTabs,
    onCloseAllTerminalTabs,
    onDuplicateTerminalTab,
    clientId,
    voiceStatus,
    voiceError,
    voiceWarning,
    isKeyHeld,
    analyserNode,
    onToggleVoice,
    onStartRecording,
    onStopRecording,
    staging,
    keyboardOpen = false,
    defaultTab = 'projects',
    renderChangesView,
}) => {
    const { t } = useTranslation();
    const [activeTab, setActiveTab] = useState<DetailTab>(defaultTab);
    const [switchingProjects, setSwitchingProjects] = useState<string[]>([]);
    const busyGitKeys = useSyncExternalStore(subscribeAnyProjectGitQueue, getBusyGitProjectKeys);
    const [expandedProject, setExpandedProject] = useState<string | null>(null);
    const [terminalFullscreen, setTerminalFullscreen] = useState(defaultTab === 'terminals');
    const [selectedChangesProjectPath, setSelectedChangesProjectPath] = useState<string | null>(null);
    const [showActionsSheet, setShowActionsSheet] = useState(false);
    const [copiedPath, setCopiedPath] = useState(false);
    const copyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

    useEffect(() => {
        return () => {
            if (copyTimerRef.current) clearTimeout(copyTimerRef.current);
        };
    }, []);

    // Sync defaultTab when prop updates
    useEffect(() => {
        setActiveTab(defaultTab);
        if (defaultTab === 'terminals') {
            setTerminalFullscreen(true);
        }
    }, [defaultTab]);

    // Reset worktree-scoped transient UI state when switching worktrees
    const worktreeName = selectedWorktree?.name;
    useEffect(() => {
        setSelectedChangesProjectPath(null);
        setShowActionsSheet(false);
    }, [worktreeName]);

    // If an active worktree becomes archived while viewing terminals or changes, return to projects tab
    useEffect(() => {
        if (selectedWorktree?.is_archived && activeTab !== 'projects') {
            setActiveTab('projects');
            setTerminalFullscreen(false);
        }
    }, [selectedWorktree?.is_archived, activeTab]);

    // When switching to terminals tab, auto-enter fullscreen
    const switchToTerminals = useCallback(() => {
        setActiveTab('terminals');
        setTerminalFullscreen(true);
        setTimeout(() => window.dispatchEvent(new Event('resize')), 100);
    }, []);

    const openTerminalForProject = useCallback((projectPath: string) => {
        onOpenTerminalPanel?.(projectPath);
        switchToTerminals();
    }, [onOpenTerminalPanel, switchToTerminals]);

    // Trigger terminal resize after fullscreen toggle
    const toggleTerminalFullscreen = useCallback(() => {
        setTerminalFullscreen(f => {
            // Exiting fullscreen -> go back to projects
            if (f) {
                setTimeout(() => setActiveTab('projects'), 0);
            }
            return !f;
        });
        // Delay to let CSS layout settle, then trigger resize
        setTimeout(() => window.dispatchEvent(new Event('resize')), 100);
    }, []);

    const handleSwitchBranch = useCallback(async (projectPath: string, branch: string) => {
        if (!onSwitchBranch || isProjectGitBusy(projectPath)) return;
        setSwitchingProjects(prev => (prev.includes(projectPath) ? prev : [...prev, projectPath]));
        try {
            await enqueueProjectGitAction(projectPath, 'switchBranch', () => onSwitchBranch(projectPath, branch));
        } catch {
            // Error is surfaced by the caller via the `error` prop
        } finally {
            setSwitchingProjects(prev => prev.filter(p => p !== projectPath));
        }
    }, [onSwitchBranch]);

    const handleCopyPath = useCallback(async (path: string) => {
        const result = await copyText(path);
        if (result !== false) {
            setCopiedPath(true);
            if (copyTimerRef.current) clearTimeout(copyTimerRef.current);
            copyTimerRef.current = setTimeout(() => setCopiedPath(false), 1500);
        }
    }, []);

    const handleDeploy = useCallback(async (name: string) => {
        try {
            await onDeployToMain?.(name);
            onRefreshAfterDeploy?.();
        } catch {
            // Error surfaces via caller's error prop
        }
    }, [onDeployToMain, onRefreshAfterDeploy]);

    const handleExitOccupation = useCallback(async () => {
        try {
            await onExitOccupation?.();
            onRefreshAfterDeploy?.();
        } catch {
            // Error surfaces via caller's error prop
        }
    }, [onExitOccupation, onRefreshAfterDeploy]);

    // Lock body scroll when terminal tab is active (prevent page bounce on mobile)
    useEffect(() => {
        if (activeTab === 'terminals') {
            document.body.style.overflow = 'hidden';
            document.body.style.touchAction = 'none';
            return () => {
                document.body.style.overflow = '';
                document.body.style.touchAction = '';
            };
        }
    }, [activeTab]);

    // Swipe-right to go back (disabled when on terminals tab to avoid interfering with xterm)
    const touchStartRef = useRef<{ x: number; y: number } | null>(null);
    const handleTouchStart = useCallback((e: React.TouchEvent) => {
        if (activeTab === 'terminals') return;
        const touch = e.touches[0];
        touchStartRef.current = { x: touch.clientX, y: touch.clientY };
    }, [activeTab]);
    const handleTouchEnd = useCallback((e: React.TouchEvent) => {
        if (!touchStartRef.current) return;
        const touch = e.changedTouches[0];
        const dx = touch.clientX - touchStartRef.current.x;
        const dy = Math.abs(touch.clientY - touchStartRef.current.y);
        touchStartRef.current = null;
        if (dx > 80 && dx > dy * 1.5) {
            onBack();
        }
    }, [onBack]);

    const totalUncommitted = useMemo(
        () => (selectedWorktree?.projects ?? []).reduce((sum, p) => sum + p.uncommitted_count, 0),
        [selectedWorktree],
    );

    if (!selectedWorktree) {
        return (
            <div className="h-full flex items-center justify-center text-[var(--color-text-muted)] text-sm">
                {t('detail.selectWorktree')}
            </div>
        );
    }

    const isArchived = selectedWorktree.is_archived;
    const isMainWorkspace = !selectedWorktree.projects?.length && mainWorkspace;
    const isOccupiedByCurrent = occupation?.worktree_name === selectedWorktree.name;
    const showBottomTabBar = !isArchived && !(keyboardOpen && activeTab === 'terminals');
    const hasActionsSheetItems = Boolean(
        onRefresh
        || !isArchived
        || onAddProjectToWorktree
        || onDeployToMain
        || (isOccupiedByCurrent && onExitOccupation)
        || onArchive
        || (isArchived && (onRestore || onDelete)),
    );

    return (
        <div
            className="h-full flex flex-col overflow-hidden"
            onTouchStart={handleTouchStart}
            onTouchEnd={handleTouchEnd}
        >
            {/* Header */}
            <div className="shrink-0 bg-[var(--color-bg-base)]/95 backdrop-blur-sm border-b border-[var(--color-border)] px-3 py-2.5 flex items-center gap-2">
                {/* Hide back button when inside iframe (iOS app already has one) */}
                {window.parent === window && (
                    <button
                        type="button"
                        onClick={onBack}
                        aria-label={t('settings.back', '返回')}
                        className="w-10 h-10 flex items-center justify-center rounded-md active:bg-[var(--color-bg-elevated)] transition-colors shrink-0"
                    >
                        <BackIcon className="w-5 h-5" />
                    </button>
                )}
                <div className="flex-1 min-w-0">
                    <div className="flex items-center gap-2 min-w-0">
                        <h2 className="text-base font-semibold truncate">
                            {selectedWorktree.display_name || selectedWorktree.name}
                        </h2>
                        {isArchived && (
                            <span className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded-full bg-[var(--color-bg-elevated)] border border-[var(--color-border)] text-[10px] font-medium text-[var(--color-text-muted)] shrink-0">
                                <Archive className="w-3 h-3" />
                                {t('sidebar.archived')}
                            </span>
                        )}
                    </div>
                    <button
                        type="button"
                        onClick={() => handleCopyPath(selectedWorktree.path)}
                        className="text-[11px] font-mono text-[var(--color-text-muted)] flex items-center gap-1 max-w-full text-left mt-0.5 active:text-[var(--color-text-secondary)]"
                    >
                        {copiedPath ? (
                            <>
                                <Check className="w-3 h-3 text-[var(--color-success)] shrink-0" />
                                <span className="text-[var(--color-success)]">{t('common.copied')}</span>
                            </>
                        ) : (
                            <>
                                <span className="truncate">{selectedWorktree.path}</span>
                                <Copy className="w-3 h-3 shrink-0 opacity-60" />
                            </>
                        )}
                    </button>
                </div>
                {hasActionsSheetItems && (
                    <button
                        type="button"
                        onClick={() => setShowActionsSheet(true)}
                        aria-label={t('mobile.moreActions', '更多操作')}
                        className="w-10 h-10 flex items-center justify-center rounded-md border border-[var(--color-border)] bg-[var(--color-bg-surface)] text-[var(--color-text-secondary)] active:bg-[var(--color-bg-elevated)] transition-colors shrink-0"
                    >
                        <MoreHorizontal className="w-4 h-4" />
                    </button>
                )}
            </div>

            {/* Tab Content */}
            <div className="flex-1 min-h-0 overflow-hidden">
                {/* Projects Tab */}
                {activeTab === 'projects' && (
                    <div className="h-full overflow-y-auto pb-[max(1.5rem,env(safe-area-inset-bottom,0px))] animate-slide-in">
                        {/* Error */}
                        {error && (
                            <div className="mx-3 mt-2 p-3 bg-[var(--color-error)]/10 border border-[var(--color-error)]/20 rounded-lg">
                                <div className="text-[var(--color-error)] text-xs">{error}</div>
                                {onClearError && (
                                    <button type="button" onClick={onClearError} className="text-[var(--color-error)] text-[10px] mt-1 underline">
                                        {t('common.close')}
                                    </button>
                                )}
                            </div>
                        )}

                        {/* Occupation banner */}
                        {isOccupiedByCurrent && occupation && (
                            <div className="mx-3 mt-3 p-3 bg-[var(--color-warning)]/10 border border-[var(--color-warning)]/30 rounded-lg">
                                <div className="text-xs text-[var(--color-warning)]">{t('deploy.occupiedBanner', { name: occupation.worktree_name })}</div>
                                <div className="flex gap-2 mt-2">
                                    {onExitOccupation && (
                                        <Button variant="secondary" size="sm" onClick={handleExitOccupation} disabled={exiting} className="h-9 text-xs">
                                            {exiting ? t('deploy.exiting') : t('deploy.exitOccupation')}
                                        </Button>
                                    )}
                                </div>
                            </div>
                        )}

                        {/* Projects */}
                        <div className="px-3 pt-3 space-y-2">
                            {selectedWorktree.projects.map((project, index) => {
                                const isExpanded = expandedProject === project.name;
                                return (
                                    <div
                                        key={project.name}
                                        className={`bg-[var(--color-bg-surface)] border border-[var(--color-border)] rounded-lg overflow-hidden ${getProjectStatusBorder(project)}`}
                                    >
                                        {/* Project header */}
                                        <div className="px-4 py-3 flex items-center justify-between gap-2">
                                            <button
                                                type="button"
                                                aria-expanded={isExpanded}
                                                onClick={() => setExpandedProject(isExpanded ? null : project.name)}
                                                className="flex-1 min-w-0 text-left flex items-center justify-between gap-2 active:opacity-80 transition-opacity"
                                            >
                                                <div className="flex-1 min-w-0">
                                                    <div className="text-sm font-medium text-[var(--color-text-primary)] truncate">{project.name}</div>
                                                    <div className="text-[11px] text-[var(--color-text-muted)] mt-1 flex items-center gap-1.5 flex-wrap">
                                                        <span className="font-mono text-[var(--color-text-secondary)]">{project.current_branch}</span>
                                                        {project.uncommitted_count > 0 && (
                                                            <span className="text-[var(--color-warning)]">{t('detail.uncommitted', { count: project.uncommitted_count })}</span>
                                                        )}
                                                        {project.unpushed_commits > 0 && (
                                                            <span className="text-[var(--color-warning)]">{t('detail.unpushedCommits', { count: project.unpushed_commits })}</span>
                                                        )}
                                                        {project.ahead_of_base > 0 && (
                                                            <span className="text-[var(--color-accent)]">{t('detail.notMergedToBase', { branch: project.base_branch, count: project.ahead_of_base })}</span>
                                                        )}
                                                        {project.ahead_of_test > 0 && (
                                                            <span className="text-[var(--color-accent)]">{t('detail.notMergedToTest', { branch: project.test_branch, count: project.ahead_of_test })}</span>
                                                        )}
                                                    </div>
                                                </div>
                                                <ChevronDown
                                                    className={`w-4 h-4 text-[var(--color-text-muted)] shrink-0 transition-transform duration-150 ${
                                                        isExpanded ? 'rotate-180' : ''
                                                    }`}
                                                />
                                            </button>

                                            {(project.uncommitted_count > 0 || (!isArchived && onOpenTerminalPanel)) && (
                                                <div className="flex items-center gap-1.5 shrink-0">
                                                    {project.uncommitted_count > 0 && (
                                                        <button
                                                            type="button"
                                                            onClick={(e) => {
                                                                e.stopPropagation();
                                                                setSelectedChangesProjectPath(project.path);
                                                                setActiveTab('changes');
                                                            }}
                                                            aria-label={t('mobile.viewChanges', {
                                                                count: project.uncommitted_count,
                                                                defaultValue: `查看变更 (${project.uncommitted_count})`,
                                                            })}
                                                            className="h-8 px-2 rounded-md bg-[var(--color-warning)]/15 border border-[var(--color-warning)]/30 text-[var(--color-warning)] text-[11px] font-mono font-semibold tabular-nums inline-flex items-center gap-1 active:bg-[var(--color-warning)]/25 transition-colors"
                                                        >
                                                            M {project.uncommitted_count}
                                                        </button>
                                                    )}
                                                    {!isArchived && onOpenTerminalPanel && (
                                                        <button
                                                            type="button"
                                                            onClick={(e) => {
                                                                e.stopPropagation();
                                                                openTerminalForProject(project.path);
                                                            }}
                                                            aria-label={`${t('mobile.openTerminal', '打开终端')} ${project.name}`}
                                                            className="w-8 h-8 rounded-md border border-[var(--color-border)] bg-[var(--color-bg-elevated)] text-[var(--color-text-secondary)] active:bg-[var(--color-accent)]/15 active:text-[var(--color-accent)] flex items-center justify-center transition-colors"
                                                        >
                                                            <TerminalIcon className="w-3.5 h-3.5" />
                                                        </button>
                                                    )}
                                                </div>
                                            )}
                                        </div>

                                        {/* Expanded: branch switch + git ops */}
                                        {isExpanded && (
                                            <div className="px-4 pb-3 space-y-3 border-t border-[var(--color-border)] pt-3">
                                                {/* Branch switch buttons */}
                                                <div>
                                                    <label className="block text-[11px] text-[var(--color-text-muted)] mb-1.5">{t('detail.switchBranch')}</label>
                                                    {(() => {
                                                        const isProjectSwitching = switchingProjects.includes(project.path);
                                                        const isProjectBusy = isProjectSwitching || busyGitKeys.has(normalizeGitProjectKey(project.path));
                                                        const targetBranch = selectedWorktree.display_name || selectedWorktree.name;
                                                        const showReturnToBranch = !isArchived && project.current_branch !== targetBranch;
                                                        return (
                                                            <>
                                                                <div className="flex gap-1.5 flex-wrap">
                                                                    <button
                                                                        type="button"
                                                                        onClick={() => handleSwitchBranch(project.path, project.base_branch)}
                                                                        disabled={isProjectBusy || project.current_branch === project.base_branch}
                                                                        className={`min-h-9 px-3.5 rounded-md border text-xs font-medium transition-colors disabled:opacity-50 ${
                                                                            project.current_branch === project.base_branch
                                                                                ? 'bg-[var(--color-accent)]/15 border-[var(--color-accent)]/40 text-[var(--color-accent)]'
                                                                                : 'bg-[var(--color-bg-elevated)] border-[var(--color-border)] text-[var(--color-text-secondary)] active:bg-[var(--color-bg-base)]'
                                                                        }`}
                                                                    >
                                                                        BASE
                                                                    </button>
                                                                    <button
                                                                        type="button"
                                                                        onClick={() => handleSwitchBranch(project.path, project.test_branch)}
                                                                        disabled={isProjectBusy || !project.test_branch || project.current_branch === project.test_branch}
                                                                        className={`min-h-9 px-3.5 rounded-md border text-xs font-medium transition-colors disabled:opacity-50 ${
                                                                            project.current_branch === project.test_branch
                                                                                ? 'bg-[var(--color-accent)]/15 border-[var(--color-accent)]/40 text-[var(--color-accent)]'
                                                                                : 'bg-[var(--color-bg-elevated)] border-[var(--color-border)] text-[var(--color-text-secondary)] active:bg-[var(--color-bg-base)]'
                                                                        }`}
                                                                    >
                                                                        TEST
                                                                    </button>
                                                                    <button
                                                                        type="button"
                                                                        onClick={() => handleSwitchBranch(project.path, 'HEAD')}
                                                                        disabled={isProjectBusy}
                                                                        className="min-h-9 px-3.5 rounded-md border bg-[var(--color-bg-elevated)] border-[var(--color-border)] text-[var(--color-text-secondary)] text-xs font-medium active:bg-[var(--color-bg-base)] transition-colors disabled:opacity-50"
                                                                    >
                                                                        HEAD
                                                                    </button>
                                                                    {showReturnToBranch && (
                                                                        <button
                                                                            type="button"
                                                                            onClick={() => handleSwitchBranch(project.path, targetBranch)}
                                                                            disabled={isProjectBusy}
                                                                            title={t('detail.returnToBranch', { branch: targetBranch })}
                                                                            className="min-h-9 px-3 rounded-md border border-[var(--color-accent)]/30 bg-[var(--color-accent)]/10 text-[var(--color-accent)] text-xs font-medium active:bg-[var(--color-accent)]/20 transition-colors disabled:opacity-50 inline-flex items-center gap-1.5"
                                                                        >
                                                                            <CornerUpLeft className="w-3.5 h-3.5 shrink-0" aria-hidden="true" />
                                                                            {t('detail.returnToBranchShort')}
                                                                        </button>
                                                                    )}
                                                                </div>
                                                                {isProjectSwitching && (
                                                                    <span className="text-[10px] text-[var(--color-text-muted)] mt-1 block">{t('detail.switching')}</span>
                                                                )}
                                                            </>
                                                        );
                                                    })()}
                                                </div>

                                                {/* Git operations */}
                                                <GitOperations
                                                    projectPath={project.path}
                                                    projectName={project.name}
                                                    baseBranch={project.base_branch}
                                                    testBranch={project.test_branch || ''}
                                                    currentBranch={project.current_branch}
                                                    worktreeDisplayName={selectedWorktree.display_name || selectedWorktree.name}
                                                    onSilentRefresh={onSilentRefresh}
                                                    onOpenTerminal={openTerminalForProject}
                                                    autoRefreshSlot={selectedWorktree.is_archived ? undefined : index}
                                                    initialStats={selectedWorktree.status_loading ? undefined : {
                                                        ahead: project.ahead_of_base,
                                                        behind: project.behind_base,
                                                        changed_files: project.uncommitted_count,
                                                        unpushed_commits: project.unpushed_commits,
                                                        ahead_of_test: project.ahead_of_test,
                                                    }}
                                                />

                                                {/* Open terminal for this project */}
                                                {onOpenTerminalPanel && (
                                                    <button
                                                        type="button"
                                                        onClick={() => openTerminalForProject(project.path)}
                                                        className="w-full min-h-9 py-2 rounded-md border border-[var(--color-border)] bg-[var(--color-bg-elevated)] text-[var(--color-text-secondary)] text-xs font-medium active:bg-[var(--color-bg-base)] transition-colors inline-flex items-center justify-center gap-1.5"
                                                    >
                                                        <TerminalIcon className="w-3.5 h-3.5" />
                                                        {t('detail.openInTerminal')}
                                                    </button>
                                                )}
                                            </div>
                                        )}
                                    </div>
                                );
                            })}

                            {/* Empty state */}
                            {selectedWorktree.projects.length === 0 && !isMainWorkspace && (
                                <div className="text-center py-8 text-[var(--color-text-muted)] text-sm">
                                    {t('detail.noProjectsConfigured')}
                                </div>
                            )}

                            {/* Add project */}
                            {!isArchived && onAddProjectToWorktree && (
                                <button
                                    type="button"
                                    onClick={onAddProjectToWorktree}
                                    className="w-full min-h-11 py-2.5 px-4 rounded-lg border border-dashed border-[var(--color-accent)]/40 text-[var(--color-accent)]/80 text-xs font-medium active:bg-[var(--color-accent)]/10 transition-colors inline-flex items-center justify-center gap-1.5"
                                >
                                    <Plus className="w-3.5 h-3.5" />
                                    {t('detail.addProject')}
                                </button>
                            )}
                        </div>

                        {/* Archive */}
                        {!isArchived && onArchive && (
                            <div className="px-3 pt-3 pb-4">
                                <button
                                    type="button"
                                    onClick={onArchive}
                                    className="w-full min-h-11 py-2.5 rounded-md text-[var(--color-error)] text-xs font-medium active:bg-[var(--color-error)]/10 transition-colors border border-[var(--color-error)]/25"
                                >
                                    {t('detail.archive')}
                                </button>
                            </div>
                        )}

                        {/* Archived actions */}
                        {isArchived && (
                            <div className="px-3 pt-3 pb-4 flex gap-2">
                                {onRestore && (
                                    <Button
                                        variant="secondary"
                                        size="sm"
                                        onClick={() => onRestore(selectedWorktree.name)}
                                        disabled={restoring}
                                        className="flex-1 min-h-11 h-11 rounded-md"
                                    >
                                        {restoring ? t('detail.restoring') : t('detail.restore')}
                                    </Button>
                                )}
                                {onDelete && (
                                    <Button
                                        variant="warning"
                                        size="sm"
                                        onClick={onDelete}
                                        className="min-h-11 h-11 rounded-md px-4"
                                    >
                                        {t('detail.delete')}
                                    </Button>
                                )}
                            </div>
                        )}
                    </div>
                )}

                {/* Changes Tab */}
                {activeTab === 'changes' && (
                    <div className="h-full overflow-hidden">
                        {renderChangesView ? (
                            renderChangesView({
                                projects: selectedWorktree.projects,
                                selectedProjectPath: selectedChangesProjectPath,
                                onSelectProjectPath: setSelectedChangesProjectPath,
                                onOpenTerminal: openTerminalForProject,
                            })
                        ) : (
                            <MobileChangedFilesView
                                projects={selectedWorktree.projects}
                                selectedProjectPath={selectedChangesProjectPath}
                                onSelectProjectPath={setSelectedChangesProjectPath}
                                onOpenTerminal={openTerminalForProject}
                            />
                        )}
                    </div>
                )}

                {/* Terminals Tab */}
                {activeTab === 'terminals' && (
                    <div className="h-full flex flex-col">
                        {/* Quick open terminal buttons */}
                        {selectedWorktree.projects.length > 0 && activatedTerminals.size === 0 && (
                            <div className="shrink-0 px-3 py-2.5 border-b border-[var(--color-border)] bg-[var(--color-bg-base)]/60">
                                <div className="text-[11px] text-[var(--color-text-muted)] mb-2">
                                    {t('mobile.openTerminalFor', '选择项目打开终端')}
                                </div>
                                <div className="flex gap-1.5 flex-wrap">
                                    {selectedWorktree.projects.map(p => (
                                        <button
                                            type="button"
                                            key={p.path}
                                            onClick={() => onOpenTerminalPanel?.(p.path)}
                                            className="min-h-9 px-3 py-1.5 rounded-md border border-[var(--color-border)] bg-[var(--color-bg-surface)] text-[var(--color-text-secondary)] text-xs font-medium active:bg-[var(--color-bg-elevated)] transition-colors inline-flex items-center gap-1.5"
                                        >
                                            <TerminalIcon className="w-3.5 h-3.5" />
                                            {p.name}
                                        </button>
                                    ))}
                                </div>
                            </div>
                        )}

                        {/* Terminal panel */}
                        <div className="flex-1 min-h-0 flex flex-col" style={{ touchAction: 'none' }}>
                            {activatedTerminals.size > 0 ? (
                                <TerminalPanel
                                    visible={true}
                                    height={0}
                                    fillContainer={true}
                                    isFullscreen={terminalFullscreen}
                                    onToggleFullscreen={toggleTerminalFullscreen}
                                    onStartResize={() => { }}
                                    terminalTabs={terminalTabs}
                                    activatedTerminals={activatedTerminals}
                                    mountedTerminals={mountedTerminals}
                                    activeTerminalTab={activeTerminalTab}
                                    onTabClick={(path) => onTerminalTabClick?.(path)}
                                    onTabContextMenu={(e, path, name) => onTerminalTabContextMenu?.(e, path, name)}
                                    onCloseTab={(path) => onCloseTerminalTab?.(path)}
                                    onReorderTabs={onReorderTerminalTabs}
                                    onCloseAllTabs={() => onCloseAllTerminalTabs?.()}
                                    onDuplicate={onDuplicateTerminalTab}
                                    onToggle={() => { }}
                                    onCollapse={toggleTerminalFullscreen}
                                    voiceStatus={voiceStatus}
                                    voiceError={voiceError}
                                    voiceWarning={voiceWarning}
                                    isKeyHeld={isKeyHeld}
                                    analyserNode={analyserNode}
                                    onToggleVoice={onToggleVoice}
                                    onStartRecording={onStartRecording}
                                    onStopRecording={onStopRecording}
                                    staging={staging}
                                    clientId={clientId}
                                />
                            ) : (
                                <div className="h-full flex flex-col items-center justify-center text-[var(--color-text-muted)] text-sm px-6 text-center">
                                    <TerminalIcon className="w-8 h-8 mb-2 text-[var(--color-text-muted)]" />
                                    <p>{t('mobile.noTerminalsOpen', '暂无打开的终端')}</p>
                                    <p className="text-[11px] text-[var(--color-text-muted)] mt-1">
                                        {t('mobile.tapProjectToStart', '点击上方项目启动终端会话')}
                                    </p>
                                </div>
                            )}
                        </div>
                    </div>
                )}
            </div>

            {/* Bottom tab bar: Projects | Changes | Terminals */}
            {showBottomTabBar && (
                <div
                    className="shrink-0 bg-[var(--color-bg-base)]/95 backdrop-blur-md border-t border-[var(--color-border)]"
                    style={{ paddingBottom: 'env(safe-area-inset-bottom, 0px)' }}
                >
                    <div className="flex items-stretch h-12">
                        <button
                            type="button"
                            onClick={() => setActiveTab('projects')}
                            className={`flex-1 flex flex-col items-center justify-center gap-0.5 relative transition-all active:scale-95 ${
                                activeTab === 'projects'
                                    ? 'text-[var(--color-accent)]'
                                    : 'text-[var(--color-text-muted)] active:text-[var(--color-text-secondary)]'
                            }`}
                        >
                            <FolderGit2 className="w-5 h-5" />
                            <span className="text-[10px] font-medium leading-none">
                                {t('mobile.tabProjects', '项目')}
                            </span>
                            {activeTab === 'projects' && (
                                <span className="absolute top-0 left-1/2 -translate-x-1/2 w-8 h-0.5 rounded-full bg-[var(--color-accent)]" />
                            )}
                        </button>
                        <button
                            type="button"
                            onClick={() => setActiveTab('changes')}
                            className={`flex-1 flex flex-col items-center justify-center gap-0.5 relative transition-all active:scale-95 ${
                                activeTab === 'changes'
                                    ? 'text-[var(--color-accent)]'
                                    : 'text-[var(--color-text-muted)] active:text-[var(--color-text-secondary)]'
                            }`}
                        >
                            <div className="relative">
                                <FileDiff className="w-5 h-5" />
                                {totalUncommitted > 0 && (
                                    <span className="absolute -top-1 -right-2.5 inline-flex items-center justify-center min-w-[14px] h-[14px] rounded-full bg-[var(--color-warning)] text-[9px] text-[var(--color-warning-fg)] font-bold px-0.5 leading-none">
                                        {totalUncommitted}
                                    </span>
                                )}
                            </div>
                            <span className="text-[10px] font-medium leading-none">
                                {t('mobile.tabChanges', '变更')}
                            </span>
                            {activeTab === 'changes' && (
                                <span className="absolute top-0 left-1/2 -translate-x-1/2 w-8 h-0.5 rounded-full bg-[var(--color-accent)]" />
                            )}
                        </button>
                        <button
                            type="button"
                            onClick={switchToTerminals}
                            className={`flex-1 flex flex-col items-center justify-center gap-0.5 relative transition-all active:scale-95 ${
                                activeTab === 'terminals'
                                    ? 'text-[var(--color-accent)]'
                                    : 'text-[var(--color-text-muted)] active:text-[var(--color-text-secondary)]'
                            }`}
                        >
                            <div className="relative">
                                <TerminalIcon className="w-5 h-5" />
                                {activatedTerminals.size > 0 && (
                                    <span className="absolute -top-1 -right-2.5 inline-flex items-center justify-center min-w-[14px] h-[14px] rounded-full bg-[var(--color-accent)] text-[9px] text-[var(--color-accent-fg)] font-bold px-0.5 leading-none">
                                        {activatedTerminals.size}
                                    </span>
                                )}
                            </div>
                            <span className="text-[10px] font-medium leading-none">
                                {t('mobile.tabTerminals', '终端')}
                            </span>
                            {activeTab === 'terminals' && (
                                <span className="absolute top-0 left-1/2 -translate-x-1/2 w-8 h-0.5 rounded-full bg-[var(--color-accent)]" />
                            )}
                        </button>
                    </div>
                </div>
            )}

            {/* More Actions Bottom Sheet */}
            {showActionsSheet && (
                <div
                    className="fixed inset-0 z-50 bg-black/60 backdrop-blur-sm flex items-end justify-center"
                    onClick={() => setShowActionsSheet(false)}
                >
                    <div
                        role="dialog"
                        aria-modal="true"
                        aria-label={t('mobile.moreActions', '更多操作')}
                        onClick={(e) => e.stopPropagation()}
                        className="w-full max-w-lg rounded-t-xl bg-[var(--color-bg-surface)] border-t border-[var(--color-border)] pb-[max(1rem,env(safe-area-inset-bottom))] pt-2 px-3 space-y-1.5 shadow-[0_-8px_32px_rgba(0,0,0,0.45)]"
                    >
                        <div className="mx-auto mb-1 h-1 w-9 rounded-full bg-[var(--color-border)]" />
                        <div className="flex items-center justify-between px-1.5 py-1">
                            <span className="text-xs font-semibold text-[var(--color-text-secondary)]">
                                {t('mobile.moreActions', '更多操作')}
                            </span>
                            <button
                                type="button"
                                onClick={() => setShowActionsSheet(false)}
                                aria-label={t('common.close', '关闭')}
                                className="w-8 h-8 rounded-md flex items-center justify-center text-[var(--color-text-muted)] active:bg-[var(--color-bg-elevated)]"
                            >
                                <X className="w-4 h-4" />
                            </button>
                        </div>

                        {onRefresh && (
                            <button
                                type="button"
                                onClick={() => {
                                    setShowActionsSheet(false);
                                    void onRefresh();
                                }}
                                className="w-full min-h-11 px-3.5 rounded-lg flex items-center gap-3 text-sm font-medium text-[var(--color-text-primary)] active:bg-[var(--color-bg-elevated)] transition-colors"
                            >
                                <RefreshCw className="w-4 h-4 text-[var(--color-text-secondary)] shrink-0" />
                                <span>{t('sidebar.refresh', '刷新')}</span>
                            </button>
                        )}

                        {!isArchived && (
                            <button
                                type="button"
                                onClick={() => {
                                    setShowActionsSheet(false);
                                    setSelectedChangesProjectPath(null);
                                    setActiveTab('changes');
                                }}
                                className="w-full min-h-11 px-3.5 rounded-lg flex items-center gap-3 text-sm font-medium text-[var(--color-text-primary)] active:bg-[var(--color-bg-elevated)] transition-colors"
                            >
                                <FileDiff className="w-4 h-4 text-[var(--color-text-secondary)] shrink-0" />
                                <span>
                                    {t('mobile.viewChanges', {
                                        count: totalUncommitted,
                                        defaultValue: `查看变更 (${totalUncommitted})`,
                                    })}
                                </span>
                            </button>
                        )}

                        {!isArchived && onAddProjectToWorktree && (
                            <button
                                type="button"
                                onClick={() => {
                                    setShowActionsSheet(false);
                                    onAddProjectToWorktree();
                                }}
                                className="w-full min-h-11 px-3.5 rounded-lg flex items-center gap-3 text-sm font-medium text-[var(--color-text-primary)] active:bg-[var(--color-bg-elevated)] transition-colors"
                            >
                                <Plus className="w-4 h-4 text-[var(--color-text-secondary)] shrink-0" />
                                <span>{t('detail.addProject')}</span>
                            </button>
                        )}

                        {isOccupiedByCurrent && onExitOccupation ? (
                            <button
                                type="button"
                                disabled={exiting}
                                onClick={() => {
                                    setShowActionsSheet(false);
                                    void handleExitOccupation();
                                }}
                                className="w-full min-h-11 px-3.5 rounded-lg flex items-center gap-3 text-sm font-medium text-[var(--color-warning)] active:bg-[var(--color-bg-elevated)] transition-colors disabled:opacity-50"
                            >
                                <LogOut className="w-4 h-4 shrink-0" />
                                <span>{exiting ? t('deploy.exiting') : t('deploy.exitOccupation')}</span>
                            </button>
                        ) : (
                            !isArchived && onDeployToMain && (
                                <button
                                    type="button"
                                    disabled={deploying}
                                    onClick={() => {
                                        setShowActionsSheet(false);
                                        void handleDeploy(selectedWorktree.name);
                                    }}
                                    className="w-full min-h-11 px-3.5 rounded-lg flex items-center gap-3 text-sm font-medium text-[var(--color-text-primary)] active:bg-[var(--color-bg-elevated)] transition-colors disabled:opacity-50"
                                >
                                    <Rocket className="w-4 h-4 text-[var(--color-accent)] shrink-0" />
                                    <span>
                                        {deploying
                                            ? t('deploy.deploying')
                                            : t('mobile.deployToMain', '部署到主工作区')}
                                    </span>
                                </button>
                            )
                        )}

                        {!isArchived && onArchive && (
                            <button
                                type="button"
                                onClick={() => {
                                    setShowActionsSheet(false);
                                    onArchive();
                                }}
                                className="w-full min-h-11 px-3.5 rounded-lg flex items-center gap-3 text-sm font-medium text-[var(--color-error)] active:bg-[var(--color-error)]/10 transition-colors"
                            >
                                <Archive className="w-4 h-4 shrink-0" />
                                <span>{t('detail.archive')}</span>
                            </button>
                        )}

                        {isArchived && onRestore && (
                            <button
                                type="button"
                                disabled={restoring}
                                onClick={() => {
                                    setShowActionsSheet(false);
                                    onRestore(selectedWorktree.name);
                                }}
                                className="w-full min-h-11 px-3.5 rounded-lg flex items-center gap-3 text-sm font-medium text-[var(--color-text-primary)] active:bg-[var(--color-bg-elevated)] transition-colors disabled:opacity-50"
                            >
                                <RefreshCw className="w-4 h-4 text-[var(--color-success)] shrink-0" />
                                <span>{restoring ? t('detail.restoring') : t('detail.restore')}</span>
                            </button>
                        )}
                    </div>
                </div>
            )}
        </div>
    );
};
