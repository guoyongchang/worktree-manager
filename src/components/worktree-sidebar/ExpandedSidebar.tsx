import { useEffect, useMemo, useRef, useState, type FC, type MutableRefObject, type TouchEvent } from 'react';
import { useTranslation } from 'react-i18next';
import {
  matchText as matchWorktreeName,
  highlightText as highlightWorktreeName,
} from '../../lib/searchMatch';
import { worktreeIconClass, worktreeIconStyle } from '../../lib/worktreeColor';
import {
  DndContext,
  DragOverlay,
  PointerSensor,
  useSensor,
  useSensors,
  closestCenter,
  type DragStartEvent,
  type DragEndEvent,
} from '@dnd-kit/core';
import {
  SortableContext,
  verticalListSortingStrategy,
  arrayMove,
} from '@dnd-kit/sortable';

import { openLink } from '@/lib/backend';
import { TimeSavedHourglass } from '@/components/TimeSavedHourglass';
import { useProcessMemory, writeMemoryWatchEnabled, writeMemoryWatchMb } from '@/hooks/useMemoryWatch';
import { persistAndReload } from '@/lib/uiRestore';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import {
  Tooltip,
  TooltipContent,
  TooltipProvider,
  TooltipTrigger,
} from '@/components/ui/tooltip';

import { callBackend, getAppVersion, isMainWindow as checkIsMainWindow } from '../../lib/backend';
import type { WorktreeListItem, BackgroundDeleteState } from '../../types';
import {
  ArchiveIcon,
  ChevronDownIcon,
  ChevronIcon,
  ExternalLinkIcon,
  FolderIcon,
  GithubIcon,
  LogIcon,
  PlusIcon,
  RefreshIcon,
  SettingsIcon,
  SidebarCollapseIcon,
  WarningIcon,
  WorkspaceIcon,
  XIcon,
} from '../Icons';
import { GitBranch } from 'lucide-react';
import type { WorktreeSidebarProps } from './types';
import { ShareBar } from './ShareBar';
import { SortableWorktreeItem } from './SortableWorktreeItem';
import { BatchArchiveModal } from '../BatchArchiveModal';

// Re-export shared search utilities under existing sidebar names
export { matchWorktreeName, highlightWorktreeName };

interface ExpandedSidebarProps extends Omit<WorktreeSidebarProps, 'worktrees'> {
  activeWorktrees: WorktreeListItem[];
  archivedWorktrees: WorktreeListItem[];
  currentWindowLabel: string;
  isPrimary?: boolean;
  isTauri: boolean;
  longPressFiredRef: MutableRefObject<boolean>;
  onSortOrderChange: (newOrder: string[]) => void;
  onTouchStart: (e: TouchEvent, worktree: WorktreeListItem) => void;
  onTouchEnd: () => void;
  onTouchMove: () => void;
  sidebarWidth: number;
  setSidebarWidth: (width: number) => void;
  batchArchiveModalOpen: boolean;
  onToggleBatchArchiveModal: () => void;
  onBatchRestore: (names: string[]) => Promise<void>;
  onBatchDelete: (names: string[]) => Promise<void>;
  onBatchBackgroundDelete?: (names: string[]) => void;
  backgroundDeleteState?: BackgroundDeleteState;
}

