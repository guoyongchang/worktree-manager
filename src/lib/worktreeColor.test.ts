import { describe, expect, it } from 'vitest';
import {
  collapsedMarkClass,
  collapsedMarkStyle,
  normalizeWorktreeColor,
  worktreeIconClass,
  worktreeIconStyle,
  worktreeMarkHex,
} from './worktreeColor';

describe('worktree colors', () => {
  it('keeps named marks and expands hex', () => {
    expect(normalizeWorktreeColor(' navy ')).toBeNull();
    expect(normalizeWorktreeColor('blue')).toBe('blue');
    expect(worktreeMarkHex('blue')).toBe('#818cf8');
    expect(normalizeWorktreeColor('#4CAF50')).toBe('#4caf50');
    expect(normalizeWorktreeColor('#abc')).toBe('#aabbcc');
    expect(normalizeWorktreeColor('nope')).toBeNull();
    expect(worktreeMarkHex(null)).toBeNull();
  });

  it('uses tailwind classes for named marks and inline color for hex', () => {
    expect(worktreeIconClass('red')).toBe('text-red-400');
    expect(worktreeIconStyle('red')).toBeUndefined();
    expect(worktreeIconClass('#4caf50')).toBeNull();
    expect(worktreeIconStyle('#4caf50')).toEqual({ color: '#4caf50' });
    expect(collapsedMarkClass('green', true)).toContain('ring-emerald-400');
    expect(collapsedMarkStyle('green', true)).toBeUndefined();
    expect(collapsedMarkStyle('#ff00aa', true)?.color).toBe('#ff00aa');
    expect(collapsedMarkStyle('#ff00aa', false)?.boxShadow).toBeUndefined();
  });
});
