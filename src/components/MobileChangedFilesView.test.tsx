import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { ChangedFile, FileDiff, ProjectStatus } from '@/types';

const { getChangedFilesMock, getFileDiffMock, copyTextMock } = vi.hoisted(() => ({
    getChangedFilesMock: vi.fn<(path: string) => Promise<ChangedFile[]>>(),
    getFileDiffMock: vi.fn<(path: string, filePath: string) => Promise<FileDiff>>(),
    copyTextMock: vi.fn<(text: string) => Promise<boolean>>().mockResolvedValue(true),
}));

vi.mock('react-i18next', () => ({
    useTranslation: () => ({
        t: (key: string, opts?: string | { defaultValue?: string; count?: number }) => {
            if (typeof opts === 'string') return opts;
            if (opts && typeof opts === 'object' && opts.defaultValue) {
                return opts.defaultValue;
            }
            return key;
        },
    }),
}));

vi.mock('@/lib/backend', () => ({
    getChangedFiles: getChangedFilesMock,
    getFileDiff: getFileDiffMock,
}));

vi.mock('@/lib/clipboard', () => ({
    copyText: copyTextMock,
}));

import { MobileChangedFilesView } from './MobileChangedFilesView';

function makeProject(overrides: Partial<ProjectStatus> = {}): ProjectStatus {
    return {
        name: 'frontend',
        path: '/ws/wt/projects/frontend',
        current_branch: 'feat/mobile-diff',
        base_branch: 'main',
        test_branch: 'test',
        has_uncommitted: true,
        uncommitted_count: 2,
        is_merged_to_test: false,
        is_merged_to_base: false,
        ahead_of_base: 1,
        behind_base: 0,
        ahead_of_test: 0,
        unpushed_commits: 0,
        remote_url: '',
        ...overrides,
    };
}