export const ExpandedSidebar: FC<ExpandedSidebarProps> = ({
  activeWorktrees,
  archivedWorktrees,
  currentWindowLabel,
  currentWorkspace,
  hasLastConfig = false,
  hasNgrokToken = false,
  isPrimary = true,
  isTauri,
  lockedWorktrees = {},
  longPressFiredRef,
  mainWorkspace,
  ngrokLoading = false,
  occupation,
  onAddWorkspace,
  onCheckUpdate,
  onContextMenu,
  onKickClient,
  onOpenCreateModal,
  onOpenInNewWindow,
  onOpenSettings,
  onQuickShare,
  onRefresh,
  onSelectWorktree,
  onShowWorkspaceMenu,
  onSortOrderChange,
  onStartShare,
  onStopShare,
  onSwitchWorkspace,
  onToggleArchived,
  onToggleCollapsed,
  onToggleNgrok,
  onToggleWms,
  onWmsManualReconnect,
  onTouchEnd,
  onTouchMove,
  onTouchStart,
  onUpdateSharePassword,
  refreshing = false,
  selectedWorktree,
  shareActive = false,
  shareNgrokUrl,
  sharePassword = '',
  shareUrls = [],
  shareWmsUrl = null,
  wmsConnected = false,
  wmsReconnecting = false,
  wmsReconnectAttempt = 0,
  wmsNextRetrySecs = 0,
  wmsLoading = false,
  showArchived,
  showWorkspaceMenu,
  sidebarWidth,
  setSidebarWidth,
  switchingWorkspace = false,
  updaterState,
  workspaces,
  connectedClients = [],
  batchArchiveModalOpen,
  onToggleBatchArchiveModal,
  onBatchRestore,
  onBatchDelete,
  onBatchBackgroundDelete,
  backgroundDeleteState,
}) => {
  const { t } = useTranslation();
  const [appVersion, setAppVersion] = useState('');
  const [isMainWin, setIsMainWin] = useState(true);
  const [switchConfirmPath, setSwitchConfirmPath] = useState<string | null>(null);
  const [isDragging, setIsDragging] = useState(false);
  const sidebarRef = useRef<HTMLDivElement>(null);
  const dragStartRef = useRef<{ x: number; width: number } | null>(null);

  const isDev = import.meta.env.DEV;

  useEffect(() => {
    checkIsMainWindow().then(setIsMainWin);
  }, []);

  useEffect(() => {
    if (isMainWin && !isDev) {
      getAppVersion().then(setAppVersion).catch(() => setAppVersion('unknown'));
    }
  }, [isMainWin, isDev]);

  // Sidebar width drag resize
  useEffect(() => {
    if (!isDragging) return;

    const handleMouseMove = (e: MouseEvent) => {
      if (!dragStartRef.current) return;
      const delta = e.clientX - dragStartRef.current.x;
      const newWidth = dragStartRef.current.width + delta;
      const clampedWidth = Math.max(200, Math.min(500, newWidth));
      setSidebarWidth(clampedWidth);
    };

    const handleMouseUp = () => {
      setIsDragging(false);
    };

    document.addEventListener('mousemove', handleMouseMove);
    document.addEventListener('mouseup', handleMouseUp);
    document.body.style.cursor = 'col-resize';
    document.body.style.userSelect = 'none';

    return () => {
      document.removeEventListener('mousemove', handleMouseMove);
      document.removeEventListener('mouseup', handleMouseUp);
      document.body.style.cursor = '';
      document.body.style.userSelect = '';
    };
  }, [isDragging, setSidebarWidth]);

  const handleSwitchClick = (workspacePath: string) => {
    if (currentWorkspace?.path === workspacePath) return;
    setSwitchConfirmPath(workspacePath);
    onShowWorkspaceMenu(false);
  };

  const confirmSwitch = () => {
    if (!switchConfirmPath) return;
    onSwitchWorkspace(switchConfirmPath);
    setSwitchConfirmPath(null);
  };

  const handleOpenLogDir = async () => {
    try {
      await callBackend('open_log_dir');
    } catch (error) {
      console.error('Failed to open log dir:', error);
    }
  };

  const switchTargetName = switchConfirmPath
    ? workspaces.find((workspace) => workspace.path === switchConfirmPath)?.name || ''
    : '';
  const hasUpdate = updaterState === 'notification' || updaterState === 'downloading' || updaterState === 'success';

  return (
    <>
      <div
        className="fixed inset-0 bg-black/50 z-40 sm:hidden"
        onClick={onToggleCollapsed}
      />
      <div
        ref={sidebarRef}
        data-search-scope="sidebar"
        style={{ width: `${sidebarWidth}px` }}
        className="bg-[var(--color-bg-surface)] border-r border-[var(--color-border)] flex flex-col shrink-0 relative max-sm:fixed max-sm:inset-y-0 max-sm:left-0 max-sm:z-50 max-sm:w-[85vw] max-sm:max-w-[320px] max-sm:bg-[var(--color-bg-surface)]"
      >
        <div className="p-3 border-b border-[var(--color-border)]">
          <div className="flex items-center gap-1.5">
            {isPrimary ? (
              isTauri ? (
                <WorkspaceSwitcher
                  currentWorkspacePath={currentWorkspace?.path ?? null}
                  currentWorkspaceName={currentWorkspace?.name || t('sidebar.selectWorkspace')}
                  onAddWorkspace={() => { onAddWorkspace(); onShowWorkspaceMenu(false); }}
                  onOpenInNewWindow={onOpenInNewWindow}
                  onShowWorkspaceMenu={onShowWorkspaceMenu}
                  onSwitchClick={handleSwitchClick}
                  showWorkspaceMenu={showWorkspaceMenu}
                  workspaces={workspaces}
                />
              ) : (
                <div className="flex-1 flex items-center gap-2 min-w-0 px-3 py-2 bg-[var(--color-bg-elevated)] rounded-md">
                  <WorkspaceIcon className="w-4 h-4 text-[var(--color-accent)] shrink-0" />
                  <span className="font-medium text-sm truncate">{currentWorkspace?.name || 'Workspace'}</span>
                </div>
              )
            ) : (
              <div className="flex-1 flex items-center gap-2 min-w-0 px-3 py-2 bg-[var(--color-bg-elevated)] rounded-md">
                <WorkspaceIcon className="w-4 h-4 text-[var(--color-text-muted)] shrink-0" />
                <span className="font-medium text-sm truncate text-[var(--color-text-secondary)]">{currentWorkspace?.name || 'Workspace'}</span>
              </div>
            )}
            {isTauri && isPrimary && (
              <TooltipProvider delayDuration={300}>
                <Tooltip>
                  <TooltipTrigger asChild>
                    <Button
                      variant="ghost"
                      size="icon"
                      onClick={onOpenSettings}
                      className="h-9 w-9 shrink-0"
                    >
                      <SettingsIcon className="w-4 h-4" />
                    </Button>
                  </TooltipTrigger>
                  <TooltipContent side="bottom">{t('sidebar.settings')}</TooltipContent>
                </Tooltip>
              </TooltipProvider>
            )}
          </div>

        </div>
        <div className="px-4 py-3 border-b border-[var(--color-border)]">
          <div className="flex items-center justify-between">
            <h1 className="text-base font-semibold text-[var(--color-text-primary)]">Worktrees</h1>
            <div className="flex items-center gap-1">
              <TooltipProvider delayDuration={300}>
                <Tooltip>
                  <TooltipTrigger asChild>
                    <Button
                      variant="ghost"
                      size="icon"
                      onClick={onRefresh}
                      aria-label={t('sidebar.refreshWorktrees')}
                      className="h-8 w-8"
                    >
                      <RefreshIcon className={`w-4 h-4${refreshing ? ' animate-spin' : ''}`} />
                    </Button>
                  </TooltipTrigger>
                  <TooltipContent side="bottom">{t('sidebar.refresh')}</TooltipContent>
                </Tooltip>
              </TooltipProvider>
              {onToggleCollapsed && (
                <TooltipProvider delayDuration={300}>
                  <Tooltip>
                    <TooltipTrigger asChild>
                      <Button
                        variant="ghost"
                        size="icon"
                        onClick={onToggleCollapsed}
                        aria-label={t('share.collapseSidebar')}
                        className="h-8 w-8"
                      >
                        <SidebarCollapseIcon className="w-4 h-4" />
                      </Button>
                    </TooltipTrigger>
                    <TooltipContent side="bottom">{t('share.collapseSidebar')}</TooltipContent>
                  </Tooltip>
                </TooltipProvider>
              )}
            </div>
          </div>
        </div>

        {mainWorkspace && (
          <MainWorkspaceCard
            occupation={occupation}
            onSelectMain={() => onSelectWorktree(null)}
            selected={!selectedWorktree}
          />
        )}

        <WorktreeList
          activeWorktrees={activeWorktrees}
          archivedWorktrees={archivedWorktrees}
          backgroundDeleteState={backgroundDeleteState}
          currentWindowLabel={currentWindowLabel}
          isTauri={isTauri}
          lockedWorktrees={lockedWorktrees}
          longPressFiredRef={longPressFiredRef}
          occupation={occupation}
          onContextMenu={onContextMenu}
          onOpenCreateModal={onOpenCreateModal}
          onSelectWorktree={onSelectWorktree}
          onSortOrderChange={onSortOrderChange}
          onToggleArchived={onToggleArchived}
          onToggleBatchArchiveModal={onToggleBatchArchiveModal}
          onTouchEnd={onTouchEnd}
          onTouchMove={onTouchMove}
          onTouchStart={onTouchStart}
          refreshing={refreshing}
          selectedWorktree={selectedWorktree}
          showArchived={showArchived}
        />

        {isTauri && isMainWin && isPrimary && (
          <ShareBar
            active={shareActive}
            urls={shareUrls}
            ngrokUrl={shareNgrokUrl || null}
            password={sharePassword}
            ngrokLoading={ngrokLoading}
            connectedClients={connectedClients}
            onToggleNgrok={onToggleNgrok}
            onStart={onStartShare}
            onStop={onStopShare}
            onUpdatePassword={onUpdateSharePassword}
            onKickClient={onKickClient}
            hasLastConfig={hasLastConfig}
            onQuickShare={onQuickShare}
            hasNgrokToken={hasNgrokToken}
            wmsUrl={shareWmsUrl}
            wmsConnected={wmsConnected}
            wmsReconnecting={wmsReconnecting}
            wmsReconnectAttempt={wmsReconnectAttempt}
            wmsNextRetrySecs={wmsNextRetrySecs}
            wmsLoading={wmsLoading}
            onToggleWms={onToggleWms}
            onWmsManualReconnect={onWmsManualReconnect}
          />
        )}

        {isPrimary ? (
          <SidebarBottomBar
            appVersion={appVersion}
            hasUpdate={hasUpdate}
            isDev={isDev}
            isMainWin={isMainWin}
            isTauri={isTauri}
            onCheckUpdate={onCheckUpdate}
            onOpenLogDir={handleOpenLogDir}
          />
        ) : (
          <div className="h-8 border-t border-[var(--color-border)] shrink-0" />
        )}

        {/* Drag handle for resizing - hidden on mobile */}
        <div
          onMouseDown={(e) => {
            e.preventDefault();
            dragStartRef.current = { x: e.clientX, width: sidebarWidth };
            setIsDragging(true);
          }}
          className={`absolute right-0 top-0 bottom-0 w-1 cursor-col-resize hover:bg-[var(--color-accent)]/50 transition-colors max-sm:hidden ${isDragging ? 'bg-[var(--color-accent)]/50' : ''}`}
          aria-label={t('sidebar.resizeWidth', 'Resize sidebar width')}
        >
          <div className="absolute right-0 top-1/2 -translate-y-1/2 w-4 h-12 flex items-center justify-center opacity-0 hover:opacity-100 transition-opacity pointer-events-none">
            <svg className="w-3 h-3 text-[var(--color-text-secondary)]" viewBox="0 0 24 24" fill="currentColor">
              <circle cx="9" cy="6" r="1.5" />
              <circle cx="9" cy="12" r="1.5" />
              <circle cx="9" cy="18" r="1.5" />
              <circle cx="15" cy="6" r="1.5" />
              <circle cx="15" cy="12" r="1.5" />
              <circle cx="15" cy="18" r="1.5" />
            </svg>
          </div>
        </div>

        <BatchArchiveModal
          open={batchArchiveModalOpen}
          archivedWorktrees={archivedWorktrees}
          onClose={onToggleBatchArchiveModal}
          onRestore={onBatchRestore}
          onDelete={onBatchDelete}
          onBackgroundDelete={onBatchBackgroundDelete}
          backgroundDeleteState={backgroundDeleteState}
        />

        <Dialog open={!!switchConfirmPath} onOpenChange={(open) => !open && setSwitchConfirmPath(null)}>
          <DialogContent className="max-w-[400px]">
            <DialogHeader>
              <DialogTitle>{t('sidebar.switchWorkspace')}</DialogTitle>
              <DialogDescription>
                {t('sidebar.switchWorkspaceConfirm', { name: switchTargetName })}
              </DialogDescription>
            </DialogHeader>
            <DialogFooter>
              <Button variant="secondary" onClick={() => setSwitchConfirmPath(null)}>
                {t('common.cancel')}
              </Button>
              <Button onClick={confirmSwitch} disabled={switchingWorkspace}>
                {switchingWorkspace ? t('sidebar.switching') : t('sidebar.confirmSwitch')}
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      </div>
    </>
  );
};

