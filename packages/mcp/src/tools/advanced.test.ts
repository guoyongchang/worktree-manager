import { test } from 'node:test';
import assert from 'node:assert/strict';
import { buildAdvancedHandlers } from './advanced.js';
import type { Transport } from '../transport/config.js';
import type { BranchDiffStats } from '../types.js';

interface MockProject {
  name: string;
  path: string;
  current_branch: string;
  base_branch: string;
  test_branch: string;
  has_uncommitted?: boolean;
  uncommitted_count?: number;
}

function createMockTransport(opts: {
  projects?: MockProject[];
  mainProjects?: MockProject[];
  stats?: BranchDiffStats;
  syncError?: Error;
}) {
  const calls: Array<{ method: string; args: unknown[] }> = [];
  const defaultStats: BranchDiffStats = opts.stats ?? {
    ahead: 2,
    behind: 0,
    changed_files: 0,
    unpushed_commits: 1,
    ahead_of_test: 2,
  };

  const transport: Transport = {
    getMode: () => 'http',
    isAvailable: async () => true,
    listWorkspaces: async () => [],
    getCurrentWorkspace: async () => null,
    switchWorkspace: async (path) => {
      calls.push({ method: 'switchWorkspace', args: [path] });
      return { ok: true };
    },
    listWorktrees: async (includeArchived) => {
      calls.push({ method: 'listWorktrees', args: [includeArchived] });
      return [{ name: 'feat-req', projects: opts.projects ?? [] }];
    },
    getMainWorkspaceStatus: async () => {
      calls.push({ method: 'getMainWorkspaceStatus', args: [] });
      return { projects: opts.mainProjects ?? [] };
    },
    checkWorktreeStatus: async () => ({}),
    createWorktree: async () => ({}),
    archiveWorktree: async () => ({}),
    deleteArchivedWorktree: async () => ({}),
    getBranchDiffStats: async (projectPath, baseBranch, testBranch) => {
      calls.push({ method: 'getBranchDiffStats', args: [projectPath, baseBranch, testBranch] });
      return defaultStats;
    },
    getChangedFiles: async () => [],
    getRemoteBranches: async () => [],
    commitAll: async (...args) => {
      calls.push({ method: 'commitAll', args });
      return {};
    },
    pushToRemote: async (...args) => {
      calls.push({ method: 'pushToRemote', args });
      return {};
    },
    switchBranch: async (projectPath, branchName) => {
      calls.push({ method: 'switchBranch', args: [projectPath, branchName] });
      return { ok: true };
    },
    fetchProjectRemote: async (projectPath) => {
      calls.push({ method: 'fetchProjectRemote', args: [projectPath] });
      return 'fetched';
    },
    pullCurrentBranch: async () => 'pulled',
    syncWithBase: async (projectPath, baseBranch) => {
      calls.push({ method: 'syncWithBase', args: [projectPath, baseBranch] });
      if (opts.syncError) throw opts.syncError;
      return `Successfully synced with ${baseBranch}`;
    },
    mergeToTest: async (projectPath, testBranch) => {
      calls.push({ method: 'mergeToTest', args: [projectPath, testBranch] });
      return `merged to ${testBranch}`;
    },
    mergeToBase: async (projectPath, baseBranch) => {
      calls.push({ method: 'mergeToBase', args: [projectPath, baseBranch] });
      return `merged to ${baseBranch}`;
    },
    requestConfirm: async (intent) => {
      calls.push({ method: 'requestConfirm', args: [intent] });
      return 'approval-token';
    },
    createWorkspace: async () => ({}),
    removeWorkspace: async () => ({}),
    restoreWorktree: async () => ({}),
    deployToMain: async (name) => {
      calls.push({ method: 'deployToMain', args: [name] });
      return { ok: true };
    },
  };

  return { transport, calls };
}

function getResultText(result: { content: Array<{ type: string; text?: string }> }): string {
  const first = result.content[0];
  return first && 'text' in first && typeof first.text === 'string' ? first.text : '';
}

