import { useState, useRef, useCallback, useEffect, useMemo, type FC } from 'react';
import { useTranslation } from 'react-i18next';
import {
    RefreshCw,
    Lock,
    Palette,
    Plus,
    Check,
    ChevronRight,
    ChevronDown,
    Archive,
    Search,
    X,
    Terminal as TerminalIcon,
    Briefcase,
} from 'lucide-react';
import type { WorktreeListItem, WorkspaceRef, MainWorkspaceStatus } from '../types';
import { useTheme } from '../hooks/useTheme';
import { worktreeMarkHex } from '../lib/worktreeColor';

type WorktreeFilter = 'active' | 'archived';

interface MobileWorktreeListProps {
    workspaces?: WorkspaceRef[];
    currentWorkspace: WorkspaceRef | null;
    worktrees: WorktreeListItem[];
    mainWorkspace: MainWorkspaceStatus | null;
    selectedWorktree: WorktreeListItem | null;
    onSelectWorktree: (wt: WorktreeListItem) => void;
    onSwitchWorkspace?: (path: string) => void;
    onRefresh: () => void;
    lockedWorktrees?: Record<string, string>;
    shareActive?: boolean;
    onOpenCreateModal?: () => void;
    activatedTerminals?: Set<string>;
    onQuickOpenTerminal?: (wt: WorktreeListItem, projectPath?: string) => void;
}

function countWorktreeTerminals(
    wt: WorktreeListItem,
    activatedTerminals?: Set<string>,
): number {
    if (!activatedTerminals || activatedTerminals.size === 0) return 0;
    let count = 0;
    for (const termPath of activatedTerminals) {
        const underRoot = termPath === wt.path
            || termPath.startsWith(`${wt.path}/`)
            || termPath.startsWith(`${wt.path}\\`)
            || termPath.startsWith(`${wt.path}#`);
        const underProject = wt.projects.some(
            (p) => termPath === p.path || termPath.startsWith(`${p.path}#`),
        );
        if (underRoot || underProject) {
            count += 1;
        }
    }
    return count;
}

function matchesSearchQuery(wt: WorktreeListItem, query: string): boolean {
    if (!query) return true;
    const q = query.toLowerCase();
    if (wt.name.toLowerCase().includes(q)) return true;
    if (wt.display_name?.toLowerCase().includes(q)) return true;
    return wt.projects.some(
        (p) => p.name.toLowerCase().includes(q) || p.current_branch.toLowerCase().includes(q),
    );
}