const WorkspaceSwitcher: FC<{
  currentWorkspaceName: string;
  currentWorkspacePath: string | null;
  onAddWorkspace: () => void;
  onOpenInNewWindow?: (workspacePath: string) => void;
  onShowWorkspaceMenu: (show: boolean) => void;
  onSwitchClick: (workspacePath: string) => void;
  showWorkspaceMenu: boolean;
  workspaces: WorktreeSidebarProps['workspaces'];
}> = ({
  currentWorkspaceName,
  currentWorkspacePath,
  onAddWorkspace,
  onOpenInNewWindow,
  onShowWorkspaceMenu,
  onSwitchClick,
  showWorkspaceMenu,
  workspaces,
}) => {
  const { t } = useTranslation();

  return (
    <DropdownMenu open={showWorkspaceMenu} onOpenChange={onShowWorkspaceMenu}>
      <DropdownMenuTrigger asChild>
        <Button
          variant="secondary"
          className="flex-1 justify-between min-w-0"
        >
          <div className="flex items-center gap-2 min-w-0 flex-1">
            <WorkspaceIcon className="w-4 h-4 text-[var(--color-accent)] shrink-0" />
            <span className="font-medium text-sm truncate">{currentWorkspaceName}</span>
          </div>
          <ChevronDownIcon className="w-4 h-4 text-[var(--color-text-secondary)] shrink-0" />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent className="w-[var(--radix-dropdown-menu-trigger-width)]" align="start">
        {workspaces.map((workspace) => {
          const isCurrent = currentWorkspacePath === workspace.path;
          return (
            <div
              key={workspace.path}
              className={`flex items-stretch rounded-sm text-sm ${isCurrent ? 'bg-[var(--color-bg-elevated)]' : 'hover:bg-[var(--color-bg-elevated)]'}`}
            >
              <button
                className={`flex-1 min-w-0 text-left px-2.5 py-2 rounded-l-sm transition-colors ${isCurrent ? 'cursor-default' : 'cursor-pointer hover:bg-[var(--color-bg-elevated)]'}`}
                onClick={() => onSwitchClick(workspace.path)}
              >
                <div className="flex items-center gap-1.5 min-w-0">
                  <span className="truncate font-medium">{workspace.name}</span>
                  {isCurrent && (
                    <span className="text-[10px] text-[var(--color-accent)] bg-[var(--color-accent)]/10 px-1 py-px rounded shrink-0">{t('sidebar.current')}</span>
                  )}
                </div>
              </button>
              {onOpenInNewWindow && (
                <TooltipProvider delayDuration={300}>
                  <Tooltip>
                    <TooltipTrigger asChild>
                      <button
                        onClick={(e) => {
                          e.stopPropagation();
                          onOpenInNewWindow(workspace.path);
                          onShowWorkspaceMenu(false);
                        }}
                        className="px-2 flex items-center text-[var(--color-text-muted)] hover:text-[var(--color-accent)] hover:bg-[var(--color-bg-elevated)] rounded-r-sm transition-colors shrink-0 border-l border-[var(--color-border)]"
                        aria-label={`${t('sidebar.openInNewWindow')} ${workspace.name}`}
                      >
                        <ExternalLinkIcon className="w-3.5 h-3.5" />
                      </button>
                    </TooltipTrigger>
                    <TooltipContent side="bottom">{t('sidebar.openInNewWindow')}</TooltipContent>
                  </Tooltip>
                </TooltipProvider>
              )}
            </div>
          );
        })}
        <DropdownMenuSeparator />
        <button
          className="w-full flex items-center gap-2 px-2 py-1.5 text-sm rounded-sm hover:bg-[var(--color-bg-elevated)] transition-colors text-[var(--color-text-secondary)]"
          onClick={onAddWorkspace}
        >
          <PlusIcon className="w-4 h-4" />
          <span>{t('sidebar.addWorkspace')}</span>
        </button>
      </DropdownMenuContent>
    </DropdownMenu>
  );
};

