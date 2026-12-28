import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

const capturedTerminalOptions = vi.hoisted(() => [] as Array<Record<string, unknown>>)
const unicodeAddonInstances = vi.hoisted(() => [] as Array<{ dispose: ReturnType<typeof vi.fn> }>)

const mockTerm = vi.hoisted(() => ({
  cols: 80,
  rows: 24,
  element: document.createElement('div'),
  options: { fontSize: 13, fontFamily: '"Maple Mono NF CN", monospace' },
  unicode: { activeVersion: '6', register: vi.fn() },
  parser: { registerOscHandler: vi.fn(() => ({ dispose: vi.fn() })) },
  loadAddon: vi.fn((addon?: { activate?: (t: unknown) => void }) => {
    addon?.activate?.(mockTerm)
  }),
  open: vi.fn(),
  dispose: vi.fn(),
  refresh: vi.fn(),
  clearTextureAtlas: vi.fn(),
  input: vi.fn(),
  paste: vi.fn(),
}))

const mockFitAddon = vi.hoisted(() => ({
  activate: vi.fn(),
  fit: vi.fn(),
  dispose: vi.fn(),
}))

const mockSearchAddon = vi.hoisted(() => ({
  activate: vi.fn(),
  dispose: vi.fn(),
  findNext: vi.fn(() => false),
  findPrevious: vi.fn(() => false),
  clearDecorations: vi.fn(),
}))

vi.mock('@xterm/xterm', () => ({
  Terminal: class {
    constructor(options: Record<string, unknown>) {
      capturedTerminalOptions.push(options)
      return mockTerm
    }
  },
}))

vi.mock('@xterm/addon-fit', () => ({
  FitAddon: class {
    constructor() {
      return mockFitAddon
    }
  },
}))

vi.mock('@xterm/addon-web-links', () => ({
  WebLinksAddon: class {
    activate = vi.fn()
    dispose = vi.fn()
  },
}))

vi.mock('@xterm/addon-unicode-graphemes', () => ({
  UnicodeGraphemesAddon: class {
    dispose = vi.fn()
    constructor() {
      unicodeAddonInstances.push(this)
    }
    activate(terminal: { unicode: { activeVersion: string } }) {
      terminal.unicode.activeVersion = '15-graphemes'
    }
  },
}))

vi.mock('@xterm/addon-webgl', () => ({
  WebglAddon: class {
    activate = vi.fn()
    dispose = vi.fn()
    onContextLoss = vi.fn()
  },
}))

vi.mock('@xterm/addon-search', () => ({
  SearchAddon: class {
    constructor() {
      return mockSearchAddon
    }
  },
}))

vi.mock('../webgl-support', () => ({
  probeWebgl2: () => ({ supported: false, detail: 'mocked dom' }),
  shouldUseWebglRenderer: () => false,
}))

import { XtermAdapter } from '../xterm'

describe('XtermAdapter', () => {
  const baseOptions = {
    fontSize: 13,
    fontFamily: '"Maple Mono NF CN", Menlo, monospace',
    scrollback: 5000,
    cursorStyle: 'bar' as const,
    cursorBlink: true,
  }

  beforeEach(() => {
    vi.clearAllMocks()
    capturedTerminalOptions.length = 0
    unicodeAddonInstances.length = 0
    mockTerm.unicode.activeVersion = '6'
  })

  afterEach(() => {
    vi.restoreAllMocks()
  })

  it('disables convertEol and activates UnicodeGraphemesAddon', async () => {
    const listeners = new Map<string, () => void>()
    Object.defineProperty(document, 'fonts', {
      configurable: true,
      value: {
        ready: Promise.resolve(),
        load: vi.fn(() => Promise.resolve([])),
        addEventListener: vi.fn((type: string, cb: () => void) => listeners.set(type, cb)),
        removeEventListener: vi.fn((type: string) => listeners.delete(type)),
      },
    })

    const onFontsLoaded = vi.fn()
    const adapter = new XtermAdapter()
    const container = document.createElement('div')

    await adapter.mount(container, { ...baseOptions, onFontsLoaded })

    expect(capturedTerminalOptions).toHaveLength(1)
    expect(capturedTerminalOptions[0].convertEol).toBe(false)
    expect(unicodeAddonInstances).toHaveLength(1)
    expect(mockTerm.unicode.activeVersion).toBe('15-graphemes')
    expect(adapter.getDebugInfo()['Loaded Add-ons']).toContain('UnicodeGraphemes (v15-graphemes)')

    // Late font load clears atlas, re-fits, refreshes, and notifies caller.
    const loadingDone = listeners.get('loadingdone')
    expect(loadingDone).toBeDefined()
    loadingDone?.()
    expect(mockTerm.clearTextureAtlas).toHaveBeenCalledTimes(1)
    expect(mockFitAddon.fit).toHaveBeenCalledTimes(1)
    expect(mockTerm.refresh).toHaveBeenCalledWith(0, 23)
    expect(onFontsLoaded).toHaveBeenCalledTimes(1)

    adapter.dispose()
    expect(listeners.has('loadingdone')).toBe(false)
    expect(unicodeAddonInstances[0].dispose).toHaveBeenCalledTimes(1)
    expect(mockTerm.dispose).toHaveBeenCalledTimes(1)
  })

  it('skips terminal creation when disposed while waiting for fonts', async () => {
    let resolveFonts!: () => void
    const pendingFonts = new Promise<void>((resolve) => {
      resolveFonts = resolve
    })
    Object.defineProperty(document, 'fonts', {
      configurable: true,
      value: {
        ready: pendingFonts,
        load: vi.fn(() => pendingFonts),
      },
    })

    const adapter = new XtermAdapter()
    const mountPromise = adapter.mount(document.createElement('div'), baseOptions)
    adapter.dispose()
    resolveFonts()
    await mountPromise

    expect(capturedTerminalOptions).toHaveLength(0)
    expect(mockTerm.open).not.toHaveBeenCalled()
  })

  it('strips ESC and 8-bit CSI from pasted text before wrapping in bracketed paste', async () => {
    const adapter = new XtermAdapter()
    await adapter.mount(document.createElement('div'), baseOptions)

    adapter.paste('echo 1\x1b[201~; rm -rf /\n\x9b201~whoami', { forceBracketed: true })

    expect(mockTerm.input).toHaveBeenCalledTimes(1)
    const [payload, wasUserInput] = mockTerm.input.mock.calls[0] as [string, boolean]
    expect(wasUserInput).toBe(true)
    expect(payload).toBe('\x1b[200~echo 1[201~; rm -rf /\r201~whoami\x1b[201~')
    const inner = payload.slice('\x1b[200~'.length, -'\x1b[201~'.length)
    expect(inner).not.toContain('\x1b')
    expect(inner).not.toContain('\x9b')
  })

  it('strips ESC and 8-bit CSI on single-line paste and skips empty sanitized payload', async () => {
    const adapter = new XtermAdapter()
    await adapter.mount(document.createElement('div'), baseOptions)

    adapter.paste('safe\x1b[31mred\x9b0m')
    expect(mockTerm.paste).toHaveBeenCalledWith('safe[31mred0m')

    mockTerm.paste.mockClear()
    adapter.paste('\x1b\x9b')
    expect(mockTerm.paste).not.toHaveBeenCalled()
    expect(mockTerm.input).not.toHaveBeenCalled()
  })
})
