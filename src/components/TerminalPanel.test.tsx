import { fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { WorktreeContextMenu, TerminalTabContextMenu } from './ContextMenus';
import { TerminalSearchBar } from './TerminalSearchBar';

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string) => key,
  }),
}));

vi.mock('@/lib/backend', () => ({
  callBackend: vi.fn(),
  getPlatform: () => 'windows',
  isTauri: () => false,
  openLink: vi.fn(),
}));

vi.mock('./Terminal', () => ({
  Terminal: ({ cwd, visible }: { cwd: string; visible: boolean }) => (
    <div data-testid={`mock-terminal-${cwd}`} data-visible={String(visible)} />
  ),
}));

describe('TerminalPanel mobile voice controls', () => {
  beforeEach(() => {
    vi.resetModules();
    Object.defineProperty(window, 'ontouchstart', {
      configurable: true,
      value: () => {},
    });
    HTMLCanvasElement.prototype.getContext = vi.fn(() => null);
    vi.spyOn(console, 'log').mockImplementation(() => {});
  });

  afterEach(() => {
    delete (window as Window & { ontouchstart?: unknown }).ontouchstart;
    vi.restoreAllMocks();
  });

  it('starts recording from the mobile floating button when voice is ready', async () => {
    const { TerminalPanel: Panel } = await import('./TerminalPanel');
    const onToggleVoice = vi.fn();
    const onStartRecording = vi.fn();
    const onStopRecording = vi.fn();

    render(
      <Panel
        visible={true}
        height={300}
        onStartResize={vi.fn()}
        terminalTabs={[]}
        activatedTerminals={new Set<string>()}
        mountedTerminals={new Set<string>()}
        activeTerminalTab={null}
        onTabClick={vi.fn()}
        onTabContextMenu={vi.fn()}
        onCloseTab={vi.fn()}
        onCloseAllTabs={vi.fn()}
        onToggle={vi.fn()}
        onCollapse={vi.fn()}
        voiceStatus="ready"
        onToggleVoice={onToggleVoice}
        onStartRecording={onStartRecording}
        onStopRecording={onStopRecording}
      />,
    );

    const floatingMic = screen.getByRole('button', { name: 'terminal.holdToRecord' });
    fireEvent.touchStart(floatingMic, { touches: [{ clientX: 10, clientY: 10 }] });
    fireEvent.touchEnd(floatingMic);

    expect(onStartRecording).toHaveBeenCalledTimes(1);
    expect(onToggleVoice).not.toHaveBeenCalled();
    expect(onStopRecording).not.toHaveBeenCalled();
  });

  it('keeps the mobile floating button anchored during a tap', async () => {
    const { TerminalPanel: Panel } = await import('./TerminalPanel');

    render(
      <Panel
        visible={true}
        height={300}
        onStartResize={vi.fn()}
        terminalTabs={[]}
        activatedTerminals={new Set<string>()}
        mountedTerminals={new Set<string>()}
        activeTerminalTab={null}
        onTabClick={vi.fn()}
        onTabContextMenu={vi.fn()}
        onCloseTab={vi.fn()}
        onCloseAllTabs={vi.fn()}
        onToggle={vi.fn()}
        onCollapse={vi.fn()}
        voiceStatus="ready"
        onToggleVoice={vi.fn()}
        onStartRecording={vi.fn()}
        onStopRecording={vi.fn()}
      />,
    );

    const floatingMic = screen.getByRole('button', { name: 'terminal.holdToRecord' });
    expect(floatingMic).toHaveStyle({ right: '16px', bottom: '80px' });

    fireEvent.touchStart(floatingMic, { touches: [{ clientX: 10, clientY: 10 }] });

    expect(floatingMic).toHaveStyle({ right: '16px', bottom: '80px' });
  });

  it('applies light/dark theme tokens to FloatingMicButton in ready and recording states', async () => {
    const { TerminalPanel: Panel } = await import('./TerminalPanel');

    const { rerender } = render(
      <Panel
        visible={true}
        height={300}
        onStartResize={vi.fn()}
        terminalTabs={[]}
        activatedTerminals={new Set<string>()}
        mountedTerminals={new Set<string>()}
        activeTerminalTab={null}
        onTabClick={vi.fn()}
        onTabContextMenu={vi.fn()}
        onCloseTab={vi.fn()}
        onCloseAllTabs={vi.fn()}
        onToggle={vi.fn()}
        onCollapse={vi.fn()}
        voiceStatus="ready"
        onToggleVoice={vi.fn()}
      />,
    );

    const readyBtn = screen.getByRole('button', { name: 'terminal.holdToRecord' });
    expect(readyBtn.className).toContain('bg-[var(--color-bg-elevated)]/95');
    expect(readyBtn.className).toContain('border-[var(--color-success)]/60');
    expect(readyBtn.className).toContain('text-[var(--color-success)]');
    expect(readyBtn.className).toContain('shadow-lg');
    expect(readyBtn.className).not.toContain('border-green-500');
    expect(readyBtn.innerHTML).not.toContain('text-white');

    rerender(
      <Panel
        visible={true}
        height={300}
        onStartResize={vi.fn()}
        terminalTabs={[]}
        activatedTerminals={new Set<string>()}
        mountedTerminals={new Set<string>()}
        activeTerminalTab={null}
        onTabClick={vi.fn()}
        onTabContextMenu={vi.fn()}
        onCloseTab={vi.fn()}
        onCloseAllTabs={vi.fn()}
        onToggle={vi.fn()}
        onCollapse={vi.fn()}
        voiceStatus="recording"
        onToggleVoice={vi.fn()}
      />,
    );

    const recBtn = screen.getByRole('button', { name: 'terminal.releaseToStopRecord' });
    expect(recBtn.className).toContain('bg-[var(--color-error)]');
    expect(recBtn.className).toContain('border-[var(--color-error)]');
    expect(recBtn.className).toContain('text-[var(--color-error-fg)]');
    expect(recBtn.className).toContain('shadow-lg');
    expect(recBtn.className).toContain('animate-pulse');

    // Mobile recording card uses rounded-lg and theme error dot
    const recordingHint = screen.getByText('terminal.recordingHint');
    const card = recordingHint.closest('div')?.parentElement;
    expect(card?.className).toContain('rounded-lg');
    expect(card?.className).not.toContain('rounded-xl');
    expect(card?.innerHTML).not.toContain('bg-red-500');
  });

  it('uses mobile pill session tabs, active dots, duplicate button, and keeps mountedTerminals mounted across tab switches', async () => {
    const { TerminalPanel: Panel } = await import('./TerminalPanel');
    const tabs = [
      { path: '/repo/a', name: 'a', isRoot: false, isDuplicate: false },
      { path: '/repo/b', name: 'b', isRoot: false, isDuplicate: false },
    ];
    const mounted = new Set(['/repo/a', '/repo/b']);
    const activated = new Set(['/repo/a', '/repo/b']);
    const onDuplicate = vi.fn();

    const { container, rerender } = render(
      <Panel
        visible={true}
        height={300}
        onStartResize={vi.fn()}
        terminalTabs={tabs}
        activatedTerminals={activated}
        mountedTerminals={mounted}
        activeTerminalTab="/repo/a"
        onTabClick={vi.fn()}
        onTabContextMenu={vi.fn()}
        onCloseTab={vi.fn()}
        onCloseAllTabs={vi.fn()}
        onToggle={vi.fn()}
        onCollapse={vi.fn()}
        onDuplicate={onDuplicate}
        voiceStatus="ready"
        onToggleVoice={vi.fn()}
      />,
    );

    // Tab strip mobile sizing and scrollbar-none
    const scrollArea = container.querySelector('.scrollbar-none');
    expect(scrollArea).not.toBeNull();
    expect(container.innerHTML).not.toContain('scrollbar-thumb-slate-600');
    expect(container.innerHTML).not.toContain('bg-blue-600');
    expect(container.innerHTML).not.toContain('bg-green-500');
    expect(container.innerHTML).not.toContain('text-green-400');

    // Pill tabs and active/running indicator dots
    const tabAEl = screen.getByText('a').parentElement!;
    expect(tabAEl.className).toContain('max-sm:rounded-full');
    expect(container.querySelector('[data-tab-status="active"]')).not.toBeNull();
    expect(container.querySelector('[data-tab-status="running"]')).not.toBeNull();

    // Quick duplicate active terminal button
    const dupBtn = screen.getByRole('button', { name: 'terminal.duplicateTerminal' });
    fireEvent.click(dupBtn);
    expect(onDuplicate).toHaveBeenCalledWith('/repo/a');

    const closeTabBtns = screen.getAllByRole('button', { name: 'terminal.closeTerminalTab' });
    expect(closeTabBtns).toHaveLength(2);
    expect(closeTabBtns[0].className).toContain('max-sm:w-6');
    expect(closeTabBtns[0].className).toContain('max-sm:h-6');

    const searchBtn = screen.getByRole('button', { name: 'terminal.search' });
    expect(searchBtn.className).toContain('max-sm:p-2');

    // Both mountedTerminals stay mounted; inactive is display: none
    const termA = screen.getByTestId('mock-terminal-/repo/a');
    const termB = screen.getByTestId('mock-terminal-/repo/b');
    expect(termA.parentElement).toHaveStyle({ display: 'block' });
    expect(termB.parentElement).toHaveStyle({ display: 'none' });
    expect(termA).toHaveAttribute('data-visible', 'true');
    expect(termB).toHaveAttribute('data-visible', 'false');

    rerender(
      <Panel
        visible={true}
        height={300}
        onStartResize={vi.fn()}
        terminalTabs={tabs}
        activatedTerminals={activated}
        mountedTerminals={mounted}
        activeTerminalTab="/repo/b"
        onTabClick={vi.fn()}
        onTabContextMenu={vi.fn()}
        onCloseTab={vi.fn()}
        onCloseAllTabs={vi.fn()}
        onToggle={vi.fn()}
        onCollapse={vi.fn()}
        onDuplicate={onDuplicate}
        voiceStatus="ready"
        onToggleVoice={vi.fn()}
      />,
    );

    expect(screen.getByTestId('mock-terminal-/repo/a').parentElement).toHaveStyle({ display: 'none' });
    expect(screen.getByTestId('mock-terminal-/repo/b').parentElement).toHaveStyle({ display: 'block' });
  });
});

