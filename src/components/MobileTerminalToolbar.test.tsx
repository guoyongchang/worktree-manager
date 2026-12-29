import { createRef } from 'react';
import { act, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  MobileTerminalToolbar,
  applyTerminalModifiers,
  sanitizePastedText,
  type MobileTerminalToolbarHandle,
} from './MobileTerminalToolbar';

const mockWsManager = vi.hoisted(() => ({
  writePty: vi.fn(),
}));

const tSpy = vi.hoisted(() =>
  vi.fn((key: string, opts?: string | { defaultValue?: string }) => {
    if (typeof opts === 'string') return opts;
    if (opts && typeof opts === 'object' && typeof opts.defaultValue === 'string') {
      return opts.defaultValue;
    }
    return key;
  }),
);

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: tSpy,
  }),
}));

vi.mock('../lib/backend', () => ({
  callBackend: vi.fn(),
  isTauri: () => false,
}));

vi.mock('../lib/websocket', () => ({
  getWebSocketManager: () => mockWsManager,
}));

describe('MobileTerminalToolbar helpers', () => {
  it('sanitizes ESC and 8-bit CSI sequences', () => {
    expect(sanitizePastedText('abc\x1b[201~def\x9b0m')).toBe('abc[201~def0m');
  });

  it('transforms Ctrl and Alt characters according to terminal rules', () => {
    expect(applyTerminalModifiers('c', true, false)).toBe('\x03');
    expect(applyTerminalModifiers('d', true, false)).toBe('\x04');
    expect(applyTerminalModifiers('l', true, false)).toBe('\x0c');
    expect(applyTerminalModifiers('r', true, false)).toBe('\x12');
    expect(applyTerminalModifiers('z', true, false)).toBe('\x1a');
    expect(applyTerminalModifiers('C', true, false)).toBe('\x03');
    expect(applyTerminalModifiers('[', true, false)).toBe('\x1b');
    expect(applyTerminalModifiers('x', false, true)).toBe('\x1bx');
    expect(applyTerminalModifiers('c', true, true)).toBe('\x1b\x03');
  });
});

