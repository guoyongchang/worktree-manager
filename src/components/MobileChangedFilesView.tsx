import { useState, useEffect, useCallback, useMemo, useRef, type FC } from 'react';
import { useTranslation } from 'react-i18next';
import {
    AlertCircle,
    ArrowLeft,
    Check,
    CheckCircle2,
    ChevronLeft,
    ChevronRight,
    Copy,
    FileCode2,
    RefreshCw,
    Search,
    Terminal,
    WrapText,
    X,
} from 'lucide-react';
import { getChangedFiles, getFileDiff } from '@/lib/backend';
import { copyText } from '@/lib/clipboard';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import {
    STATUS_BG,
    STATUS_COLORS,
    STATUS_LABELS,
    STATUS_ORDER,
    computeSideBySideDiff,
    detectLanguage,
    highlightLine,
} from './ChangedFilesPanel';
import type { ChangedFile, FileDiff, ProjectStatus } from '@/types';

export interface MobileChangedFilesViewProps {
    projects: ProjectStatus[];
    selectedProjectPath?: string | null;
    onSelectProjectPath?: (path: string | null) => void;
    onOpenTerminal?: (projectPath: string) => void;
}

interface MobileChangedFileEntry extends ChangedFile {
    projectName: string;
    projectPath: string;
    key: string;
}

export interface UnifiedDiffLine {
    type: 'context' | 'add' | 'remove';
    content: string;
    oldLine?: number;
    newLine?: number;
}

type UnifiedRenderRow =
    | { type: 'line'; line: UnifiedDiffLine; index: number }
    | { type: 'gap'; id: string; startIndex: number; endIndex: number; hiddenCount: number };

const UNIFIED_CONTEXT_LINES = 3;
const COLLAPSE_THRESHOLD_LINES = 6;
const LARGE_DIFF_LINE_LIMIT = 500;

function splitFilePath(filePath: string): { fileName: string; dirName: string } {
    const normalized = filePath.replace(/\\/g, '/');
    const lastSlash = normalized.lastIndexOf('/');
    if (lastSlash < 0) {
        return { fileName: normalized, dirName: '' };
    }
    return {
        fileName: normalized.slice(lastSlash + 1),
        dirName: normalized.slice(0, lastSlash),
    };
}

export function computeUnifiedDiff(diff: FileDiff): UnifiedDiffLine[] {
    if (diff.is_binary) return [];

    if (diff.is_new && diff.old_content === '') {
        if (!diff.new_content) return [];
        const lines = diff.new_content.replace(/\r?\n$/, '').split(/\r?\n/);
        return lines.map((content, idx) => ({
            type: 'add',
            content,
            newLine: idx + 1,
        }));
    }

    if (diff.is_deleted && diff.new_content === '') {
        if (!diff.old_content) return [];
        const lines = diff.old_content.replace(/\r?\n$/, '').split(/\r?\n/);
        return lines.map((content, idx) => ({
            type: 'remove',
            content,
            oldLine: idx + 1,
        }));
    }

    const pairs = computeSideBySideDiff(diff.old_content, diff.new_content);
    const unified: UnifiedDiffLine[] = [];

    for (const pair of pairs) {
        if (pair.left.type === 'same') {
            unified.push({
                type: 'context',
                content: pair.left.content,
                oldLine: pair.left.oldLine,
                newLine: pair.right.newLine,
            });
            continue;
        }
        if (pair.left.type === 'remove') {
            unified.push({
                type: 'remove',
                content: pair.left.content,
                oldLine: pair.left.oldLine,
            });
        }
        if (pair.right.type === 'add') {
            unified.push({
                type: 'add',
                content: pair.right.content,
                newLine: pair.right.newLine,
            });
        }
    }

    return unified;
}

