import { describe, expect, it } from 'vitest';
import {
  applyTabOrder,
  defaultDuplicateName,
  nextDuplicateSuffix,
  parseTabUi,
  reorderPaths,
} from './terminalTabs';

describe('terminal tab order', () => {
  it('builds the same default duplicate name the tab bar used to show', () => {
    expect(nextDuplicateSuffix('/wt', ['/wt', '/wt#2'])).toBe(3);
    expect(defaultDuplicateName('工作区', 3)).toBe('工作区-3');
  });

  it('orders known tabs and appends new ones in their original order', () => {
    const tabs = [
      { path: 'root', name: '工作区' },
      { path: 'app', name: 'app' },
      { path: 'api', name: 'api' },
    ];
    expect(applyTabOrder(tabs, ['api', 'root']).map((tab) => tab.path)).toEqual(['api', 'root', 'app']);
    expect(applyTabOrder(tabs, []).map((tab) => tab.path)).toEqual(['root', 'app', 'api']);
  });

  it('moves a dragged tab in front of the drop target', () => {
    expect(reorderPaths(['a', 'b', 'c'], 'c', 'a')).toEqual(['c', 'a', 'b']);
    expect(reorderPaths(['a', 'b', 'c'], 'a', 'a')).toEqual(['a', 'b', 'c']);
    expect(reorderPaths(['a', 'b'], 'missing', 'a')).toEqual(['a', 'b']);
  });

  it('drops malformed saved tab ui instead of throwing', () => {
    expect(parseTabUi('not-json')).toEqual({ order: [], labels: {} });
    expect(parseTabUi(JSON.stringify({
      order: ['ok', 1, ''],
      labels: { kept: ' 自定义 ', blank: '  ', bad: 2 },
    }))).toEqual({
      order: ['ok'],
      labels: { kept: ' 自定义 ' },
    });
  });
});
