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
})