describe('MobileChangedFilesView', () => {
    beforeEach(() => {
        vi.resetAllMocks();
        copyTextMock.mockResolvedValue(true);
    });

    afterEach(() => {
        vi.useRealTimers();
    });

    it('loads changed files across multiple projects and displays status summary, paths, staged badge, and project tags', async () => {
        const apiProject = makeProject({
            name: 'api',
            path: '/ws/wt/projects/api',
            uncommitted_count: 2,
        });
        const webProject = makeProject({
            name: 'web',
            path: '/ws/wt/projects/web',
            uncommitted_count: 2,
        });

        getChangedFilesMock.mockImplementation(async (projectPath: string) => {
            if (projectPath === apiProject.path) {
                return [
                    { path: 'src/server.ts', status: 'M', staged: true },
                    { path: 'README.md', status: '?', staged: false },
                ];
            }
            return [
                { path: 'src/components/App.tsx', status: 'A', staged: false },
                { path: 'legacy.js', status: 'D', staged: false },
            ];
        });

        render(<MobileChangedFilesView projects={[apiProject, webProject]} />);

        await waitFor(() => {
            expect(screen.getByText('server.ts')).toBeInTheDocument();
        });

        expect(getChangedFilesMock).toHaveBeenCalledWith('/ws/wt/projects/api');
        expect(getChangedFilesMock).toHaveBeenCalledWith('/ws/wt/projects/web');

        // Project pills
        expect(screen.getByRole('button', { name: '全部 (4)' })).toBeInTheDocument();
        expect(screen.getByRole('button', { name: 'api (2)' })).toBeInTheDocument();
        expect(screen.getByRole('button', { name: 'web (2)' })).toBeInTheDocument();

        // Filenames and relative directories
        expect(screen.getByText('App.tsx')).toBeInTheDocument();
        expect(screen.getByText('src/components')).toBeInTheDocument();
        expect(screen.getByText('legacy.js')).toBeInTheDocument();
        expect(screen.getByText('README.md')).toBeInTheDocument();

        // Staged badge shown for staged file
        expect(screen.getByText('staged')).toBeInTheDocument();

        // Status summary pills
        expect(screen.getByTitle('Modified')).toHaveTextContent('M1');
        expect(screen.getByTitle('Added')).toHaveTextContent('A1');
        expect(screen.getByTitle('Deleted')).toHaveTextContent('D1');
        expect(screen.getByTitle('Untracked')).toHaveTextContent('?1');
    });

    it('filters by project pill (controlled and uncontrolled) and status pill', async () => {
        const apiProject = makeProject({ name: 'api', path: '/ws/api', uncommitted_count: 1 });
        const webProject = makeProject({ name: 'web', path: '/ws/web', uncommitted_count: 2 });

        getChangedFilesMock.mockImplementation(async (projectPath: string) => {
            if (projectPath === apiProject.path) {
                return [{ path: 'routes.ts', status: 'M', staged: false }];
            }
            return [
                { path: 'index.tsx', status: 'A', staged: false },
                { path: 'styles.css', status: 'M', staged: false },
            ];
        });

        const onSelectProjectPath = vi.fn();
        const { rerender } = render(
            <MobileChangedFilesView
                projects={[apiProject, webProject]}
                selectedProjectPath={null}
                onSelectProjectPath={onSelectProjectPath}
            />
        );

        await waitFor(() => {
            expect(screen.getByText('routes.ts')).toBeInTheDocument();
        });

        // Clicking project pill notifies parent
        fireEvent.click(screen.getByRole('button', { name: 'api (1)' }));
        expect(onSelectProjectPath).toHaveBeenCalledWith('/ws/api');

        // Controlled update filters rows
        rerender(
            <MobileChangedFilesView
                projects={[apiProject, webProject]}
                selectedProjectPath="/ws/web"
                onSelectProjectPath={onSelectProjectPath}
            />
        );
        expect(screen.queryByText('routes.ts')).not.toBeInTheDocument();
        expect(screen.getByText('index.tsx')).toBeInTheDocument();
        expect(screen.getByText('styles.css')).toBeInTheDocument();

        // Filter by status summary pill 'A'
        fireEvent.click(screen.getByTitle('Added'));
        expect(screen.getByText('index.tsx')).toBeInTheDocument();
        expect(screen.queryByText('styles.css')).not.toBeInTheDocument();

        // Toggle 'A' off restores both web files
        fireEvent.click(screen.getByTitle('Added'));
        expect(screen.getByText('styles.css')).toBeInTheDocument();

        // Clicking All notifies parent with null
        fireEvent.click(screen.getByRole('button', { name: '全部 (3)' }));
        expect(onSelectProjectPath).toHaveBeenCalledWith(null);
    });

    it('filters files by search query and clears search', async () => {
        const project = makeProject({ name: 'web', path: '/ws/web', uncommitted_count: 2 });
        getChangedFilesMock.mockResolvedValue([
            { path: 'src/utils/date.ts', status: 'M', staged: false },
            { path: 'src/components/Header.tsx', status: 'A', staged: false },
        ]);

        render(<MobileChangedFilesView projects={[project]} />);

        await waitFor(() => {
            expect(screen.getByText('date.ts')).toBeInTheDocument();
        });

        const searchInput = screen.getByPlaceholderText('筛选变更文件...');
        fireEvent.change(searchInput, { target: { value: 'Header' } });

        expect(screen.queryByText('date.ts')).not.toBeInTheDocument();
        expect(screen.getByText('Header.tsx')).toBeInTheDocument();

        // No-match state offers clear button
        fireEvent.change(searchInput, { target: { value: 'does-not-exist' } });
        expect(screen.getByText('No changed files match the current filters')).toBeInTheDocument();

        const clearButtons = screen.getAllByRole('button', { name: 'Clear' });
        fireEvent.click(clearButtons[clearButtons.length - 1]);
        expect(screen.getByText('date.ts')).toBeInTheDocument();
        expect(screen.getByText('Header.tsx')).toBeInTheDocument();
    });

    it('renders error banner with retry and refreshes changed files manually', async () => {
        const project = makeProject({ name: 'web', path: '/ws/web', uncommitted_count: 1 });
        getChangedFilesMock
            .mockRejectedValueOnce(new Error('git status failed'))
            .mockResolvedValueOnce([{ path: 'fixed.ts', status: 'M', staged: false }])
            .mockResolvedValueOnce([
                { path: 'fixed.ts', status: 'M', staged: false },
                { path: 'extra.ts', status: 'A', staged: false },
            ]);

        render(<MobileChangedFilesView projects={[project]} />);

        await waitFor(() => {
            expect(screen.getByText('git status failed')).toBeInTheDocument();
        });

        fireEvent.click(screen.getByRole('button', { name: 'Retry' }));

        await waitFor(() => {
            expect(screen.getByText('fixed.ts')).toBeInTheDocument();
        });
        expect(screen.queryByText('git status failed')).not.toBeInTheDocument();

        // Manual refresh reloads files
        fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
        await waitFor(() => {
            expect(screen.getByText('extra.ts')).toBeInTheDocument();
        });
    });

    it('safely ignores pending fetch resolution after unmount', async () => {
        let resolveFiles: (files: ChangedFile[]) => void = () => {};
        getChangedFilesMock.mockImplementation(
            () =>
                new Promise((resolve) => {
                    resolveFiles = resolve;
                })
        );

        const consoleErrorSpy = vi.spyOn(console, 'error').mockImplementation(() => {});
        const project = makeProject();
        const { unmount } = render(<MobileChangedFilesView projects={[project]} />);

        unmount();

        await act(async () => {
            resolveFiles([{ path: 'late.ts', status: 'M', staged: false }]);
            await Promise.resolve();
        });

        expect(consoleErrorSpy).not.toHaveBeenCalled();
        consoleErrorSpy.mockRestore();
    });

    it('opens single-column unified diff viewer with +/- lines, line wrap toggle, copy path, and prev/next navigation', async () => {
        const project = makeProject({ name: 'web', path: '/ws/web', uncommitted_count: 2 });
        getChangedFilesMock.mockResolvedValue([
            { path: 'src/a.ts', status: 'M', staged: false },
            { path: 'src/b.ts', status: 'A', staged: true },
        ]);

        getFileDiffMock.mockImplementation(async (_projPath, filePath) => {
            if (filePath === 'src/a.ts') {
                return {
                    file_path: 'src/a.ts',
                    old_content: 'const a = 1;\nconst oldVal = 2;',
                    new_content: 'const a = 1;\nconst newVal = 3;',
                    is_new: false,
                    is_deleted: false,
                    is_binary: false,
                };
            }
            return {
                file_path: 'src/b.ts',
                old_content: '',
                new_content: 'export const b = true;\n',
                is_new: true,
                is_deleted: false,
                is_binary: false,
            };
        });

        render(<MobileChangedFilesView projects={[project]} />);

        await waitFor(() => {
            expect(screen.getByText('a.ts')).toBeInTheDocument();
        });

        // Open first file diff
        fireEvent.click(screen.getByText('a.ts'));

        await waitFor(() => {
            expect(getFileDiffMock).toHaveBeenCalledWith('/ws/web', 'src/a.ts');
            expect(screen.getByText((_, node) => node?.tagName === 'CODE' && node.textContent === 'const oldVal = 2;')).toBeInTheDocument();
        });

        const removedCode = screen.getByText(
            (_, node) => node?.tagName === 'CODE' && node.textContent === 'const oldVal = 2;'
        );
        const addedCode = screen.getByText(
            (_, node) => node?.tagName === 'CODE' && node.textContent === 'const newVal = 3;'
        );

        // Single-column unified diff styles + highlight.js syntax tokens
        expect(removedCode.closest('div')).toHaveClass('border-l-[var(--color-error)]');
        expect(addedCode.closest('div')).toHaveClass('border-l-[var(--color-success)]');
        expect(addedCode.querySelector('.hljs-keyword')).toBeInTheDocument();

        // Line wrap toggle switches between scroll (whitespace-pre) and wrap (whitespace-pre-wrap)
        const wrapBtn = screen.getByRole('button', { name: '横向滚动' });
        expect(addedCode).toHaveClass('whitespace-pre');
        fireEvent.click(wrapBtn);
        expect(screen.getByRole('button', { name: '自动换行' })).toHaveAttribute('aria-pressed', 'true');
        expect(addedCode).toHaveClass('whitespace-pre-wrap');

        // Copy path button copies relative path
        fireEvent.click(screen.getByRole('button', { name: 'Click to copy' }));
        await waitFor(() => {
            expect(copyTextMock).toHaveBeenCalledWith('src/a.ts');
        });

        // Prev disabled on first file, Next navigates to second file
        const prevBtn = screen.getByRole('button', { name: '上一个文件' });
        const nextBtn = screen.getByRole('button', { name: '下一个文件' });
        expect(prevBtn).toBeDisabled();
        expect(nextBtn).not.toBeDisabled();
        expect(screen.getByText('1/2')).toBeInTheDocument();

        fireEvent.click(nextBtn);

        await waitFor(() => {
            expect(getFileDiffMock).toHaveBeenCalledWith('/ws/web', 'src/b.ts');
            expect(screen.getByText('2/2')).toBeInTheDocument();
            expect(
                screen.getByText((_, node) => node?.tagName === 'CODE' && node.textContent === 'export const b = true;')
            ).toBeInTheDocument();
        });
        expect(screen.getByRole('button', { name: '下一个文件' })).toBeDisabled();

        // Back button returns to file list
        fireEvent.click(screen.getByRole('button', { name: '返回文件列表' }));
        expect(screen.getByPlaceholderText('筛选变更文件...')).toBeInTheDocument();
    });

    it('collapses > 6 unchanged context lines and expands on tap', async () => {
        const project = makeProject({ name: 'web', path: '/ws/web', uncommitted_count: 1 });
        getChangedFilesMock.mockResolvedValue([{ path: 'src/long.ts', status: 'M', staged: false }]);

        const unchangedTop = Array.from({ length: 10 }, (_, idx) => `line ${idx + 1}`);
        const unchangedBottom = Array.from({ length: 10 }, (_, idx) => `tail ${idx + 1}`);
        const oldLines = [...unchangedTop, 'old target', ...unchangedBottom];
        const newLines = [...unchangedTop, 'new target', ...unchangedBottom];

        getFileDiffMock.mockResolvedValue({
            file_path: 'src/long.ts',
            old_content: oldLines.join('\n'),
            new_content: newLines.join('\n'),
            is_new: false,
            is_deleted: false,
            is_binary: false,
        });

        render(<MobileChangedFilesView projects={[project]} />);

        await waitFor(() => {
            expect(screen.getByText('long.ts')).toBeInTheDocument();
        });
        fireEvent.click(screen.getByText('long.ts'));

        await waitFor(() => {
            expect(screen.getAllByRole('button', { name: '展开 7 行未变更代码' })).toHaveLength(2);
        });

        // line 1 is initially collapsed while context line 8 is shown
        expect(
            screen.queryByText((_, node) => node?.tagName === 'CODE' && node.textContent === 'line 1')
        ).not.toBeInTheDocument();
        expect(
            screen.getByText((_, node) => node?.tagName === 'CODE' && node.textContent === 'line 8')
        ).toBeInTheDocument();

        // Tap first expand pill to reveal top hidden lines
        const expandButtons = screen.getAllByRole('button', { name: '展开 7 行未变更代码' });
        fireEvent.click(expandButtons[0]);

        expect(
            screen.getByText((_, node) => node?.tagName === 'CODE' && node.textContent === 'line 1')
        ).toBeInTheDocument();
        expect(screen.getAllByRole('button', { name: '展开 7 行未变更代码' })).toHaveLength(1);
    });

    it('guards large diffs (> 500 lines) behind loadFullDiff and renders binary and clean empty states', async () => {
        const project = makeProject({ name: 'web', path: '/ws/web', uncommitted_count: 2 });
        getChangedFilesMock.mockResolvedValue([
            { path: 'assets/logo.png', status: 'M', staged: false },
            { path: 'generated.ts', status: 'A', staged: false },
        ]);

        const bigLines = Array.from({ length: 550 }, (_, idx) => `const item${idx + 1} = ${idx + 1};`);

        getFileDiffMock.mockImplementation(async (_projPath, filePath) => {
            if (filePath === 'assets/logo.png') {
                return {
                    file_path: 'assets/logo.png',
                    old_content: '',
                    new_content: '',
                    is_new: false,
                    is_deleted: false,
                    is_binary: true,
                };
            }
            return {
                file_path: 'generated.ts',
                old_content: '',
                new_content: bigLines.join('\n'),
                is_new: true,
                is_deleted: false,
                is_binary: false,
            };
        });

        const { unmount } = render(<MobileChangedFilesView projects={[project]} />);

        await waitFor(() => {
            expect(screen.getByText('logo.png')).toBeInTheDocument();
        });

        // Binary file state
        fireEvent.click(screen.getByText('logo.png'));
        await waitFor(() => {
            expect(screen.getByText('二进制文件，无法预览文本差异')).toBeInTheDocument();
        });

        // Next to large diff (> 500 lines)
        fireEvent.click(screen.getByRole('button', { name: '下一个文件' }));
        await waitFor(() => {
            expect(screen.getByRole('button', { name: '加载完整差异' })).toBeInTheDocument();
        });
        expect(screen.queryByText((_, node) => node?.tagName === 'CODE' && node.textContent === 'const item550 = 550;')).not.toBeInTheDocument();

        fireEvent.click(screen.getByRole('button', { name: '加载完整差异' }));
        expect(screen.getByText((_, node) => node?.tagName === 'CODE' && node.textContent === 'const item550 = 550;')).toBeInTheDocument();

        unmount();

        // Clean empty state with optional onOpenTerminal when selectedProjectPath is set
        getChangedFilesMock.mockResolvedValue([]);
        const onOpenTerminal = vi.fn();
        render(
            <MobileChangedFilesView
                projects={[makeProject({ path: '/ws/clean', uncommitted_count: 0 })]}
                selectedProjectPath="/ws/clean"
                onOpenTerminal={onOpenTerminal}
            />
        );

        await waitFor(() => {
            expect(screen.getByText('工作区干净，暂无未提交变更')).toBeInTheDocument();
        });

        const termBtn = screen.getByRole('button', { name: 'Open in Terminal' });
        fireEvent.click(termBtn);
        expect(onOpenTerminal).toHaveBeenCalledWith('/ws/clean');
    });

    it('shows clean empty state for a clean selected project even when another project has changes, and supports diff retry', async () => {
        const dirtyProject = makeProject({ name: 'api', path: '/ws/api', uncommitted_count: 1 });
        const cleanProject = makeProject({ name: 'clean', path: '/ws/clean', uncommitted_count: 0 });
        const onOpenTerminal = vi.fn();

        getChangedFilesMock.mockImplementation(async (projectPath: string) => {
            if (projectPath === dirtyProject.path) {
                return [{ path: 'api.ts', status: 'M', staged: false }];
            }
            return [];
        });

        getFileDiffMock
            .mockRejectedValueOnce(new Error('diff load failed'))
            .mockResolvedValueOnce({
                file_path: 'api.ts',
                old_content: 'const v = 1;',
                new_content: 'const v = 2;',
                is_new: false,
                is_deleted: false,
                is_binary: false,
            });

        const { rerender } = render(
            <MobileChangedFilesView
                projects={[dirtyProject, cleanProject]}
                selectedProjectPath="/ws/clean"
                onOpenTerminal={onOpenTerminal}
            />
        );

        await waitFor(() => {
            expect(screen.getByText('工作区干净，暂无未提交变更')).toBeInTheDocument();
        });
        fireEvent.click(screen.getByRole('button', { name: 'Open in Terminal' }));
        expect(onOpenTerminal).toHaveBeenCalledWith('/ws/clean');

        rerender(
            <MobileChangedFilesView
                projects={[dirtyProject, cleanProject]}
                selectedProjectPath={null}
                onOpenTerminal={onOpenTerminal}
            />
        );
        expect(screen.getByText('api.ts')).toBeInTheDocument();
        fireEvent.click(screen.getByText('api.ts'));

        await waitFor(() => {
            expect(screen.getByText('diff load failed')).toBeInTheDocument();
        });
        fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
        await waitFor(() => {
            expect(
                screen.getByText((_, node) => node?.tagName === 'CODE' && node.textContent === 'const v = 2;')
            ).toBeInTheDocument();
        });
    });
});