test('merge_to_test checks branch, confirms, syncs base, fetches remote, and merges', async () => {
  const projectPath = '/ws/worktrees/feat-1/projects/api';
  const { transport, calls } = createMockTransport({
    projects: [
      {
        name: 'api',
        path: projectPath,
        current_branch: 'feat/req-1',
        base_branch: 'uat',
        test_branch: 'test',
        has_uncommitted: false,
      },
    ],
  });
  const handlers = buildAdvancedHandlers(transport);

  const res = await handlers.merge_to_test({
    project_path: projectPath,
    base_branch: 'uat',
    test_branch: 'test',
  });

  assert.equal(res.isError, undefined);
  assert.deepEqual(
    calls.map((c) => c.method),
    [
      'listWorktrees',
      'getMainWorkspaceStatus',
      'requestConfirm',
      'syncWithBase',
      'fetchProjectRemote',
      'getBranchDiffStats',
      'mergeToTest',
    ]
  );
  assert.deepEqual(calls[2].args[0], {
    intent: 'merge',
    project_path: projectPath,
    sync_base_branch: 'uat',
    target_branch: 'test',
    target_kind: 'test',
  });
  assert.deepEqual(calls[3].args, [projectPath, 'uat']);
  assert.deepEqual(calls[6].args, [projectPath, 'test']);
  assert.equal(calls.filter((c) => c.method === 'requestConfirm').length, 1);
  const body = JSON.parse(getResultText(res));
  assert.equal(body.checked_branch, 'feat/req-1');
  assert.equal(body.synced_base, 'uat');
});

test('merge_to_test blocks protected branch before syncing base', async () => {
  const projectPath = '/ws/projects/api';
  const { transport, calls } = createMockTransport({
    mainProjects: [
      {
        name: 'api',
        path: projectPath,
        current_branch: 'uat',
        base_branch: 'uat',
        test_branch: 'test',
        has_uncommitted: false,
      },
    ],
  });
  const handlers = buildAdvancedHandlers(transport);

  const res = await handlers.merge_to_test({
    project_path: projectPath,
    base_branch: 'uat',
    test_branch: 'test',
  });

  assert.equal(res.isError, true);
  assert.match(getResultText(res), /受保护分支/);
  assert.equal(calls.some((c) => c.method === 'syncWithBase'), false);
  assert.equal(calls.some((c) => c.method === 'mergeToTest'), false);
});

test('merge_to_test blocks dirty worktree before syncing base', async () => {
  const projectPath = '/ws/worktrees/feat-1/projects/api';
  const { transport, calls } = createMockTransport({
    projects: [
      {
        name: 'api',
        path: projectPath,
        current_branch: 'feat/req-1',
        base_branch: 'uat',
        test_branch: 'test',
        has_uncommitted: true,
        uncommitted_count: 3,
      },
    ],
  });
  const handlers = buildAdvancedHandlers(transport);

  const res = await handlers.merge_to_test({
    project_path: projectPath,
    base_branch: 'uat',
    test_branch: 'test',
  });

  assert.equal(res.isError, true);
  assert.match(getResultText(res), /未提交变更/);
  assert.equal(calls.some((c) => c.method === 'syncWithBase'), false);
  assert.equal(calls.some((c) => c.method === 'mergeToTest'), false);
});

test('merge_to_test aborts merge when syncWithBase fails', async () => {
  const projectPath = '/ws/worktrees/feat-1/projects/api';
  const { transport, calls } = createMockTransport({
    projects: [
      {
        name: 'api',
        path: projectPath,
        current_branch: 'feat/req-1',
        base_branch: 'uat',
        test_branch: 'test',
        has_uncommitted: false,
      },
    ],
    syncError: new Error('Git merge failed: CONFLICT in src/app.ts'),
  });
  const handlers = buildAdvancedHandlers(transport);

  const res = await handlers.merge_to_test({
    project_path: projectPath,
    base_branch: 'uat',
    test_branch: 'test',
  });

  assert.equal(res.isError, true);
  assert.match(getResultText(res), /合并前同步基线分支「uat」失败/);
  assert.match(getResultText(res), /CONFLICT/);
  assert.equal(calls.some((c) => c.method === 'mergeToTest'), false);
});