function buildUnifiedDiffRows(lines: UnifiedDiffLine[]): UnifiedRenderRow[] {
    const changedIndices: number[] = [];
    for (let i = 0; i < lines.length; i++) {
        if (lines[i].type !== 'context') {
            changedIndices.push(i);
        }
    }

    if (changedIndices.length === 0) {
        return lines.map((line, index) => ({ type: 'line', line, index }));
    }

    const ranges: Array<{ start: number; end: number }> = [];
    for (const index of changedIndices) {
        const start = Math.max(0, index - UNIFIED_CONTEXT_LINES);
        const end = Math.min(lines.length - 1, index + UNIFIED_CONTEXT_LINES);
        const prev = ranges[ranges.length - 1];
        if (!prev || start > prev.end + 1) {
            ranges.push({ start, end });
        } else {
            prev.end = Math.max(prev.end, end);
        }
    }

    const rows: UnifiedRenderRow[] = [];
    let cursor = 0;
    const minBoundaryHidden = COLLAPSE_THRESHOLD_LINES - UNIFIED_CONTEXT_LINES;

    for (let r = 0; r < ranges.length; r++) {
        const range = ranges[r];
        const hiddenBefore = range.start - cursor;
        const shouldCollapseBefore = r === 0
            ? hiddenBefore > minBoundaryHidden
            : hiddenBefore > 0;

        if (shouldCollapseBefore) {
            rows.push({
                type: 'gap',
                id: `${cursor}-${range.start}`,
                startIndex: cursor,
                endIndex: range.start,
                hiddenCount: hiddenBefore,
            });
        } else {
            for (let i = cursor; i < range.start; i++) {
                rows.push({ type: 'line', line: lines[i], index: i });
            }
        }

        for (let i = range.start; i <= range.end; i++) {
            rows.push({ type: 'line', line: lines[i], index: i });
        }
        cursor = range.end + 1;
    }

    const hiddenAfter = lines.length - cursor;
    if (hiddenAfter > minBoundaryHidden) {
        rows.push({
            type: 'gap',
            id: `${cursor}-${lines.length}`,
            startIndex: cursor,
            endIndex: lines.length,
            hiddenCount: hiddenAfter,
        });
    } else {
        for (let i = cursor; i < lines.length; i++) {
            rows.push({ type: 'line', line: lines[i], index: i });
        }
    }

    return rows;
}

