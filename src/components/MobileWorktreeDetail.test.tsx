import { act, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { MobileWorktreeDetail } from './MobileWorktreeDetail';
import { isProjectGitBusy, resetGitActionQueuesForTest } from '@/lib/gitActionQueue';

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string) => key,
  }),
}));

vi.mock('./GitOperations', () => ({
  GitOperations: () => <div data-testid="git-operations" />,
}));

vi.mock('./TerminalPanel', () => ({
  TerminalPanel: () => <div data-testid="terminal-panel" />,
}));

vi.mock('../lib/clipboard', () => ({
  copyText: vi.fn().mockResolvedValue(undefined),
}));

describe('MobileWorktreeDetail', () => {
  afterEach(() => {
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
        selectedWorktree={{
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
        }}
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
});