test('merge_to_uat checks branch, confirms once, syncs project base, enforces gate, and merges', async () => {
  const projectPath = '/ws/worktrees/feat-1/projects/api';
  const { transport, calls } = createMockTransport({
    projects: [
      {
        name: 'api',
        path: projectPath,
        current_branch: 'feat/req-1',
        base_branch: 'uat',
        test_branch: 'test',
        has_uncommitted: false,
      },
    ],
  });
  const handlers = buildAdvancedHandlers(transport);

  const res = await handlers.merge_to_uat({ project_path: projectPath });

  assert.equal(res.isError, undefined);
  assert.deepEqual(
    calls.map((c) => c.method),
    [
      'listWorktrees',
      'getMainWorkspaceStatus',
      'requestConfirm',
      'syncWithBase',
      'getBranchDiffStats',
      'mergeToBase',
    ]
  );
  assert.deepEqual(calls[2].args[0], {
    intent: 'merge',
    project_path: projectPath,
    sync_base_branch: 'uat',
    target_branch: 'uat',
    target_kind: 'uat',
  });
  assert.deepEqual(calls[3].args, [projectPath, 'uat']);
  assert.deepEqual(calls[5].args, [projectPath, 'uat']);
  assert.equal(calls.filter((c) => c.method === 'requestConfirm').length, 1);
});

test('merge_to_base sends structured base merge intent', async () => {
  const projectPath = '/ws/worktrees/feat-1/projects/api';
  const { transport, calls } = createMockTransport({
    projects: [
      {
        name: 'api',
        path: projectPath,
        current_branch: 'feat/req-1',
        base_branch: 'main',
        test_branch: 'test',
        has_uncommitted: false,
      },
    ],
  });
  const handlers = buildAdvancedHandlers(transport);

  const res = await handlers.merge_to_base({
    project_path: projectPath,
    base_branch: 'main',
  });

  assert.equal(res.isError, undefined);
  assert.deepEqual(calls[2].args[0], {
    intent: 'merge',
    project_path: projectPath,
    sync_base_branch: 'main',
    target_branch: 'main',
    target_kind: 'base',
  });
});

test('merge_to_uat fetches remote when project base differs from uat target', async () => {
  const projectPath = '/ws/worktrees/feat-1/projects/bpm';
  const { transport, calls } = createMockTransport({
    projects: [
      {
        name: 'bpm',
        path: projectPath,
        current_branch: 'feat/workflow',
        base_branch: 'main',
        test_branch: 'test',
        has_uncommitted: false,
      },
    ],
  });
  const handlers = buildAdvancedHandlers(transport);

  const res = await handlers.merge_to_uat({ project_path: projectPath });

  assert.equal(res.isError, undefined);
  assert.deepEqual(
    calls.map((c) => c.method),
    [
      'listWorktrees',
      'getMainWorkspaceStatus',
      'requestConfirm',
      'syncWithBase',
      'fetchProjectRemote',
      'getBranchDiffStats',
      'mergeToBase',
    ]
  );
  assert.deepEqual(calls[3].args, [projectPath, 'main']);
  assert.deepEqual(calls[5].args, [projectPath, 'uat', undefined]);
  assert.deepEqual(calls[6].args, [projectPath, 'uat']);
});

test('merge_to_uat blocks when ahead commits exceed max_ahead threshold', async () => {
  const projectPath = '/ws/worktrees/feat-1/projects/api';
  const { transport, calls } = createMockTransport({
    projects: [
      {
        name: 'api',
        path: projectPath,
        current_branch: 'feat/req-1',
        base_branch: 'uat',
        test_branch: 'test',
        has_uncommitted: false,
      },
    ],
    stats: { ahead: 80, behind: 0, changed_files: 0, unpushed_commits: 0, ahead_of_test: 0 },
  });
  const handlers = buildAdvancedHandlers(transport);

  const res = await handlers.merge_to_uat({ project_path: projectPath, max_ahead: 50 });

  assert.equal(res.isError, true);
  assert.match(getResultText(res), /超过阈值 50/);
  assert.equal(calls.some((c) => c.method === 'mergeToBase'), false);
});

