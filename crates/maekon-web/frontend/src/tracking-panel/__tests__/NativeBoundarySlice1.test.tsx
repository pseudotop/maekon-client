import fs from 'node:fs'
import path from 'node:path'
import { act, fireEvent, screen, waitFor } from '@testing-library/react'
import { Route, Routes } from 'react-router-dom'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { renderWithProviders } from '../../__tests__/helpers/render-helpers'
import { HubSnapBottomBar, SNAP_VIEWPORT_MAX_WIDTH } from '../../components/shell/HubSnapBottomBar'
import HubWorkspaceBar from '../../components/shell/HubWorkspaceBar'
import i18n from '../../i18n'
import {
  FIRST_CLOSE_GUIDE_STORAGE_KEY,
  MAIN_HIDDEN_TO_TRAY_EVENT,
  TIMED_PAUSE_UNTIL_STORAGE_KEY,
  App as TrackingPanelApp,
} from '../App'

const { mockInvoke, mockEmit, mockListen, mockOuterPosition, mockSetPosition, mockSetSize, mockCurrentMonitor } =
  vi.hoisted(() => ({
    mockInvoke: vi.fn(),
    mockEmit: vi.fn(),
    mockListen: vi.fn(),
    mockOuterPosition: vi.fn(),
    mockSetPosition: vi.fn(),
    mockSetSize: vi.fn(),
    mockCurrentMonitor: vi.fn(),
  }))

vi.mock('@tauri-apps/api/core', () => ({
  invoke: (...args: unknown[]) => mockInvoke(...args),
}))

vi.mock('@tauri-apps/api/event', () => ({
  emit: (...args: unknown[]) => mockEmit(...args),
  listen: (...args: unknown[]) => mockListen(...args),
}))

vi.mock('@tauri-apps/api/window', () => ({
  currentMonitor: () => mockCurrentMonitor(),
  getCurrentWindow: () => ({
    outerPosition: (...args: unknown[]) => mockOuterPosition(...args),
    scaleFactor: vi.fn().mockResolvedValue(1),
    setPosition: (...args: unknown[]) => mockSetPosition(...args),
    setSize: (...args: unknown[]) => mockSetSize(...args),
    startDragging: vi.fn(),
  }),
}))

vi.mock('@tauri-apps/api/dpi', () => ({
  LogicalPosition: class {
    constructor(
      readonly x: number,
      readonly y: number,
    ) {}
  },
  LogicalSize: class {
    constructor(
      readonly width: number,
      readonly height: number,
    ) {}
  },
}))