export const MobileChangedFilesView: FC<MobileChangedFilesViewProps> = ({
    projects,
    selectedProjectPath,
    onSelectProjectPath,
    onOpenTerminal,
}) => {
    const { t } = useTranslation();

    const [internalProjectPath, setInternalProjectPath] = useState<string | null>(
        selectedProjectPath ?? null
    );
    const [files, setFiles] = useState<MobileChangedFileEntry[]>([]);
    const [hasLoadedOnce, setHasLoadedOnce] = useState(false);
    const [loadingFiles, setLoadingFiles] = useState(false);
    const [filesError, setFilesError] = useState<string | null>(null);

    const [searchQuery, setSearchQuery] = useState('');
    const [statusFilter, setStatusFilter] = useState<string | null>(null);

    const [activeFileKey, setActiveFileKey] = useState<string | null>(null);
    const [diffs, setDiffs] = useState<Map<string, FileDiff>>(new Map());
    const [loadingDiffKey, setLoadingDiffKey] = useState<string | null>(null);
    const [diffError, setDiffError] = useState<string | null>(null);

    const [wrapLines, setWrapLines] = useState(false);
    const [expandedGapIds, setExpandedGapIds] = useState<Set<string>>(new Set());
    const [fullDiffLoaded, setFullDiffLoaded] = useState(false);
    const [copiedPath, setCopiedPath] = useState(false);

    const mountedRef = useRef(true);
    const fetchSeqRef = useRef(0);
    const diffSeqRef = useRef(0);
    const copyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
    const projectsRef = useRef(projects);
    projectsRef.current = projects;

    useEffect(() => {
        mountedRef.current = true;
        return () => {
            mountedRef.current = false;
            if (copyTimerRef.current) {
                clearTimeout(copyTimerRef.current);
            }
        };
    }, []);

    useEffect(() => {
        if (selectedProjectPath !== undefined) {
            setInternalProjectPath(selectedProjectPath);
        }
    }, [selectedProjectPath]);

    const activeProjectPath =
        selectedProjectPath !== undefined && onSelectProjectPath
            ? selectedProjectPath
            : internalProjectPath;

    const handleSelectProject = useCallback(
        (path: string | null) => {
            setInternalProjectPath(path);
            onSelectProjectPath?.(path);
        },
        [onSelectProjectPath]
    );

    const projectsKey = useMemo(
        () => projects.map((p) => `${p.path}\0${p.name}\0${p.uncommitted_count}`).join('\n'),
        [projects]
    );

    const loadChangedFiles = useCallback(async (options?: { clearDiffCache?: boolean }) => {
        const currentProjects = projectsRef.current;
        const seq = ++fetchSeqRef.current;

        if (options?.clearDiffCache) {
            setDiffs(new Map());
        }

        if (currentProjects.length === 0) {
            setFiles([]);
            setFilesError(null);
            setLoadingFiles(false);
            setHasLoadedOnce(true);
            return;
        }

        setLoadingFiles(true);
        setFilesError(null);

        const settled = await Promise.allSettled(
            currentProjects.map(async (project) => {
                const changed = await getChangedFiles(project.path);
                return changed.map<MobileChangedFileEntry>((file) => ({
                    ...file,
                    projectName: project.name,
                    projectPath: project.path,
                    key: `${project.path}::${file.path}`,
                }));
            })
        );

        if (!mountedRef.current || fetchSeqRef.current !== seq) return;

        const nextFiles: MobileChangedFileEntry[] = [];
        const errors: string[] = [];

        for (const result of settled) {
            if (result.status === 'fulfilled') {
                nextFiles.push(...result.value);
            } else {
                errors.push(
                    result.reason instanceof Error
                        ? result.reason.message
                        : String(result.reason)
                );
            }
        }

        nextFiles.sort((a, b) => {
            const byProject = a.projectName.localeCompare(b.projectName);
            if (byProject !== 0) return byProject;
            return a.path.localeCompare(b.path);
        });

        setFiles(nextFiles);
        setFilesError(errors.length > 0 ? errors[0] : null);
        setLoadingFiles(false);
        setHasLoadedOnce(true);
    }, []);

    useEffect(() => {
        void loadChangedFiles();
    }, [projectsKey, loadChangedFiles]);

    const projectFileCounts = useMemo(() => {
        const counts = new Map<string, number>();
        for (const file of files) {
            counts.set(file.projectPath, (counts.get(file.projectPath) ?? 0) + 1);
        }
        return counts;
    }, [files]);

    const totalFileCount = hasLoadedOnce
        ? files.length
        : projects.reduce((sum, p) => sum + p.uncommitted_count, 0);

    const filesInProjectScope = useMemo(() => {
        if (!activeProjectPath) return files;
        return files.filter((file) => file.projectPath === activeProjectPath);
    }, [activeProjectPath, files]);

    const normalizedQuery = searchQuery.trim().toLowerCase();

    const filesInSearchScope = useMemo(() => {
        if (!normalizedQuery) return filesInProjectScope;
        return filesInProjectScope.filter((file) =>
            `${file.projectName}/${file.path}`.toLowerCase().includes(normalizedQuery)
        );
    }, [filesInProjectScope, normalizedQuery]);

    const statusCounts = useMemo(() => {
        const counts: Record<string, number> = {};
        for (const file of filesInSearchScope) {
            counts[file.status] = (counts[file.status] || 0) + 1;
        }
        return counts;
    }, [filesInSearchScope]);

    const visibleFiles = useMemo(() => {
        if (!statusFilter) return filesInSearchScope;
        return filesInSearchScope.filter((file) => file.status === statusFilter);
    }, [filesInSearchScope, statusFilter]);

    useEffect(() => {
        if (statusFilter && !statusCounts[statusFilter]) {
            setStatusFilter(null);
        }
    }, [statusCounts, statusFilter]);

    const activeFile = useMemo(
        () =>
            activeFileKey
                ? visibleFiles.find((f) => f.key === activeFileKey) ??
                  files.find((f) => f.key === activeFileKey) ??
                  null
                : null,
        [activeFileKey, files, visibleFiles]
    );

    const activeIndex = useMemo(
        () =>
            activeFile
                ? visibleFiles.findIndex((f) => f.key === activeFile.key)
                : -1,
        [activeFile, visibleFiles]
    );

    useEffect(() => {
        if (activeFileKey && hasLoadedOnce && !files.some((f) => f.key === activeFileKey)) {
            setActiveFileKey(null);
        }
    }, [activeFileKey, files, hasLoadedOnce]);

    const loadDiffForEntry = useCallback(
        async (entry: MobileChangedFileEntry, options?: { force?: boolean }) => {
            setActiveFileKey(entry.key);
            setExpandedGapIds(new Set());
            setFullDiffLoaded(false);
            setDiffError(null);
            setCopiedPath(false);

            if (!options?.force && diffs.has(entry.key)) {
                setLoadingDiffKey(null);
                return;
            }

            const seq = ++diffSeqRef.current;
            setLoadingDiffKey(entry.key);

            try {
                const diff = await getFileDiff(entry.projectPath, entry.path);
                if (!mountedRef.current || diffSeqRef.current !== seq) return;
                setDiffs((prev) => {
                    const next = new Map(prev);
                    next.set(entry.key, diff);
                    return next;
                });
            } catch (err) {
                if (!mountedRef.current || diffSeqRef.current !== seq) return;
                setDiffError(err instanceof Error ? err.message : String(err));
            } finally {
                if (mountedRef.current && diffSeqRef.current === seq) {
                    setLoadingDiffKey((prev) => (prev === entry.key ? null : prev));
                }
            }
        },
        [diffs]
    );

    const handleBackToFiles = useCallback(() => {
        diffSeqRef.current++;
        setActiveFileKey(null);
        setLoadingDiffKey(null);
        setDiffError(null);
        setCopiedPath(false);
    }, []);

    const handleNavigateFile = useCallback(
        (offset: -1 | 1) => {
            if (activeIndex < 0) return;
            const target = visibleFiles[activeIndex + offset];
            if (!target) return;
            void loadDiffForEntry(target);
        },
        [activeIndex, loadDiffForEntry, visibleFiles]
    );

    const handleCopyPath = useCallback(async (filePath: string) => {
        const ok = await copyText(filePath);
        if (!mountedRef.current) return;
        if (ok) {
            setCopiedPath(true);
            if (copyTimerRef.current) clearTimeout(copyTimerRef.current);
            copyTimerRef.current = setTimeout(() => {
                if (mountedRef.current) setCopiedPath(false);
            }, 1500);
        }
    }, []);

    const activeDiff = activeFile ? diffs.get(activeFile.key) ?? null : null;
    const isDiffLoading = activeFile ? loadingDiffKey === activeFile.key : false;

    const unifiedLines = useMemo(
        () => (activeDiff ? computeUnifiedDiff(activeDiff) : []),
        [activeDiff]
    );

    const isLargeDiff = unifiedLines.length > LARGE_DIFF_LINE_LIMIT;
    const cappedLines = useMemo(
        () =>
            isLargeDiff && !fullDiffLoaded
                ? unifiedLines.slice(0, LARGE_DIFF_LINE_LIMIT)
                : unifiedLines,
        [fullDiffLoaded, isLargeDiff, unifiedLines]
    );

    const diffRows = useMemo(() => buildUnifiedDiffRows(cappedLines), [cappedLines]);
    const diffLang = useMemo(
        () => (activeFile ? detectLanguage(activeFile.path) : undefined),
        [activeFile]
    );

    const diffStats = useMemo(() => {
        let added = 0;
        let removed = 0;
        for (const line of unifiedLines) {
            if (line.type === 'add') added++;
            else if (line.type === 'remove') removed++;
        }
        return { added, removed };
    }, [unifiedLines]);

    const handleExpandGap = useCallback((gapId: string) => {
        setExpandedGapIds((prev) => {
            const next = new Set(prev);
            next.add(gapId);
            return next;
        });
    }, []);

    const renderDiffLine = useCallback(
        (line: UnifiedDiffLine, key: string) => {
            const rowClass =
                line.type === 'add'
                    ? 'bg-[var(--color-success)]/12 border-l-2 border-l-[var(--color-success)]'
                    : line.type === 'remove'
                        ? 'bg-[var(--color-error)]/12 border-l-2 border-l-[var(--color-error)]'
                        : 'border-l-2 border-l-transparent';

            const marker =
                line.type === 'add' ? '+' : line.type === 'remove' ? '-' : ' ';
            const markerColor =
                line.type === 'add'
                    ? 'text-[var(--color-success)]'
                    : line.type === 'remove'
                        ? 'text-[var(--color-error)]'
                        : 'text-[var(--color-text-muted)]';

            return (
                <div key={key} className={`flex items-start min-h-5 ${rowClass}`}>
                    <span className="w-9 shrink-0 text-right pr-1.5 font-mono text-[10px] leading-5 text-[var(--color-text-muted)] select-none tabular-nums">
                        {line.oldLine ?? ''}
                    </span>
                    <span className="w-9 shrink-0 text-right pr-1.5 font-mono text-[10px] leading-5 text-[var(--color-text-muted)] select-none tabular-nums border-r border-[var(--color-border)]/50">
                        {line.newLine ?? ''}
                    </span>
                    <span
                        className={`w-4 shrink-0 text-center font-mono text-[11px] leading-5 select-none font-semibold ${markerColor}`}
                    >
                        {marker}
                    </span>
                    <code
                        className={`font-mono text-[12px] leading-5 text-[var(--color-text-primary)] pr-3 ${
                            wrapLines
                                ? 'flex-1 min-w-0 whitespace-pre-wrap break-all'
                                : 'flex-1 whitespace-pre'
                        }`}
                    >
                        {highlightLine(line.content, diffLang)}
                    </code>
                </div>
            );
        },
        [diffLang, wrapLines]
    );

    // ==================== Diff Viewer Mode ====================
    if (activeFile) {
        const { fileName, dirName } = splitFilePath(activeFile.path);
        const statusColor = STATUS_COLORS[activeFile.status] || 'text-[var(--color-text-muted)]';
        const statusBg =
            STATUS_BG[activeFile.status] ||
            'bg-[var(--color-text-muted)]/10 border-[var(--color-text-muted)]/30';

        return (
            <div className="h-full flex flex-col bg-[var(--color-bg-base)]">
                {/* Sticky top bar */}
                <div className="sticky top-0 z-10 shrink-0 bg-[var(--color-bg-base)]/95 backdrop-blur-sm border-b border-[var(--color-border)] px-3 py-2 space-y-2">
                    <div className="flex items-center justify-between gap-2">
                        <button
                            type="button"
                            onClick={handleBackToFiles}
                            className="h-9 px-2 -ml-1 rounded-md flex items-center gap-1.5 text-xs font-medium text-[var(--color-text-secondary)] active:bg-[var(--color-bg-elevated)] transition-colors shrink-0"
                        >
                            <ArrowLeft className="w-4 h-4" />
                            <span>{t('mobileDiff.backToFiles', '返回文件列表')}</span>
                        </button>

                        <div className="flex items-center gap-1 shrink-0">
                            <span className="text-[11px] font-mono text-[var(--color-text-muted)] tabular-nums px-1.5">
                                {activeIndex >= 0 ? `${activeIndex + 1}/${visibleFiles.length}` : ''}
                            </span>
                            <button
                                type="button"
                                aria-label={t('mobileDiff.prevFile', '上一个文件')}
                                disabled={activeIndex <= 0}
                                onClick={() => handleNavigateFile(-1)}
                                className="w-9 h-9 rounded-md border border-[var(--color-border)] bg-[var(--color-bg-surface)] flex items-center justify-center text-[var(--color-text-secondary)] active:bg-[var(--color-bg-elevated)] disabled:opacity-40 disabled:pointer-events-none transition-colors"
                            >
                                <ChevronLeft className="w-4 h-4" />
                            </button>
                            <button
                                type="button"
                                aria-label={t('mobileDiff.nextFile', '下一个文件')}
                                disabled={activeIndex < 0 || activeIndex >= visibleFiles.length - 1}
                                onClick={() => handleNavigateFile(1)}
                                className="w-9 h-9 rounded-md border border-[var(--color-border)] bg-[var(--color-bg-surface)] flex items-center justify-center text-[var(--color-text-secondary)] active:bg-[var(--color-bg-elevated)] disabled:opacity-40 disabled:pointer-events-none transition-colors"
                            >
                                <ChevronRight className="w-4 h-4" />
                            </button>
                        </div>
                    </div>

                    <div className="flex items-center justify-between gap-2">
                        <div className="flex items-center gap-2 min-w-0 flex-1">
                            <span
                                className={`px-1.5 py-0.5 rounded border font-mono text-[10px] font-semibold shrink-0 ${statusBg} ${statusColor}`}
                            >
                                {activeFile.status}
                            </span>
                            <div className="min-w-0 flex-1">
                                <div className="flex items-center gap-1.5 min-w-0">
                                    <span className="font-mono text-xs font-semibold text-[var(--color-text-primary)] truncate">
                                        {fileName}
                                    </span>
                                    <span className="px-1.5 py-0.5 rounded bg-[var(--color-bg-elevated)] text-[10px] font-mono text-[var(--color-text-secondary)] shrink-0">
                                        {activeFile.projectName}
                                    </span>
                                </div>
                                {dirName && (
                                    <div className="font-mono text-[10px] text-[var(--color-text-muted)] truncate">
                                        {dirName}
                                    </div>
                                )}
                            </div>
                        </div>

                        <div className="flex items-center gap-1.5 shrink-0">
                            {activeDiff && !activeDiff.is_binary && (
                                <span className="text-[10px] font-mono tabular-nums text-[var(--color-text-muted)] hidden min-[380px]:inline">
                                    <span className="text-[var(--color-success)]">+{diffStats.added}</span>{' '}
                                    <span className="text-[var(--color-error)]">-{diffStats.removed}</span>
                                </span>
                            )}
                            <button
                                type="button"
                                aria-pressed={wrapLines}
                                onClick={() => setWrapLines((prev) => !prev)}
                                className={`h-8 px-2 rounded-md border flex items-center gap-1 text-[11px] font-medium transition-colors ${
                                    wrapLines
                                        ? 'border-[var(--color-accent)]/40 bg-[var(--color-accent)]/15 text-[var(--color-accent)]'
                                        : 'border-[var(--color-border)] bg-[var(--color-bg-surface)] text-[var(--color-text-secondary)] active:bg-[var(--color-bg-elevated)]'
                                }`}
                            >
                                <WrapText className="w-3.5 h-3.5 shrink-0" />
                                <span>
                                    {wrapLines
                                        ? t('mobileDiff.wrapLines', '自动换行')
                                        : t('mobileDiff.scrollLines', '横向滚动')}
                                </span>
                            </button>
                            <button
                                type="button"
                                aria-label={
                                    copiedPath
                                        ? t('common.copied', 'Copied!')
                                        : t('common.clickToCopy', 'Click to copy')
                                }
                                onClick={() => void handleCopyPath(activeFile.path)}
                                className="w-8 h-8 rounded-md border border-[var(--color-border)] bg-[var(--color-bg-surface)] flex items-center justify-center text-[var(--color-text-secondary)] active:bg-[var(--color-bg-elevated)] transition-colors"
                            >
                                {copiedPath ? (
                                    <Check className="w-3.5 h-3.5 text-[var(--color-success)]" />
                                ) : (
                                    <Copy className="w-3.5 h-3.5" />
                                )}
                            </button>
                        </div>
                    </div>
                </div>

                {/* Diff Body */}
                <div className="flex-1 min-h-0 overflow-y-auto">
                    {isDiffLoading ? (
                        <div className="flex flex-col items-center justify-center py-16 gap-2 text-[var(--color-text-muted)]">
                            <RefreshCw className="w-5 h-5 animate-spin" />
                            <span className="text-xs">{t('common.loading', 'Loading...')}</span>
                        </div>
                    ) : diffError ? (
                        <div className="m-3 p-3 rounded-lg bg-[var(--color-error)]/10 border border-[var(--color-error)]/30 flex items-center justify-between gap-3">
                            <div className="flex items-center gap-2 min-w-0 text-xs text-[var(--color-error)]">
                                <AlertCircle className="w-4 h-4 shrink-0" />
                                <span className="break-all">{diffError}</span>
                            </div>
                            <Button
                                type="button"
                                variant="outline"
                                size="sm"
                                className="h-8 shrink-0 text-xs"
                                onClick={() => void loadDiffForEntry(activeFile, { force: true })}
                            >
                                {t('common.retry', 'Retry')}
                            </Button>
                        </div>
                    ) : activeDiff?.is_binary ? (
                        <div className="m-4 p-6 rounded-lg bg-[var(--color-bg-surface)] border border-[var(--color-border)] flex flex-col items-center justify-center gap-2 text-center">
                            <FileCode2 className="w-8 h-8 text-[var(--color-text-muted)]" />
                            <p className="text-sm text-[var(--color-text-secondary)]">
                                {t('mobileDiff.binaryFile', '二进制文件，无法预览文本差异')}
                            </p>
                        </div>
                    ) : activeDiff && unifiedLines.length === 0 ? (
                        <div className="m-4 p-6 rounded-lg bg-[var(--color-bg-surface)] border border-[var(--color-border)] text-center text-xs text-[var(--color-text-muted)]">
                            {STATUS_LABELS[activeFile.status] || activeFile.status}
                        </div>
                    ) : activeDiff ? (
                        <div className={wrapLines ? 'w-full' : 'overflow-x-auto'}>
                            <div className={wrapLines ? 'w-full py-1' : 'min-w-full w-max py-1'}>
                                {diffRows.map((row) => {
                                    if (row.type === 'gap') {
                                        if (expandedGapIds.has(row.id)) {
                                            return cappedLines
                                                .slice(row.startIndex, row.endIndex)
                                                .map((line, offset) =>
                                                    renderDiffLine(
                                                        line,
                                                        `exp-${row.id}-${row.startIndex + offset}`
                                                    )
                                                );
                                        }
                                        return (
                                            <div
                                                key={`gap-${row.id}`}
                                                className="px-3 py-1.5 my-0.5 bg-[var(--color-bg-surface)] border-y border-[var(--color-border)]/50 flex justify-center"
                                            >
                                                <button
                                                    type="button"
                                                    onClick={() => handleExpandGap(row.id)}
                                                    className="px-3 py-1 rounded-full bg-[var(--color-bg-elevated)] border border-[var(--color-border)] text-[11px] text-[var(--color-text-secondary)] active:bg-[var(--color-border)] transition-colors"
                                                >
                                                    {t('mobileDiff.expandLines', {
                                                        count: row.hiddenCount,
                                                        defaultValue: `展开 ${row.hiddenCount} 行未变更代码`,
                                                    })}
                                                </button>
                                            </div>
                                        );
                                    }
                                    return renderDiffLine(row.line, `line-${row.index}`);
                                })}
                            </div>

                            {isLargeDiff && !fullDiffLoaded && (
                                <div className="p-3 border-t border-[var(--color-border)] bg-[var(--color-bg-surface)] flex flex-col items-center gap-2">
                                    <span className="text-[11px] font-mono text-[var(--color-text-muted)] tabular-nums">
                                        {LARGE_DIFF_LINE_LIMIT} / {unifiedLines.length}
                                    </span>
                                    <Button
                                        type="button"
                                        variant="outline"
                                        size="sm"
                                        className="h-9 px-4 rounded-md text-xs font-medium border-[var(--color-accent)]/40 text-[var(--color-accent)] hover:bg-[var(--color-accent)]/10"
                                        onClick={() => setFullDiffLoaded(true)}
                                    >
                                        {t('mobileDiff.loadFullDiff', '加载完整差异')}
                                    </Button>
                                </div>
                            )}
                        </div>
                    ) : null}
                </div>
            </div>
        );
    }

    // ==================== File List Mode ====================
    return (
        <div className="h-full flex flex-col bg-[var(--color-bg-base)]">
            {/* Sticky Filters Header */}
            <div className="shrink-0 bg-[var(--color-bg-base)]/95 backdrop-blur-sm border-b border-[var(--color-border)] px-3 py-2.5 space-y-2">
                {/* Project filter pills */}
                {projects.length > 0 && (
                    <div className="flex items-center gap-1.5 overflow-x-auto scrollbar-none pb-0.5">
                        <button
                            type="button"
                            aria-pressed={!activeProjectPath}
                            onClick={() => handleSelectProject(null)}
                            className={`shrink-0 h-7 px-2.5 rounded-full border text-xs transition-colors ${
                                !activeProjectPath
                                    ? 'border-[var(--color-accent)]/40 bg-[var(--color-accent)]/15 text-[var(--color-accent)] font-medium'
                                    : 'border-[var(--color-border)] bg-[var(--color-bg-surface)] text-[var(--color-text-secondary)] active:bg-[var(--color-bg-elevated)]'
                            }`}
                        >
                            {t('mobileDiff.allProjects', {
                                count: totalFileCount,
                                defaultValue: `全部 (${totalFileCount})`,
                            })}
                        </button>
                        {projects.map((project) => {
                            const count = hasLoadedOnce
                                ? projectFileCounts.get(project.path) ?? 0
                                : project.uncommitted_count;
                            const isSelected = activeProjectPath === project.path;
                            return (
                                <button
                                    key={project.path}
                                    type="button"
                                    aria-pressed={isSelected}
                                    onClick={() => handleSelectProject(project.path)}
                                    className={`shrink-0 h-7 px-2.5 rounded-full border text-xs transition-colors ${
                                        isSelected
                                            ? 'border-[var(--color-accent)]/40 bg-[var(--color-accent)]/15 text-[var(--color-accent)] font-medium'
                                            : 'border-[var(--color-border)] bg-[var(--color-bg-surface)] text-[var(--color-text-secondary)] active:bg-[var(--color-bg-elevated)]'
                                    }`}
                                >
                                    {project.name} ({count})
                                </button>
                            );
                        })}
                    </div>
                )}

                {/* Search + Refresh */}
                <div className="flex items-center gap-2">
                    <div className="relative flex-1 min-w-0">
                        <Search className="w-4 h-4 text-[var(--color-text-muted)] absolute left-2.5 top-1/2 -translate-y-1/2 pointer-events-none" />
                        <Input
                            value={searchQuery}
                            onChange={(e) => setSearchQuery(e.target.value)}
                            placeholder={t('mobileDiff.searchPlaceholder', '筛选变更文件...')}
                            className="h-9 pl-8 pr-8 rounded-md text-base sm:text-sm bg-[var(--color-bg-surface)] border-[var(--color-border)]"
                        />
                        {searchQuery && (
                            <button
                                type="button"
                                aria-label={t('common.clear', 'Clear')}
                                onClick={() => setSearchQuery('')}
                                className="w-7 h-7 rounded-md flex items-center justify-center text-[var(--color-text-muted)] active:text-[var(--color-text-primary)] absolute right-1 top-1/2 -translate-y-1/2"
                            >
                                <X className="w-3.5 h-3.5" />
                            </button>
                        )}
                    </div>
                    <button
                        type="button"
                        aria-label={t('sidebar.refresh', 'Refresh')}
                        onClick={() => void loadChangedFiles({ clearDiffCache: true })}
                        disabled={loadingFiles}
                        className="w-9 h-9 shrink-0 rounded-md border border-[var(--color-border)] bg-[var(--color-bg-surface)] flex items-center justify-center text-[var(--color-text-secondary)] active:bg-[var(--color-bg-elevated)] disabled:opacity-50 transition-colors"
                    >
                        <RefreshCw className={`w-4 h-4 ${loadingFiles ? 'animate-spin' : ''}`} />
                    </button>
                </div>

                {/* Status summary pills */}
                {filesInSearchScope.length > 0 && (
                    <div className="flex items-center gap-1.5 flex-wrap">
                        {STATUS_ORDER.map((status) => {
                            const count = statusCounts[status] || 0;
                            if (count === 0) return null;
                            const isActive = statusFilter === status;
                            const dimmed = statusFilter !== null && !isActive;
                            return (
                                <button
                                    key={status}
                                    type="button"
                                    title={STATUS_LABELS[status]}
                                    aria-pressed={isActive}
                                    onClick={() =>
                                        setStatusFilter((prev) => (prev === status ? null : status))
                                    }
                                    className={`px-2 py-0.5 rounded-md border text-[11px] font-medium transition-all flex items-center gap-1 ${
                                        STATUS_BG[status] ||
                                        'bg-[var(--color-text-muted)]/10 border-[var(--color-text-muted)]/30'
                                    } ${STATUS_COLORS[status] || 'text-[var(--color-text-muted)]'} ${
                                        isActive
                                            ? 'ring-1 ring-[var(--color-accent)]/40'
                                            : dimmed
                                                ? 'opacity-45'
                                                : ''
                                    }`}
                                >
                                    <span className="font-mono font-bold">{status}</span>
                                    <span className="tabular-nums">{count}</span>
                                </button>
                            );
                        })}
                    </div>
                )}
            </div>

            {/* List Body */}
            <div className="flex-1 min-h-0 overflow-y-auto px-3 py-3 space-y-2">
                {filesError && (
                    <div className="p-3 rounded-lg bg-[var(--color-error)]/10 border border-[var(--color-error)]/30 flex items-center justify-between gap-2">
                        <div className="flex items-center gap-2 min-w-0 text-xs text-[var(--color-error)]">
                            <AlertCircle className="w-4 h-4 shrink-0" />
                            <span className="break-all">{filesError}</span>
                        </div>
                        <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            className="h-8 shrink-0 text-xs"
                            onClick={() => void loadChangedFiles({ clearDiffCache: true })}
                        >
                            {t('common.retry', 'Retry')}
                        </Button>
                    </div>
                )}

                {loadingFiles && !hasLoadedOnce ? (
                    <div className="flex flex-col items-center justify-center py-14 gap-2 text-[var(--color-text-muted)]">
                        <RefreshCw className="w-5 h-5 animate-spin" />
                        <span className="text-xs">{t('common.loading', 'Loading...')}</span>
                    </div>
                ) : filesInProjectScope.length === 0 && !filesError ? (
                    <div className="py-12 px-4 rounded-lg bg-[var(--color-bg-surface)] border border-[var(--color-border)] flex flex-col items-center justify-center text-center gap-3">
                        <CheckCircle2 className="w-8 h-8 text-[var(--color-success)]" />
                        <p className="text-sm text-[var(--color-text-secondary)]">
                            {t('mobileDiff.noChanges', '工作区干净，暂无未提交变更')}
                        </p>
                        {activeProjectPath && onOpenTerminal && (
                            <Button
                                type="button"
                                variant="outline"
                                size="sm"
                                className="h-9 px-3 rounded-md text-xs gap-1.5"
                                onClick={() => onOpenTerminal(activeProjectPath)}
                            >
                                <Terminal className="w-3.5 h-3.5" />
                                <span>{t('detail.openInTerminal', 'Open in Terminal')}</span>
                            </Button>
                        )}
                    </div>
                ) : visibleFiles.length === 0 && !filesError ? (
                    <div className="py-10 px-4 rounded-lg bg-[var(--color-bg-surface)] border border-[var(--color-border)] flex flex-col items-center justify-center text-center gap-3">
                        <Search className="w-6 h-6 text-[var(--color-text-muted)]" />
                        <p className="text-sm text-[var(--color-text-secondary)]">
                            {t('detail.noChangedFilesMatch', 'No changed files match the current filters')}
                        </p>
                        <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            className="h-8 px-3 rounded-md text-xs"
                            onClick={() => {
                                setSearchQuery('');
                                setStatusFilter(null);
                            }}
                        >
                            {t('common.clear', 'Clear')}
                        </Button>
                    </div>
                ) : (
                    visibleFiles.map((file) => {
                        const { fileName, dirName } = splitFilePath(file.path);
                        const statusColor =
                            STATUS_COLORS[file.status] || 'text-[var(--color-text-muted)]';
                        const statusBg =
                            STATUS_BG[file.status] ||
                            'bg-[var(--color-text-muted)]/10 border-[var(--color-text-muted)]/30';

                        return (
                            <button
                                key={file.key}
                                type="button"
                                onClick={() => void loadDiffForEntry(file)}
                                className="w-full text-left rounded-lg bg-[var(--color-bg-surface)] border border-[var(--color-border)] px-3.5 py-2.5 min-h-12 active:bg-[var(--color-bg-elevated)] transition-colors flex items-center gap-3"
                            >
                                <span
                                    className={`w-6 h-6 rounded border font-mono text-xs font-bold flex items-center justify-center shrink-0 ${statusBg} ${statusColor}`}
                                >
                                    {file.status}
                                </span>
                                <div className="flex-1 min-w-0">
                                    <div className="flex items-center gap-2 min-w-0">
                                        <span className="font-mono text-sm font-medium text-[var(--color-text-primary)] truncate">
                                            {fileName}
                                        </span>
                                        {file.staged && (
                                            <span className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded-full bg-[var(--color-success)]/10 border border-[var(--color-success)]/30 text-[10px] font-mono text-[var(--color-success)] shrink-0">
                                                <span className="w-1.5 h-1.5 rounded-full bg-[var(--color-success)]" />
                                                staged
                                            </span>
                                        )}
                                    </div>
                                    {(dirName || !activeProjectPath) && (
                                        <div className="flex items-center gap-1.5 mt-0.5 min-w-0">
                                            {dirName && (
                                                <span className="font-mono text-xs text-[var(--color-text-muted)] truncate">
                                                    {dirName}
                                                </span>
                                            )}
                                            {!activeProjectPath && (
                                                <span className="px-1.5 py-0.5 rounded bg-[var(--color-bg-elevated)] text-[10px] font-mono text-[var(--color-text-secondary)] shrink-0 max-w-[120px] truncate">
                                                    {file.projectName}
                                                </span>
                                            )}
                                        </div>
                                    )}
                                </div>
                                <ChevronRight className="w-4 h-4 text-[var(--color-text-muted)] shrink-0" />
                            </button>
                        );
                    })
                )}
            </div>
        </div>
    );
};
