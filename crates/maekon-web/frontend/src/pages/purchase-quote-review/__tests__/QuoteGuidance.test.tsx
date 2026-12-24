import { act, fireEvent, render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { StrictMode } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import i18n from '../../../i18n'
import type { LiveQuoteKey } from '../../../i18n/liveQuote'
import { QuoteGuidance } from '../GuidedQuoteReviewPage'

const invoke = vi.hoisted(() => vi.fn())
vi.mock('@tauri-apps/api/core', () => ({ invoke }))

const session = '12000000-ffff-4343-8111-e5d1507001da'
const price = { item: 'B-208', amount: 14_800, currency: 'KRW', unit: 'EA', cell: 'Quote!H18' }
const source = { attemptId: 'review', sourceId: 'choice', price, clear: vi.fn() }
function active(remaining_ms = 60_000, session_id = session) {
  return { outcome: 'guidance', session: { state: 'active', session_id, remaining_ms } }
}
function mount() {
  return render(
    <StrictMode>
      <QuoteGuidance source={source} />
    </StrictMode>,
  )
}
const guideText = (key: LiveQuoteKey) => i18n.t(`liveQuote:${key}`)
function button(key: LiveQuoteKey) {
  return screen.getByRole('button', { name: guideText(key) })
}
async function click(key: LiveQuoteKey) {
  await act(async () => {
    fireEvent.click(button(key))
  })
}
function commands() {
  return invoke.mock.calls.map(([name, { request }]) => {
    expect(name).toBe('review_purchase_quote')
    expect(request.action).toBe('guidance')
    return request.command
  })
}

describe('read-only quote session', () => {
  beforeEach(async () => {
    invoke.mockReset().mockResolvedValue({ outcome: 'guidance', session: { state: 'ended' } })
    source.clear.mockReset()
    await i18n.changeLanguage('en')
  })
  afterEach(() => {
    vi.useRealTimers()
    vi.unstubAllGlobals()
  })

  it.each([
    'en',
    'ko',
  ])('announces the default state and accepts keyboard denial without a start (%s)', async (language) => {
    await i18n.changeLanguage(language)
    const user = userEvent.setup()
    mount()
    expect(screen.getByRole('status')).toHaveTextContent(guideText('offer'))
    expect(button('start')).toHaveAccessibleDescription(expect.stringContaining(guideText('rights')))
    await user.tab()
    expect(button('deny')).toHaveFocus()
    await user.keyboard('[Enter]')
    expect(source.clear).toHaveBeenCalledWith('ended')
    expect(invoke).not.toHaveBeenCalled()
  })

  it('counts IPC, screen, microphone, input and network calls across consent and stop', async () => {
    vi.useFakeTimers()
    const media = { getDisplayMedia: vi.fn(), getUserMedia: vi.fn() }
    const fetch = vi.fn()
    const writeText = vi.fn()
    vi.stubGlobal('fetch', fetch)
    vi.stubGlobal(
      'navigator',
      Object.create(navigator, {
        mediaDevices: { value: media },
        clipboard: { value: { writeText } },
      }),
    )
    const counts = () =>
      [
        window.navigator.mediaDevices.getDisplayMedia,
        navigator.mediaDevices.getUserMedia,
        window.fetch,
        navigator.clipboard.writeText,
      ].map((fn) => vi.mocked(fn).mock.calls.length)
    // Positive controls exercise the same interception points without real devices.
    await navigator.mediaDevices.getDisplayMedia()
    await navigator.mediaDevices.getUserMedia()
    await window.fetch('/control')
    await navigator.clipboard.writeText('control')
    expect(counts()).toEqual([1, 1, 1, 1])
    for (const counter of [media.getDisplayMedia, media.getUserMedia, fetch, writeText]) counter.mockClear()
    invoke.mockResolvedValueOnce(active()).mockResolvedValueOnce(active(59_000)).mockResolvedValueOnce(active())
    mount()
    expect(commands()).toEqual([])
    expect(counts()).toEqual([0, 0, 0, 0])
    await click('start')
    expect(screen.getByRole('timer')).toHaveTextContent('60')
    await act(() => vi.advanceTimersByTimeAsync(1000))
    expect(screen.getByRole('timer')).toHaveTextContent('59')
    await click('refresh')
    expect(screen.getByRole('timer')).toHaveTextContent('60')
    expect(counts()).toEqual([0, 0, 0, 0])
    await click('stop')
    await act(() => vi.advanceTimersByTimeAsync(61_000))
    expect(commands()).toEqual([
      { action: 'start', attempt_id: 'review', source_id: 'choice' },
      { action: 'status', session_id: session },
      { action: 'refresh', session_id: session },
      { action: 'stop', session_id: session },
    ])
    expect(counts()).toEqual([0, 0, 0, 0])
    expect(source.clear).toHaveBeenCalledTimes(1)
  })

  it.each(['blur', 'pagehide', 'unmount'])('releases once on %s and never resumes on refocus', async (event) => {
    invoke.mockResolvedValueOnce(active())
    const page = mount()
    await click('start')
    if (event === 'unmount') page.unmount()
    else {
      fireEvent(window, new Event(event))
      fireEvent.keyDown(window, { key: 'Escape' })
      fireEvent.focus(window)
      expect(source.clear).toHaveBeenCalledTimes(1)
    }
    expect(commands().map((c) => c.action)).toEqual(['start', 'stop'])
  })

  it('cancels only the late ID when Esc beats the start response', async () => {
    let done!: (value: unknown) => void
    invoke.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          done = resolve
        }),
    )
    const page = mount()
    await click('start')
    fireEvent.keyDown(window, { key: 'Escape' })
    page.unmount()
    await act(async () => done(active()))
    expect(commands().at(-1)).toEqual({ action: 'stop', session_id: session })
    expect(source.clear).toHaveBeenCalledOnce()
  })

  it('expires locally if a status poll hangs', async () => {
    vi.useFakeTimers()
    invoke.mockResolvedValueOnce(active(1200)).mockImplementationOnce(() => new Promise(() => {}))
    mount()
    await click('start')
    await act(() => vi.advanceTimersByTimeAsync(1199))
    expect(source.clear).not.toHaveBeenCalled()
    await act(() => vi.advanceTimersByTimeAsync(1))
    expect(source.clear).toHaveBeenCalledWith('ended')
    expect(commands().at(-1)).toEqual({ action: 'stop', session_id: session })
  })

  it.each([
    [active(0), 'unavailable'],
    [active(60_001), 'unavailable'],
    [active(123, 'other'), 'unavailable'],
    [active(100, '99000000-ffff-4343-8111-e5d1507001da'), 'unavailable'],
    [{ outcome: 'guidance', session: { state: 'changed' } }, 'changed'],
    [{ outcome: 'guidance', session: { state: 'blocked' } }, 'blocked'],
    [{ outcome: 'guidance', session: { state: 'ended' } }, 'ended'],
  ] as const)('clears the source on a malformed, changed or expired reply %#', async (bad, reason) => {
    invoke.mockResolvedValueOnce(active()).mockResolvedValueOnce(bad)
    mount()
    await click('start')
    await click('refresh')
    expect(source.clear).toHaveBeenCalledWith(reason)
    expect(commands().at(-1)).toEqual({ action: 'stop', session_id: session })
  })

  it('wires push-to-talk voice turns to the active guidance session and tears down on stop', async () => {
    const focusSpy = vi.spyOn(document, 'hasFocus').mockReturnValue(true)
    try {
      await i18n.changeLanguage('ko')
      invoke
        .mockResolvedValueOnce(active())
        .mockResolvedValueOnce({
          outcome: 'voice',
          voice: { state: 'opened', session_generation: 1, turn_number: 1 },
        })
        .mockResolvedValueOnce({
          outcome: 'voice',
          voice: {
            state: 'completed',
            session_generation: 1,
            turn_number: 1,
            outcome: { kind: 'transcript', text: 'B-208 14800' },
          },
        })

      mount()
      await click('start')

      const consentBox = screen.getByTestId('live-ptt-consent')
      fireEvent.click(consentBox)

      const holdBtn = screen.getByTestId('live-ptt-button')
      await act(async () => {
        fireEvent.pointerDown(holdBtn, { button: 0 })
      })
      await act(async () => {
        fireEvent.pointerUp(holdBtn, { button: 0 })
      })

      expect(screen.getByTestId('live-ptt-status')).toHaveTextContent('B-208 14800')

      await click('stop')
      const actions = invoke.mock.calls.map(([, { request }]) => [request.action, request.command.action])
      expect(actions).toEqual([
        ['guidance', 'start'],
        ['voice', 'open'],
        ['voice', 'release'],
        ['guidance', 'stop'],
        ['voice', 'teardown'],
      ])
    } finally {
      focusSpy.mockRestore()
    }
  })
})