const MainWorkspaceCard: FC<{
  occupation: WorktreeSidebarProps['occupation'];
  onSelectMain: () => void;
  selected: boolean;
}> = ({ occupation, onSelectMain, selected }) => {
  const { t } = useTranslation();

  return (
    <div
      className={`px-4 py-3 border-b border-[var(--color-border)] cursor-pointer transition-all duration-150 border-l-2 ${selected ? 'bg-[var(--color-bg-elevated)] border-l-[var(--color-accent)]' : 'border-l-transparent hover:bg-[var(--color-bg-elevated)]'}`}
      onClick={onSelectMain}
    >
      <div className="flex items-center justify-between">
        <div className="flex items-center gap-2.5 min-w-0 flex-1">
          <FolderIcon className="w-4 h-4 text-[var(--color-text-secondary)] shrink-0" />
          <span className="font-medium text-sm shrink-0">{t('sidebar.main')}</span>
          {occupation && (
            <div className="sidebar-marquee-container min-w-0 flex-1">
              <span className="sidebar-marquee-text text-xs text-[var(--color-accent)]">({occupation.worktree_name})</span>
            </div>
          )}
        </div>
      </div>
    </div>
  );
};

const WorktreeList: FC<{
  activeWorktrees: WorktreeListItem[];
  archivedWorktrees: WorktreeListItem[];
  backgroundDeleteState?: BackgroundDeleteState;
  currentWindowLabel: string;
  isTauri: boolean;
  lockedWorktrees: Record<string, string>;
  longPressFiredRef: MutableRefObject<boolean>;
  occupation: WorktreeSidebarProps['occupation'];
  onContextMenu: WorktreeSidebarProps['onContextMenu'];
  onOpenCreateModal: () => void;
  onSelectWorktree: WorktreeSidebarProps['onSelectWorktree'];
  onSortOrderChange: (newOrder: string[]) => void;
  onToggleArchived: WorktreeSidebarProps['onToggleArchived'];
  onToggleBatchArchiveModal: () => void;
  onTouchEnd: () => void;
  onTouchMove: () => void;
  onTouchStart: (e: TouchEvent, worktree: WorktreeListItem) => void;
  refreshing?: boolean;
  selectedWorktree: WorktreeSidebarProps['selectedWorktree'];
  showArchived: boolean;
}> = ({
  activeWorktrees,
  archivedWorktrees,
  backgroundDeleteState,
  currentWindowLabel,
  isTauri,
  lockedWorktrees,
  longPressFiredRef,
  occupation,
  onContextMenu,
  onOpenCreateModal,
  onSelectWorktree,
  onSortOrderChange,
  onToggleArchived,
  onToggleBatchArchiveModal,
  onTouchEnd,
  onTouchMove,
  onTouchStart,
  refreshing = false,
  selectedWorktree,
  showArchived,
}) => {
  const { t } = useTranslation();
  const [activeSearchQuery, setActiveSearchQuery] = useState('');
  const [debouncedQuery, setDebouncedQuery] = useState('');

  useEffect(() => {
    const timer = setTimeout(() => setDebouncedQuery(activeSearchQuery.trim()), 100);
    return () => clearTimeout(timer);
  }, [activeSearchQuery]);

  // activeWorktrees is pre-sorted by WorktreeSidebar (user drag-order or alphabetical fallback)

  const worktreesWithMatch = useMemo(() => {
    return activeWorktrees.map((wt) => {
      const displayName = wt.display_name || wt.name;
      const result = matchWorktreeName(displayName, debouncedQuery);
      return { wt, matchResult: result };
    });
  }, [debouncedQuery, activeWorktrees]);

  const [activeId, setActiveId] = useState<string | null>(null);
  const activeWorktree = activeId ? activeWorktrees.find(w => w.name === activeId) : null;

  const sensors = useSensors(
    useSensor(PointerSensor, {
      activationConstraint: { distance: 5 },
    })
  );

  const handleDragStart = (event: DragStartEvent) => {
    setActiveId(event.active.id as string);
  };

  const handleDragEnd = (event: DragEndEvent) => {
    setActiveId(null);
    const { active, over } = event;
    if (!over || active.id === over.id) return;

    const names = activeWorktrees.map(w => w.name);
    const oldIndex = names.indexOf(active.id as string);
    const newIndex = names.indexOf(over.id as string);
    if (oldIndex === -1 || newIndex === -1) return;

    const newOrder = arrayMove(names, oldIndex, newIndex);
    onSortOrderChange(newOrder);
  };

  // Sort archived worktrees by display_name (or name) alphabetically
  const sortedArchivedWorktrees = useMemo(() => {
    return [...archivedWorktrees].sort((a, b) => {
      const nameA = a.display_name || a.name;
      const nameB = b.display_name || b.name;
      return nameA.localeCompare(nameB, undefined, { sensitivity: 'base' });
    });
  }, [archivedWorktrees]);

  const bgDeleteStatusMap = useMemo(() => {
    const map = new Map<string, BackgroundDeleteState['items'][number]['status']>();
    for (const item of backgroundDeleteState?.items ?? []) {
      if (item.status === 'pending' || item.status === 'deleting') {
        map.set(item.name, item.status);
      }
    }
    return map;
  }, [backgroundDeleteState?.items]);

  const bgDeleteProgress = useMemo(() => {
    if (!backgroundDeleteState?.active) return null;
    const total = backgroundDeleteState.items.length;
    if (total === 0) return null;
    const done = backgroundDeleteState.items.filter(
      (it) => it.status === 'done' || it.status === 'failed',
    ).length;
    return { done, total };
  }, [backgroundDeleteState]);
  return (
    <div className="flex-1 overflow-x-hidden overflow-y-auto">
      <div className="px-4 py-2">
        <div className="relative h-7 min-w-0 overflow-hidden">
          <span className="block truncate text-[11px] leading-7 font-medium text-[var(--color-text-muted)] uppercase tracking-wider">
            {t('sidebar.active')} ({activeWorktrees.length})
          </span>
          <div className="absolute inset-y-0 right-0 z-10 w-[160px] max-w-full">
            <Input
              data-search-input="sidebar"
              value={activeSearchQuery}
              onChange={(event) => setActiveSearchQuery(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === 'Escape') {
                  event.stopPropagation();
                  if (activeSearchQuery) {
                    setActiveSearchQuery('');
                  } else {
                    event.currentTarget.blur();
                  }
                }
              }}
              placeholder={t('sidebar.searchWorktrees')}
              aria-label={t('sidebar.searchWorktrees')}
              className={`h-7 w-full text-xs ${activeSearchQuery ? 'pr-6' : ''}`}
            />
            {activeSearchQuery && (
              <button
                type="button"
                onClick={() => setActiveSearchQuery('')}
                aria-label={t('detail.clearSearch')}
                className="absolute right-1.5 top-1/2 -translate-y-1/2 text-[var(--color-text-muted)] hover:text-[var(--color-text-primary)] transition-colors"
              >
                <XIcon className="w-3 h-3" />
              </button>
            )}
          </div>
        </div>
      </div>
      {activeWorktrees.length === 0 ? (
        refreshing && archivedWorktrees.length === 0 ? (
          <div className="px-4 py-8 flex items-center justify-center gap-2 text-[var(--color-text-muted)] text-sm">
            <RefreshIcon className="w-4 h-4 animate-spin" />
            <span>{t('common.loading')}</span>
          </div>
        ) : (
          <div className="px-4 py-8 text-center">
            <div className="flex justify-center mb-3">
              <FolderIcon className="w-10 h-10 text-[var(--color-text-muted)]" />
            </div>
            <p className="text-[var(--color-text-muted)] text-sm">{t('sidebar.noWorktrees')}</p>
            <p className="text-[var(--color-text-muted)] text-xs mt-1">{t('sidebar.noWorktreesHint')}</p>
          </div>
        )
      ) : (
        <DndContext
          sensors={sensors}
          collisionDetection={closestCenter}
          onDragStart={handleDragStart}
          onDragEnd={handleDragEnd}
        >
          <SortableContext
            items={activeWorktrees.map(w => w.name)}
            strategy={verticalListSortingStrategy}
          >
            {worktreesWithMatch.map(({ wt: worktree, matchResult }) => {
              const lockedBy = lockedWorktrees[worktree.name];
              const isLockedByOther = lockedBy && lockedBy !== currentWindowLabel;
              const isLockedBySameWindow = isLockedByOther && lockedBy.split(':')[0] === currentWindowLabel.split(':')[0];
              const isDeployed = worktree.name === occupation?.worktree_name;
              const canSelect = (!isLockedByOther || !isTauri) && !isDeployed;

              return (
                <SortableWorktreeItem key={worktree.name} id={worktree.name}>
                  <div
                    className={`pl-1 pr-3 py-2.5 transition-all duration-150 border-l-2 ${isDeployed
                      ? 'border-transparent opacity-50 cursor-not-allowed'
                      : isLockedByOther && isTauri
                        ? 'border-transparent opacity-50 cursor-not-allowed'
                        : selectedWorktree?.name === worktree.name
                          ? 'bg-[var(--color-bg-elevated)] border-[var(--color-accent)] cursor-pointer'
                          : 'border-transparent hover:bg-[var(--color-bg-elevated)] cursor-pointer'
                      }`}
                    onClick={() => {
                      if (longPressFiredRef.current) return;
                      if (canSelect) onSelectWorktree(worktree);
                    }}
                    onContextMenu={(e) => canSelect && onContextMenu(e, worktree)}
                    onTouchStart={(e) => !activeId && canSelect && onTouchStart(e, worktree)}
                    onTouchEnd={() => !activeId && onTouchEnd()}
                    onTouchMove={() => !activeId && onTouchMove()}
                  >
                    <div className="flex items-center gap-2.5">
                      <GitBranch className={`w-4 h-4 ${isLockedByOther || isDeployed ? 'text-[var(--color-text-muted)]' :
                        worktreeIconClass(worktree.color) ?? (worktreeIconStyle(worktree.color) ? '' : 'text-[var(--color-accent)]')
                      }`} style={isLockedByOther || isDeployed ? undefined : worktreeIconStyle(worktree.color)} />
                      <TooltipProvider delayDuration={300}>
                        <Tooltip>
                          <TooltipTrigger asChild>
                            <span className="font-medium text-sm truncate flex-1">{highlightWorktreeName(worktree.display_name || worktree.name, matchResult)}</span>
                          </TooltipTrigger>
                          <TooltipContent side="right">
                            <div>{worktree.display_name ? `${worktree.display_name} (${worktree.name})` : worktree.name}</div>
                            <div className="text-[var(--color-text-muted)] text-xs mt-0.5">{t('sidebar.projects', { count: worktree.projects.length })}</div>
                          </TooltipContent>
                        </Tooltip>
                      </TooltipProvider>
                      {isDeployed && (
                        <StatusBadge label={t('deploy.deployed')} tooltip={t('deploy.deployedTooltip')} tone="blue" />
                      )}
                      {isLockedByOther && !isDeployed && (
                        <StatusBadge
                          label={t(isLockedBySameWindow ? 'sidebar.occupiedByCell' : 'sidebar.occupied')}
                          tooltip={t(isLockedBySameWindow ? 'sidebar.occupiedByCellTooltip' : 'sidebar.occupiedTooltip')}
                          tone="amber"
                        />
                      )}
                      {!worktree.status_loading && worktree.projects.some(project => project.has_uncommitted) && !isLockedByOther && !isDeployed && (() => {
                        const tip = worktree.projects
                          .filter(project => project.has_uncommitted)
                          .map(project => t('sidebar.uncommittedTip', { name: project.name, count: project.uncommitted_count }))
                          .join('\n');
                        return (
                          <TooltipProvider delayDuration={300}>
                            <Tooltip>
                              <TooltipTrigger asChild>
                                <span className="shrink-0"><WarningIcon className="w-3.5 h-3.5 text-amber-500" /></span>
                              </TooltipTrigger>
                              <TooltipContent side="right" className="whitespace-pre">{tip}</TooltipContent>
                            </Tooltip>
                          </TooltipProvider>
                        );
                      })()}
                    </div>
                  </div>
                </SortableWorktreeItem>
              );
            })}
          </SortableContext>
          <DragOverlay>
            {activeWorktree ? (
              <div className="bg-[var(--color-bg-surface)] border border-[var(--color-border)] rounded-md px-4 py-2.5 shadow-xl opacity-70">
                <div className="flex items-center gap-2.5">
                  <GitBranch className="w-4 h-4 text-[var(--color-accent)]" />
                  <span className="font-medium text-sm">{activeWorktree.display_name || activeWorktree.name}</span>
                </div>
              </div>
            ) : null}
          </DragOverlay>
        </DndContext>
      )}

      {isTauri && (
        <div
          className="mx-3 my-2 py-1.5 rounded-md border border-dashed border-[var(--color-accent)]/40 flex items-center justify-center gap-1.5 cursor-pointer hover:bg-[var(--color-accent)]/10 hover:border-[var(--color-accent)] transition-colors text-[var(--color-accent)]/70 hover:text-[var(--color-accent)]"
          onClick={onOpenCreateModal}
        >
          <PlusIcon className="w-3.5 h-3.5" />
          <span className="text-xs font-medium">{t('sidebar.newWorktree')}</span>
        </div>
      )}

      <div
        className="px-4 py-2 cursor-pointer hover:bg-[var(--color-bg-elevated)] flex items-center justify-between transition-colors group"
        onClick={onToggleArchived}
      >
        <span className="text-[11px] font-medium text-[var(--color-text-muted)] uppercase tracking-wider group-hover:text-[var(--color-text-secondary)] transition-colors">
          {t('sidebar.archive')} ({archivedWorktrees.length})
        </span>
        <div className="flex items-center gap-1">
          {bgDeleteProgress && (
            <button
              onClick={(e) => {
                e.stopPropagation();
                onToggleBatchArchiveModal();
              }}
              className="inline-flex items-center gap-1 text-[10px] px-1.5 py-0.5 rounded bg-[var(--color-error)]/15 text-[var(--color-error)] hover:bg-[var(--color-error)]/25 transition-colors tabular-nums"
              title={t('batchArchive.title')}
            >
              <RefreshIcon className="w-2.5 h-2.5 animate-spin shrink-0" />
              {t('sidebar.bgDeletingBadge', { done: bgDeleteProgress.done, total: bgDeleteProgress.total })}
            </button>
          )}
          {showArchived && archivedWorktrees.length > 0 && (
            <button
              onClick={(e) => {
                e.stopPropagation();
                onToggleBatchArchiveModal();
              }}
              className="text-[10px] px-2 py-0.5 rounded bg-[var(--color-bg-elevated)] text-[var(--color-text-secondary)] hover:text-[var(--color-text-primary)] hover:bg-[var(--color-bg-elevated)] transition-colors"
            >
              {t('sidebar.manageArchive')}
            </button>
          )}
          <ChevronIcon expanded={showArchived} className="w-3.5 h-3.5 text-[var(--color-text-muted)] group-hover:text-[var(--color-text-secondary)] transition-colors" />
        </div>
      </div>

      {showArchived && sortedArchivedWorktrees.map((worktree) => {
        const deleteStatus = bgDeleteStatusMap.get(worktree.name);
        return (
          <div
            key={worktree.name}
            className={`px-3 py-2.5 cursor-pointer transition-colors opacity-60 ${selectedWorktree?.name === worktree.name ? 'bg-[var(--color-bg-elevated)]' : 'hover:bg-[var(--color-bg-elevated)]'}`}
            onClick={() => onSelectWorktree(worktree)}
          >
            <div className="flex items-center gap-2.5">
              <ArchiveIcon className="w-4 h-4 text-[var(--color-text-muted)] shrink-0" />
              <TooltipProvider delayDuration={300}>
                <Tooltip>
                  <TooltipTrigger asChild>
                    <span className="font-medium text-sm line-clamp-2 break-words flex-1">{worktree.display_name || worktree.name}</span>
                  </TooltipTrigger>
                  <TooltipContent side="right">{worktree.display_name ? `${worktree.display_name} (${worktree.name})` : worktree.name}</TooltipContent>
                </Tooltip>
              </TooltipProvider>
              {deleteStatus === 'deleting' && (
                <span className="inline-flex items-center gap-1 text-[10px] px-1.5 py-0.5 rounded bg-[var(--color-error)]/15 text-[var(--color-error)] shrink-0">
                  <RefreshIcon className="w-2.5 h-2.5 animate-spin" />
                  {t('batchArchive.statusDeleting')}
                </span>
              )}
              {deleteStatus === 'pending' && (
                <span className="text-[10px] px-1.5 py-0.5 rounded bg-[var(--color-bg-elevated)] text-[var(--color-text-muted)] shrink-0">
                  {t('batchArchive.statusPending')}
                </span>
              )}
            </div>
          </div>
        );
      })}
    </div>
  );
};

