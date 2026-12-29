import {
  useState,
  useEffect,
  useRef,
  useCallback,
  forwardRef,
  useImperativeHandle,
} from 'react';
import { useTranslation } from 'react-i18next';
import {
  ArrowDown,
  ArrowUp,
  ClipboardPaste,
  Keyboard,
  MoreHorizontal,
  Send,
  SquarePen,
} from 'lucide-react';
import { callBackend, isTauri } from '../lib/backend';
import { getWebSocketManager } from '../lib/websocket';

const ESC_CHAR = '\x1b';
const CSI_CHAR = '\x9b';
const ARROW_REPEAT_DELAY_MS = 350;
const ARROW_REPEAT_INTERVAL_MS = 65;

export type ModifierMode = 'off' | 'armed' | 'locked';

export function sanitizePastedText(text: string): string {
  return text.split(ESC_CHAR).join('').split(CSI_CHAR).join('');
}

export function writeToPty(sessionId: string, data: string) {
  if (!isTauri()) {
    getWebSocketManager().writePty(sessionId, data);
  } else {
    callBackend('pty_write', { sessionId, data }).catch(() => {});
  }
}

const CTRL_CHAR_PATTERN = /^[a-zA-Z@[\\\]^_]$/;

function applyModifiersToChar(ch: string, ctrl: boolean, alt: boolean): string {
  let out = ch;
  if (ctrl && CTRL_CHAR_PATTERN.test(out)) {
    out = String.fromCharCode(out.charCodeAt(0) & 0x1f);
  }
  if (alt) {
    out = `${ESC_CHAR}${out}`;
  }
  return out;
}

export function applyTerminalModifiers(data: string, ctrl: boolean, alt: boolean): string {
  if ((!ctrl && !alt) || !data) return data;
  if (data.length === 1) {
    return applyModifiersToChar(data, ctrl, alt);
  }
  if (data.startsWith(ESC_CHAR)) {
    return alt ? `${ESC_CHAR}${data}` : data;
  }
  return `${applyModifiersToChar(data[0], ctrl, alt)}${data.slice(1)}`;
}

function triggerHaptic() {
  try {
    navigator.vibrate?.(8);
  } catch {
    // Ignore environments without vibration support
  }
}

function preventFocusLoss(e: React.PointerEvent) {
  e.preventDefault();
}

interface AccessoryKey {
  label: string;
  ariaLabel?: string;
  data: string;
  confirm?: boolean;
  isArrow?: boolean;
}

const PRIMARY_SYMBOL_AND_ACTION_KEYS: AccessoryKey[] = [
  { label: '/', data: '/' },
  { label: '-', data: '-' },
  { label: '|', data: '|' },
  { label: '~', data: '~' },
  { label: '^C', data: '\x03', confirm: true },
];

const ARROW_KEYS: AccessoryKey[] = [
  { label: '↑', ariaLabel: 'Arrow Up', data: '\x1b[A', isArrow: true },
  { label: '↓', ariaLabel: 'Arrow Down', data: '\x1b[B', isArrow: true },
  { label: '←', ariaLabel: 'Arrow Left', data: '\x1b[D', isArrow: true },
  { label: '→', ariaLabel: 'Arrow Right', data: '\x1b[C', isArrow: true },
];

const MORE_KEYS: AccessoryKey[] = [
  { label: 'Home', data: '\x1b[H' },
  { label: 'End', data: '\x1b[F' },
  { label: 'PgUp', data: '\x1b[5~' },
  { label: 'PgDn', data: '\x1b[6~' },
  { label: '^D', data: '\x04', confirm: true },
  { label: '^Z', data: '\x1a', confirm: true },
  { label: '^L', data: '\x0c' },
];

export interface MobileTerminalToolbarHandle {
  consumeActiveModifiers: (data: string) => string;
}

export interface MobileTerminalToolbarProps {
  sessionId: string;
  onResize?: () => void;
  onDebug?: () => void;
  onCopy?: () => Promise<boolean | void> | boolean | void;
  onDismissKeyboard?: () => void;
  onSendInput?: (data: string) => void;
}