describe('MK-LIFECYCLE-02.1 Slice 1 — Native Tauri Window, Close-to-Tray & Halo Boundary Alignment', () => {
  const originalInnerWidth = window.innerWidth
  let listeners: Record<string, Array<(event: { payload?: unknown }) => void>> = {}
  let pausedState = false

  beforeEach(async () => {
    window.localStorage.clear()
    window.sessionStorage.clear()
    listeners = {}
    pausedState = false
    mockInvoke.mockReset()
    mockEmit.mockReset().mockResolvedValue(undefined)
    mockListen.mockReset().mockImplementation((event: string, cb: (evt: { payload?: unknown }) => void) => {
      listeners[event] = listeners[event] ?? []
      listeners[event].push(cb)
      return Promise.resolve(() => {
        listeners[event] = (listeners[event] ?? []).filter((fn) => fn !== cb)
      })
    })
    mockOuterPosition.mockReset().mockResolvedValue({ x: 830, y: 924 })
    mockSetPosition.mockReset().mockResolvedValue(undefined)
    mockSetSize.mockReset().mockResolvedValue(undefined)
    mockCurrentMonitor.mockReset().mockResolvedValue({
      workArea: { position: { x: 0, y: 0 }, size: { width: 1920, height: 1040 } },
    })
    mockInvoke.mockImplementation((cmd: string) => {
      if (cmd === 'get_capture_status') {
        return Promise.resolve({
          paused: pausedState,
          indicator_visible: true,
          consent_granted: true,
          permitted: true,
        })
      }
      if (cmd === 'toggle_capture_pause') {
        pausedState = !pausedState
        return Promise.resolve({
          paused: pausedState,
          indicator_visible: true,
          consent_granted: true,
          permitted: true,
        })
      }
      if (cmd === 'get_connection_status') {
        return Promise.resolve({ server: false, llm: false, cli: false })
      }
      if (cmd === 'get_pending_suggestion_count') {
        return Promise.resolve(0)
      }
      if (cmd === 'get_panel_position') {
        return Promise.resolve(null)
      }
      return Promise.resolve(undefined)
    })
    Object.defineProperty(window, 'innerWidth', { configurable: true, writable: true, value: 1280 })
    await i18n.changeLanguage('en')
  })

  afterEach(() => {
    Object.defineProperty(window, 'innerWidth', { configurable: true, writable: true, value: originalInnerWidth })
    vi.restoreAllMocks()
  })

  it('configures Tauri main window minWidth < 720px and deduplicates top vs bottom 4-Hub switchers in <720px snap mode', () => {
    const tauriConfPath = path.resolve(__dirname, '../../../../../../src-tauri/tauri.conf.json')
    const tauriConf = JSON.parse(fs.readFileSync(tauriConfPath, 'utf-8')) as {
      app: { windows: Array<{ label: string; minWidth: number }> }
    }
    const mainWin = tauriConf.app.windows.find((w) => w.label === 'main')
    expect(mainWin).toBeDefined()
    expect(mainWin?.minWidth).toBeLessThan(SNAP_VIEWPORT_MAX_WIDTH + 1)
    expect(mainWin?.minWidth).toBeGreaterThanOrEqual(400)

    // Positive desktop control (>=720px): top 4-Hub switcher is visible, bottom snap bar is unmounted.
    Object.defineProperty(window, 'innerWidth', { configurable: true, writable: true, value: 960 })
    renderWithProviders(
      <Routes>
        <Route
          path="*"
          element={
            <>
              <HubWorkspaceBar />
              <HubSnapBottomBar />
            </>
          }
        />
      </Routes>,
      { routerProps: { initialEntries: ['/overview'] } },
    )
    expect(screen.getByTestId('hub-top-switcher')).toBeInTheDocument()
    expect(screen.getByTestId('hub-segmented-tabs')).toBeInTheDocument()
    expect(screen.queryByTestId('hub-snap-bottom-bar')).not.toBeInTheDocument()

    // Half-screen Excel snap (<720px): bottom 4-Hub bar mounts AND top duplicate 4-Hub switcher collapses,
    // while keeping compact sub-destination tabs intact.
    act(() => {
      Object.defineProperty(window, 'innerWidth', { configurable: true, writable: true, value: 640 })
      window.dispatchEvent(new Event('resize'))
    })
    expect(screen.queryByTestId('hub-top-switcher')).not.toBeInTheDocument()
    expect(screen.getByTestId('hub-segmented-tabs')).toBeInTheDocument()
    expect(screen.getByTestId('hub-snap-bottom-bar')).toBeInTheDocument()
  })

  it('displays the surviving Halo first-close guide banner once with dynamic window resize, and suppresses it on repeat closes', async () => {
    renderWithProviders(<TrackingPanelApp />)
    await waitFor(() => {
      expect(listeners[MAIN_HIDDEN_TO_TRAY_EVENT]?.length).toBeGreaterThan(0)
    })

    // Initial compact mount must NOT spuriously resize the 260x36 window.
    expect(mockSetSize).not.toHaveBeenCalled()

    // First main-window close-to-tray event -> surviving Halo Pill shows guide & grows native window above 36px.
    act(() => {
      for (const cb of listeners[MAIN_HIDDEN_TO_TRAY_EVENT] ?? []) {
        cb({})
      }
    })

    expect(screen.getByTestId('halo-first-close-guide')).toBeInTheDocument()
    expect(window.localStorage.getItem(FIRST_CLOSE_GUIDE_STORAGE_KEY)).toBe('1')
    await waitFor(() => {
      expect(mockSetSize).toHaveBeenCalledWith(expect.objectContaining({ width: 300, height: 108 }))
    })

    // Dismissing restores exact compact 260x36 geometry.
    fireEvent.click(screen.getByTestId('halo-first-close-dismiss'))
    expect(screen.queryByTestId('halo-first-close-guide')).not.toBeInTheDocument()
    await waitFor(() => {
      expect(mockSetSize).toHaveBeenLastCalledWith(expect.objectContaining({ width: 260, height: 36 }))
    })

    // Falsification: second close-to-tray event must NOT re-open the guide banner.
    act(() => {
      for (const cb of listeners[MAIN_HIDDEN_TO_TRAY_EVENT] ?? []) {
        cb({})
      }
    })
    expect(screen.queryByTestId('halo-first-close-guide')).not.toBeInTheDocument()
  })

  it('resizes native Halo window for compact privacy card, uses calm local-mode dot, and resets timed pause on external resume', async () => {
    renderWithProviders(<TrackingPanelApp />)
    await waitFor(() => {
      expect(listeners['overlay:capture-state-changed']?.length).toBeGreaterThan(0)
    })

    // Local-only mode (0/3 optional lanes) must use calm neutral indicator, never scary bg-status-error.
    const laneDot = screen.getByTestId('halo-lane-indicator')
    expect(laneDot.className).toContain('bg-content-tertiary')
    expect(laneDot.className).not.toContain('bg-status-error')

    // Opening compact privacy card grows native Tauri window height above 36px so card is never clipped.
    fireEvent.click(screen.getByTestId('halo-privacy-trigger'))
    expect(screen.getByTestId('halo-privacy-hover-card')).toBeInTheDocument()
    await waitFor(() => {
      expect(mockSetSize).toHaveBeenCalledWith(expect.objectContaining({ width: 300, height: 152 }))
    })

    // Start 30m timed pause -> persists deadline in localStorage.
    await act(async () => {
      fireEvent.click(screen.getByTestId('halo-pause-30m'))
    })
    expect(screen.getByTestId('halo-pause-countdown')).toHaveTextContent('30m')
    expect(Number(window.localStorage.getItem(TIMED_PAUSE_UNTIL_STORAGE_KEY))).toBeGreaterThan(Date.now())

    // Falsification: resuming capture externally (from System Tray or Studio) must immediately clear countdown & storage.
    act(() => {
      for (const cb of listeners['overlay:capture-state-changed'] ?? []) {
        cb({
          payload: {
            paused: false,
            indicator_visible: true,
            consent_granted: true,
            permitted: true,
          },
        })
      }
    })
    expect(screen.queryByTestId('halo-pause-countdown')).not.toBeInTheDocument()
    expect(window.localStorage.getItem(TIMED_PAUSE_UNTIL_STORAGE_KEY)).toBeNull()

    // Closing compact privacy card snaps native Tauri window back to 260x36.
    fireEvent.click(screen.getByTestId('halo-privacy-close'))
    await waitFor(() => {
      expect(mockSetSize).toHaveBeenLastCalledWith(expect.objectContaining({ width: 260, height: 36 }))
    })
  })
})