describe('MobileTerminalToolbar', () => {
  const origVibrate = navigator.vibrate;
  const origClipboard = navigator.clipboard;

  beforeEach(() => {
    vi.clearAllMocks();
    Object.defineProperty(navigator, 'vibrate', {
      configurable: true,
      writable: true,
      value: vi.fn(() => true),
    });
  });

  afterEach(() => {
    vi.useRealTimers();
    Object.defineProperty(navigator, 'vibrate', {
      configurable: true,
      writable: true,
      value: origVibrate,
    });
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      writable: true,
      value: origClipboard,
    });
    vi.restoreAllMocks();
  });

  it('never blurs active element on accessory key tap and prevents pointer focus loss', () => {
    render(
      <div>
        <textarea aria-label="xterm-input" />
        <MobileTerminalToolbar sessionId="pty-1" />
      </div>,
    );

    const textarea = screen.getByLabelText('xterm-input');
    textarea.focus();
    expect(document.activeElement).toBe(textarea);

    const escBtn = screen.getByRole('button', { name: 'Esc' });
    const pdEvent = new MouseEvent('pointerdown', { bubbles: true, cancelable: true });
    escBtn.dispatchEvent(pdEvent);
    expect(pdEvent.defaultPrevented).toBe(true);

    fireEvent.click(escBtn);
    expect(document.activeElement).toBe(textarea);
    expect(mockWsManager.writePty).toHaveBeenCalledWith('pty-1', '\x1b');
    expect(navigator.vibrate).toHaveBeenCalledWith(8);
  });

  it('calls onDismissKeyboard when Keyboard hide button is pressed', () => {
    const onDismissKeyboard = vi.fn();
    render(<MobileTerminalToolbar sessionId="pty-1" onDismissKeyboard={onDismissKeyboard} />);

    const hideBtn = screen.getByRole('button', { name: '收起键盘' });
    expect(tSpy).toHaveBeenCalledWith('terminal.mobileHideKeyboard', '收起键盘');
    fireEvent.click(hideBtn);

    expect(onDismissKeyboard).toHaveBeenCalledTimes(1);
  });

  it('supports sticky and locked Ctrl / Alt modifiers via consumeActiveModifiers and bar taps', () => {
    const ref = createRef<MobileTerminalToolbarHandle>();
    render(<MobileTerminalToolbar ref={ref} sessionId="pty-1" />);

    const ctrlBtn = screen.getByRole('button', { name: 'Ctrl' });
    const altBtn = screen.getByRole('button', { name: 'Alt' });
    const tabBtn = screen.getByRole('button', { name: 'Tab' });

    // Single-tap arms sticky Ctrl
    fireEvent.click(ctrlBtn);
    expect(ctrlBtn).toHaveAttribute('data-modifier-state', 'armed');
    expect(ctrlBtn.className).toContain('border-[var(--color-accent)]');
    act(() => {
      expect(ref.current?.consumeActiveModifiers('c')).toBe('\x03');
    });
    // Auto-clears after one char
    expect(ctrlBtn).toHaveAttribute('data-modifier-state', 'off');
    expect(ref.current?.consumeActiveModifiers('c')).toBe('c');

    // Double-tap locks Ctrl with lock dot
    fireEvent.click(ctrlBtn);
    fireEvent.click(ctrlBtn);
    expect(ctrlBtn).toHaveAttribute('data-modifier-state', 'locked');
    expect(ctrlBtn.querySelector('[data-modifier-lock="ctrl"]')).not.toBeNull();
    act(() => {
      expect(ref.current?.consumeActiveModifiers('a')).toBe('\x01');
      expect(ref.current?.consumeActiveModifiers('z')).toBe('\x1a');
    });
    expect(ctrlBtn).toHaveAttribute('data-modifier-state', 'locked');

    // Tap again clears lock
    fireEvent.click(ctrlBtn);
    expect(ctrlBtn).toHaveAttribute('data-modifier-state', 'off');

    // Alt single-tap modifies Tab bar tap and auto-clears
    fireEvent.click(altBtn);
    expect(altBtn).toHaveAttribute('data-modifier-state', 'armed');
    fireEvent.click(tabBtn);
    expect(mockWsManager.writePty).toHaveBeenCalledWith('pty-1', '\x1b\t');
    expect(altBtn).toHaveAttribute('data-modifier-state', 'off');

    // Double-click also locks Alt
    fireEvent.dblClick(altBtn);
    expect(altBtn).toHaveAttribute('data-modifier-state', 'locked');
    expect(altBtn.querySelector('[data-modifier-lock="alt"]')).not.toBeNull();
  });

  it('auto-repeats arrow keys on long press (350ms delay -> 65ms interval) without double-firing quick taps', () => {
    vi.useFakeTimers();
    render(<MobileTerminalToolbar sessionId="pty-1" />);

    const upBtn = screen.getByRole('button', { name: 'Arrow Up' });

    // Long press: initial + 3 repeats after 350 + 3*65 = 545ms
    fireEvent.pointerDown(upBtn);
    expect(mockWsManager.writePty).toHaveBeenCalledTimes(1);
    expect(mockWsManager.writePty).toHaveBeenLastCalledWith('pty-1', '\x1b[A');

    act(() => {
      vi.advanceTimersByTime(349);
    });
    expect(mockWsManager.writePty).toHaveBeenCalledTimes(1);

    act(() => {
      vi.advanceTimersByTime(1 + 65 * 3);
    });
    expect(mockWsManager.writePty).toHaveBeenCalledTimes(4);

    fireEvent.pointerUp(upBtn);
    fireEvent.click(upBtn);
    act(() => {
      vi.advanceTimersByTime(200);
    });
    // Neither trailing click nor extra interval ticks should fire after pointerUp
    expect(mockWsManager.writePty).toHaveBeenCalledTimes(4);
  });

  it('requires 2-tap safety confirm for ^C and sanitizes bracketed Paste', async () => {
    const readText = vi.fn().mockResolvedValue('echo hi\x1b[201~evil\x9b0m\nline2');
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      writable: true,
      value: { readText },
    });

    render(<MobileTerminalToolbar sessionId="pty-1" />);

    const ctrlC = screen.getByRole('button', { name: '^C' });
    fireEvent.click(ctrlC);
    expect(ctrlC.className).toContain('bg-[var(--color-warning)]/20');
    expect(mockWsManager.writePty).not.toHaveBeenCalled();

    fireEvent.click(ctrlC);
    expect(mockWsManager.writePty).toHaveBeenCalledWith('pty-1', '\x03');
    expect(screen.getByText('^C sent')).toBeInTheDocument();

    mockWsManager.writePty.mockClear();
    const pasteBtn = screen.getByRole('button', { name: '粘贴' });
    await act(async () => {
      fireEvent.click(pasteBtn);
      await Promise.resolve();
    });
    expect(mockWsManager.writePty).toHaveBeenCalledWith(
      'pty-1',
      '\x1b[200~echo hi[201~evil0m\rline2\x1b[201~',
    );
  });

  it('reveals More Keys drawer with Resize, Debug, Copy, paging, and control shortcuts', async () => {
    const onResize = vi.fn();
    const onDebug = vi.fn();
    const onCopy = vi.fn(() => true);

    render(
      <MobileTerminalToolbar
        sessionId="pty-1"
        onResize={onResize}
        onDebug={onDebug}
        onCopy={onCopy}
      />,
    );

    const moreBtn = screen.getByRole('button', { name: '更多按键' });
    fireEvent.click(moreBtn);

    expect(screen.getByRole('button', { name: 'Home' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'End' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'PgUp' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'PgDn' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: '^D' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: '^Z' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: '^L' })).toBeInTheDocument();

    const resizeBtn = screen.getByRole('button', { name: 'Resize' });
    expect(resizeBtn.className).toContain('bg-[var(--color-accent)]/15');
    expect(resizeBtn.className).toContain('text-[var(--color-accent)]');
    fireEvent.click(resizeBtn);
    expect(onResize).toHaveBeenCalledTimes(1);

    const debugBtn = screen.getByRole('button', { name: 'Debug' });
    expect(debugBtn.className).toContain('bg-[var(--color-warning)]/15');
    fireEvent.click(debugBtn);
    expect(onDebug).toHaveBeenCalledTimes(1);

    const copyBtn = screen.getByRole('button', { name: 'terminal.copyContent' });
    await act(async () => {
      fireEvent.click(copyBtn);
      await Promise.resolve();
    });
    expect(onCopy).toHaveBeenCalledTimes(1);
    expect(screen.getByText('Copy sent')).toBeInTheDocument();
  });

  it('supports expandable Composer bar with sanitization, send, and local history recall', () => {
    render(<MobileTerminalToolbar sessionId="pty-1" />);

    fireEvent.click(screen.getByRole('button', { name: 'Command composer' }));

    const textarea = screen.getByPlaceholderText('输入命令或 Prompt 发送到终端...') as HTMLTextAreaElement;
    expect(textarea.className).toContain('text-base');
    expect(textarea.className).toContain('max-h-24');
    expect(textarea).toHaveAttribute('autocapitalize', 'off');
    expect(textarea).toHaveAttribute('spellcheck', 'false');

    const sendBtn = screen.getByRole('button', { name: '发送' });

    fireEvent.change(textarea, { target: { value: 'git status' } });
    fireEvent.click(sendBtn);
    expect(mockWsManager.writePty).toHaveBeenCalledWith('pty-1', 'git status\r');
    expect(textarea.value).toBe('');

    fireEvent.change(textarea, { target: { value: 'echo \x1b[31mhi\x9b0m' } });
    fireEvent.click(sendBtn);
    expect(mockWsManager.writePty).toHaveBeenLastCalledWith('pty-1', 'echo [31mhi0m\r');

    // Type a draft then cycle history up and back down
    fireEvent.change(textarea, { target: { value: 'draft' } });
    const prevCmdBtn = screen.getByRole('button', { name: 'terminal.prevCommand' });
    const nextCmdBtn = screen.getByRole('button', { name: 'terminal.nextCommand' });

    fireEvent.click(prevCmdBtn);
    expect(textarea.value).toBe('echo [31mhi0m');

    fireEvent.click(prevCmdBtn);
    expect(textarea.value).toBe('git status');

    fireEvent.click(nextCmdBtn);
    expect(textarea.value).toBe('echo [31mhi0m');

    fireEvent.click(nextCmdBtn);
    expect(textarea.value).toBe('draft');
  });
});
