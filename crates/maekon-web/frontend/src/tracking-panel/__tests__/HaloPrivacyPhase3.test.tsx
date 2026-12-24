import { act, fireEvent, screen } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { renderWithProviders } from '../../__tests__/helpers/render-helpers'
import { App } from '../App'

const mockInvoke = vi.fn()
const mockEmit = vi.fn()
const mockListen = vi.fn()

vi.mock('@tauri-apps/api/core', () => ({
  invoke: (...args: unknown[]) => mockInvoke(...args),
}))

vi.mock('@tauri-apps/api/event', () => ({
  emit: (...args: unknown[]) => mockEmit(...args),
  listen: (...args: unknown[]) => mockListen(...args),
}))

vi.mock('@tauri-apps/api/window', () => ({
  currentMonitor: vi.fn().mockResolvedValue({
    workArea: { position: { x: 0, y: 0 }, size: { width: 1920, height: 1040 } },
  }),
  getCurrentWindow: () => ({
    outerPosition: vi.fn().mockResolvedValue({ x: 0, y: 0 }),
    scaleFactor: vi.fn().mockResolvedValue(1),
    setPosition: vi.fn().mockResolvedValue(undefined),
    setSize: vi.fn().mockResolvedValue(undefined),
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

describe('Phase 3 Tracking Halo — 1s Privacy Hover, 30m Timed Pause & 10s Resume Pre-Notice', () => {
  let pausedState = false

  beforeEach(() => {
    vi.useFakeTimers()
    pausedState = false
    mockInvoke.mockReset()
    mockEmit.mockReset().mockResolvedValue(undefined)
    mockListen.mockReset().mockResolvedValue(vi.fn())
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
        return Promise.resolve({ server: true, llm: true, cli: true })
      }
      if (cmd === 'get_pending_suggestion_count') {
        return Promise.resolve(1)
      }
      if (cmd === 'get_panel_position') {
        return Promise.resolve(null)
      }
      return Promise.resolve(undefined)
    })
  })

  afterEach(() => {
    vi.useRealTimers()
    vi.clearAllMocks()
  })

  it('falsification control: cancels privacy hover card if pointer leaves before 1000ms, and opens at >=1000ms', async () => {
    const { container } = renderWithProviders(<App />)
    await act(async () => {
      await Promise.resolve()
    })

    const halo = container.querySelector('[data-visual-region="floating-bar-anchor"]') as HTMLElement
    expect(halo).toBeTruthy()

    // Negative control: hover for 700ms (< 1000ms) then leave -> card must NOT open
    fireEvent.mouseEnter(halo)
    act(() => {
      vi.advanceTimersByTime(700)
    })
    fireEvent.mouseLeave(halo)
    act(() => {
      vi.advanceTimersByTime(1500)
    })
    expect(screen.queryByTestId('halo-privacy-hover-card')).not.toBeInTheDocument()

    // Positive control: hover continuously for 1000ms -> privacy card opens
    fireEvent.mouseEnter(halo)
    act(() => {
      vi.advanceTimersByTime(1000)
    })
    expect(screen.getByTestId('halo-privacy-hover-card')).toBeInTheDocument()
  })

  it('runs 30m timed pause, shows 10s pre-resume warning with +30m extend, and auto-resumes at 0s', async () => {
    renderWithProviders(<App />)
    await act(async () => {
      await Promise.resolve()
    })

    // Open privacy card via button
    fireEvent.click(screen.getByTestId('halo-privacy-trigger'))
    expect(screen.getByTestId('halo-privacy-hover-card')).toBeInTheDocument()

    // Start 30m timed pause
    await act(async () => {
      fireEvent.click(screen.getByTestId('halo-pause-30m'))
    })
    expect(mockInvoke).toHaveBeenCalledWith('toggle_capture_pause', undefined)
    expect(screen.getByTestId('halo-pause-countdown')).toHaveTextContent('30m')
    expect(screen.queryByTestId('halo-resume-warning')).not.toBeInTheDocument()

    // Advance 1792s -> 8s remaining (<= 10s pre-resume warning threshold)
    await act(async () => {
      vi.advanceTimersByTime(1792 * 1000)
    })
    expect(screen.getByTestId('halo-resume-warning')).toHaveTextContent('Resuming in 8s')

    // Click +30m extension -> resets to 30m and hides pre-resume warning
    await act(async () => {
      fireEvent.click(screen.getByTestId('halo-extend-30m'))
    })
    expect(screen.getByTestId('halo-pause-countdown')).toHaveTextContent('30m')
    expect(screen.queryByTestId('halo-resume-warning')).not.toBeInTheDocument()

    // Advance full 1800s -> auto-resumes capture at 0s
    await act(async () => {
      vi.advanceTimersByTime(1800 * 1000)
    })
    expect(screen.queryByTestId('halo-pause-countdown')).not.toBeInTheDocument()
    expect(pausedState).toBe(false)
  })

  it('opens main Studio window directly to /privacy/data when Exclusion rules is clicked', async () => {
    renderWithProviders(<App />)
    await act(async () => {
      await Promise.resolve()
    })

    fireEvent.click(screen.getByTestId('halo-privacy-trigger'))
    await act(async () => {
      fireEvent.click(screen.getByTestId('halo-open-privacy'))
    })

    expect(mockInvoke).toHaveBeenCalledWith('show_main_window', undefined)
    expect(mockEmit).toHaveBeenCalledWith('navigate', '/privacy/data')
  })
})