test('merge_to_uat blocks merging from test branch even when force:true is passed', async () => {
  const projectPath = '/ws/worktrees/feat-1/projects/api';
  const { transport, calls } = createMockTransport({
    projects: [
      {
        name: 'api',
        path: projectPath,
        current_branch: 'test',
        base_branch: 'uat',
        test_branch: 'test',
        has_uncommitted: false,
      },
    ],
  });
  const handlers = buildAdvancedHandlers(transport);

  const res = await handlers.merge_to_uat({ project_path: projectPath, force: true });

  assert.equal(res.isError, true);
  assert.match(getResultText(res), /受保护分支/);
  assert.equal(calls.some((c) => c.method === 'syncWithBase'), false);
  assert.equal(calls.some((c) => c.method === 'mergeToBase'), false);
});

test('merge_to_uat blocks merging from custom configured test_branch (e.g. sit)', async () => {
  const projectPath = '/ws/worktrees/feat-1/projects/api';
  const { transport, calls } = createMockTransport({
    projects: [
      {
        name: 'api',
        path: projectPath,
        current_branch: 'sit',
        base_branch: 'uat',
        test_branch: 'sit',
        has_uncommitted: false,
      },
    ],
  });
  const handlers = buildAdvancedHandlers(transport);

  const res = await handlers.merge_to_uat({ project_path: projectPath });

  assert.equal(res.isError, true);
  assert.match(getResultText(res), /受保护分支/);
  assert.equal(calls.some((c) => c.method === 'syncWithBase'), false);
  assert.equal(calls.some((c) => c.method === 'mergeToBase'), false);
});

test('merge_to_uat blocks when project path is not found in current workspace', async () => {
  const { transport, calls } = createMockTransport({ projects: [], mainProjects: [] });
  const handlers = buildAdvancedHandlers(transport);

  const res = await handlers.merge_to_uat({ project_path: '/other-ws/projects/api' });

  assert.equal(res.isError, true);
  assert.match(getResultText(res), /无法在当前工作区找到项目路径/);
  assert.equal(calls.some((c) => c.method === 'syncWithBase'), false);
  assert.equal(calls.some((c) => c.method === 'mergeToBase'), false);
});

test('single-step mutations rely on server-side confirmation without duplicate client confirm', async () => {
  const { transport, calls } = createMockTransport({});
  const handlers = buildAdvancedHandlers(transport);

  await handlers.workspace_switch({ path: '/ws/clp' });
  await handlers.deploy_to_main({ worktree_name: 'feat-1' });
  await handlers.git_switch_branch({ project_path: '/ws/clp/projects/api', branch_name: 'feat/x' });

  assert.deepEqual(calls, [
    { method: 'switchWorkspace', args: ['/ws/clp'] },
    { method: 'deployToMain', args: ['feat-1'] },
    { method: 'switchBranch', args: ['/ws/clp/projects/api', 'feat/x'] },
  ]);
});

test('commit_and_push confirms once and reuses the approval token', async () => {
  const { transport, calls } = createMockTransport({});
  const handlers = buildAdvancedHandlers(transport);

  const res = await handlers.commit_and_push({
    project_path: '/ws/projects/api',
    message: 'feat: confirm once',
  });

  assert.equal(res.isError, undefined);
  assert.deepEqual(calls.map((c) => c.method), ['requestConfirm', 'commitAll', 'pushToRemote']);
  assert.deepEqual(calls[0].args[0], {
    intent: 'commit_and_push',
    project_path: '/ws/projects/api',
    message: 'feat: confirm once',
  });
  assert.equal(calls[1].args[5], 'approval-token');
  assert.equal(calls[2].args[1], 'approval-token');
});
