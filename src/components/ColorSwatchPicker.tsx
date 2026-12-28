import { type FC } from 'react';
import { TAG_PRESET_COLORS } from '../constants';
import { worktreeMarkHex } from '../lib/worktreeColor';

function toColorInputValue(value?: string | null): string {
  const hex = worktreeMarkHex(value);
  return hex && /^#[0-9a-fA-F]{6}$/.test(hex) ? hex : '#6366f1';
}

interface ColorSwatchPickerProps {
  value?: string | null;
  onSelect: (color: string) => void;
  onInput?: (color: string) => void;
  onClear?: () => void;
  clearLabel?: string;
  customLabel?: string;
}

export const ColorSwatchPicker: FC<ColorSwatchPickerProps> = ({
  value,
  onSelect,
  onInput,
  onClear,
  clearLabel,
  customLabel,
}) => {
  const current = worktreeMarkHex(value);
  return (
    <div className="grid grid-cols-6 gap-1.5">
      {TAG_PRESET_COLORS.map((color) => {
        const selected = current?.toLowerCase() === color.toLowerCase();
        return (
          <button
            key={color}
            type="button"
            onClick={() => onSelect(color)}
            className={`w-5 h-5 rounded-full border border-black/20 transition-transform ${selected ? 'ring-2 ring-white/70' : 'hover:scale-110'}`}
            style={{ backgroundColor: color }}
            title={color}
            aria-label={color}
          />
        );
      })}
      <label
        className="relative w-5 h-5 rounded-full border border-[var(--color-border)] overflow-hidden cursor-pointer"
        title={customLabel}
      >
        <span
          className="absolute inset-0"
          style={{ background: 'conic-gradient(red, yellow, lime, cyan, blue, magenta, red)' }}
        />
        <input
          type="color"
          value={toColorInputValue(value)}
          onChange={(e) => (onInput ?? onSelect)(e.target.value)}
          className="absolute inset-0 opacity-0 cursor-pointer"
          aria-label={customLabel || 'custom color'}
        />
      </label>
      {onClear && value && (
        <button
          type="button"
          onClick={onClear}
          className="w-5 h-5 rounded-full border border-[var(--color-border)] flex items-center justify-center text-[var(--color-text-muted)] hover:text-[var(--color-text-primary)] hover:bg-[var(--color-bg-elevated)] transition-colors"
          title={clearLabel}
          aria-label={clearLabel}
        >
          <svg className="w-3 h-3" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M6 18L18 6M6 6l12 12" />
          </svg>
        </button>
      )}
    </div>
  );
};
