// src/terminal/adapters/xterm.ts

import { Terminal } from '@xterm/xterm'
import { FitAddon } from '@xterm/addon-fit'
import { WebLinksAddon } from '@xterm/addon-web-links'
import { UnicodeGraphemesAddon } from '@xterm/addon-unicode-graphemes'
import { WebglAddon } from '@xterm/addon-webgl'
import { SearchAddon } from '@xterm/addon-search'
import '@xterm/xterm/css/xterm.css'

import type {
  TerminalAdapter,
  TerminalOptions,
  TerminalDimensions,
  Disposable,
  SearchOptions,
  TerminalPasteOptions,
} from '../types'
import { OscParser } from '../shell-integration/osc-parser'
import { CommandDetection } from '../shell-integration/command-detection'
import type { CommandInfo } from '../shell-integration/types'
import { probeWebgl2, shouldUseWebglRenderer } from './webgl-support'

const XTERM_THEME = {
  background: '#0f172a',
  foreground: '#cbd5e1',
  cursor: '#cbd5e1',
  cursorAccent: '#0f172a',
  selectionBackground: '#334155',
  black: '#1e293b',
  red: '#f87171',
  green: '#4ade80',
  yellow: '#facc15',
  blue: '#60a5fa',
  magenta: '#c084fc',
  cyan: '#22d3ee',
  white: '#f1f5f9',
  brightBlack: '#475569',
  brightRed: '#fca5a5',
  brightGreen: '#86efac',
  brightYellow: '#fde047',
  brightBlue: '#93c5fd',
  brightMagenta: '#d8b4fe',
  brightCyan: '#67e8f9',
  brightWhite: '#ffffff',
} as const

async function waitForTerminalFonts(
  fontSize: number,
  fontFamily: string,
  timeoutMs = 800,
): Promise<void> {
  if (typeof document === 'undefined' || !document.fonts) return
  const primaryFamily = fontFamily.split(',')[0]?.trim()
  const waiters: Array<Promise<unknown>> = []
  try {
    if (primaryFamily && typeof document.fonts.load === 'function') {
      waiters.push(document.fonts.load(`${fontSize}px ${primaryFamily}`).catch(() => {}))
    }
    if (document.fonts.ready) {
      waiters.push(document.fonts.ready.catch(() => {}))
    }
    if (waiters.length === 0) return
    let timer: ReturnType<typeof setTimeout> | undefined
    const timeout = new Promise<void>((resolve) => {
      timer = setTimeout(resolve, timeoutMs)
    })
    try {
      await Promise.race([Promise.all(waiters), timeout])
    } finally {
      if (timer !== undefined) clearTimeout(timer)
    }
  } catch {
    // Font Loading API unavailable or rejected — proceed with fallback metrics.
  }
}

const ESC_CHAR = '\x1b'
const CSI_CHAR = '\x9b'

export function sanitizePastedText(data: string): string {
  return data.split(ESC_CHAR).join('').split(CSI_CHAR).join('')
}

export class XtermAdapter implements TerminalAdapter {
  private term: Terminal | null = null
  private fitAddon: FitAddon | null = null
  private container: HTMLElement | null = null
  private mobileKeyboardInitialized = false
  private dblclickHandler: (() => void) | null = null
  private oscParser: OscParser | null = null
  private commandDetection: CommandDetection | null = null
  private webglAddon: WebglAddon | null = null
  private searchAddon: SearchAddon | null = null
  private unicodeAddon: UnicodeGraphemesAddon | null = null
  private disposed = false
  private fontLoadHandler: (() => void) | null = null

  get cols(): number {
    return this.term?.cols ?? 80
  }

  get rows(): number {
    return this.term?.rows ?? 24
  }