const StatusBadge: FC<{
  label: string;
  tooltip: string;
  tone: 'amber' | 'blue' | 'green' | 'gray';
}> = ({ label, tooltip, tone }) => {
  const toneClasses: Record<typeof tone, string> = {
    blue: 'text-[var(--color-accent)]/80 bg-[var(--color-accent)]/10 border border-[var(--color-accent)]/20',
    amber: 'text-[var(--color-warning)]/80 bg-[var(--color-warning)]/10 border border-[var(--color-warning)]/20',
    green: 'text-emerald-400 bg-emerald-900/30 border border-emerald-800/30',
    gray: 'text-gray-400 bg-gray-800/50 border border-gray-700/30',
  };

  return (
    <TooltipProvider delayDuration={300}>
      <Tooltip>
        <TooltipTrigger asChild>
          <span className={`text-[10px] px-1 py-0 rounded-sm shrink-0 cursor-help ${toneClasses[tone]}`}>{label}</span>
        </TooltipTrigger>
        <TooltipContent side="right">{tooltip}</TooltipContent>
      </Tooltip>
    </TooltipProvider>
  );
};
function memoryPressureColor(percent: number): string {
  const t = Math.min(1, Math.max(0, (percent - 10) / 80));
  const green: [number, number, number] = [34, 197, 94];
  const yellow: [number, number, number] = [234, 179, 8];
  const red: [number, number, number] = [239, 68, 68];
  const [from, to, u] = t < 0.5 ? [green, yellow, t * 2] : [yellow, red, (t - 0.5) * 2];
  const mix = (a: number, b: number) => Math.round(a + (b - a) * u);
  return `rgb(${mix(from[0], to[0])}, ${mix(from[1], to[1])}, ${mix(from[2], to[2])})`;
}