export const MobileTerminalToolbar = forwardRef<MobileTerminalToolbarHandle, MobileTerminalToolbarProps>(
  function MobileTerminalToolbar(
    { sessionId, onResize, onDebug, onCopy, onDismissKeyboard, onSendInput },
    ref,
  ) {
    const { t } = useTranslation();
    const [ctrlMode, setCtrlMode] = useState<ModifierMode>('off');
    const [altMode, setAltMode] = useState<ModifierMode>('off');
    const ctrlModeRef = useRef<ModifierMode>('off');
    const altModeRef = useRef<ModifierMode>('off');
    const justLockedCtrlRef = useRef(false);
    const justLockedAltRef = useRef(false);

    const [pendingBtn, setPendingBtn] = useState<string | null>(null);
    const [sentToast, setSentToast] = useState<string | null>(null);
    const [composerOpen, setComposerOpen] = useState(false);
    const [moreKeysOpen, setMoreKeysOpen] = useState(false);
    const [composerText, setComposerText] = useState('');
    const [history, setHistory] = useState<string[]>([]);
    const [historyIndex, setHistoryIndex] = useState<number>(-1);

    const toolbarRef = useRef<HTMLDivElement>(null);
    const composerInputRef = useRef<HTMLTextAreaElement>(null);
    const draftBeforeHistoryRef = useRef('');
    const toastTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
    const repeatDelayRef = useRef<ReturnType<typeof setTimeout> | null>(null);
    const repeatIntervalRef = useRef<ReturnType<typeof setInterval> | null>(null);
    const arrowPointerActiveRef = useRef(false);

    const updateCtrlMode = useCallback((next: ModifierMode) => {
      ctrlModeRef.current = next;
      setCtrlMode(next);
    }, []);

    const updateAltMode = useCallback((next: ModifierMode) => {
      altModeRef.current = next;
      setAltMode(next);
    }, []);

    const sendRaw = useCallback(
      (data: string) => {
        if (onSendInput) {
          onSendInput(data);
        } else {
          writeToPty(sessionId, data);
        }
      },
      [onSendInput, sessionId],
    );

    const consumeActiveModifiers = useCallback(
      (data: string): string => {
        const curCtrl = ctrlModeRef.current;
        const curAlt = altModeRef.current;
        if (curCtrl === 'off' && curAlt === 'off') return data;

        const transformed = applyTerminalModifiers(data, curCtrl !== 'off', curAlt !== 'off');
        if (curCtrl === 'armed') updateCtrlMode('off');
        if (curAlt === 'armed') updateAltMode('off');
        return transformed;
      },
      [updateCtrlMode, updateAltMode],
    );

    useImperativeHandle(
      ref,
      () => ({
        consumeActiveModifiers,
      }),
      [consumeActiveModifiers],
    );

    const stopArrowRepeat = useCallback(() => {
      if (repeatDelayRef.current !== null) {
        clearTimeout(repeatDelayRef.current);
        repeatDelayRef.current = null;
      }
      if (repeatIntervalRef.current !== null) {
        clearInterval(repeatIntervalRef.current);
        repeatIntervalRef.current = null;
      }
      if (arrowPointerActiveRef.current) {
        setTimeout(() => {
          arrowPointerActiveRef.current = false;
        }, 0);
      }
    }, []);

    useEffect(() => {
      return () => {
        if (toastTimerRef.current) clearTimeout(toastTimerRef.current);
        stopArrowRepeat();
      };
    }, [stopArrowRepeat]);

    // Click outside toolbar / timeout clears pending safety confirmation state
    useEffect(() => {
      if (!pendingBtn) return;
      const timer = setTimeout(() => setPendingBtn(null), 2000);
      const handleOutside = (e: PointerEvent) => {
        if (toolbarRef.current?.contains(e.target as Node)) return;
        setPendingBtn(null);
      };
      document.addEventListener('pointerdown', handleOutside);
      return () => {
        clearTimeout(timer);
        document.removeEventListener('pointerdown', handleOutside);
      };
    }, [pendingBtn]);

    const showSentToast = useCallback((label: string) => {
      setSentToast(label);
      if (toastTimerRef.current) clearTimeout(toastTimerRef.current);
      toastTimerRef.current = setTimeout(() => {
        toastTimerRef.current = null;
        setSentToast(null);
      }, 800);
    }, []);

    const cycleModifier = (
      currentRef: React.MutableRefObject<ModifierMode>,
      updateFn: (next: ModifierMode) => void,
      justLockedRef: React.MutableRefObject<boolean>,
    ) => {
      triggerHaptic();
      const cur = currentRef.current;
      if (cur === 'off') {
        justLockedRef.current = false;
        updateFn('armed');
      } else if (cur === 'armed') {
        justLockedRef.current = true;
        updateFn('locked');
      } else {
        justLockedRef.current = false;
        updateFn('off');
      }
    };

    const lockModifierOnDblClick = (
      currentRef: React.MutableRefObject<ModifierMode>,
      updateFn: (next: ModifierMode) => void,
      justLockedRef: React.MutableRefObject<boolean>,
    ) => {
      // If a real browser double-tap just moved armed -> locked in this gesture, consume the flag and keep locked;
      // if dblclick was dispatched directly (e.g. synthetic test event), lock immediately.
      if (justLockedRef.current) {
        justLockedRef.current = false;
        return;
      }
      if (currentRef.current !== 'locked') {
        triggerHaptic();
        updateFn('locked');
      }
    };

    const handleAccessoryKey = useCallback(
      (btn: AccessoryKey, applyModifiers = true) => {
        triggerHaptic();
        if (btn.confirm) {
          if (pendingBtn === btn.label) {
            sendRaw(btn.data);
            setPendingBtn(null);
            showSentToast(btn.label);
          } else {
            setPendingBtn(btn.label);
          }
          return;
        }
        setPendingBtn(null);
        const payload = applyModifiers ? consumeActiveModifiers(btn.data) : btn.data;
        sendRaw(payload);
      },
      [consumeActiveModifiers, pendingBtn, sendRaw, showSentToast],
    );

    const startArrowRepeat = (btn: AccessoryKey) => {
      stopArrowRepeat();
      arrowPointerActiveRef.current = true;
      handleAccessoryKey(btn, true);
      repeatDelayRef.current = setTimeout(() => {
        repeatDelayRef.current = null;
        repeatIntervalRef.current = setInterval(() => {
          const payload = consumeActiveModifiers(btn.data);
          sendRaw(payload);
        }, ARROW_REPEAT_INTERVAL_MS);
      }, ARROW_REPEAT_DELAY_MS);
    };

    const handlePaste = async () => {
      triggerHaptic();
      setPendingBtn(null);
      try {
        const text = await navigator.clipboard?.readText?.();
        if (!text) return;
        const sanitized = sanitizePastedText(text);
        if (!sanitized) return;
        const normalized = sanitized.replace(/\r\n|\r|\n/g, '\r');
        sendRaw(`\x1b[200~${normalized}\x1b[201~`);
        showSentToast(t('terminal.mobilePaste', '粘贴'));
      } catch {
        // Ignore clipboard permission errors
      }
    };

    const handleCopy = async () => {
      triggerHaptic();
      setPendingBtn(null);
      const result = await onCopy?.();
      if (result !== false) {
        showSentToast('Copy');
      }
    };

    const syncComposerHeight = (el: HTMLTextAreaElement) => {
      el.style.height = 'auto';
      el.style.height = `${Math.min(el.scrollHeight, 96)}px`;
    };

    const handleComposerSend = () => {
      const cleaned = sanitizePastedText(composerText);
      if (!cleaned) return;
      triggerHaptic();
      sendRaw(`${cleaned}\r`);
      setHistory((prev) => {
        if (prev[prev.length - 1] === cleaned) return prev;
        return [...prev.slice(-49), cleaned];
      });
      setHistoryIndex(-1);
      draftBeforeHistoryRef.current = '';
      setComposerText('');
      if (composerInputRef.current) {
        composerInputRef.current.style.height = 'auto';
      }
    };

    const handleHistoryPrev = () => {
      if (history.length === 0) return;
      triggerHaptic();
      if (historyIndex === -1) {
        draftBeforeHistoryRef.current = composerText;
        const nextIdx = history.length - 1;
        setHistoryIndex(nextIdx);
        setComposerText(history[nextIdx]);
      } else if (historyIndex > 0) {
        const nextIdx = historyIndex - 1;
        setHistoryIndex(nextIdx);
        setComposerText(history[nextIdx]);
      }
    };

    const handleHistoryNext = () => {
      if (historyIndex === -1) return;
      triggerHaptic();
      if (historyIndex < history.length - 1) {
        const nextIdx = historyIndex + 1;
        setHistoryIndex(nextIdx);
        setComposerText(history[nextIdx]);
      } else {
        setHistoryIndex(-1);
        setComposerText(draftBeforeHistoryRef.current);
      }
    };

    const keyClass = (pending = false) =>
      `shrink-0 rounded-md min-h-8 px-2.5 text-xs font-medium select-none touch-manipulation transition-colors inline-flex items-center justify-center gap-1 ${
        pending
          ? 'bg-[var(--color-warning)]/20 text-[var(--color-warning)] ring-1 ring-[var(--color-warning)]/50 border border-[var(--color-warning)]/40'
          : 'bg-[var(--color-bg-elevated)] text-[var(--color-text-secondary)] border border-[var(--color-border)] active:bg-[var(--color-border)]'
      }`;

    const modifierClass = (mode: ModifierMode) =>
      `shrink-0 rounded-md min-h-8 px-2.5 text-xs font-medium select-none touch-manipulation transition-colors inline-flex items-center justify-center gap-1 border ${
        mode === 'locked'
          ? 'bg-[var(--color-accent)]/25 text-[var(--color-accent)] border-[var(--color-accent)] ring-1 ring-[var(--color-accent)]/50'
          : mode === 'armed'
            ? 'bg-[var(--color-accent)]/15 text-[var(--color-accent)] border-[var(--color-accent)]'
            : 'bg-[var(--color-bg-elevated)] text-[var(--color-text-secondary)] border-[var(--color-border)] active:bg-[var(--color-border)]'
      }`;

    return (
      <div
        ref={toolbarRef}
        className="flex flex-col bg-[var(--color-bg-surface)]/95 border-t border-[var(--color-border)]/50 shrink-0"
      >
        {/* Expandable Orca-style Command / Prompt Composer Bar */}
        {composerOpen && (
          <div className="flex items-end gap-1.5 px-2 pt-2 pb-1.5 border-b border-[var(--color-border)]/50 bg-[var(--color-bg-surface)]">
            <div className="flex flex-col gap-1 shrink-0">
              <button
                type="button"
                onPointerDown={preventFocusLoss}
                onClick={handleHistoryPrev}
                disabled={history.length === 0 || historyIndex === 0}
                aria-label={t('terminal.prevCommand')}
                className="w-7 h-7 rounded-md flex items-center justify-center bg-[var(--color-bg-elevated)] border border-[var(--color-border)] text-[var(--color-text-secondary)] disabled:opacity-40"
              >
                <ArrowUp className="w-3.5 h-3.5" />
              </button>
              <button
                type="button"
                onPointerDown={preventFocusLoss}
                onClick={handleHistoryNext}
                disabled={historyIndex === -1}
                aria-label={t('terminal.nextCommand')}
                className="w-7 h-7 rounded-md flex items-center justify-center bg-[var(--color-bg-elevated)] border border-[var(--color-border)] text-[var(--color-text-secondary)] disabled:opacity-40"
              >
                <ArrowDown className="w-3.5 h-3.5" />
              </button>
            </div>
            <textarea
              ref={composerInputRef}
              rows={1}
              value={composerText}
              onChange={(e) => {
                setComposerText(e.target.value);
                syncComposerHeight(e.target);
              }}
              onKeyDown={(e) => {
                if ((e.metaKey || e.ctrlKey) && e.key === 'Enter') {
                  e.preventDefault();
                  handleComposerSend();
                }
              }}
              placeholder={t('terminal.mobileComposerPlaceholder', '输入命令或 Prompt 发送到终端...')}
              autoCapitalize="off"
              autoCorrect="off"
              spellCheck={false}
              className="flex-1 min-w-0 max-h-24 resize-none rounded-md border border-[var(--color-border)] bg-[var(--color-bg-base)] px-2.5 py-1.5 text-base text-[var(--color-text-primary)] placeholder-[var(--color-text-muted)] outline-none focus:border-[var(--color-accent)]"
            />
            <button
              type="button"
              onPointerDown={preventFocusLoss}
              onClick={handleComposerSend}
              disabled={!composerText}
              className="shrink-0 min-h-9 px-3 rounded-md bg-[var(--color-accent)] hover:bg-[var(--color-accent-hover)] text-[var(--color-accent-fg)] text-xs font-medium inline-flex items-center gap-1 transition-colors disabled:opacity-40"
            >
              <span>{t('terminal.mobileSend', '发送')}</span>
              <Send className="w-3.5 h-3.5" />
            </button>
          </div>
        )}

        {/* Expandable More Keys Drawer */}
        {moreKeysOpen && (
          <div className="flex flex-wrap items-center gap-1.5 px-2 py-1.5 border-b border-[var(--color-border)]/50 bg-[var(--color-bg-base)]/60">
            {MORE_KEYS.map((btn) => (
              <button
                key={btn.label}
                type="button"
                onPointerDown={preventFocusLoss}
                onClick={() => handleAccessoryKey(btn, !btn.confirm)}
                className={keyClass(Boolean(btn.confirm && pendingBtn === btn.label))}
              >
                {btn.label}
              </button>
            ))}
            <button
              type="button"
              onPointerDown={preventFocusLoss}
              onClick={() => {
                void handleCopy();
              }}
              className={keyClass(false)}
              aria-label={t('terminal.copyContent')}
            >
              Copy
            </button>
            {onResize && (
              <button
                type="button"
                onPointerDown={preventFocusLoss}
                onClick={() => {
                  triggerHaptic();
                  onResize();
                }}
                className="shrink-0 rounded-md min-h-8 px-2.5 bg-[var(--color-accent)]/15 text-[var(--color-accent)] border border-[var(--color-accent)]/30 active:bg-[var(--color-accent)]/25 text-xs font-medium select-none touch-manipulation transition-colors"
              >
                {t('terminal.mobileResize', 'Resize')}
              </button>
            )}
            {onDebug && (
              <button
                type="button"
                onPointerDown={preventFocusLoss}
                onClick={() => {
                  triggerHaptic();
                  onDebug();
                }}
                className="shrink-0 rounded-md min-h-8 px-2.5 bg-[var(--color-warning)]/15 text-[var(--color-warning)] border border-[var(--color-warning)]/30 active:bg-[var(--color-warning)]/25 text-xs font-medium select-none touch-manipulation transition-colors"
              >
                {t('terminal.mobileDebug', 'Debug')}
              </button>
            )}
          </div>
        )}

        {/* Primary Accessory Key Row */}
        <div className="flex items-center gap-1.5 px-2 py-1.5">
          <button
            type="button"
            onPointerDown={preventFocusLoss}
            onClick={() => {
              triggerHaptic();
              setComposerOpen((open) => !open);
            }}
            aria-label="Command composer"
            aria-expanded={composerOpen}
            className={`shrink-0 rounded-md min-h-8 px-2 border text-xs font-medium inline-flex items-center justify-center transition-colors ${
              composerOpen
                ? 'bg-[var(--color-accent)]/15 text-[var(--color-accent)] border-[var(--color-accent)]/40'
                : 'bg-[var(--color-bg-elevated)] text-[var(--color-text-secondary)] border-[var(--color-border)] active:bg-[var(--color-border)]'
            }`}
          >
            <SquarePen className="w-3.5 h-3.5" />
          </button>

          <div
            className="flex-1 min-w-0 flex items-center gap-1.5 overflow-x-auto scrollbar-none"
            style={{ touchAction: 'pan-x' }}
          >
            <button
              type="button"
              onPointerDown={preventFocusLoss}
              onClick={() => handleAccessoryKey({ label: 'Esc', data: ESC_CHAR }, false)}
              className={keyClass(false)}
            >
              Esc
            </button>

            <button
              type="button"
              onPointerDown={preventFocusLoss}
              onClick={() => cycleModifier(ctrlModeRef, updateCtrlMode, justLockedCtrlRef)}
              onDoubleClick={() => lockModifierOnDblClick(ctrlModeRef, updateCtrlMode, justLockedCtrlRef)}
              aria-pressed={ctrlMode !== 'off'}
              data-modifier-state={ctrlMode}
              className={modifierClass(ctrlMode)}
            >
              <span>Ctrl</span>
              {ctrlMode === 'locked' && (
                <span
                  data-modifier-lock="ctrl"
                  className="w-1.5 h-1.5 rounded-full bg-[var(--color-accent)]"
                  aria-hidden="true"
                />
              )}
            </button>

            <button
              type="button"
              onPointerDown={preventFocusLoss}
              onClick={() => cycleModifier(altModeRef, updateAltMode, justLockedAltRef)}
              onDoubleClick={() => lockModifierOnDblClick(altModeRef, updateAltMode, justLockedAltRef)}
              aria-pressed={altMode !== 'off'}
              data-modifier-state={altMode}
              className={modifierClass(altMode)}
            >
              <span>Alt</span>
              {altMode === 'locked' && (
                <span
                  data-modifier-lock="alt"
                  className="w-1.5 h-1.5 rounded-full bg-[var(--color-accent)]"
                  aria-hidden="true"
                />
              )}
            </button>

            <button
              type="button"
              onPointerDown={preventFocusLoss}
              onClick={() => handleAccessoryKey({ label: 'Tab', data: '\t' }, true)}
              className={keyClass(false)}
            >
              Tab
            </button>

            {ARROW_KEYS.map((btn) => (
              <button
                key={btn.label}
                type="button"
                aria-label={btn.ariaLabel}
                onPointerDown={(e) => {
                  e.preventDefault();
                  startArrowRepeat(btn);
                }}
                onPointerUp={stopArrowRepeat}
                onPointerCancel={stopArrowRepeat}
                onPointerLeave={stopArrowRepeat}
                onClick={() => {
                  if (arrowPointerActiveRef.current) {
                    arrowPointerActiveRef.current = false;
                    return;
                  }
                  handleAccessoryKey(btn, true);
                }}
                className={keyClass(false)}
              >
                {btn.label}
              </button>
            ))}

            {PRIMARY_SYMBOL_AND_ACTION_KEYS.map((btn) => (
              <button
                key={btn.label}
                type="button"
                onPointerDown={preventFocusLoss}
                onClick={() => handleAccessoryKey(btn, !btn.confirm)}
                className={keyClass(Boolean(btn.confirm && pendingBtn === btn.label))}
              >
                {btn.label}
              </button>
            ))}

            <button
              type="button"
              onPointerDown={preventFocusLoss}
              onClick={() => {
                void handlePaste();
              }}
              className={keyClass(false)}
            >
              <ClipboardPaste className="w-3 h-3" />
              <span>{t('terminal.mobilePaste', '粘贴')}</span>
            </button>
          </div>

          <button
            type="button"
            onPointerDown={preventFocusLoss}
            onClick={() => {
              triggerHaptic();
              setMoreKeysOpen((open) => !open);
            }}
            aria-label={t('terminal.mobileMoreKeys', '更多按键')}
            aria-expanded={moreKeysOpen}
            className={`shrink-0 rounded-md min-h-8 px-2 border text-xs font-medium inline-flex items-center justify-center transition-colors ${
              moreKeysOpen
                ? 'bg-[var(--color-accent)]/15 text-[var(--color-accent)] border-[var(--color-accent)]/40'
                : 'bg-[var(--color-bg-elevated)] text-[var(--color-text-secondary)] border-[var(--color-border)] active:bg-[var(--color-border)]'
            }`}
          >
            <MoreHorizontal className="w-3.5 h-3.5" />
          </button>

          <button
            type="button"
            onClick={() => {
              triggerHaptic();
              onDismissKeyboard?.();
            }}
            aria-label={t('terminal.mobileHideKeyboard', '收起键盘')}
            className="shrink-0 rounded-md min-h-8 px-2 bg-[var(--color-bg-elevated)] text-[var(--color-text-secondary)] border border-[var(--color-border)] active:bg-[var(--color-border)] text-xs font-medium inline-flex items-center justify-center transition-colors"
          >
            <Keyboard className="w-3.5 h-3.5" />
          </button>
        </div>

        {sentToast && (
          <div className="fixed top-1/2 left-1/2 -translate-x-1/2 -translate-y-1/2 z-[100] px-4 py-2 rounded-lg bg-[var(--color-bg-elevated)] border border-[var(--color-success)]/40 text-[var(--color-success)] text-sm font-medium shadow-lg pointer-events-none animate-pulse">
            {t('terminal.mobileKeySent', { key: sentToast, defaultValue: `${sentToast} sent` })}
          </div>
        )}
      </div>
    );
  },
);
