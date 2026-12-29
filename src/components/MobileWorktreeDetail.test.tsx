import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { ChangedFile, FileDiff } from '@/types';

import { MobileWorktreeDetail } from './MobileWorktreeDetail';
import { isProjectGitBusy, resetGitActionQueuesForTest } from '@/lib/gitActionQueue';

const { gitOpsPropsSpy, terminalPanelPropsSpy, getChangedFilesMock, getFileDiffMock } = vi.hoisted(() => ({
  gitOpsPropsSpy: vi.fn(),
  terminalPanelPropsSpy: vi.fn(),
  getChangedFilesMock: vi.fn<(path: string) => Promise<ChangedFile[]>>(),
  getFileDiffMock: vi.fn<(path: string, filePath: string) => Promise<FileDiff>>(),
}));

vi.mock('@/lib/backend', () => ({
  getChangedFiles: getChangedFilesMock,
  getFileDiff: getFileDiffMock,
}));

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string, opts?: string | { count?: number; defaultValue?: string }) => {
      if (typeof opts === 'object' && opts !== null && typeof opts.count === 'number') {
        return `${key}(${opts.count})`;
      }
      return key;
    },
  }),
}));

vi.mock('./GitOperations', () => ({
  GitOperations: (props: { projectPath: string; onOpenTerminal?: (path: string) => void }) => {
    gitOpsPropsSpy(props);
    return (
      <div data-testid="git-operations">
        {props.onOpenTerminal && (
          <button type="button" onClick={() => props.onOpenTerminal?.(props.projectPath)}>
            git-open-terminal
          </button>
        )}
      </div>
    );
  },
}));

vi.mock('./TerminalPanel', () => ({
  TerminalPanel: (props: {
    activeTerminalTab?: string | null;
    activatedTerminals?: Set<string>;
    mountedTerminals?: Set<string>;
    onDuplicate?: (path: string) => void;
  }) => {
    terminalPanelPropsSpy(props);
    return (
      <div data-testid="terminal-panel">
        {props.onDuplicate && props.activeTerminalTab && (
          <button
            type="button"
            onClick={() => props.onDuplicate?.(props.activeTerminalTab!)}
          >
            terminal-duplicate
          </button>
        )}
      </div>
    );
  },
}));

vi.mock('../lib/clipboard', () => ({
  copyText: vi.fn().mockResolvedValue(undefined),
}));

const sampleWorktree = {
  name: 'feat/mobile',
  path: '/ws/worktrees/feat-mobile',
  is_archived: false,
  projects: [
    {
      name: 'api',
      path: '/ws/worktrees/feat-mobile/projects/api',
      current_branch: 'feat/mobile',
      base_branch: 'main',
      test_branch: 'test',
      has_uncommitted: false,
      uncommitted_count: 0,
      is_merged_to_test: false,
      is_merged_to_base: false,
      ahead_of_base: 0,
      behind_base: 0,
      ahead_of_test: 0,
      unpushed_commits: 0,
      remote_url: '',
    },
  ],
};

