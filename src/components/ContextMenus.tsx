import { type FC, type ReactNode, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { useTranslation } from 'react-i18next';
import { ArchiveIcon, EditorIcon, TerminalAppIcon } from './Icons';
import { isTauri } from '@/lib/backend';
import { ColorSwatchPicker } from './ColorSwatchPicker';

interface ContextMenuProps {
  x: number;
  y: number;
  onClose: () => void;
  onArchive: () => void;
  currentColor?: string | null;
  onSetColor?: (color: string | null) => void;
}

function useClampedMenuPosition(x: number, y: number, layoutKey: string) {
  const menuRef = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState({ left: x, top: y });
  useLayoutEffect(() => {
    const el = menuRef.current;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    setPos({
      left: Math.max(8, Math.min(x, window.innerWidth - rect.width - 8)),
      top: Math.max(8, Math.min(y, window.innerHeight - rect.height - 8)),
    });
  }, [x, y, layoutKey]);
  return { menuRef, pos };
}

export const WorktreeContextMenu: FC<ContextMenuProps> = ({
  x,
  y,
  onClose,
  onArchive,
  currentColor,
  onSetColor,
}) => {
  const { t } = useTranslation();
  const { menuRef, pos } = useClampedMenuPosition(x, y, currentColor ?? '');
  return (
    <div
      className="fixed inset-0 z-50"
      onClick={onClose}
    >
      <div
        ref={menuRef}
        className="absolute bg-[var(--color-bg-surface)] border border-[var(--color-border)] rounded-lg shadow-lg py-1 min-w-[180px] max-w-[calc(100vw-16px)]"
        style={{ left: pos.left, top: pos.top }}
        onClick={(e) => e.stopPropagation()}
      >
        {onSetColor && (
          <div className="px-3 py-1.5">
            <div className="text-[10px] text-[var(--color-text-muted)] mb-1.5 uppercase tracking-wider">{t('contextMenu.setColor', '标记颜色')}</div>
            <ColorSwatchPicker
              value={currentColor}
              onSelect={(color) => { onSetColor(color); onClose(); }}
              onInput={(color) => onSetColor(color)}
              onClear={() => { onSetColor(null); onClose(); }}
              clearLabel={t('contextMenu.removeColor', '清除')}
              customLabel={t('contextMenu.customColor', '自定义颜色')}
            />
          </div>
        )}
        {isTauri() && (
          <>
            <div className="border-t border-[var(--color-border)] my-1" />
            <button
              onClick={onArchive}
              className="w-full px-3 py-1.5 max-sm:py-2.5 text-left text-sm text-[var(--color-text-primary)] hover:bg-[var(--color-bg-elevated)] flex items-center gap-2 transition-colors"
            >
              <ArchiveIcon className="w-4 h-4" />
              {t('contextMenu.archive')}
            </button>
          </>
        )}
      </div>
    </div>
  );
};

interface TerminalTabContextMenuProps {
  x: number;
  y: number;
  onClose: () => void;
  onDuplicate: (name: string) => void;
  onRename: (name: string) => void;
  onCloseTab: () => void;
  onCloseOtherTabs: () => void;
  onCloseAllTabs: () => void;
  defaultDuplicateName: string;
  currentName: string;
}

export const TerminalTabContextMenu: FC<TerminalTabContextMenuProps> = ({
  x,
  y,
  onClose,
  onDuplicate,
  onRename,
  onCloseTab,
  onCloseOtherTabs,
  onCloseAllTabs,
  defaultDuplicateName,
  currentName,
}) => {
  const { t } = useTranslation();
  const [mode, setMode] = useState<'menu' | 'duplicate' | 'rename'>('menu');
  const [draft, setDraft] = useState('');
  const inputRef = useRef<HTMLInputElement>(null);
  const { menuRef, pos } = useClampedMenuPosition(x, y, mode);

  useEffect(() => {
    if (mode === 'menu') return;
    inputRef.current?.focus();
    inputRef.current?.select();
  }, [mode]);

  const openName = (next: 'duplicate' | 'rename') => {
    setMode(next);
    setDraft(next === 'duplicate' ? defaultDuplicateName : currentName);
  };

  const submit = () => {
    const name = draft.trim();
    if (!name) return;
    if (mode === 'duplicate') onDuplicate(name);
    if (mode === 'rename') onRename(name);
    onClose();
  };

  return (
    <div
      className="fixed inset-0 z-50"
      onClick={onClose}
    >
      <div
        ref={menuRef}
        className="absolute bg-[var(--color-bg-surface)] border border-[var(--color-border)] rounded-lg shadow-lg py-1 min-w-[180px] max-w-[calc(100vw-16px)]"
        style={{ left: pos.left, top: pos.top }}
        onClick={(e) => e.stopPropagation()}
      >
        {mode === 'menu' ? (
          <>
            <button
              onClick={() => openName('duplicate')}
              className="w-full px-3 py-1.5 max-sm:py-2.5 text-left text-sm text-[var(--color-text-primary)] hover:bg-[var(--color-bg-elevated)] flex items-center gap-2 transition-colors"
            >
              <svg className="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={1.5} d="M8 16H6a2 2 0 01-2-2V6a2 2 0 012-2h8a2 2 0 012 2v2m-6 12h8a2 2 0 002-2v-8a2 2 0 00-2-2h-8a2 2 0 00-2 2v8a2 2 0 002 2z" />
              </svg>
              {t('contextMenu.duplicateTerminal')}
            </button>
            <button
              onClick={() => openName('rename')}
              className="w-full px-3 py-1.5 max-sm:py-2.5 text-left text-sm text-[var(--color-text-primary)] hover:bg-[var(--color-bg-elevated)] flex items-center gap-2 transition-colors"
            >
              <svg className="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={1.5} d="M11 5H6a2 2 0 00-2 2v11a2 2 0 002 2h11a2 2 0 002-2v-5m-1.414-9.414a2 2 0 112.828 2.828L11.828 15H9v-2.828l8.586-8.586z" />
              </svg>
              {t('contextMenu.renameTab')}
            </button>
            <div className="border-t border-[var(--color-border)] my-1" />
            <button
              onClick={onCloseTab}
              className="w-full px-3 py-1.5 max-sm:py-2.5 text-left text-sm text-[var(--color-text-primary)] hover:bg-[var(--color-bg-elevated)] flex items-center gap-2 transition-colors"
            >
              <svg className="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={1.5} d="M6 18L18 6M6 6l12 12" />
              </svg>
              {t('contextMenu.closeTab')}
            </button>
            <button
              onClick={onCloseOtherTabs}
              className="w-full px-3 py-1.5 max-sm:py-2.5 text-left text-sm text-[var(--color-text-primary)] hover:bg-[var(--color-bg-elevated)] flex items-center gap-2 transition-colors"
            >
              <svg className="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={1.5} d="M9 9V4.5M9 9H4.5M9 9L3.75 3.75M9 15v4.5M9 15H4.5M9 15l-5.25 5.25M15 9h4.5M15 9V4.5M15 9l5.25-5.25M15 15h4.5M15 15v4.5m0-4.5l5.25 5.25" />
              </svg>
              {t('contextMenu.closeOtherTabs')}
            </button>
            <button
              onClick={onCloseAllTabs}
              className="w-full px-3 py-1.5 max-sm:py-2.5 text-left text-sm text-[var(--color-text-primary)] hover:bg-[var(--color-bg-elevated)] flex items-center gap-2 transition-colors"
            >
              <svg className="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={1.5} d="M6 18L18 6M6 6l12 12" />
              </svg>
              {t('contextMenu.closeAllTabs')}
            </button>
          </>
        ) : (
          <form
            className="px-3 py-2 space-y-2"
            onSubmit={(e) => { e.preventDefault(); submit(); }}
          >
            <label className="block text-[10px] text-[var(--color-text-muted)] uppercase tracking-wider">
              {t('contextMenu.tabName')}
            </label>
            <input
              ref={inputRef}
              value={draft}
              onChange={(e) => setDraft(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Escape') {
                  e.preventDefault();
                  e.stopPropagation();
                  setMode('menu');
                }
              }}
              className="w-full rounded-md border border-[var(--color-border)] bg-[var(--color-bg-base)] px-2 py-1 text-base sm:text-xs text-[var(--color-text-primary)] outline-none focus:border-[var(--color-accent)]"
              aria-label={t('contextMenu.tabName')}
            />
            <div className="flex justify-end gap-2">
              <button
                type="button"
                onClick={() => setMode('menu')}
                className="px-2 py-1 text-xs text-[var(--color-text-secondary)] hover:text-[var(--color-text-primary)]"
              >
                {t('common.cancel')}
              </button>
              <button
                type="submit"
                disabled={!draft.trim()}
                className="px-2 py-1 text-xs rounded-md bg-[var(--color-accent)] text-[var(--color-accent-fg)] disabled:opacity-40"
              >
                {t('common.confirm')}
              </button>
            </div>
          </form>
        )}
      </div>
    </div>
  );
};