  async mount(container: HTMLElement, options: TerminalOptions): Promise<void> {
    this.disposed = false
    await waitForTerminalFonts(options.fontSize, options.fontFamily, 800)
    if (this.disposed) return

    const term = new Terminal({
      theme: options.theme ? { ...XTERM_THEME, ...options.theme } : XTERM_THEME,
      fontSize: options.fontSize,
      fontFamily: options.fontFamily,
      cursorBlink: options.cursorBlink,
      cursorStyle: options.cursorStyle,
      scrollback: options.scrollback,
      // Real PTYs handle cooked-mode LF->CRLF (ONLCR / ConPTY). Enabling convertEol
      // breaks raw-mode TUI apps (agy, vim, Claude Code, Codex) that send bare \n
      // (cud1=^J) to move down one row while keeping the current column.
      convertEol: false,
      allowProposedApi: true,
    })

    const fitAddon = new FitAddon()
    term.loadAddon(fitAddon)

    if (options.linkHandler) {
      const handler = options.linkHandler
      const webLinksAddon = new WebLinksAddon((_event, uri) => handler(uri))
      term.loadAddon(webLinksAddon)
    }

    term.open(container)
    if (term.element) {
      term.element.style.width = '100%'
      term.element.style.height = '100%'
    }

    // Unicode 18 + grapheme clusters: accurate CJK, emoji, VS16/ZWJ, and symbol widths
    const unicodeGraphemes = new UnicodeGraphemesAddon()
    term.loadAddon(unicodeGraphemes)
    term.unicode.activeVersion = '15-graphemes'
    this.unicodeAddon = unicodeGraphemes

    // WebGL: GPU-accelerated rendering with fallback.
    // auto mode keeps WebKit on the DOM renderer (WebglAddon used to paint blank
    // there); `wm_terminal_renderer=webgl` in localStorage forces it for testing.
    if (shouldUseWebglRenderer(navigator.userAgent, navigator.platform, navigator.maxTouchPoints)) {
      try {
        const webglAddon = new WebglAddon()
        webglAddon.onContextLoss(() => {
          webglAddon.dispose()
          this.webglAddon = null
          options.onRendererFallback?.()
        })
        term.loadAddon(webglAddon)
        this.webglAddon = webglAddon
      } catch {
        options.onRendererFallback?.()
      }
    }

    this.term = term
    this.fitAddon = fitAddon
    this.container = container

    // Search: terminal content search
    const searchAddon = new SearchAddon()
    term.loadAddon(searchAddon)
    this.searchAddon = searchAddon

    // Shell integration: passive OSC 633 parsing
    this.oscParser = new OscParser()
    term.loadAddon(this.oscParser)
    this.commandDetection = new CommandDetection(this.oscParser, term)

    // Re-measure and clear cached glyphs if web fonts finish loading after timeout.
    if (typeof document !== 'undefined' && typeof document.fonts?.addEventListener === 'function') {
      const onFontsLoadingDone = () => {
        if (this.disposed || !this.term) return
        this.clearTextureAtlas()
        this.fit()
        this.refresh(0, Math.max(0, this.rows - 1))
        options.onFontsLoaded?.()
      }
      this.fontLoadHandler = onFontsLoadingDone
      document.fonts.addEventListener('loadingdone', onFontsLoadingDone)
    }
  }

  dispose(): void {
    this.disposed = true
    if (this.fontLoadHandler && typeof document !== 'undefined') {
      document.fonts?.removeEventListener?.('loadingdone', this.fontLoadHandler)
      this.fontLoadHandler = null
    }
    if (this.dblclickHandler && this.container) {
      this.container.removeEventListener('dblclick', this.dblclickHandler)
      this.dblclickHandler = null
    }
    this.commandDetection?.dispose()
    this.commandDetection = null
    this.oscParser?.dispose()
    this.oscParser = null
    this.searchAddon?.dispose()
    this.searchAddon = null
    this.unicodeAddon?.dispose()
    this.unicodeAddon = null
    this.webglAddon?.dispose()
    this.webglAddon = null
    this.term?.dispose()
    this.term = null
    this.fitAddon = null
    this.container = null
  }

  write(data: string): void {
    this.term?.write(data)
  }

  paste(data: string, options?: TerminalPasteOptions): void {
    if (!this.term) return
    const sanitized = sanitizePastedText(data)
    if (!sanitized) return

    if (options?.forceBracketed) {
      const normalized = sanitized.replace(/\r\n|\r|\n/g, '\r')
      this.term.input(`\x1b[200~${normalized}\x1b[201~`, true)
      return
    }

    this.term.paste(sanitized)
  }

  onInput(callback: (data: string) => void): Disposable {
    const disposable = this.term?.onData(callback)
    return { dispose: () => disposable?.dispose() }
  }

  onKeyEvent(callback: (event: KeyboardEvent) => boolean): Disposable {
    this.term?.attachCustomKeyEventHandler(callback)
    return {
      dispose: () => {
        // xterm.js does not support removing a custom key handler,
        // so replace with a pass-through on dispose.
        this.term?.attachCustomKeyEventHandler(() => true)
      },
    }
  }

  fit(): TerminalDimensions {
    try {
      this.fitAddon?.fit()
    } catch {
      // fit() can throw if container has zero dimensions
    }
    return { cols: this.cols, rows: this.rows }
  }

  resize(cols: number, rows: number): void {
    this.term?.resize(cols, rows)
  }

  focus(): void {
    this.term?.focus()
  }

  blur(): void {
    this.term?.blur()
  }

  clear(): void {
    this.term?.clear()
  }

  selectAll(): void {
    this.term?.selectAll()
  }

  refresh(start: number, end: number): void {
    this.term?.refresh(start, end)
  }

  clearTextureAtlas(): void {
    this.term?.clearTextureAtlas()
  }

  getSelection(): string {
    return this.term?.getSelection() ?? ''
  }

  hasSelection(): boolean {
    return this.term?.hasSelection() ?? false
  }

