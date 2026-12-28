import { render, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { Terminal } from './Terminal';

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
    t: (key: string) => key,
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

  afterEach(() => {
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
});