// Shared popover used by both IDE and Terminal pickers
interface AppPickerPopoverProps {
  anchorRect: DOMRect;
  items: Array<{ id: string; name: string }>;
  onSelect: (id: string) => void;
  onClose: () => void;
  renderIcon: (id: string) => ReactNode;
}

const AppPickerPopover: FC<AppPickerPopoverProps> = ({ anchorRect, items, onSelect, onClose, renderIcon }) => {
  const menuRef = useRef<HTMLDivElement>(null);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;

  // 3 cols × 32px icon + 2 gaps × 4px + 8px padding ≈ 112px
  const popoverWidth = 116;
  const rows = Math.ceil(items.length / 3);
  const popoverHeight = rows * 36 + 8;
  // Right-align: popover's right edge = button's right edge
  const left = Math.max(8, Math.min(anchorRect.right - popoverWidth, window.innerWidth - popoverWidth - 8));
  const spaceBelow = window.innerHeight - anchorRect.bottom;
  const rawTop = spaceBelow >= popoverHeight + 8 ? anchorRect.bottom + 4 : anchorRect.top - popoverHeight - 4;
  const top = Math.max(8, Math.min(rawTop, window.innerHeight - popoverHeight - 8));

  useEffect(() => {
    let removeListener: (() => void) | undefined;
    const timer = setTimeout(() => {
      const handle = (e: MouseEvent) => {
        if (menuRef.current && !menuRef.current.contains(e.target as Node)) {
          onCloseRef.current();
        }
      };
      document.addEventListener('mousedown', handle, true);
      removeListener = () => document.removeEventListener('mousedown', handle, true);
    }, 0);
    return () => {
      clearTimeout(timer);
      removeListener?.();
    };
  }, []);

  return createPortal(
    <div
      ref={menuRef}
      className="fixed z-[9999] grid grid-cols-3 gap-1 p-1 bg-[var(--color-bg-surface)] border border-[var(--color-border)] rounded-lg shadow-lg"
      style={{ left, top }}
      onContextMenu={(e) => e.preventDefault()}
    >
      {items.map((item) => (
        <button
          key={item.id}
          title={item.name}
          onClick={() => { onSelect(item.id); onCloseRef.current(); }}
          className="p-1.5 rounded text-[var(--color-text-secondary)] hover:text-[var(--color-text-primary)] hover:bg-[var(--color-bg-elevated)] transition-colors"
        >
          {renderIcon(item.id)}
        </button>
      ))}
    </div>,
    document.body,
  );
};

interface IdePickerContextMenuProps {
  anchorRect: DOMRect;
  editors: Array<{ id: string; name: string }>;
  onSelect: (editorId: string) => void;
  onClose: () => void;
}

export const IdePickerContextMenu: FC<IdePickerContextMenuProps> = ({ anchorRect, editors, onSelect, onClose }) => (
  <AppPickerPopover
    anchorRect={anchorRect}
    items={editors}
    onSelect={onSelect}
    onClose={onClose}
    renderIcon={(id) => <EditorIcon editorId={id} className="w-5 h-5" />}
  />
);

interface TerminalPickerPopoverProps {
  anchorRect: DOMRect;
  terminals: Array<{ id: string; name: string }>;
  onSelect: (terminalId: string) => void;
  onClose: () => void;
}

export const TerminalPickerPopover: FC<TerminalPickerPopoverProps> = ({ anchorRect, terminals, onSelect, onClose }) => (
  <AppPickerPopover
    anchorRect={anchorRect}
    items={terminals}
    onSelect={onSelect}
    onClose={onClose}
    renderIcon={(id) => <TerminalAppIcon terminalId={id} className="w-5 h-5" />}
  />
);