export const MobileWorktreeList: FC<MobileWorktreeListProps> = ({
    workspaces = [],
    currentWorkspace,
    worktrees,
    mainWorkspace,
    selectedWorktree,
    onSelectWorktree,
    onSwitchWorkspace,
    onRefresh,
    lockedWorktrees = {},
    shareActive = false,
    onOpenCreateModal,
    activatedTerminals,
    onQuickOpenTerminal,
}) => {
    const { t } = useTranslation();
    const [refreshing, setRefreshing] = useState(false);
    const [showThemePicker, setShowThemePicker] = useState(false);
    const [showWorkspaceSwitcher, setShowWorkspaceSwitcher] = useState(false);
    const [filter, setFilter] = useState<WorktreeFilter>('active');
    const [searchQuery, setSearchQuery] = useState('');
    const { themeId, setTheme, themes } = useTheme();
    const refreshTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

    useEffect(() => {
        return () => {
            if (refreshTimerRef.current) clearTimeout(refreshTimerRef.current);
        };
    }, []);

    const triggerRefresh = useCallback(() => {
        setRefreshing(true);
        onRefresh();
        if (refreshTimerRef.current) clearTimeout(refreshTimerRef.current);
        refreshTimerRef.current = setTimeout(() => setRefreshing(false), 1000);
    }, [onRefresh]);

    // Pull-to-refresh
    const pullStartY = useRef(0);
    const [pullDistance, setPullDistance] = useState(0);
    const containerRef = useRef<HTMLDivElement>(null);

    const handleTouchStart = useCallback((e: React.TouchEvent) => {
        if (containerRef.current && containerRef.current.scrollTop === 0) {
            pullStartY.current = e.touches[0].clientY;
        }
    }, []);

    const handleTouchMove = useCallback((e: React.TouchEvent) => {
        if (pullStartY.current === 0) return;
        const dy = e.touches[0].clientY - pullStartY.current;
        if (dy > 0 && containerRef.current && containerRef.current.scrollTop === 0) {
            setPullDistance(Math.min(dy * 0.4, 80));
        }
    }, []);

    const handleTouchEnd = useCallback(() => {
        if (pullDistance > 50) {
            triggerRefresh();
        }
        setPullDistance(0);
        pullStartY.current = 0;
    }, [pullDistance, triggerRefresh]);

    const activeWorktrees = useMemo(
        () => worktrees.filter((w) => !w.is_archived),
        [worktrees],
    );
    const archivedWorktrees = useMemo(
        () => worktrees.filter((w) => w.is_archived),
        [worktrees],
    );
    const trimmedQuery = searchQuery.trim();
    const baseWorktrees = filter === 'active' ? activeWorktrees : archivedWorktrees;
    const visibleWorktrees = useMemo(
        () => baseWorktrees.filter((wt) => matchesSearchQuery(wt, trimmedQuery)),
        [baseWorktrees, trimmedQuery],
    );

    const getWorktreeStatus = (wt: WorktreeListItem): 'clean' | 'modified' | 'archived' => {
        if (wt.is_archived) return 'archived';
        const total = wt.projects.reduce((acc, p) => acc + p.uncommitted_count, 0);
        if (total > 0) return 'modified';
        return 'clean';
    };

    const statusColors: Record<'clean' | 'modified' | 'archived', string> = {
        clean: 'bg-[var(--color-success)]',
        modified: 'bg-[var(--color-warning)]',
        archived: 'bg-[var(--color-text-muted)]',
    };

    const hasAnyLocked = Object.keys(lockedWorktrees).length > 0;
    const canSwitchWorkspace = workspaces.length > 1 && !!onSwitchWorkspace;

    return (
        <div
            ref={containerRef}
            className="h-full overflow-y-auto pb-[max(1.5rem,env(safe-area-inset-bottom,0px))]"
            onTouchStart={handleTouchStart}
            onTouchMove={handleTouchMove}
            onTouchEnd={handleTouchEnd}
        >
            {/* Pull-to-refresh indicator */}
            {(pullDistance > 0 || refreshing) && (
                <div
                    className="flex items-center justify-center text-[var(--color-text-muted)] transition-all"
                    style={{ height: refreshing ? 40 : pullDistance }}
                >
                    <RefreshCw className={`w-4 h-4 ${refreshing ? 'ptr-spinner' : ''}`} />
                </div>
            )}

            {/* Header */}
            <div className="px-4 pt-3 pb-2">
                <div className="flex items-center justify-between gap-2">
                    <div className="flex items-center gap-2.5 min-w-0 flex-1">
                        <button
                            type="button"
                            onClick={() => {
                                setShowWorkspaceSwitcher(false);
                                setShowThemePicker(v => !v);
                            }}
                            aria-label={t('settings.activeTheme', '当前主题')}
                            aria-expanded={showThemePicker}
                            className="w-10 h-10 rounded-md bg-[var(--color-bg-surface)] border border-[var(--color-border)] flex items-center justify-center text-[var(--color-text-secondary)] active:bg-[var(--color-bg-elevated)] transition-colors shrink-0"
                        >
                            <Palette className="w-4 h-4" />
                        </button>
                        <div className="min-w-0 flex-1">
                            {canSwitchWorkspace ? (
                                <button
                                    type="button"
                                    onClick={() => {
                                        setShowThemePicker(false);
                                        setShowWorkspaceSwitcher(v => !v);
                                    }}
                                    aria-label={t('sidebar.workspaceSelector', '切换 Workspace')}
                                    aria-expanded={showWorkspaceSwitcher}
                                    className="inline-flex items-center gap-1.5 max-w-full text-left py-1 rounded-md active:opacity-80 transition-opacity"
                                >
                                    <span className="text-lg font-semibold tracking-tight leading-tight text-[var(--color-text-primary)] truncate">
                                        {currentWorkspace?.name || 'Worktree Manager'}
                                    </span>
                                    <ChevronDown
                                        className={`w-4 h-4 text-[var(--color-text-muted)] shrink-0 transition-transform duration-150 ${
                                            showWorkspaceSwitcher ? 'rotate-180' : ''
                                        }`}
                                    />
                                </button>
                            ) : (
                                <h1 className="text-lg font-semibold tracking-tight leading-tight text-[var(--color-text-primary)] truncate">
                                    {currentWorkspace?.name || 'Worktree Manager'}
                                </h1>
                            )}
                            {shareActive && (
                                <span className="inline-flex items-center gap-1 text-[10px] text-[var(--color-success)] mt-0.5">
                                    <span className="w-1.5 h-1.5 rounded-full bg-[var(--color-success)] animate-pulse" />
                                    {t('mobile.sharing', '分享中')}
                                </span>
                            )}
                        </div>
                    </div>
                    <div className="flex items-center gap-2 shrink-0">
                        <button
                            type="button"
                            onClick={triggerRefresh}
                            aria-label={t('sidebar.refreshWorktrees', '刷新 Worktree 列表')}
                            className="w-10 h-10 rounded-md bg-[var(--color-bg-surface)] border border-[var(--color-border)] flex items-center justify-center text-[var(--color-text-secondary)] active:bg-[var(--color-bg-elevated)] transition-colors"
                        >
                            <RefreshCw className={`w-4 h-4 ${refreshing ? 'ptr-spinner' : ''}`} />
                        </button>
                        {onOpenCreateModal && (
                            <button
                                type="button"
                                onClick={onOpenCreateModal}
                                aria-label={t('sidebar.newWorktree', '新建 Worktree')}
                                className="w-10 h-10 rounded-md bg-[var(--color-accent)] text-[var(--color-accent-fg)] flex items-center justify-center active:bg-[var(--color-accent-hover)] transition-colors"
                            >
                                <Plus className="w-4 h-4" />
                            </button>
                        )}
                    </div>
                </div>
                {mainWorkspace && mainWorkspace.projects.length > 0 && (
                    <div className="mt-2.5 px-3 py-2 bg-[var(--color-bg-surface)] border border-[var(--color-border)] rounded-lg">
                        <div className="text-[11px] text-[var(--color-text-muted)] uppercase tracking-wider mb-0.5">
                            {t('mobile.mainWorkspace', '主工作区')}
                        </div>
                        <div className="text-xs text-[var(--color-text-secondary)] truncate">
                            {mainWorkspace.projects.map(p => p.name).join(', ')}
                        </div>
                    </div>
                )}
            </div>

            {/* Workspace Switcher Sheet */}
            {showWorkspaceSwitcher && canSwitchWorkspace && (
                <div className="px-4 pb-2.5">
                    <div className="bg-[var(--color-bg-surface)] border border-[var(--color-border)] rounded-lg p-3 space-y-1.5">
                        <div className="text-[11px] text-[var(--color-text-muted)] uppercase tracking-wider mb-1">
                            {t('sidebar.selectWorkspace', '选择 Workspace')}
                        </div>
                        {workspaces.map((ws) => {
                            const isCurrent = ws.path === currentWorkspace?.path;
                            return (
                                <button
                                    type="button"
                                    key={ws.path}
                                    onClick={() => {
                                        onSwitchWorkspace(ws.path);
                                        setShowWorkspaceSwitcher(false);
                                    }}
                                    className={`w-full flex items-center gap-2.5 px-3 py-2.5 rounded-lg transition-all active:scale-[0.98] ${
                                        isCurrent
                                            ? 'bg-[var(--color-accent)]/10 border border-[var(--color-accent)]/30'
                                            : 'border border-transparent active:bg-[var(--color-bg-elevated)]'
                                    }`}
                                >
                                    <Briefcase className={`w-4 h-4 shrink-0 ${isCurrent ? 'text-[var(--color-accent)]' : 'text-[var(--color-text-muted)]'}`} />
                                    <div className="flex-1 min-w-0 text-left">
                                        <div className={`text-xs font-medium truncate ${isCurrent ? 'text-[var(--color-accent)]' : 'text-[var(--color-text-primary)]'}`}>
                                            {ws.name}
                                        </div>
                                        <div className="text-[10px] font-mono text-[var(--color-text-muted)] truncate">
                                            {ws.path}
                                        </div>
                                    </div>
                                    {isCurrent && (
                                        <Check className="w-4 h-4 text-[var(--color-accent)] shrink-0" />
                                    )}
                                </button>
                            );
                        })}
                    </div>
                </div>
            )}

            {/* Theme Picker */}
            {showThemePicker && (
                <div className="px-4 pb-2.5">
                    <div className="bg-[var(--color-bg-surface)] border border-[var(--color-border)] rounded-lg p-3 space-y-1.5">
                        <div className="text-[11px] text-[var(--color-text-muted)] uppercase tracking-wider mb-1">
                            {t('settings.activeTheme', '主题')}
                        </div>
                        {themes.map(theme => {
                            const isActive = themeId === theme.id;
                            const c = theme.colors;
                            return (
                                <button
                                    type="button"
                                    key={theme.id}
                                    onClick={() => { setTheme(theme.id); setShowThemePicker(false); }}
                                    className={`w-full flex items-center gap-3 px-3 py-2.5 rounded-lg transition-all active:scale-[0.98] ${
                                        isActive
                                            ? 'bg-[var(--color-accent)]/10 border border-[var(--color-accent)]/30'
                                            : 'border border-transparent active:bg-[var(--color-bg-elevated)]'
                                    }`}
                                >
                                    <div className="flex gap-1 shrink-0">
                                        <span className="w-4 h-4 rounded-full border border-[var(--color-border)]" style={{ background: c.bgBase }} />
                                        <span className="w-4 h-4 rounded-full border border-[var(--color-border)]" style={{ background: c.accent }} />
                                        <span className="w-4 h-4 rounded-full border border-[var(--color-border)]" style={{ background: c.success }} />
                                    </div>
                                    <span className={`text-xs font-medium flex-1 text-left ${isActive ? 'text-[var(--color-accent)]' : 'text-[var(--color-text-primary)]'}`}>
                                        {t(theme.nameKey || theme.id)}
                                    </span>
                                    {isActive && (
                                        <Check className="w-4 h-4 text-[var(--color-accent)] shrink-0" />
                                    )}
                                </button>
                            );
                        })}
                    </div>
                </div>
            )}

            {/* Search / Filter Input */}
            <div className="px-4 pb-2">
                <div className="relative flex items-center">
                    <Search className="w-4 h-4 text-[var(--color-text-muted)] absolute left-3 pointer-events-none" />
                    <input
                        type="text"
                        value={searchQuery}
                        onChange={(e) => setSearchQuery(e.target.value)}
                        placeholder={t('mobile.searchWorktrees', '搜索分支或 Worktree...')}
                        aria-label={t('mobile.searchWorktrees', '搜索分支或 Worktree...')}
                        className="w-full h-10 pl-9 pr-9 rounded-md border border-[var(--color-border)] bg-[var(--color-bg-surface)] text-base sm:text-sm text-[var(--color-text-primary)] placeholder:text-[var(--color-text-muted)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--color-accent)]/40"
                    />
                    {searchQuery && (
                        <button
                            type="button"
                            onClick={() => setSearchQuery('')}
                            aria-label={t('common.clear', '清除')}
                            className="absolute right-1.5 w-7 h-7 rounded-md flex items-center justify-center text-[var(--color-text-muted)] active:bg-[var(--color-bg-elevated)]"
                        >
                            <X className="w-3.5 h-3.5" />
                        </button>
                    )}
                </div>
            </div>

            {/* Active / Archive Segmented Filter */}
            <div className="px-4 pb-2.5">
                <div
                    role="tablist"
                    className="grid grid-cols-2 gap-1 p-1 rounded-lg bg-[var(--color-bg-surface)] border border-[var(--color-border)]"
                >
                    <button
                        type="button"
                        role="tab"
                        aria-selected={filter === 'active'}
                        onClick={() => setFilter('active')}
                        className={`h-8 rounded-md text-xs font-medium transition-colors flex items-center justify-center gap-1.5 ${
                            filter === 'active'
                                ? 'bg-[var(--color-bg-elevated)] text-[var(--color-text-primary)] shadow-sm'
                                : 'text-[var(--color-text-secondary)] active:text-[var(--color-text-primary)]'
                        }`}
                    >
                        {t('mobile.activeCount', {
                            count: activeWorktrees.length,
                            defaultValue: `活跃 (${activeWorktrees.length})`,
                        })}
                    </button>
                    <button
                        type="button"
                        role="tab"
                        aria-selected={filter === 'archived'}
                        onClick={() => setFilter('archived')}
                        className={`h-8 rounded-md text-xs font-medium transition-colors flex items-center justify-center gap-1.5 ${
                            filter === 'archived'
                                ? 'bg-[var(--color-bg-elevated)] text-[var(--color-text-primary)] shadow-sm'
                                : 'text-[var(--color-text-secondary)] active:text-[var(--color-text-primary)]'
                        }`}
                    >
                        <Archive className="w-3.5 h-3.5" />
                        {t('mobile.archivedCount', {
                            count: archivedWorktrees.length,
                            defaultValue: `归档 (${archivedWorktrees.length})`,
                        })}
                    </button>
                </div>
            </div>

            {/* Worktree Cards */}
            <div className="px-4 space-y-2">
                {visibleWorktrees.map(wt => {
                    const status = getWorktreeStatus(wt);
                    const isSelected = selectedWorktree?.name === wt.name;
                    const isLocked = !!lockedWorktrees[wt.name];
                    const totalUncommitted = wt.projects.reduce((acc, p) => acc + p.uncommitted_count, 0);
                    // Active worktrees stay gated to PC-locked entries when locks exist; archived worktrees remain openable for restore/delete
                    const isDisabled = !wt.is_archived && hasAnyLocked && !isLocked;
                    const markHex = worktreeMarkHex(wt.color);
                    const runningTerminalCount = countWorktreeTerminals(wt, activatedTerminals);
                    const displayName = wt.display_name || wt.name;

                    const leftEdgeClass = totalUncommitted > 0
                        ? 'border-l-[3px] border-l-[var(--color-warning)]'
                        : isSelected
                            ? 'border-l-2 border-l-[var(--color-accent)]'
                            : '';

                    return (
                        <div
                            key={wt.name}
                            data-worktree-card={wt.name}
                            className={`flex items-center rounded-lg border border-[var(--color-border)] transition-all ${leftEdgeClass} ${
                                isDisabled ? 'opacity-40' : ''
                            } ${
                                isSelected
                                    ? 'bg-[var(--color-bg-elevated)]'
                                    : 'bg-[var(--color-bg-surface)]'
                            }`}
                        >
                            <button
                                type="button"
                                onClick={() => !isDisabled && onSelectWorktree(wt)}
                                disabled={isDisabled}
                                className={`flex-1 min-w-0 text-left px-3.5 py-3 flex items-center gap-3 rounded-lg transition-all ${
                                    isDisabled ? 'cursor-not-allowed' : 'active:scale-[0.99]'
                                }`}
                            >
                                <span className={`w-2.5 h-2.5 rounded-full shrink-0 ${statusColors[status]}`} />
                                <div className="flex-1 min-w-0">
                                    <div className="flex items-center gap-1.5 min-w-0">
                                        {markHex && (
                                            <span
                                                data-testid={`worktree-color-${wt.name}`}
                                                className="w-2 h-2 rounded-full shrink-0 ring-1 ring-[var(--color-border)]"
                                                style={{ backgroundColor: markHex }}
                                            />
                                        )}
                                        <span className="text-sm font-medium text-[var(--color-text-primary)] truncate">
                                            {displayName}
                                        </span>
                                        {isLocked && <Lock className="w-3.5 h-3.5 text-[var(--color-warning)] shrink-0" />}
                                        {wt.is_archived && <Archive className="w-3.5 h-3.5 text-[var(--color-text-muted)] shrink-0" />}
                                    </div>
                                    {(wt.projects.length > 0 || runningTerminalCount > 0) && (
                                        <div className="flex items-center flex-wrap gap-1.5 mt-1.5">
                                            {wt.projects.map(p => (
                                                <span
                                                    key={p.name}
                                                    className={`px-1.5 py-0.5 rounded text-[11px] font-mono text-[var(--color-text-secondary)] max-w-full truncate ${
                                                        isSelected
                                                            ? 'bg-[var(--color-bg-surface)]'
                                                            : 'bg-[var(--color-bg-elevated)]'
                                                    }`}
                                                >
                                                    {p.name}:{p.current_branch}
                                                </span>
                                            ))}
                                            {runningTerminalCount > 0 && (
                                                <span className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded-full bg-[var(--color-accent)]/15 text-[var(--color-accent)] text-[10px] font-medium tabular-nums shrink-0">
                                                    <TerminalIcon className="w-3 h-3" />
                                                    <span>
                                                        {t('mobile.runningTerminals', {
                                                            count: runningTerminalCount,
                                                            defaultValue: `${runningTerminalCount} 个运行中终端`,
                                                        })}
                                                    </span>
                                                </span>
                                            )}
                                        </div>
                                    )}
                                </div>
                                {totalUncommitted > 0 && (
                                    <span className="text-[10px] text-[var(--color-warning)] bg-[var(--color-warning)]/15 px-1.5 py-0.5 rounded-full font-medium tabular-nums shrink-0">
                                        {totalUncommitted}
                                    </span>
                                )}
                                {!isDisabled && !onQuickOpenTerminal && (
                                    <ChevronRight className="w-4 h-4 text-[var(--color-text-muted)] shrink-0" />
                                )}
                            </button>

                            {!wt.is_archived && onQuickOpenTerminal && (
                                <button
                                    type="button"
                                    disabled={isDisabled}
                                    onClick={(e) => {
                                        e.stopPropagation();
                                        if (!isDisabled) {
                                            onQuickOpenTerminal(wt, wt.projects[0]?.path || wt.path);
                                        }
                                    }}
                                    aria-label={`${t('mobile.openTerminal', '打开终端')} ${displayName}`}
                                    className="mr-2.5 w-9 h-9 rounded-md border border-[var(--color-border)] bg-[var(--color-bg-elevated)] text-[var(--color-text-secondary)] active:bg-[var(--color-accent)]/15 active:text-[var(--color-accent)] flex items-center justify-center shrink-0 transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
                                >
                                    <TerminalIcon className="w-4 h-4" />
                                </button>
                            )}
                        </div>
                    );
                })}
            </div>

            {/* Empty states */}
            {trimmedQuery && visibleWorktrees.length === 0 && (
                <div className="flex flex-col items-center justify-center py-12 text-center px-6">
                    <p className="text-[var(--color-text-muted)] text-sm">
                        {t('sidebar.noWorktreesFound', '没有找到匹配的 worktree')}
                    </p>
                    <button
                        type="button"
                        onClick={() => setSearchQuery('')}
                        className="mt-3 px-4 min-h-9 rounded-md border border-[var(--color-border)] bg-[var(--color-bg-surface)] text-xs font-medium text-[var(--color-text-secondary)] active:bg-[var(--color-bg-elevated)] transition-colors"
                    >
                        {t('common.clear', '清除')}
                    </button>
                </div>
            )}

            {!trimmedQuery && filter === 'active' && activeWorktrees.length === 0 && (
                <div className="flex flex-col items-center justify-center py-16 text-center px-6">
                    <p className="text-[var(--color-text-muted)] text-sm">{t('sidebar.noWorktrees')}</p>
                    {onOpenCreateModal && (
                        <button
                            type="button"
                            onClick={onOpenCreateModal}
                            className="mt-3 inline-flex items-center justify-center gap-1.5 border border-dashed border-[var(--color-accent)]/40 text-[var(--color-accent)]/80 active:bg-[var(--color-accent)]/10 rounded-lg min-h-11 px-4 text-sm font-medium transition-colors"
                        >
                            <Plus className="w-4 h-4" />
                            {t('sidebar.createWorktree')}
                        </button>
                    )}
                </div>
            )}

            {!trimmedQuery && filter === 'archived' && archivedWorktrees.length === 0 && (
                <div className="flex flex-col items-center justify-center py-16 text-center px-6">
                    <Archive className="w-8 h-8 text-[var(--color-text-muted)] mb-2" />
                    <p className="text-[var(--color-text-muted)] text-sm">
                        {t('mobile.noArchivedWorktrees', '暂无已归档的 Worktree')}
                    </p>
                </div>
            )}
        </div>
    );
};