const MemoryReloadIcon: FC = () => {
  const { percent } = useProcessMemory();
  const color = memoryPressureColor(percent);
  return (
    <span className="relative inline-flex w-3.5 h-3.5">
      <RefreshIcon className="w-3.5 h-3.5 text-[var(--color-text-muted)]" />
      <span className="absolute inset-0 overflow-hidden" style={{ clipPath: `inset(${100 - percent}% 0 0 0)`, color }}>
        <RefreshIcon className="w-3.5 h-3.5" />
      </span>
    </span>
  );
};

const MemoryReloadTip: FC = () => {
  const { t } = useTranslation();
  const { rssMb, threshold, enabled, percent } = useProcessMemory();
  const [draftMb, setDraftMb] = useState(String(threshold));
  useEffect(() => { setDraftMb(String(threshold)); }, [threshold]);
  return (
    <div className="space-y-2 min-w-[180px]" onPointerDown={(e) => e.stopPropagation()}>
      <div>{t('sidebar.memoryUsage', { mb: rssMb, percent })}</div>
      <label className="flex items-center gap-2 cursor-pointer">
        <input
          type="checkbox"
          checked={enabled}
          onChange={(e) => writeMemoryWatchEnabled(e.target.checked)}
        />
        <span>{t('sidebar.memoryAutoClean')}</span>
      </label>
      <label className="flex items-center gap-2">
        <span className="shrink-0">{t('sidebar.memoryOver')}</span>
        <input
          type="number"
          min={256}
          value={draftMb}
          onChange={(e) => setDraftMb(e.target.value)}
          onBlur={() => setDraftMb(String(writeMemoryWatchMb(Number(draftMb))))}
          className="w-20 h-6 px-1 rounded bg-[var(--color-bg)] border border-[var(--color-border)] text-right [appearance:textfield] [&::-webkit-outer-spin-button]:appearance-none [&::-webkit-inner-spin-button]:appearance-none"
        />
        <span>MB</span>
      </label>
    </div>
  );
};