  clearSelection(): void {
    this.term?.clearSelection()
  }

  scrollLines(lines: number): void {
    this.term?.scrollLines(lines)
  }

  scrollToBottom(): void {
    this.term?.scrollToBottom()
  }

  findNext(query: string, options?: SearchOptions): boolean {
    return this.searchAddon?.findNext(query, {
      caseSensitive: options?.caseSensitive,
      regex: options?.regex,
    }) ?? false
  }

  findPrevious(query: string, options?: SearchOptions): boolean {
    return this.searchAddon?.findPrevious(query, {
      caseSensitive: options?.caseSensitive,
      regex: options?.regex,
    }) ?? false
  }

  clearSearch(): void {
    this.searchAddon?.clearDecorations()
  }

  setMobileKeyboardPolicy(mode: 'none' | 'text'): void {
    if (!this.container) return
    const textarea = this.container.querySelector(
      '.xterm-helper-textarea',
    ) as HTMLTextAreaElement | null
    if (!textarea) return

    textarea.inputMode = mode

    if (mode === 'none' && !this.mobileKeyboardInitialized) {
      this.mobileKeyboardInitialized = true
      this.dblclickHandler = () => {
        textarea.inputMode = 'text'
        textarea.focus()
        textarea.addEventListener('blur', () => {
          textarea.inputMode = 'none'
        }, { once: true })
      }
      this.container.addEventListener('dblclick', this.dblclickHandler)
    }
  }

  getDebugInfo(): Record<string, string> {
    const renderer = this.webglAddon ? 'WebGL' : 'DOM'
    const unicodeVersion = this.term?.unicode.activeVersion ?? 'unknown'
    const addons: string[] = []
    if (this.webglAddon) addons.push('WebGL')
    addons.push('UnicodeGraphemes (v' + unicodeVersion + ')')
    if (this.searchAddon) addons.push('Search')
    if (this.fitAddon) addons.push('FitAddon')
    const fontSize = this.term?.options.fontSize ?? 'unknown'
    const fontFamily = this.term?.options.fontFamily ?? 'unknown'
    return {
      'Renderer': renderer,
      'WebGL probe': probeWebgl2().detail,
      'Font': `${fontFamily} @ ${fontSize}px`,
      'Unicode Version': unicodeVersion,
      'Loaded Add-ons': addons.join(', ') || 'none',
    }
  }

  /** Get detected commands (shell integration feature, not part of TerminalAdapter interface) */
  getCommands(): readonly CommandInfo[] {
    return this.commandDetection?.commands ?? []
  }

  /** Subscribe to command finished events */
  onCommandFinished(callback: (cmd: CommandInfo) => void): Disposable | undefined {
    const unsub = this.commandDetection?.onCommandFinished.on(callback)
    return unsub ? { dispose: unsub } : undefined
  }

  /** Get the current working directory reported by the shell via OSC 7/633 */
  getShellCwd(): string | undefined {
    return this.commandDetection?.currentCwd
  }

  /** Scroll terminal to show the previous/next command */
  scrollToCommand(direction: 'prev' | 'next'): void {
    if (!this.term || !this.commandDetection) return
    const commands = this.commandDetection.commands
    if (commands.length === 0) return

    const buf = this.term.buffer.active
    // In xterm.js 5.x, baseY = total lines scrolled into scrollback,
    // viewportY = lines scrolled up from bottom. Top visible line:
    const topVisibleLine = buf.baseY - buf.viewportY
    const centerLine = topVisibleLine + Math.floor(this.term.rows / 2)

    let target: CommandInfo | undefined
    if (direction === 'prev') {
      for (let i = commands.length - 1; i >= 0; i--) {
        if (commands[i].marker.line < centerLine) {
          target = commands[i]
          break
        }
      }
    } else {
      for (const cmd of commands) {
        if (cmd.marker.line > centerLine) {
          target = cmd
          break
        }
      }
    }

    if (target && target.marker.line >= 0) {
      const scrollDelta = target.marker.line - topVisibleLine
      this.term.scrollLines(scrollDelta)
    }
  }

  /** Whether shell integration is active (has detected at least one command) */
  get hasShellIntegration(): boolean {
    return (this.commandDetection?.commands.length ?? 0) > 0
  }

  /** Subscribe to command started events (used to make hasShellIntegration reactive) */
  onCommandStarted(callback: (cmd: CommandInfo) => void): Disposable | undefined {
    const unsub = this.commandDetection?.onCommandStarted.on(callback)
    return unsub ? { dispose: unsub } : undefined
  }

  /** Subscribe to CWD changes */
  onCwdChanged(callback: (cwd: string) => void): Disposable | undefined {
    const unsub = this.commandDetection?.onCwdChanged.on(callback)
    return unsub ? { dispose: unsub } : undefined
  }
}
