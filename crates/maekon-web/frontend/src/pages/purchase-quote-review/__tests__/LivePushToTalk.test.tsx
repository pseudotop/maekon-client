import { act, cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import i18n from '../../../i18n'
import { liveVoice } from '../../../i18n/liveVoice'
import {
  LivePushToTalk,
  type LiveVoiceAbortReason,
  type LiveVoiceHandoff,
  type LiveVoiceOutcome,
  type LiveVoiceTransport,
} from '../LivePushToTalk'

function createHarness() {
  const opens: Array<{ gen: number; turn: number }> = []
  const releases: Array<{ gen: number; turn: number }> = []
  const aborts: Array<{ gen: number; turn: number; reason: LiveVoiceAbortReason }> = []
  let teardowns = 0
  let nextOpen: { ok: true } | { ok: false; reason: 'device_unavailable' | 'model_not_installed' } = {
    ok: true,
  }
  let pendingRelease: ((outcome: LiveVoiceOutcome) => void) | null = null

  const transport: LiveVoiceTransport = {
    open: (gen, turn) => {
      opens.push({ gen, turn })
      return Promise.resolve(nextOpen)
    },
    release: (gen, turn) => {
      releases.push({ gen, turn })
      return new Promise<LiveVoiceOutcome>((resolve) => {
        pendingRelease = resolve
      })
    },
    abort: (gen, turn, reason) => {
      aborts.push({ gen, turn, reason })
    },
    teardown: () => {
      teardowns += 1
    },
  }

  return {
    transport,
    opens,
    releases,
    aborts,
    getTeardowns: () => teardowns,
    setNextOpen: (reply: typeof nextOpen) => {
      nextOpen = reply
    },
    resolveRelease: async (outcome: LiveVoiceOutcome) => {
      await act(async () => {
        pendingRelease?.(outcome)
      })
    },
  }
}

describe('LivePushToTalk (#14446)', () => {
  beforeEach(async () => {
    vi.useFakeTimers()
    vi.spyOn(document, 'hasFocus').mockReturnValue(true)
    await i18n.changeLanguage('ko')
  })

  afterEach(() => {
    cleanup()
    vi.restoreAllMocks()
    vi.useRealTimers()
  })

  it('keeps microphone reads at zero before consent and announces Korean/English screen-reader states across pointer hold and release', async () => {
    const harness = createHarness()
    const handoffs: LiveVoiceHandoff[] = []

    render(
      <LivePushToTalk
        sessionGeneration={4}
        transport={harness.transport}
        partialPreview={{ sessionGeneration: 4, turnNumber: 1, text: '이번 달' }}
        onFinalHandoff={(h) => handoffs.push(h)}
      />,
    )

    const status = screen.getByTestId('live-ptt-status')
    const button = screen.getByTestId('live-ptt-button')
    const consent = screen.getByTestId('live-ptt-consent')

    expect(status).toHaveAttribute('role', 'status')
    expect(status).toHaveTextContent(liveVoice.ko.statusConsentNeeded)
    expect(button).toBeDisabled()
    fireEvent.pointerDown(button, { button: 0 })
    expect(harness.opens).toHaveLength(0)

    // Grant voice consent for this session.
    fireEvent.click(consent)
    expect(status).toHaveTextContent(liveVoice.ko.statusIdle)
    expect(button).not.toBeDisabled()

    // Pointer hold opens microphone for (session 4, turn 1).
    await act(async () => {
      fireEvent.pointerDown(button, { button: 0 })
    })
    expect(harness.opens).toEqual([{ gen: 4, turn: 1 }])
    expect(button).toHaveAttribute('aria-pressed', 'true')
    expect(status).toHaveTextContent(liveVoice.ko.statusRecording)
    expect(screen.getByTestId('live-ptt-stop-hint')).toHaveTextContent(liveVoice.ko.stopHint)
    expect(screen.getByTestId('live-ptt-partial')).toHaveTextContent('이번 달')
    // Partial preview never triggers final handoff.
    expect(handoffs).toHaveLength(0)

    // Switch language to English live and verify screen-reader status updates cleanly.
    await act(async () => {
      await i18n.changeLanguage('en')
    })
    expect(status).toHaveTextContent(liveVoice.en.statusRecording)

    // Pointer release closes capture first and enters local recognition state.
    await act(async () => {
      fireEvent.pointerUp(button)
    })
    expect(harness.releases).toEqual([{ gen: 4, turn: 1 }])
    expect(button).toHaveAttribute('aria-pressed', 'false')
    expect(status).toHaveTextContent(liveVoice.en.statusTranscribing)

    await harness.resolveRelease({ kind: 'transcript', text: '  이번 달 단가 보여 줘  ' })
    expect(handoffs).toEqual([
      {
        sessionGeneration: 4,
        turnNumber: 1,
        outcome: { kind: 'transcript', text: '이번 달 단가 보여 줘' },
      },
    ])
    expect(status).toHaveTextContent('이번 달 단가 보여 줘')
  })

  it('ignores keyboard repeat without duplicate streams and aborts on missing keyup, Escape, pointer cancel, and focus loss', async () => {
    const harness = createHarness()
    const handoffs: LiveVoiceHandoff[] = []

    render(
      <LivePushToTalk
        sessionGeneration={2}
        transport={harness.transport}
        missingKeyUpMs={500}
        maxDurationMs={15_000}
        onFinalHandoff={(h) => handoffs.push(h)}
      />,
    )

    fireEvent.click(screen.getByTestId('live-ptt-consent'))
    const button = screen.getByTestId('live-ptt-button')

    // 1. Space hold + repeated keydown + competing pointer press -> single stream open.
    await act(async () => {
      fireEvent.keyDown(button, { key: ' ', repeat: false })
    })
    await act(async () => {
      fireEvent.keyDown(button, { key: ' ', repeat: true })
      fireEvent.pointerDown(button, { button: 0 })
    })
    expect(harness.opens).toEqual([{ gen: 2, turn: 1 }])

    // Missing keyup watchdog closes the stream and discards incomplete audio.
    await act(async () => {
      vi.advanceTimersByTime(500)
    })
    expect(harness.aborts).toContainEqual({ gen: 2, turn: 1, reason: 'missing_key_up' })
    expect(screen.getByTestId('live-ptt-status')).toHaveTextContent(liveVoice.ko.statusCancelled_missing_key_up)

    // 2. Escape cancels active keyboard hold.
    await act(async () => {
      fireEvent.keyDown(button, { key: 'Enter', repeat: false })
    })
    await act(async () => {
      fireEvent.keyDown(button, { key: 'Escape' })
    })
    expect(harness.aborts).toContainEqual({ gen: 2, turn: 2, reason: 'escape' })

    // 3. Pointer cancel and window focus loss abort immediately.
    await act(async () => {
      fireEvent.pointerDown(button, { button: 0 })
    })
    await act(async () => {
      fireEvent.pointerCancel(button)
    })
    expect(harness.aborts).toContainEqual({ gen: 2, turn: 3, reason: 'pointer_cancel' })

    await act(async () => {
      fireEvent.pointerDown(button, { button: 0 })
    })
    await act(async () => {
      fireEvent.blur(window)
    })
    expect(harness.aborts).toContainEqual({ gen: 2, turn: 4, reason: 'focus_lost' })

    // 4. 15-second ceiling stops without auto-resume.
    await act(async () => {
      fireEvent.pointerDown(button, { button: 0 })
    })
    await act(async () => {
      vi.advanceTimersByTime(15_000)
    })
    expect(harness.aborts).toContainEqual({ gen: 2, turn: 5, reason: 'max_duration_reached' })
    expect(button).toHaveAttribute('aria-pressed', 'false')
    expect(handoffs).toHaveLength(5)
  })

  it('aborts pending transcription on consent revocation, device unplug, or session change and suppresses late prior-session results', async () => {
    const harness = createHarness()
    const handoffs: LiveVoiceHandoff[] = []

    const view = render(
      <LivePushToTalk
        sessionGeneration={9}
        transport={harness.transport}
        deviceConnected={true}
        onFinalHandoff={(h) => handoffs.push(h)}
      />,
    )

    const consent = screen.getByTestId('live-ptt-consent')
    const button = screen.getByTestId('live-ptt-button')
    fireEvent.click(consent)

    // 1. Mid-transcription consent revocation drops the late transcript.
    await act(async () => {
      fireEvent.pointerDown(button, { button: 0 })
    })
    await act(async () => {
      fireEvent.pointerUp(button)
    })
    fireEvent.click(consent) // revoke consent while STT is running
    expect(harness.aborts).toContainEqual({ gen: 9, turn: 1, reason: 'permission_revoked' })
    await harness.resolveRelease({ kind: 'transcript', text: '철회 뒤 늦은 결과' })
    expect(handoffs).toEqual([
      {
        sessionGeneration: 9,
        turnNumber: 1,
        outcome: { kind: 'cancelled', reason: 'permission_revoked' },
      },
    ])

    // 2. Device unplug while recording immediately aborts.
    fireEvent.click(consent)
    await act(async () => {
      fireEvent.pointerDown(button, { button: 0 })
    })
    view.rerender(
      <LivePushToTalk
        sessionGeneration={9}
        transport={harness.transport}
        deviceConnected={false}
        onFinalHandoff={(h) => handoffs.push(h)}
      />,
    )
    expect(harness.aborts).toContainEqual({ gen: 9, turn: 2, reason: 'device_disconnected' })

    // 3. Reconnect device, release turn, then advance sessionGeneration before STT finishes -> late result ignored.
    view.rerender(
      <LivePushToTalk
        sessionGeneration={9}
        transport={harness.transport}
        deviceConnected={true}
        onFinalHandoff={(h) => handoffs.push(h)}
      />,
    )
    await act(async () => {
      fireEvent.pointerDown(button, { button: 0 })
    })
    await act(async () => {
      fireEvent.pointerUp(button)
    })
    view.rerender(
      <LivePushToTalk
        sessionGeneration={10}
        transport={harness.transport}
        deviceConnected={true}
        onFinalHandoff={(h) => handoffs.push(h)}
      />,
    )
    await harness.resolveRelease({ kind: 'transcript', text: '이전 세션 결과' })
    expect(handoffs.some((h) => h.outcome.kind === 'transcript')).toBe(false)

    view.unmount()
    expect(harness.getTeardowns()).toBe(1)
  })

  it('preserves fallback text input without network or auto-download when model is missing or recognition fails', async () => {
    const harness = createHarness()
    const submitted: string[] = []
    const handoffs: LiveVoiceHandoff[] = []

    const view = render(
      <LivePushToTalk
        sessionGeneration={1}
        transport={harness.transport}
        modelReady={false}
        onTextSubmit={(value) => submitted.push(value)}
        onFinalHandoff={(h) => handoffs.push(h)}
      />,
    )

    fireEvent.click(screen.getByTestId('live-ptt-consent'))
    expect(screen.getByTestId('live-ptt-button')).toBeDisabled()
    expect(screen.getByTestId('live-ptt-fallback-notice')).toHaveTextContent(
      liveVoice.ko.unavailable_model_not_installed,
    )
    expect(harness.opens).toHaveLength(0)

    // Fallback text input works immediately while voice is unavailable.
    const input = screen.getByTestId('live-ptt-fallback-input')
    fireEvent.change(input, { target: { value: '  이번 달 단가 보여 줘  ' } })
    fireEvent.click(screen.getByTestId('live-ptt-fallback-submit'))
    expect(submitted).toEqual(['이번 달 단가 보여 줘'])

    // Enable local model and verify whitespace transcript becomes Silence and recognition_error recovers cleanly.
    view.rerender(
      <LivePushToTalk
        sessionGeneration={1}
        transport={harness.transport}
        modelReady={true}
        onTextSubmit={(value) => submitted.push(value)}
        onFinalHandoff={(h) => handoffs.push(h)}
      />,
    )
    const button = screen.getByTestId('live-ptt-button')
    await act(async () => {
      fireEvent.keyDown(button, { key: ' ', repeat: false })
    })
    await act(async () => {
      fireEvent.keyUp(button, { key: ' ' })
    })
    await harness.resolveRelease({ kind: 'transcript', text: '   ' })
    expect(handoffs[0]).toEqual({
      sessionGeneration: 1,
      turnNumber: 1,
      outcome: { kind: 'silence' },
    })

    await act(async () => {
      fireEvent.pointerDown(button, { button: 0 })
    })
    await act(async () => {
      fireEvent.pointerUp(button)
    })
    await harness.resolveRelease({ kind: 'recognition_error' })
    expect(screen.getByTestId('live-ptt-fallback-notice')).toHaveTextContent(liveVoice.ko.unavailable_recognition_error)
  })
})