describe('ContextMenus viewport clamping and mobile touch targets', () => {
  const origInnerWidth = window.innerWidth;
  const origInnerHeight = window.innerHeight;

  beforeEach(() => {
    Object.defineProperty(window, 'innerWidth', { configurable: true, writable: true, value: 375 });
    Object.defineProperty(window, 'innerHeight', { configurable: true, writable: true, value: 667 });
    vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue({
      width: 200,
      height: 220,
      top: 0,
      left: 0,
      right: 200,
      bottom: 220,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    });
  });

  afterEach(() => {
    Object.defineProperty(window, 'innerWidth', { configurable: true, writable: true, value: origInnerWidth });
    Object.defineProperty(window, 'innerHeight', { configurable: true, writable: true, value: origInnerHeight });
    vi.restoreAllMocks();
  });

  it('clamps TerminalTabContextMenu within viewport bounds with 8px margin and touch padding', () => {
    render(
      <TerminalTabContextMenu
        x={360}
        y={650}
        onClose={vi.fn()}
        onDuplicate={vi.fn()}
        onRename={vi.fn()}
        onCloseTab={vi.fn()}
        onCloseOtherTabs={vi.fn()}
        onCloseAllTabs={vi.fn()}
        defaultDuplicateName="tab copy"
        currentName="tab"
      />,
    );

    const renameBtn = screen.getByRole('button', { name: 'contextMenu.renameTab' });
    expect(renameBtn.className).toContain('max-sm:py-2.5');
    const menu = renameBtn.parentElement!;
    expect(menu.className).toContain('max-w-[calc(100vw-16px)]');
    expect(menu).toHaveStyle({ left: '167px', top: '439px' });
  });

  it('clamps WorktreeContextMenu to minimum 8px margin when opened near top-left edge', () => {
    render(
      <WorktreeContextMenu
        x={-15}
        y={2}
        onClose={vi.fn()}
        onArchive={vi.fn()}
        currentColor={null}
        onSetColor={vi.fn()}
      />,
    );

    const label = screen.getByText('contextMenu.setColor');
    const menu = label.closest('.absolute')!;
    expect(menu.className).toContain('max-w-[calc(100vw-16px)]');
    expect(menu).toHaveStyle({ left: '8px', top: '8px' });
  });
});

describe('TerminalSearchBar narrow-screen responsiveness', () => {
  it('uses mobile full-width positioning and fluid input sizing', () => {
    const { container } = render(
      <TerminalSearchBar
        onFindNext={vi.fn(() => true)}
        onFindPrevious={vi.fn(() => true)}
        onClose={vi.fn()}
      />,
    );

    const wrapper = container.firstElementChild as HTMLElement;
    expect(wrapper.className).toContain('max-sm:left-2');
    expect(wrapper.className).toContain('max-sm:right-2');

    const input = screen.getByRole('textbox', { name: 'terminal.search' });
    expect(input.className).toContain('flex-1');
    expect(input.className).toContain('min-w-0');
    expect(input.className).toContain('text-base');
    expect(input.className).toContain('sm:text-xs');

    const closeBtn = screen.getByRole('button', { name: 'terminal.closeSearch' });
    expect(closeBtn.className).toContain('max-sm:p-1.5');
  });
});