const SidebarBottomBar: FC<{
  appVersion: string;
  hasUpdate: boolean;
  isDev: boolean;
  isMainWin: boolean;
  isTauri: boolean;
  onCheckUpdate: () => void;
  onOpenLogDir: () => void;
}> = ({ appVersion, hasUpdate, isDev, isMainWin, isTauri, onCheckUpdate, onOpenLogDir }) => {
  const { t } = useTranslation();
  const [devConsoleEnabled, setDevConsoleEnabled] = useState(() => localStorage.getItem('dev-console-enabled') === 'true');
  useEffect(() => {
    const handler = () => {
      setDevConsoleEnabled(localStorage.getItem('dev-console-enabled') === 'true');
    };
    window.addEventListener('storage', handler);
    window.addEventListener('dev-console-enabled-changed', handler);
    return () => {
      window.removeEventListener('storage', handler);
      window.removeEventListener('dev-console-enabled-changed', handler);
    };
  }, []);

  return (
    <div className="border-t border-[var(--color-border)] shrink-0">
      <div className="relative h-8 overflow-hidden">
        <div className="h-full px-3 flex items-center min-w-0">
      {isMainWin ? (
        isDev ? (
          <button
            onClick={() => { callBackend('open_devtools').catch(() => { /* ignore */ }); }}
            className="text-xs text-[var(--color-warning)]/70 hover:text-[var(--color-warning)] transition-colors cursor-pointer font-mono whitespace-nowrap"
            title={t('sidebar.openDevTools')}
          >
            DEV
          </button>
        ) : (
          <div className="flex items-center gap-2 min-w-0">
            <TooltipProvider delayDuration={300}>
              <Tooltip>
                <TooltipTrigger asChild>
                  <button
                    onClick={onCheckUpdate}
                    className="relative text-xs text-[var(--color-text-muted)] hover:text-[var(--color-text-secondary)] transition-colors cursor-pointer whitespace-nowrap"
                  >
                    v{appVersion}
                    {hasUpdate && (
                      <span className="absolute -top-1 -right-2.5 w-2 h-2 bg-red-500 rounded-full" />
                    )}
                  </button>
                </TooltipTrigger>
                <TooltipContent side="top">
                  {hasUpdate ? t('sidebar.hasUpdateAvailable') : t('settings.checkUpdate')}
                </TooltipContent>
              </Tooltip>
            </TooltipProvider>
            {devConsoleEnabled && (
              <button
                onClick={() => { callBackend('open_devtools').catch(() => { /* ignore */ }); }}
                className="text-[10px] text-[var(--color-warning)]/70 hover:text-[var(--color-warning)] transition-colors cursor-pointer font-mono whitespace-nowrap"
                title={t('sidebar.openDevTools')}
              >
                DevTools
              </button>
            )}
          </div>
        )
      ) : (
        <div />
      )}
        </div>
        <div className="absolute inset-y-0 right-0 z-10 flex items-center gap-1 pl-2 pr-3 bg-[var(--color-bg-surface)]">
        <TimeSavedHourglass />
        <TooltipProvider delayDuration={300}>
          <Tooltip>
            <TooltipTrigger asChild>
              <Button
                variant="ghost"
                size="icon"
                onClick={() => persistAndReload()}
                className="h-7 w-7"
              >
                <MemoryReloadIcon />
              </Button>
            </TooltipTrigger>
            <TooltipContent side="top"><MemoryReloadTip /></TooltipContent>
          </Tooltip>
        </TooltipProvider>
        {isTauri && (
          <TooltipProvider delayDuration={300}>
            <Tooltip>
              <TooltipTrigger asChild>
                <Button
                  variant="ghost"
                  size="icon"
                  onClick={onOpenLogDir}
                  className="h-7 w-7"
                >
                  <LogIcon className="w-3.5 h-3.5" />
                </Button>
              </TooltipTrigger>
              <TooltipContent side="top">{t('sidebar.logFolder')}</TooltipContent>
            </Tooltip>
          </TooltipProvider>
        )}
        <TooltipProvider delayDuration={300}>
          <Tooltip>
            <TooltipTrigger asChild>
              <Button
                variant="ghost"
                size="icon"
                onClick={() => openLink('https://github.com/guoyongchang/worktree-manager')}
                className="h-7 w-7"
              >
                <GithubIcon className="w-3.5 h-3.5" />
              </Button>
            </TooltipTrigger>
            <TooltipContent side="top">GitHub</TooltipContent>
          </Tooltip>
        </TooltipProvider>
        </div>
      </div>
    </div>
  );
};