describe('MobileWorktreeDetail', () => {
  beforeEach(() => {
    getChangedFilesMock.mockResolvedValue([]);
    getFileDiffMock.mockResolvedValue({
      file_path: '',
      old_content: '',
      new_content: '',
      is_binary: false,
      is_new: false,
      is_deleted: false,
    });
  });

  afterEach(() => {
    cleanup();
    vi.useRealTimers();
    resetGitActionQueuesForTest();
    vi.clearAllMocks();
  });

  it('passes project.path (not selectedWorktree.path) to onSwitchBranch for BASE, TEST, and HEAD', async () => {
    let resolveSwitch: () => void = () => {};
    const onSwitchBranch = vi.fn(
      () => new Promise<void>((resolve) => {
        resolveSwitch = resolve;
      }),
    );

    render(
      <MobileWorktreeDetail
        selectedWorktree={sampleWorktree}
        mainWorkspace={null}
        onBack={vi.fn()}
        onSwitchBranch={onSwitchBranch}
      />,
    );

    fireEvent.click(screen.getByText('api'));

    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'HEAD' }));
      await Promise.resolve();
    });

    expect(onSwitchBranch).toHaveBeenCalledWith('/ws/worktrees/feat-mobile/projects/api', 'HEAD');
    expect(onSwitchBranch).not.toHaveBeenCalledWith('/ws/worktrees/feat-mobile', expect.anything());
    expect(isProjectGitBusy('/ws/worktrees/feat-mobile/projects/api')).toBe(true);
    expect(screen.getByText('detail.switching')).toBeInTheDocument();

    await act(async () => {
      resolveSwitch();
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(isProjectGitBusy('/ws/worktrees/feat-mobile/projects/api')).toBe(false);

    onSwitchBranch.mockResolvedValueOnce(undefined).mockResolvedValueOnce(undefined);
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'BASE' }));
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(onSwitchBranch).toHaveBeenCalledWith('/ws/worktrees/feat-mobile/projects/api', 'main');

    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'TEST' }));
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(onSwitchBranch).toHaveBeenCalledWith('/ws/worktrees/feat-mobile/projects/api', 'test');
  });

  it('shows copy-path feedback for 1.5s and applies 3px warning left border for uncommitted projects', async () => {
    vi.useFakeTimers();

    render(
      <MobileWorktreeDetail
        selectedWorktree={{
          ...sampleWorktree,
          projects: [
            {
              ...sampleWorktree.projects[0],
              uncommitted_count: 2,
              has_uncommitted: true,
            },
          ],
        }}
        mainWorkspace={null}
        onBack={vi.fn()}
      />,
    );

    const projectCard = screen.getByText('api').closest('.bg-\\[var\\(--color-bg-surface\\)\\]')!;
    expect(projectCard.className).toContain('border-l-[3px]');
    expect(projectCard.className).toContain('border-l-[var(--color-warning)]');

    await act(async () => {
      fireEvent.click(screen.getByText('/ws/worktrees/feat-mobile'));
      await Promise.resolve();
    });
    expect(screen.getByText('common.copied')).toBeInTheDocument();

    await act(async () => {
      vi.advanceTimersByTime(1500);
    });
    expect(screen.queryByText('common.copied')).not.toBeInTheDocument();
  });

  it('supports 3-tab switching (Projects | Changes | Terminals), project M chip filter, quick terminal, and keyboardOpen hiding', () => {
    const onOpenTerminalPanel = vi.fn();
    const renderChangesView = vi.fn((ctx) => (
      <div data-testid="changes-view" data-selected-project={ctx.selectedProjectPath ?? 'all'}>
        <button type="button" onClick={() => ctx.onOpenTerminal('/ws/worktrees/feat-mobile/projects/api')}>
          changes-open-terminal
        </button>
      </div>
    ));

    render(
      <MobileWorktreeDetail
        selectedWorktree={{
          ...sampleWorktree,
          projects: [
            {
              ...sampleWorktree.projects[0],
              uncommitted_count: 4,
              has_uncommitted: true,
            },
          ],
        }}
        mainWorkspace={null}
        onBack={vi.fn()}
        onOpenTerminalPanel={onOpenTerminalPanel}
        keyboardOpen={true}
        renderChangesView={renderChangesView}
      />,
    );

    expect(screen.getByText('mobile.tabProjects')).toBeInTheDocument();
    expect(screen.getByText('mobile.tabChanges')).toBeInTheDocument();
    expect(screen.getByText('mobile.tabTerminals')).toBeInTheDocument();
    expect(screen.getByText('4')).toBeInTheDocument();

    // Tapping M 4 chip jumps to Changes tab pre-filtered to project path without expanding project card
    fireEvent.click(screen.getByRole('button', { name: 'mobile.viewChanges(4)' }));
    expect(screen.getByTestId('changes-view')).toHaveAttribute(
      'data-selected-project',
      '/ws/worktrees/feat-mobile/projects/api',
    );
    expect(screen.queryByTestId('git-operations')).not.toBeInTheDocument();

    // Tapping open terminal inside Changes view jumps to Terminals tab and hides bottom bar when keyboardOpen
    fireEvent.click(screen.getByRole('button', { name: 'changes-open-terminal' }));
    expect(onOpenTerminalPanel).toHaveBeenCalledWith('/ws/worktrees/feat-mobile/projects/api');
    expect(screen.getByText('mobile.openTerminalFor')).toBeInTheDocument();
    expect(screen.getByText('mobile.noTerminalsOpen')).toBeInTheDocument();
    expect(screen.getByText('mobile.tapProjectToStart')).toBeInTheDocument();
    expect(screen.queryByText('mobile.tabProjects')).not.toBeInTheDocument();
    expect(screen.queryByText('mobile.tabChanges')).not.toBeInTheDocument();
    expect(screen.queryByText('mobile.tabTerminals')).not.toBeInTheDocument();
  });

  it('wires 1-tap quick terminal button on project card header and GitOperations onOpenTerminal', () => {
    const onOpenTerminalPanel = vi.fn();

    render(
      <MobileWorktreeDetail
        selectedWorktree={sampleWorktree}
        mainWorkspace={null}
        onBack={vi.fn()}
        onOpenTerminalPanel={onOpenTerminalPanel}
      />,
    );

    fireEvent.click(screen.getByRole('button', { name: 'mobile.openTerminal api' }));
    expect(onOpenTerminalPanel).toHaveBeenCalledWith('/ws/worktrees/feat-mobile/projects/api');
    expect(screen.getByText('mobile.openTerminalFor')).toBeInTheDocument();

    // Return to Projects tab and test GitOperations onOpenTerminal
    fireEvent.click(screen.getByText('mobile.tabProjects'));
    fireEvent.click(screen.getByText('api'));
    fireEvent.click(screen.getByRole('button', { name: 'git-open-terminal' }));
    expect(onOpenTerminalPanel).toHaveBeenCalledTimes(2);
    expect(screen.getByText('mobile.openTerminalFor')).toBeInTheDocument();
  });

  it('opens More Actions bottom sheet and triggers deploy, exit occupation, add project, refresh, and archive', async () => {
    const onDeployToMain = vi.fn().mockResolvedValue({ success: true });
    const onExitOccupation = vi.fn().mockResolvedValue(undefined);
    const onAddProjectToWorktree = vi.fn();
    const onRefresh = vi.fn();
    const onArchive = vi.fn();
    const onRefreshAfterDeploy = vi.fn();

    const { rerender } = render(
      <MobileWorktreeDetail
        selectedWorktree={sampleWorktree}
        mainWorkspace={null}
        onBack={vi.fn()}
        onDeployToMain={onDeployToMain}
        onExitOccupation={onExitOccupation}
        onAddProjectToWorktree={onAddProjectToWorktree}
        onRefresh={onRefresh}
        onArchive={onArchive}
        onRefreshAfterDeploy={onRefreshAfterDeploy}
      />,
    );

    fireEvent.click(screen.getByRole('button', { name: 'mobile.moreActions' }));
    const sheet = screen.getByRole('dialog', { name: 'mobile.moreActions' });
    expect(sheet).toBeInTheDocument();

    await act(async () => {
      fireEvent.click(within(sheet).getByRole('button', { name: 'mobile.deployToMain' }));
      await Promise.resolve();
    });
    expect(onDeployToMain).toHaveBeenCalledWith('feat/mobile');
    expect(onRefreshAfterDeploy).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole('button', { name: 'mobile.moreActions' }));
    fireEvent.click(within(screen.getByRole('dialog', { name: 'mobile.moreActions' })).getByRole('button', { name: 'sidebar.refresh' }));
    expect(onRefresh).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole('button', { name: 'mobile.moreActions' }));
    fireEvent.click(within(screen.getByRole('dialog', { name: 'mobile.moreActions' })).getByRole('button', { name: 'detail.addProject' }));
    expect(onAddProjectToWorktree).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole('button', { name: 'mobile.moreActions' }));
    fireEvent.click(within(screen.getByRole('dialog', { name: 'mobile.moreActions' })).getByRole('button', { name: 'detail.archive' }));
    expect(onArchive).toHaveBeenCalledTimes(1);

    // When occupied by current worktree, action sheet shows exit occupation
    rerender(
      <MobileWorktreeDetail
        selectedWorktree={sampleWorktree}
        mainWorkspace={null}
        onBack={vi.fn()}
        occupation={{ worktree_name: 'feat/mobile', original_branches: {}, deployed_at: 'now' }}
        onDeployToMain={onDeployToMain}
        onExitOccupation={onExitOccupation}
        onRefreshAfterDeploy={onRefreshAfterDeploy}
      />,
    );

    fireEvent.click(screen.getByRole('button', { name: 'mobile.moreActions' }));
    await act(async () => {
      fireEvent.click(within(screen.getByRole('dialog', { name: 'mobile.moreActions' })).getByRole('button', { name: 'deploy.exitOccupation' }));
      await Promise.resolve();
    });
    expect(onExitOccupation).toHaveBeenCalledTimes(1);
  });

  it('shows archived badge and restore/delete actions without bottom tab bar when archived', () => {
    const onRestore = vi.fn();
    const onDelete = vi.fn();

    render(
      <MobileWorktreeDetail
        selectedWorktree={{ ...sampleWorktree, is_archived: true }}
        mainWorkspace={null}
        onBack={vi.fn()}
        onRestore={onRestore}
        onDelete={onDelete}
      />,
    );

    expect(screen.getByText('sidebar.archived')).toBeInTheDocument();
    expect(screen.queryByText('mobile.tabProjects')).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'detail.restore' }));
    expect(onRestore).toHaveBeenCalledWith('feat/mobile');

    fireEvent.click(screen.getByRole('button', { name: 'detail.delete' }));
    expect(onDelete).toHaveBeenCalledTimes(1);
  });

  it('integrates Projects -> Changes (MobileChangedFilesView unified diff) -> Terminals 3-tab flow with separated terminal sets and onDuplicate wiring', async () => {
    const multiProjectWorktree = {
      ...sampleWorktree,
      projects: [
        {
          ...sampleWorktree.projects[0],
          uncommitted_count: 2,
          has_uncommitted: true,
        },
        {
          ...sampleWorktree.projects[0],
          name: 'web',
          path: '/ws/worktrees/feat-mobile/projects/web',
          uncommitted_count: 1,
          has_uncommitted: true,
        },
      ],
    };

    getChangedFilesMock.mockImplementation(async (projectPath: string) => {
      if (projectPath === '/ws/worktrees/feat-mobile/projects/api') {
        return [
          { path: 'src/server.ts', status: 'M', staged: true },
          { path: 'README.md', status: '?', staged: false },
        ];
      }
      if (projectPath === '/ws/worktrees/feat-mobile/projects/web') {
        return [{ path: 'src/web.ts', status: 'A', staged: false }];
      }
      return [];
    });

    getFileDiffMock.mockResolvedValue({
      file_path: 'src/server.ts',
      old_content: 'const port = 3000;\n',
      new_content: 'const port = 8080;\n',
      is_binary: false,
      is_new: false,
      is_deleted: false,
    });

    const activatedTerminals = new Set(['/ws/worktrees/feat-mobile/projects/api']);
    const mountedTerminals = new Set([
      '/ws/worktrees/feat-mobile/projects/api',
      '/ws/worktrees/other/projects/api',
    ]);
    const onDuplicateTerminalTab = vi.fn();

    render(
      <MobileWorktreeDetail
        selectedWorktree={multiProjectWorktree}
        mainWorkspace={null}
        onBack={vi.fn()}
        onOpenTerminalPanel={vi.fn()}
        terminalTabs={[
          {
            path: '/ws/worktrees/feat-mobile/projects/api',
            name: 'api',
            isRoot: false,
            isDuplicate: false,
          },
        ]}
        activatedTerminals={activatedTerminals}
        mountedTerminals={mountedTerminals}
        activeTerminalTab="/ws/worktrees/feat-mobile/projects/api"
        onDuplicateTerminalTab={onDuplicateTerminalTab}
      />,
    );

    // 1. Projects tab: both project cards render; clicking api's M 2 chip switches to Changes tab pre-filtered to api
    expect(screen.getByText('api')).toBeInTheDocument();
    expect(screen.getByText('web')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'mobile.viewChanges(2)' }));

    // 2. Changes tab: real MobileChangedFilesView mounts and shows api files, excluding web until All pill is tapped
    await waitFor(() => {
      expect(screen.getByText('server.ts')).toBeInTheDocument();
    });
    expect(screen.queryByText('web.ts')).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'mobileDiff.allProjects(3)' }));
    expect(screen.getByText('web.ts')).toBeInTheDocument();

    // Open unified diff viewer for src/server.ts
    fireEvent.click(screen.getByText('server.ts'));
    await waitFor(() => {
      expect(getFileDiffMock).toHaveBeenCalledWith(
        '/ws/worktrees/feat-mobile/projects/api',
        'src/server.ts',
      );
      expect(screen.getByText('mobileDiff.backToFiles')).toBeInTheDocument();
    });
    const removedCode = screen.getByText(
      (_, node) => node?.tagName === 'CODE' && node.textContent === 'const port = 3000;',
    );
    const addedCode = screen.getByText(
      (_, node) => node?.tagName === 'CODE' && node.textContent === 'const port = 8080;',
    );
    expect(removedCode.closest('div')).toHaveClass('border-l-[var(--color-error)]');
    expect(addedCode.closest('div')).toHaveClass('border-l-[var(--color-success)]');

    fireEvent.click(screen.getByRole('button', { name: 'mobileDiff.backToFiles' }));
    expect(screen.getByText('server.ts')).toBeInTheDocument();

    // 3. Terminals tab: renders TerminalPanel with strictly separated activatedTerminals & mountedTerminals and wired onDuplicate
    fireEvent.click(screen.getByText('mobile.tabTerminals'));
    expect(screen.getByTestId('terminal-panel')).toBeInTheDocument();

    const lastCall = terminalPanelPropsSpy.mock.calls[terminalPanelPropsSpy.mock.calls.length - 1]?.[0];
    expect(lastCall?.activatedTerminals).toBe(activatedTerminals);
    expect(lastCall?.mountedTerminals).toBe(mountedTerminals);
    expect(lastCall?.activatedTerminals.size).toBe(1);
    expect(lastCall?.mountedTerminals.size).toBe(2);

    fireEvent.click(screen.getByRole('button', { name: 'terminal-duplicate' }));
    expect(onDuplicateTerminalTab).toHaveBeenCalledWith('/ws/worktrees/feat-mobile/projects/api');
  });

  it('navigates from clean MobileChangedFilesView open-in-terminal action directly to Terminals tab', async () => {
    const onOpenTerminalPanel = vi.fn();
    getChangedFilesMock.mockResolvedValue([]);

    render(
      <MobileWorktreeDetail
        selectedWorktree={{
          ...sampleWorktree,
          projects: [
            {
              ...sampleWorktree.projects[0],
              uncommitted_count: 1,
              has_uncommitted: true,
            },
          ],
        }}
        mainWorkspace={null}
        onBack={vi.fn()}
        onOpenTerminalPanel={onOpenTerminalPanel}
      />,
    );

    fireEvent.click(screen.getByRole('button', { name: 'mobile.viewChanges(1)' }));

    await waitFor(() => {
      expect(screen.getByText('mobileDiff.noChanges')).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole('button', { name: 'detail.openInTerminal' }));
    expect(onOpenTerminalPanel).toHaveBeenCalledWith('/ws/worktrees/feat-mobile/projects/api');
    expect(screen.getByText('mobile.noTerminalsOpen')).toBeInTheDocument();
  });

  it('renders return-to-feature-branch button when diverged from targetBranch, switches on click, and omits when matched or archived', async () => {
    const chineseBranch = 'Web-13774PMS_平台品牌授权导出mq消息长度优化';
    let resolveSwitch: () => void = () => {};
    const onSwitchBranch = vi.fn(
      () => new Promise<void>((resolve) => {
        resolveSwitch = resolve;
      }),
    );

    const aliasedWorktree = {
      name: 'mango-erupt-bomb',
      display_name: chineseBranch,
      path: '/ws/worktrees/mango-erupt-bomb',
      is_archived: false,
      projects: [
        {
          ...sampleWorktree.projects[0],
          name: 'pms-parent',
          path: '/ws/worktrees/mango-erupt-bomb/projects/pms-parent',
          current_branch: 'uat',
          base_branch: 'uat',
        },
      ],
    };

    const { rerender } = render(
      <MobileWorktreeDetail
        selectedWorktree={aliasedWorktree}
        mainWorkspace={null}
        onBack={vi.fn()}
        onSwitchBranch={onSwitchBranch}
      />,
    );

    fireEvent.click(screen.getByText('pms-parent'));

    const returnBtn = screen.getByRole('button', { name: 'detail.returnToBranchShort' });
    expect(returnBtn).toBeInTheDocument();
    expect(returnBtn).toHaveAttribute('title', 'detail.returnToBranch');

    await act(async () => {
      fireEvent.click(returnBtn);
      await Promise.resolve();
    });

    expect(onSwitchBranch).toHaveBeenCalledWith(
      '/ws/worktrees/mango-erupt-bomb/projects/pms-parent',
      chineseBranch,
    );
    expect(returnBtn).toBeDisabled();

    await act(async () => {
      resolveSwitch();
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(returnBtn).not.toBeDisabled();

    // Already on targetBranch -> button is omitted
    rerender(
      <MobileWorktreeDetail
        selectedWorktree={{
          ...aliasedWorktree,
          projects: [
            {
              ...aliasedWorktree.projects[0],
              current_branch: chineseBranch,
            },
          ],
        }}
        mainWorkspace={null}
        onBack={vi.fn()}
        onSwitchBranch={onSwitchBranch}
      />,
    );
    expect(screen.queryByRole('button', { name: 'detail.returnToBranchShort' })).not.toBeInTheDocument();

    // Archived worktree even when diverged -> button is omitted
    rerender(
      <MobileWorktreeDetail
        selectedWorktree={{
          ...aliasedWorktree,
          is_archived: true,
        }}
        mainWorkspace={null}
        onBack={vi.fn()}
        onSwitchBranch={onSwitchBranch}
      />,
    );
    expect(screen.queryByRole('button', { name: 'detail.returnToBranchShort' })).not.toBeInTheDocument();

    // Falls back to selectedWorktree.name when display_name is absent
    onSwitchBranch.mockResolvedValueOnce(undefined);
    rerender(
      <MobileWorktreeDetail
        selectedWorktree={{
          ...sampleWorktree,
          projects: [
            {
              ...sampleWorktree.projects[0],
              current_branch: 'main',
            },
          ],
        }}
        mainWorkspace={null}
        onBack={vi.fn()}
        onSwitchBranch={onSwitchBranch}
      />,
    );
    fireEvent.click(screen.getByText('api'));
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'detail.returnToBranchShort' }));
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(onSwitchBranch).toHaveBeenLastCalledWith(
      '/ws/worktrees/feat-mobile/projects/api',
      'feat/mobile',
    );
  });
});
