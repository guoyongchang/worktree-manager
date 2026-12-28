export interface TabUiState {
  order: string[];
  labels: Record<string, string>;
}

const STORAGE_PREFIX = 'wtm.terminalTabs.';

export function tabUiStorageKey(workspaceRoot: string): string {
  return `${STORAGE_PREFIX}${encodeURIComponent(workspaceRoot)}`;
}

export function emptyTabUi(): TabUiState {
  return { order: [], labels: {} };
}

export function parseTabUi(raw: string | null): TabUiState {
  if (!raw) return emptyTabUi();
  try {
    const parsed = JSON.parse(raw) as Partial<TabUiState>;
    const order = Array.isArray(parsed.order)
      ? parsed.order.filter((path): path is string => typeof path === 'string' && path.length > 0)
      : [];
    const labels: Record<string, string> = {};
    if (parsed.labels && typeof parsed.labels === 'object') {
      for (const [path, label] of Object.entries(parsed.labels)) {
        if (typeof label === 'string' && label.trim()) labels[path] = label;
      }
    }
    return { order, labels };
  } catch {
    return emptyTabUi();
  }
}

export function loadTabUi(workspaceRoot: string): TabUiState {
  if (!workspaceRoot || typeof localStorage === 'undefined') return emptyTabUi();
  try {
    return parseTabUi(localStorage.getItem(tabUiStorageKey(workspaceRoot)));
  } catch {
    return emptyTabUi();
  }
}

export function saveTabUi(workspaceRoot: string, state: TabUiState): void {
  if (!workspaceRoot || typeof localStorage === 'undefined') return;
  try {
    localStorage.setItem(tabUiStorageKey(workspaceRoot), JSON.stringify(state));
  } catch {
    // Private mode or quota: order stays in memory for this session.
  }
}

export function nextDuplicateSuffix(basePath: string, existing: Iterable<string>): number {
  const taken = new Set(existing);
  let suffix = 2;
  while (taken.has(`${basePath}#${suffix}`)) suffix += 1;
  return suffix;
}

export function defaultDuplicateName(baseName: string, suffix: number): string {
  return `${baseName}-${suffix}`;
}

export function applyTabOrder<T extends { path: string }>(tabs: T[], order: string[]): T[] {
  if (order.length === 0) return tabs;
  const rank = new Map(order.map((path, index) => [path, index]));
  return tabs
    .map((tab, index) => ({ tab, index, rank: rank.get(tab.path) ?? Number.MAX_SAFE_INTEGER }))
    .sort((a, b) => (a.rank - b.rank) || (a.index - b.index))
    .map((entry) => entry.tab);
}

export function reorderPaths(paths: string[], from: string, to: string): string[] {
  if (!from || from === to || !paths.includes(from) || !paths.includes(to)) return paths;
  const next = paths.filter((path) => path !== from);
  const index = next.indexOf(to);
  if (index < 0) return paths;
  next.splice(index, 0, from);
  return next;
}
