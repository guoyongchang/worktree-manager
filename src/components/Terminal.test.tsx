import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { Terminal } from './Terminal';

const tSpy = vi.hoisted(() =>
  vi.fn((key: string, opts?: string | { defaultValue?: string }) => {
    if (typeof opts === 'string') return opts;
    if (opts && typeof opts === 'object' && typeof opts.defaultValue === 'string') {
      return opts.defaultValue;
    }
    return key;
  }),
);

const callBackend = vi.hoisted(() => vi.fn());
const mockWsManager = vi.hoisted(() => ({
  isConnected: vi.fn(() => true),
  subscribePty: vi.fn(),
  unsubscribePty: vi.fn(),
  writePty: vi.fn(),
  onConnectionStateChange: vi.fn(() => () => {}),
}));

let keyHandler: ((event: KeyboardEvent) => boolean) | null = null;
let mountOptions: { onFontsLoaded?: () => void } | null = null;

const mockAdapter = {
  cols: 80,
  rows: 24,
  mount: vi.fn(async (_container: HTMLElement, options: { onFontsLoaded?: () => void }) => {
    mountOptions = options;
  }),
  dispose: vi.fn(),
  write: vi.fn(),
  paste: vi.fn(),
  onInput: vi.fn(() => ({ dispose: vi.fn() })),
  onKeyEvent: vi.fn((callback: (event: KeyboardEvent) => boolean) => {
    keyHandler = callback;
    return { dispose: vi.fn() };
  }),
  fit: vi.fn(() => ({ cols: 80, rows: 24 })),
  resize: vi.fn(),
  focus: vi.fn(),
  blur: vi.fn(),
  clear: vi.fn(),
  selectAll: vi.fn(),
  refresh: vi.fn(),
  getSelection: vi.fn(() => ''),
  hasSelection: vi.fn(() => false),
  clearSelection: vi.fn(),
  scrollLines: vi.fn(),
  scrollToBottom: vi.fn(),
  setMobileKeyboardPolicy: vi.fn(),
};

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: tSpy,
  }),
}));

vi.mock('../lib/backend', () => ({
  callBackend,
  isTauri: () => false,
  openLink: vi.fn(),
  getPlatform: () => 'windows',
}));

vi.mock('../lib/websocket', () => ({
  getWebSocketManager: () => mockWsManager,
}));

vi.mock('../terminal', () => ({
  TerminalRegistry: {
    create: () => mockAdapter,
  },
}));

