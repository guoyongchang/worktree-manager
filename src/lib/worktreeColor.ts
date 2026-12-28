export const NAMED_WORKTREE_COLORS = ['red', 'orange', 'yellow', 'green', 'blue', 'purple'] as const;

export type NamedWorktreeColor = (typeof NAMED_WORKTREE_COLORS)[number];

const NAMED_WORKTREE_COLOR_HEX: Record<NamedWorktreeColor, string> = {
  red: '#f87171',
  orange: '#fb923c',
  yellow: '#facc15',
  green: '#34d399',
  blue: '#818cf8',
  purple: '#c084fc',
};

const HEX_COLOR = /^#(?:[0-9a-fA-F]{3}|[0-9a-fA-F]{6})$/;

export function isHexColor(value: string): boolean {
  return HEX_COLOR.test(value);
}

function expandHex(raw: string): string {
  const body = raw.slice(1);
  if (body.length === 3) {
    return `#${body[0]}${body[0]}${body[1]}${body[1]}${body[2]}${body[2]}`.toLowerCase();
  }
  return `#${body.toLowerCase()}`;
}

export function normalizeWorktreeColor(value: string | null | undefined): string | null {
  if (!value) return null;
  const trimmed = value.trim();
  if ((NAMED_WORKTREE_COLORS as readonly string[]).includes(trimmed)) return trimmed;
  if (isHexColor(trimmed)) return expandHex(trimmed);
  return null;
}

/** CSS color for a stored mark. Named colors keep their existing swatch hex. */
export function worktreeMarkHex(value: string | null | undefined): string | null {
  const normalized = normalizeWorktreeColor(value);
  if (!normalized) return null;
  if ((NAMED_WORKTREE_COLORS as readonly string[]).includes(normalized)) {
    return NAMED_WORKTREE_COLOR_HEX[normalized as NamedWorktreeColor];
  }
  return normalized;
}

export function worktreeIconClass(color: string | null | undefined): string | null {
  switch (color) {
    case 'red': return 'text-red-400';
    case 'orange': return 'text-orange-400';
    case 'yellow': return 'text-yellow-400';
    case 'green': return 'text-emerald-400';
    case 'blue': return 'text-[var(--color-accent)]';
    case 'purple': return 'text-purple-400';
    default: return null;
  }
}

export function worktreeIconStyle(color: string | null | undefined): { color: string } | undefined {
  if (worktreeIconClass(color)) return undefined;
  const hex = worktreeMarkHex(color);
  return hex ? { color: hex } : undefined;
}

export function collapsedMarkClass(color: string | null | undefined, selected: boolean): string | null {
  switch (color) {
    case 'red':
      return selected
        ? 'bg-red-500/20 text-red-400 ring-1 ring-red-400'
        : 'bg-red-500/10 text-red-400 hover:bg-red-500/20';
    case 'orange':
      return selected
        ? 'bg-orange-500/20 text-orange-400 ring-1 ring-orange-400'
        : 'bg-orange-500/10 text-orange-400 hover:bg-orange-500/20';
    case 'yellow':
      return selected
        ? 'bg-yellow-500/20 text-yellow-400 ring-1 ring-yellow-400'
        : 'bg-yellow-500/10 text-yellow-400 hover:bg-yellow-500/20';
    case 'green':
      return selected
        ? 'bg-emerald-500/20 text-emerald-400 ring-1 ring-emerald-400'
        : 'bg-emerald-500/10 text-emerald-400 hover:bg-emerald-500/20';
    case 'blue':
      return selected
        ? 'bg-[var(--color-accent)]/20 text-[var(--color-accent)] ring-1 ring-[var(--color-accent)]'
        : 'bg-[var(--color-bg-elevated)] text-[var(--color-accent)] hover:bg-[var(--color-accent)]/10';
    case 'purple':
      return selected
        ? 'bg-purple-500/20 text-purple-400 ring-1 ring-purple-400'
        : 'bg-purple-500/10 text-purple-400 hover:bg-purple-500/20';
    default:
      return null;
  }
}

export function collapsedMarkStyle(
  color: string | null | undefined,
  selected: boolean,
): { color: string; backgroundColor: string; boxShadow?: string } | undefined {
  if (collapsedMarkClass(color, selected)) return undefined;
  const hex = worktreeMarkHex(color);
  if (!hex) return undefined;
  return {
    color: hex,
    backgroundColor: `color-mix(in srgb, ${hex} ${selected ? 22 : 12}%, transparent)`,
    boxShadow: selected ? `inset 0 0 0 1px ${hex}` : undefined,
  };
}
