import { fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { MobileWorktreeList } from './MobileWorktreeList';
import type { WorktreeListItem } from '../types';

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

const makeWorktree = (overrides: Partial<WorktreeListItem> = {}): WorktreeListItem => ({
  name: 'feat/demo',
  path: '/ws/worktrees/feat-demo',
  is_archived: false,
  projects: [
    {
      name: 'web',
      path: '/ws/worktrees/feat-demo/projects/web',
      current_branch: 'feat/demo',
      base_branch: 'main',
      test_branch: 'test',
      has_uncommitted: false,
      uncommitted_count: 0,
      is_merged_to_test: true,
      is_merged_to_base: true,
      ahead_of_base: 0,
      behind_base: 0,
      ahead_of_test: 0,
      unpushed_commits: 0,
      remote_url: '',
    },
  ],
  ...overrides,
});

describe('MobileWorktreeList', () => {
  beforeEach(() => {
    localStorage.clear();
    document.documentElement.removeAttribute('data-theme');
  });

  it('toggles between active and archived worktrees and opens archived items even when active locks exist', () => {
    const activeClean = makeWorktree({
      name: 'feat/clean',
      path: '/ws/feat-clean',
      color: 'blue',
    });
    const activeDirty = makeWorktree({
      name: 'feat/dirty',
      path: '/ws/feat-dirty',
      projects: [
        {
          ...makeWorktree().projects[0],
          path: '/ws/feat-dirty/projects/web',
          uncommitted_count: 3,
          has_uncommitted: true,
        },
      ],
    });
    const archivedItem = makeWorktree({
      name: 'feat/old',
      path: '/ws/feat-old',
      is_archived: true,
    });
    const onSelectWorktree = vi.fn();

    const { container } = render(
      <MobileWorktreeList
        workspaces={[{ name: 'ws', path: '/ws' }]}
        currentWorkspace={{ name: 'ws', path: '/ws' }}
        worktrees={[activeClean, activeDirty, archivedItem]}
        mainWorkspace={null}
        selectedWorktree={activeClean}
        onSelectWorktree={onSelectWorktree}
        onRefresh={vi.fn()}
        lockedWorktrees={{ 'feat/dirty': 'main:0' }}
        activatedTerminals={new Set(['/ws/feat-dirty/projects/web', '/ws/feat-dirty#1'])}
      />,
    );

    expect(screen.getByRole('tab', { name: 'mobile.activeCount(2)' })).toHaveAttribute('aria-selected', 'true');
    expect(screen.getByRole('tab', { name: /mobile\.archivedCount\(1\)/ })).toHaveAttribute('aria-selected', 'false');

    const cleanCard = container.querySelector('[data-worktree-card="feat/clean"]')!;
    const dirtyCard = container.querySelector('[data-worktree-card="feat/dirty"]')!;
    const cleanButton = screen.getByText('feat/clean').closest('button')!;
    const dirtyButton = screen.getByText('feat/dirty').closest('button')!;
    expect(cleanButton).toBeDisabled();
    expect(cleanCard.className).toContain('border-l-2');
    expect(cleanCard.className).toContain('border-l-[var(--color-accent)]');
    expect(cleanCard.className).toContain('bg-[var(--color-bg-elevated)]');
    expect(screen.getByTestId('worktree-color-feat/clean')).toHaveStyle({ backgroundColor: '#818cf8' });
    expect(dirtyButton).not.toBeDisabled();
    expect(dirtyCard.className).toContain('border-l-[3px]');
    expect(dirtyCard.className).toContain('border-l-[var(--color-warning)]');
    expect(screen.getByText('3')).toBeInTheDocument();
    expect(screen.getByText('mobile.runningTerminals(2)')).toBeInTheDocument();
    expect(screen.queryByText('feat/old')).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole('tab', { name: /mobile\.archivedCount\(1\)/ }));
    const archivedButton = screen.getByText('feat/old').closest('button')!;
    expect(archivedButton).not.toBeDisabled();
    fireEvent.click(archivedButton);
    expect(onSelectWorktree).toHaveBeenCalledWith(archivedItem);
  });

  it('filters worktrees by name or branch and clears search', () => {
    const wtAlpha = makeWorktree({
      name: 'wt-alpha',
      display_name: 'Feature Payments',
      path: '/ws/wt-alpha',
      projects: [{ ...makeWorktree().projects[0], name: 'billing', current_branch: 'pay/v2' }],
    });
    const wtBeta = makeWorktree({
      name: 'wt-beta',
      display_name: 'Bugfix Auth',
      path: '/ws/wt-beta',
      projects: [{ ...makeWorktree().projects[0], name: 'auth', current_branch: 'fix/oauth' }],
    });

    render(
      <MobileWorktreeList
        currentWorkspace={{ name: 'ws', path: '/ws' }}
        worktrees={[wtAlpha, wtBeta]}
        mainWorkspace={null}
        selectedWorktree={null}
        onSelectWorktree={vi.fn()}
        onRefresh={vi.fn()}
      />,
    );

    const searchInput = screen.getByLabelText('mobile.searchWorktrees');
    fireEvent.change(searchInput, { target: { value: 'fix/oauth' } });
    expect(screen.queryByText('Feature Payments')).not.toBeInTheDocument();
    expect(screen.getByText('Bugfix Auth')).toBeInTheDocument();

    fireEvent.change(searchInput, { target: { value: 'nonexistent-branch' } });
    expect(screen.getByText('sidebar.noWorktreesFound')).toBeInTheDocument();

    const clearButtons = screen.getAllByRole('button', { name: 'common.clear' });
    expect(clearButtons.length).toBe(2);
    fireEvent.click(clearButtons[1]);
    expect(screen.getByText('Feature Payments')).toBeInTheDocument();
    expect(screen.getByText('Bugfix Auth')).toBeInTheDocument();
  });

  it('supports workspace switcher dropdown and 1-tap quick terminal button without selecting card twice', () => {
    const wt = makeWorktree({
      name: 'feat/quick',
      path: '/ws/feat-quick',
      projects: [{ ...makeWorktree().projects[0], path: '/ws/feat-quick/projects/api' }],
    });
    const onSelectWorktree = vi.fn();
    const onSwitchWorkspace = vi.fn();
    const onQuickOpenTerminal = vi.fn();

    render(
      <MobileWorktreeList
        workspaces={[
          { name: 'alpha', path: '/ws/alpha' },
          { name: 'beta', path: '/ws/beta' },
        ]}
        currentWorkspace={{ name: 'alpha', path: '/ws/alpha' }}
        worktrees={[wt]}
        mainWorkspace={null}
        selectedWorktree={null}
        onSelectWorktree={onSelectWorktree}
        onSwitchWorkspace={onSwitchWorkspace}
        onRefresh={vi.fn()}
        onQuickOpenTerminal={onQuickOpenTerminal}
      />,
    );

    fireEvent.click(screen.getByRole('button', { name: 'sidebar.workspaceSelector' }));
    fireEvent.click(screen.getByText('beta'));
    expect(onSwitchWorkspace).toHaveBeenCalledWith('/ws/beta');

    fireEvent.click(screen.getByRole('button', { name: 'mobile.openTerminal feat/quick' }));
    expect(onQuickOpenTerminal).toHaveBeenCalledWith(wt, '/ws/feat-quick/projects/api');
    expect(onSelectWorktree).not.toHaveBeenCalled();

    fireEvent.click(screen.getByText('feat/quick'));
    expect(onSelectWorktree).toHaveBeenCalledWith(wt);
  });

  it('renders active and archived empty states and triggers header actions', () => {
    const onRefresh = vi.fn();
    const onOpenCreateModal = vi.fn();

    render(
      <MobileWorktreeList
        workspaces={[{ name: 'alpha', path: '/ws/alpha' }]}
        currentWorkspace={{ name: 'alpha', path: '/ws/alpha' }}
        worktrees={[]}
        mainWorkspace={{ path: '/ws/alpha', name: 'alpha', projects: [] }}
        selectedWorktree={null}
        onSelectWorktree={vi.fn()}
        onRefresh={onRefresh}
        shareActive={true}
        onOpenCreateModal={onOpenCreateModal}
      />,
    );

    expect(screen.getByText('mobile.sharing')).toBeInTheDocument();
    expect(screen.getByText('sidebar.noWorktrees')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'sidebar.refreshWorktrees' }));
    expect(onRefresh).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole('button', { name: 'sidebar.createWorktree' }));
    expect(onOpenCreateModal).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole('button', { name: 'sidebar.newWorktree' }));
    expect(onOpenCreateModal).toHaveBeenCalledTimes(2);

    fireEvent.click(screen.getByRole('button', { name: 'settings.activeTheme' }));
    fireEvent.click(screen.getByText('themes.dracula'));
    expect(document.documentElement.getAttribute('data-theme')).toBe('dracula');

    fireEvent.click(screen.getByRole('tab', { name: /mobile\.archivedCount\(0\)/ }));
    expect(screen.getByText('mobile.noArchivedWorktrees')).toBeInTheDocument();
  });
});