describe('Terminal', () => {
  beforeEach(() => {
    keyHandler = null;
    mountOptions = null;
    mockAdapter.cols = 80;
    mockAdapter.rows = 24;
    vi.clearAllMocks();
    callBackend.mockImplementation(async (command: string) => {
      if (command === 'pty_exists') return false;
      return undefined;
    });

    Object.defineProperty(document, 'fonts', {
      configurable: true,
      value: { ready: Promise.resolve() },
    });

    // Minimal browser polyfills used by the component during init.
    globalThis.ResizeObserver = class {
      observe() {}
      disconnect() {}
      unobserve() {}
    } as typeof ResizeObserver;

    globalThis.requestAnimationFrame = ((cb: FrameRequestCallback) => {
      return window.setTimeout(() => cb(performance.now()), 0);
    }) as typeof requestAnimationFrame;
  });

  const origInnerWidth = window.innerWidth;
  const origVisualViewport = window.visualViewport;

  afterEach(() => {
    delete (window as Window & { ontouchstart?: unknown }).ontouchstart;
    Object.defineProperty(window, 'innerWidth', {
      configurable: true,
      writable: true,
      value: origInnerWidth,
    });
    Object.defineProperty(window, 'visualViewport', {
      configurable: true,
      writable: true,
      value: origVisualViewport,
    });
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it('blocks paste shortcuts from xterm so the native paste event handles it', async () => {
    render(<Terminal cwd="F:/repo" visible />);

    await waitFor(() => {
      expect(mockAdapter.onKeyEvent).toHaveBeenCalled();
      expect(keyHandler).not.toBeNull();
    });

    const ctrlV = new KeyboardEvent('keydown', {
      code: 'KeyV',
      key: 'v',
      ctrlKey: true,
    });

    // Ctrl+V returns false to block xterm; browser native paste event still fires
    expect(keyHandler?.(ctrlV)).toBe(false);

    const shiftInsert = new KeyboardEvent('keydown', {
      code: 'Insert',
      key: 'Insert',
      shiftKey: true,
    });

    // Shift+Insert is also blocked from xterm; native paste handles it
    expect(keyHandler?.(shiftInsert)).toBe(false);
  });

  it('blocks Alt+V from reaching xterm when voice is active', async () => {
    const { rerender } = render(<Terminal cwd="F:/repo" visible voiceStatus="idle" />);

    await waitFor(() => {
      expect(keyHandler).not.toBeNull();
    });

    const altV = new KeyboardEvent('keydown', {
      code: 'KeyV',
      key: 'v',
      altKey: true,
    });

    // idle → key reaches xterm (voice shortcut not active)
    expect(keyHandler?.(altV)).toBe(true);

    rerender(<Terminal cwd="F:/repo" visible voiceStatus="ready" />);
    // ready → key is consumed so the voice shortcut can fire
    expect(keyHandler?.(altV)).toBe(false);

    rerender(<Terminal cwd="F:/repo" visible voiceStatus="recording" />);
    // recording → still blocked
    expect(keyHandler?.(altV)).toBe(false);

    rerender(<Terminal cwd="F:/repo" visible voiceStatus="error" />);
    // error → key reaches xterm again
    expect(keyHandler?.(altV)).toBe(true);
  });

  it('blocks Cmd+V from xterm to prevent clipboard permission popup', async () => {
    render(<Terminal cwd="F:/repo" visible />);

    await waitFor(() => {
      expect(keyHandler).not.toBeNull();
    });

    const metaV = new KeyboardEvent('keydown', {
      code: 'KeyV',
      key: 'v',
      metaKey: true,
    });

    // Cmd+V returns false to block xterm (prevents navigator.clipboard.readText popup)
    // The native ClipboardEvent paste handler takes care of the actual paste
    expect(keyHandler?.(metaV)).toBe(false);
  });

  it('mounts a new adapter after the terminal remounts', async () => {
    const { unmount } = render(<Terminal cwd="F:/repo" visible />);
    await waitFor(() => {
      expect(mockAdapter.mount).toHaveBeenCalled();
    });

    unmount();
    expect(mockAdapter.dispose).toHaveBeenCalledTimes(1);

    render(<Terminal cwd="F:/repo" visible />);

    await waitFor(() => {
      expect(mockAdapter.mount).toHaveBeenCalledTimes(2);
    });
  });

  it('refreshes the terminal when becoming visible again', async () => {
    const { rerender } = render(<Terminal cwd="F:/repo" visible />);
    await waitFor(() => {
      expect(mockAdapter.mount).toHaveBeenCalledTimes(1);
    });
    await waitFor(() => {
      expect(callBackend).toHaveBeenCalledWith('pty_create', expect.any(Object));
    });

    mockAdapter.refresh.mockClear();
    rerender(<Terminal cwd="F:/repo" visible={false} />);
    rerender(<Terminal cwd="F:/repo" visible />);

    await waitFor(() => {
      expect(mockAdapter.refresh).toHaveBeenCalledWith(0, 23);
    });
  });

  it('resizes the PTY when fonts finish loading late', async () => {
    render(<Terminal cwd="F:/repo" visible />);
    await waitFor(() => {
      expect(mountOptions?.onFontsLoaded).toBeTypeOf('function');
    });
    await waitFor(() => {
      expect(callBackend).toHaveBeenCalledWith('pty_resize', expect.any(Object));
    });

    callBackend.mockClear();
    mockAdapter.cols = 100;
    mockAdapter.rows = 30;
    mountOptions?.onFontsLoaded?.();

    await waitFor(() => {
      expect(callBackend).toHaveBeenCalledWith('pty_resize', {
        sessionId: 'pty-F:-repo',
        cols: 100,
        rows: 30,
      });
    });
  });

  it('sanitizes ESC and 8-bit CSI from clipboard paste before forwarding to adapter.paste', async () => {
    const { container } = render(<Terminal cwd="F:/repo" visible />);

    await waitFor(() => {
      expect(mockAdapter.onKeyEvent).toHaveBeenCalled();
    });

    const target = Array.from(container.querySelectorAll('div')).find(
      (el) => el.style.padding === '4px 8px',
    );
    expect(target).toBeDefined();

    const makePasteEvent = (text: string) => {
      const event = new Event('paste', { bubbles: true, cancelable: true }) as ClipboardEvent;
      Object.defineProperty(event, 'clipboardData', {
        value: {
          getData: (type: string) => (type === 'text/plain' ? text : ''),
        },
      });
      return event;
    };

    target!.dispatchEvent(makePasteEvent('line1\n\x1b[201~evil\x9b201~cmd'));
    expect(mockAdapter.paste).toHaveBeenCalledWith('line1\n[201~evil201~cmd', {
      forceBracketed: true,
    });

    mockAdapter.paste.mockClear();
    target!.dispatchEvent(makePasteEvent('single\x1b[201~cmd\x9b0m'));
    expect(mockAdapter.paste).toHaveBeenCalledWith('single[201~cmd0m', {
      forceBracketed: false,
    });
  });

  it('renders MobileTerminalToolbar with fixed Resize contrast, theme tokens, and i18n fallback labels', async () => {
    Object.defineProperty(window, 'ontouchstart', {
      configurable: true,
      value: () => {},
    });
    Object.defineProperty(window, 'innerWidth', {
      configurable: true,
      writable: true,
      value: 375,
    });

    render(<Terminal cwd="F:/repo" visible />);

    const resizeBtn = await screen.findByRole('button', { name: 'Resize' });
    const debugBtn = screen.getByRole('button', { name: 'Debug' });
    const escBtn = screen.getByRole('button', { name: 'Esc' });
    const tabBtn = screen.getByRole('button', { name: 'Tab' });

    expect(tSpy).toHaveBeenCalledWith('terminal.mobileResize', 'Resize');
    expect(tSpy).toHaveBeenCalledWith('terminal.mobileDebug', 'Debug');

    // Resize button contrast fix + design system 6px radius & 32px target
    expect(resizeBtn.className).toContain('bg-[var(--color-accent)]/15');
    expect(resizeBtn.className).toContain('text-[var(--color-accent)]');
    expect(resizeBtn.className).toContain('border-[var(--color-accent)]/30');
    expect(resizeBtn.className).toContain('rounded-md');
    expect(resizeBtn.className).toContain('min-h-8');
    expect(resizeBtn.className).not.toContain('bg-[var(--color-accent)]/80');

    // Debug button theme tokens (no hardcoded amber)
    expect(debugBtn.className).toContain('bg-[var(--color-warning)]/15');
    expect(debugBtn.className).toContain('text-[var(--color-warning)]');
    expect(debugBtn.className).not.toContain('amber-');

    // Standard key theme tokens
    expect(tabBtn.className).toContain('bg-[var(--color-bg-elevated)]');
    expect(tabBtn.className).toContain('text-[var(--color-text-secondary)]');
    expect(tabBtn.className).toContain('border-[var(--color-border)]');
    expect(tabBtn.className).toContain('rounded-md');

    // Confirm key: first tap enters pending warning state, second tap sends & shows i18n toast
    fireEvent.click(escBtn);
    expect(escBtn.className).toContain('bg-[var(--color-warning)]/20');
    expect(escBtn.className).toContain('text-[var(--color-warning)]');
    expect(escBtn.className).not.toContain('yellow-');

    fireEvent.click(escBtn);
    expect(mockWsManager.writePty).toHaveBeenCalledWith('pty-F:-repo', '\x1b');
    expect(tSpy).toHaveBeenCalledWith('terminal.mobileKeySent', {
      key: 'Esc',
      defaultValue: 'Esc sent',
    });
    const toast = screen.getByText('Esc sent');
    expect(toast.className).toContain('bg-[var(--color-bg-elevated)]');
    expect(toast.className).toContain('border-[var(--color-success)]/40');
    expect(toast.className).toContain('text-[var(--color-success)]');
  });

  it('subscribes to window.visualViewport resize on mobile to keep terminal size synced', async () => {
    Object.defineProperty(window, 'ontouchstart', {
      configurable: true,
      value: () => {},
    });
    Object.defineProperty(window, 'innerWidth', {
      configurable: true,
      writable: true,
      value: 375,
    });

    const vvTarget = new EventTarget();
    const addSpy = vi.spyOn(vvTarget, 'addEventListener');
    const removeSpy = vi.spyOn(vvTarget, 'removeEventListener');
    Object.defineProperty(window, 'visualViewport', {
      configurable: true,
      writable: true,
      value: vvTarget,
    });

    const { unmount } = render(<Terminal cwd="F:/repo" visible />);

    await waitFor(() => {
      expect(addSpy).toHaveBeenCalledWith('resize', expect.any(Function));
    });
    await waitFor(() => {
      expect(callBackend).toHaveBeenCalledWith('pty_resize', expect.any(Object));
    });

    callBackend.mockClear();
    mockAdapter.cols = 44;
    mockAdapter.rows = 12;

    act(() => {
      vvTarget.dispatchEvent(new Event('resize'));
    });

    await waitFor(() => {
      expect(callBackend).toHaveBeenCalledWith('pty_resize', {
        sessionId: 'pty-F:-repo',
        cols: 44,
        rows: 12,
      });
    });

    unmount();
    expect(removeSpy).toHaveBeenCalledWith('resize', expect.any(Function));
  });
});
