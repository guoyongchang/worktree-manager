import { useMemo, useState, useEffect, useRef, type FC } from 'react';
import { useTranslation } from 'react-i18next';
import { AlertTriangle, ChevronDown, ChevronRight, RefreshCw } from 'lucide-react';
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Checkbox } from '@/components/ui/checkbox';
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import type { WorkspaceConfig, TagDefinition } from '../types';
import { containsNonAscii, generateFolderAlias } from '../lib/bip39-words';

// Git branch name rules: no spaces, ~, ^, :, \, .., *, ?, [, leading/trailing dots, @{
const WORKTREE_NAME_INVALID_CHARS = /[\s~^:*?[\\]/;
const WORKTREE_NAME_INVALID_PATTERNS = /(?:\.\.)|(?:^\.)|(?:\.$)|(?:@\{)|(?:\.lock$)/;
// Folder alias validation: allow ASCII letters (uppercase/lowercase), digits, and hyphens
export const FOLDER_ALIAS_VALID = /^[a-zA-Z0-9]+(-[a-zA-Z0-9]+)*$/;

interface CreateWorktreeModalProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  config: WorkspaceConfig | null;
  worktreeName: string;
  onWorktreeNameChange: (name: string) => void;
  folderAlias: string;
  onFolderAliasChange: (alias: string) => void;
  useFolderAlias: boolean;
  onUseFolderAliasChange: (use: boolean) => void;
  selectedProjects: Map<string, string>;
  onToggleProject: (name: string, baseBranch: string) => void;
  onUpdateBaseBranch: (name: string, baseBranch: string) => void;
  onSubmit: () => void;
  creating: boolean;
  syncBeforeCreate: boolean;
  onSyncBeforeCreateChange: (checked: boolean) => void;
}

export const CreateWorktreeModal: FC<CreateWorktreeModalProps> = ({
  open,
  onOpenChange,
  config,
  worktreeName,
  onWorktreeNameChange,
  folderAlias,
  onFolderAliasChange,
  useFolderAlias,
  onUseFolderAliasChange,
  selectedProjects,
  onToggleProject,
  onUpdateBaseBranch,
  onSubmit,
  creating,
  syncBeforeCreate,
  onSyncBeforeCreateChange,
}) => {
  const { t } = useTranslation();

  // Elapsed time tracking for creation
  const [elapsedSeconds, setElapsedSeconds] = useState(0);
  const elapsedTimerRef = useRef<ReturnType<typeof setInterval> | null>(null);

  useEffect(() => {
    if (creating) {
      setElapsedSeconds(0);
      elapsedTimerRef.current = setInterval(() => {
        setElapsedSeconds((prev) => prev + 1);
      }, 1000);
    } else {
      if (elapsedTimerRef.current) {
        clearInterval(elapsedTimerRef.current);
        elapsedTimerRef.current = null;
      }
    }
    return () => {
      if (elapsedTimerRef.current) {
        clearInterval(elapsedTimerRef.current);
      }
    };
  }, [creating]);

  const formatElapsed = (s: number) => {
    const min = Math.floor(s / 60);
    const sec = s % 60;
    return min > 0 ? `${min}:${sec.toString().padStart(2, '0')}` : `${sec}s`;
  };

  const hasNonAscii = useMemo(() => containsNonAscii(worktreeName.trim()), [worktreeName]);

  // Auto-generate folder alias when non-ASCII is first detected
  const prevHasNonAscii = useRef(false);
  useEffect(() => {
    if (hasNonAscii && !prevHasNonAscii.current) {
      if (!folderAlias) {
        onFolderAliasChange(generateFolderAlias());
      }
      onUseFolderAliasChange(true);
    }
    if (!hasNonAscii) {
      onUseFolderAliasChange(false);
    }
    prevHasNonAscii.current = hasNonAscii;
    // folderAlias intentionally excluded - only checked on hasNonAscii transition
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [hasNonAscii, onFolderAliasChange, onUseFolderAliasChange]);

  const nameValidation = useMemo(() => {
    const trimmed = worktreeName.trim();
    if (!trimmed) {
      return { valid: false, error: '' };
    }
    if (WORKTREE_NAME_INVALID_CHARS.test(trimmed)) {
      return { valid: false, error: t('createWorktree.invalidChars') };
    }
    if (WORKTREE_NAME_INVALID_PATTERNS.test(trimmed)) {
      return { valid: false, error: t('createWorktree.invalidPatterns') };
    }
    return { valid: true, error: '' };
  }, [worktreeName, t]);

  const aliasValidation = useMemo(() => {
    if (!useFolderAlias) return { valid: true, error: '' };
    const trimmed = folderAlias.trim();
    if (!trimmed) return { valid: false, error: t('createWorktree.aliasRequired') };
    if (!FOLDER_ALIAS_VALID.test(trimmed)) return { valid: false, error: t('createWorktree.aliasInvalid') };
    return { valid: true, error: '' };
  }, [useFolderAlias, folderAlias, t]);

  const canSubmit = nameValidation.valid && aliasValidation.valid && selectedProjects.size > 0 && !creating;

  const handleRegenerate = () => {
    onFolderAliasChange(generateFolderAlias());
  };

  // Tag grouping
  const [viewMode, setViewMode] = useState<'all' | 'byTag'>('all');
  const [collapsedGroups, setCollapsedGroups] = useState<Set<string>>(new Set());

  const tagGroups = useMemo(() => {
    if (!config) return null;
    const tags = config.tags ?? [];
    if (tags.length === 0) return null;

    const groups: Array<{ tag: TagDefinition | null; projects: typeof config.projects }> = [];

    for (const tag of tags) {
      const tagProjects = config!.projects.filter(p => (p.tags ?? []).includes(tag.id));
      if (tagProjects.length > 0) {
        groups.push({ tag, projects: tagProjects });
      }
    }

    // Untagged
    const taggedNames = new Set(
      tags.flatMap(tag =>
        config!.projects.filter(p => (p.tags ?? []).includes(tag.id)).map(p => p.name)
      )
    );
    const untagged = config!.projects.filter(p => !taggedNames.has(p.name));
    if (untagged.length > 0) {
      groups.push({ tag: null, projects: untagged });
    }

    return groups;
  }, [config]);

  const toggleGroupCollapse = (tagId: string) => {
    setCollapsedGroups(prev => {
      const next = new Set(prev);
      if (next.has(tagId)) next.delete(tagId);
      else next.add(tagId);
      return next;
    });
  };

  const getProjectTags = (projectName: string): TagDefinition[] => {
    const pc = config?.projects.find(p => p.name === projectName);
    return (pc?.tags ?? [])
      .map(tid => (config?.tags ?? []).find(t => t.id === tid))
      .filter((t): t is TagDefinition => !!t);
  };

  if (!config) return null;

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-w-[560px] flex flex-col gap-0 max-h-[88dvh] sm:max-h-[80vh] overflow-hidden max-sm:overflow-hidden p-0 max-sm:p-0 max-sm:before:mt-2.5 max-sm:before:mb-0.5">
        <DialogHeader className="p-4 sm:p-5 pr-12 text-left border-b border-[var(--color-border)] shrink-0">
          <DialogTitle>{t('createWorktree.title')}</DialogTitle>
        </DialogHeader>
        <div className="p-4 sm:p-5 flex-1 min-h-0 overflow-y-auto">
          <div className="mb-5">
            <label className="block text-sm font-medium text-[var(--color-text-secondary)] mb-2">{t('createWorktree.nameLabel')}</label>
            <Input
              type="text"
              value={worktreeName}
              onChange={(e) => onWorktreeNameChange(e.target.value)}
              placeholder="feature-login-page"
              autoFocus
              onKeyDown={(e) => { if (e.key === 'Enter' && canSubmit) onSubmit(); }}
              className={nameValidation.error ? 'border-[var(--color-error)] focus:border-[var(--color-error)]' : ''}
            />
            {nameValidation.error && (
              <p className="text-[var(--color-error)] text-xs mt-1">{nameValidation.error}</p>
            )}
          </div>

          {/* Folder alias section — shown when non-ASCII characters detected */}
          {hasNonAscii && nameValidation.valid && (
            <div className="mb-5 p-3 rounded-lg border border-[var(--color-warning)]/30 bg-[var(--color-warning)]/10">
              <div className="flex items-start gap-2 mb-2">
                <AlertTriangle className="w-4 h-4 text-[var(--color-warning)] mt-0.5 shrink-0" />
                <p className="text-xs text-[var(--color-warning)]/90">{t('createWorktree.nonAsciiWarning')}</p>
              </div>
              <label className="flex items-center gap-2 cursor-pointer mb-2">
                <Checkbox
                  checked={useFolderAlias}
                  onChange={() => onUseFolderAliasChange(!useFolderAlias)}
                />
                <span className="text-sm text-[var(--color-text-secondary)]">{t('createWorktree.useFolderAlias')}</span>
              </label>
              {useFolderAlias && (
                <div>
                  <div className="flex items-center gap-2">
                    <Input
                      type="text"
                      value={folderAlias}
                      onChange={(e) => onFolderAliasChange(e.target.value)}
                      placeholder="apple-brave-crane"
                      className={`flex-1 h-10 sm:h-8 text-base sm:text-sm ${aliasValidation.error ? 'border-[var(--color-error)] focus:border-[var(--color-error)]' : ''}`}
                    />
                    <Button
                      variant="secondary"
                      size="sm"
                      onClick={handleRegenerate}
                      className="h-10 sm:h-8 px-2.5 sm:px-2 shrink-0"
                      type="button"
                    >
                      <RefreshCw className="w-3.5 h-3.5" />
                    </Button>
                  </div>
                  {aliasValidation.error && (
                    <p className="text-[var(--color-error)] text-xs mt-1">{aliasValidation.error}</p>
                  )}
                  <p className="text-xs text-[var(--color-text-muted)] mt-1.5">
                    {t('createWorktree.aliasMappingHint', { alias: folderAlias.trim() || '...', name: worktreeName.trim() })}
                  </p>
                </div>
              )}
            </div>
          )}

          <div>
            <label className="block text-sm font-medium text-[var(--color-text-secondary)] mb-2">{t('createWorktree.selectProjects')}</label>

            {/* Tab switcher — only shown when tags exist */}
            {tagGroups && (
              <div className="flex gap-0 border-b border-[var(--color-border)] mb-4">
                <button
                  className={`px-4 py-2 text-sm transition-colors ${viewMode === 'all' ? 'border-b-2 border-[var(--color-accent)] text-[var(--color-accent)] font-medium' : 'text-[var(--color-text-muted)] hover:text-[var(--color-text-secondary)]'}`}
                  onClick={() => setViewMode('all')}
                >
                  {t('addProject.viewAll')}
                </button>
                <button
                  className={`px-4 py-2 text-sm transition-colors ${viewMode === 'byTag' ? 'border-b-2 border-[var(--color-accent)] text-[var(--color-accent)] font-medium' : 'text-[var(--color-text-muted)] hover:text-[var(--color-text-secondary)]'}`}
                  onClick={() => setViewMode('byTag')}
                >
                  {t('addProject.viewByTag')}
                </button>
              </div>
            )}

            {viewMode === 'byTag' && tagGroups ? (
              <div className="space-y-2">
                {tagGroups.map(({ tag, projects: groupProjects }) => {
                  const tagId = tag?.id ?? '__untagged__';
                  const isCollapsed = collapsedGroups.has(tagId);
                  const selectedCount = groupProjects.filter(p => selectedProjects.has(p.name)).length;

                  const allSelected = selectedCount === groupProjects.length;

                  const handleToggleGroup = (e: React.MouseEvent) => {
                    e.stopPropagation();
                    for (const proj of groupProjects) {
                      if (allSelected) {
                        // Deselect all: only toggle those currently selected
                        if (selectedProjects.has(proj.name)) onToggleProject(proj.name, proj.base_branch);
                      } else {
                        // Select all: only toggle those not yet selected
                        if (!selectedProjects.has(proj.name)) onToggleProject(proj.name, proj.base_branch);
                      }
                    }
                  };

                  return (
                    <div key={tagId} className="bg-[var(--color-bg-elevated)]/50 rounded-lg overflow-hidden">
                      <div
                        className="flex items-center gap-2.5 px-3 py-2 cursor-pointer select-none hover:bg-[var(--color-bg-elevated)] transition-colors"
                        onClick={() => toggleGroupCollapse(tagId)}
                      >
                        {isCollapsed ? (
                          <ChevronRight className="w-3.5 h-3.5 text-[var(--color-text-muted)] shrink-0" />
                        ) : (
                          <ChevronDown className="w-3.5 h-3.5 text-[var(--color-text-muted)] shrink-0" />
                        )}
                        <Checkbox
                          checked={allSelected}
                          onChange={() => {}}
                          onClick={handleToggleGroup}
                          className={selectedCount > 0 && !allSelected ? 'opacity-60' : ''}
                        />
                        <span
                          className="w-2.5 h-2.5 rounded-full shrink-0"
                          style={{ backgroundColor: tag?.color ?? 'var(--color-text-muted)' }}
                        />
                        <span className="font-medium text-sm text-[var(--color-text-primary)]">{tag?.name ?? t('tags.untagged')}</span>
                        <span className="text-xs text-[var(--color-text-muted)]">
                          ({selectedCount}/{groupProjects.length})
                        </span>
                      </div>

                      {!isCollapsed && (
                        <div className="px-2 pb-2 space-y-1">
                          {groupProjects.map(proj => (
                            <div
                              key={proj.name}
                              className={`p-3 rounded-lg border cursor-pointer transition-all ${
                                selectedProjects.has(proj.name)
                                  ? "bg-[var(--color-accent)]/10 border-[var(--color-accent)]/50"
                                  : "bg-[var(--color-bg-base)]/50 border-[var(--color-border)] hover:border-[var(--color-border)]"
                              }`}
                              onClick={() => onToggleProject(proj.name, proj.base_branch)}
                            >
                              <div className="flex flex-wrap items-center justify-between gap-2">
                                <div className="flex items-center gap-3 min-w-0 flex-1">
                                  <Checkbox checked={selectedProjects.has(proj.name)} onChange={() => {}} />
                                  <span className="font-medium text-[var(--color-text-primary)] break-words">{proj.name}</span>
                                </div>
                                {selectedProjects.has(proj.name) && (
                                  <div className="flex items-center gap-2 shrink-0" onClick={e => e.stopPropagation()}>
                                    <span className="text-xs text-[var(--color-text-secondary)]">Base:</span>
                                    <Select
                                      value={selectedProjects.get(proj.name) || proj.base_branch}
                                      onValueChange={(value) => onUpdateBaseBranch(proj.name, value)}
                                    >
                                      <SelectTrigger className="h-8 sm:h-7 w-24 text-xs">
                                        <SelectValue />
                                      </SelectTrigger>
                                      <SelectContent>
                                        <SelectItem value={proj.base_branch}>{proj.base_branch}</SelectItem>
                                        {proj.base_branch !== "uat" && <SelectItem value="uat">uat</SelectItem>}
                                        {proj.base_branch !== "master" && <SelectItem value="master">master</SelectItem>}
                                        {proj.base_branch !== "test" && <SelectItem value="test">test</SelectItem>}
                                        {proj.base_branch !== "staging" && <SelectItem value="staging">staging</SelectItem>}
                                      </SelectContent>
                                    </Select>
                                  </div>
                                )}
                              </div>
                              <div className="text-[var(--color-text-muted)] text-xs mt-1.5 pl-7">{t('addProjectToWorktree.defaultBranch')}: {proj.base_branch} · {t('addProjectToWorktree.testBranch')}: {proj.test_branch}</div>
                            </div>
                          ))}
                        </div>
                      )}
                    </div>
                  );
                })}
              </div>
            ) : (
              <div className="space-y-2">
                {config.projects.map(proj => (
                  <div
                    key={proj.name}
                    className={`p-3 rounded-lg border cursor-pointer transition-all ${
                      selectedProjects.has(proj.name)
                        ? "bg-[var(--color-accent)]/10 border-[var(--color-accent)]/50"
                        : "bg-[var(--color-bg-base)]/50 border-[var(--color-border)] hover:border-[var(--color-border)]"
                    }`}
                    onClick={() => onToggleProject(proj.name, proj.base_branch)}
                  >
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <div className="flex items-center gap-3 min-w-0 flex-1">
                        <Checkbox checked={selectedProjects.has(proj.name)} onChange={() => {}} />
                        <div className="min-w-0">
                          <span className="font-medium text-[var(--color-text-primary)] break-words">{proj.name}</span>
                          {getProjectTags(proj.name).length > 0 && (
                            <div className="flex flex-wrap gap-1 mt-0.5">
                              {getProjectTags(proj.name).map(tag => (
                                <span
                                  key={tag.id}
                                  className="px-1.5 py-0.5 rounded-full text-[10px]"
                                  style={{ backgroundColor: `${tag.color}22`, color: tag.color }}
                                >
                                  {tag.name}
                                </span>
                              ))}
                            </div>
                          )}
                        </div>
                      </div>
                      {selectedProjects.has(proj.name) && (
                        <div className="flex items-center gap-2 shrink-0" onClick={e => e.stopPropagation()}>
                          <span className="text-xs text-[var(--color-text-secondary)]">Base:</span>
                          <Select
                            value={selectedProjects.get(proj.name) || proj.base_branch}
                            onValueChange={(value) => onUpdateBaseBranch(proj.name, value)}
                          >
                            <SelectTrigger className="h-8 sm:h-7 w-24 text-xs">
                              <SelectValue />
                            </SelectTrigger>
                            <SelectContent>
                              <SelectItem value={proj.base_branch}>{proj.base_branch}</SelectItem>
                              {proj.base_branch !== "uat" && <SelectItem value="uat">uat</SelectItem>}
                              {proj.base_branch !== "master" && <SelectItem value="master">master</SelectItem>}
                              {proj.base_branch !== "test" && <SelectItem value="test">test</SelectItem>}
                              {proj.base_branch !== "staging" && <SelectItem value="staging">staging</SelectItem>}
                            </SelectContent>
                          </Select>
                        </div>
                      )}
                    </div>
                    <div className="text-[var(--color-text-muted)] text-xs mt-1.5 pl-7">{t('addProjectToWorktree.defaultBranch')}: {proj.base_branch} · {t('addProjectToWorktree.testBranch')}: {proj.test_branch}</div>
                  </div>
                ))}
              </div>
            )}
          </div>
        </div>
        {creating && (
          <div className="px-4 sm:px-5 py-2 shrink-0">
            <div className="flex items-center gap-2 text-xs text-[var(--color-accent)]/80">
              <div className="flex-1 h-1 bg-[var(--color-bg-elevated)] rounded-full overflow-hidden">
                <div className="h-full rounded-full animate-progress-indeterminate" />
              </div>
              <span className="whitespace-nowrap tabular-nums">{t('common.creating')} {formatElapsed(elapsedSeconds)}</span>
            </div>
          </div>
        )}
        <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between p-4 sm:p-5 max-sm:pb-[max(1rem,env(safe-area-inset-bottom))] border-t border-[var(--color-border)] shrink-0">
          <label className="flex items-center gap-2 cursor-pointer select-none">
            <Checkbox
              checked={syncBeforeCreate}
              onChange={() => onSyncBeforeCreateChange(!syncBeforeCreate)}
              disabled={creating}
            />
            <span className="text-xs text-[var(--color-text-secondary)]">{t('createWorktree.syncBeforeCreate', '创建前同步 Base')}</span>
          </label>
          <div className="flex flex-col-reverse sm:flex-row items-stretch sm:items-center gap-2 max-sm:w-full">
            <Button variant="secondary" onClick={() => onOpenChange(false)} disabled={creating} className="max-sm:w-full">{t('common.cancel')}</Button>
            <Button
              onClick={onSubmit}
              disabled={!canSubmit}
              className="max-sm:w-full"
            >
              {creating ? t('common.creating') : t('createWorktree.createCount', { count: selectedProjects.size })}
            </Button>
          </div>
        </div>
      </DialogContent>
    </Dialog>
  );
};
