import { act, cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import i18n from '../../../i18n'
import { liveCorrection } from '../../../i18n/liveCorrection'
import { type ImmediateStopCause, LiveCorrectionBar } from '../LiveCorrectionBar'

describe('LiveCorrectionBar (#14448)', () => {
  beforeEach(async () => {
    await i18n.changeLanguage('ko')
  })

  afterEach(() => {
    cleanup()
  })

  it('shows voice-stop availability accurately and keeps keyboard input, Stop button, and Escape active outside voice recording', async () => {
    const submitted: string[] = []
    const stops: ImmediateStopCause[] = []
    let editBegun = 0

    const view = render(
      <LiveCorrectionBar
        turnNumber={2}
        recordingActive={false}
        uiState={{ kind: 'awaiting_approval', revision: 1, target: 'B-208@7/2026-12.confirmed' }}
        onBeginEdit={() => {
          editBegun += 1
        }}
        onSubmitTextInstruction={(txt) => {
          submitted.push(txt)
        }}
        onImmediateStop={(cause) => {
          stops.push(cause)
        }}
      />,
    )

    expect(screen.getByTestId('live-correction-voice-stop-hint')).toHaveAttribute('data-recording-active', 'false')
    expect(screen.getByTestId('live-correction-voice-stop-hint')).toHaveTextContent(
      liveCorrection.ko.voiceStopInactiveHint,
    )

    // Typing starts an edit turn once to hold pending execution immediately, then submits cleanly.
    const input = screen.getByTestId('live-correction-text-input')
    fireEvent.change(input, { target: { value: '옆 칸으로' } })
    fireEvent.change(input, { target: { value: '그거 말고 옆 칸으로' } })
    expect(editBegun).toBe(1)
    fireEvent.click(screen.getByTestId('live-correction-submit-button'))
    expect(submitted).toEqual(['그거 말고 옆 칸으로'])

    // Stop button and Escape key deliver immediate stop without waiting for STT.
    fireEvent.click(screen.getByTestId('live-correction-stop-button'))
    fireEvent.keyDown(document, { key: 'Escape' })
    expect(stops).toEqual(['button', 'escape'])

    // Switching to recordingActive=true and English updates the voice-stop hint and status.
    await act(async () => {
      await i18n.changeLanguage('en')
    })
    view.rerender(
      <LiveCorrectionBar
        turnNumber={3}
        recordingActive={true}
        uiState={{ kind: 'held_superseded' }}
        onSubmitTextInstruction={vi.fn()}
        onImmediateStop={vi.fn()}
      />,
    )
    expect(screen.getByTestId('live-correction-voice-stop-hint')).toHaveAttribute('data-recording-active', 'true')
    expect(screen.getByTestId('live-correction-voice-stop-hint')).toHaveTextContent(
      liveCorrection.en.voiceStopActiveHint,
    )
    expect(screen.getByRole('status')).toHaveTextContent(liveCorrection.en.statusHeldSuperseded)
  })

  it('renders ambiguity single-prompt, source conflict hold, and post-write indeterminate warnings in Korean and English', async () => {
    const view = render(
      <LiveCorrectionBar
        turnNumber={4}
        recordingActive={false}
        uiState={{ kind: 'source_conflict', reason: '148,000 KRW != 14,800 KRW' }}
        onSubmitTextInstruction={vi.fn()}
        onImmediateStop={vi.fn()}
      />,
    )

    expect(screen.getByTestId('live-correction-bar')).toHaveAttribute('data-correction-state', 'source_conflict')
    expect(screen.getByRole('status')).toHaveTextContent('148,000 KRW != 14,800 KRW')

    view.rerender(
      <LiveCorrectionBar
        turnNumber={5}
        recordingActive={false}
        uiState={{ kind: 'ambiguous_once', reason: 'multiple_neighbor_cells' }}
        onSubmitTextInstruction={vi.fn()}
        onImmediateStop={vi.fn()}
      />,
    )
    expect(screen.getByTestId('live-correction-bar')).toHaveAttribute('data-correction-state', 'ambiguous_once')

    await act(async () => {
      await i18n.changeLanguage('en')
    })
    view.rerender(
      <LiveCorrectionBar
        turnNumber={6}
        recordingActive={false}
        uiState={{ kind: 'post_write_indeterminate' }}
        onSubmitTextInstruction={vi.fn()}
        onImmediateStop={vi.fn()}
      />,
    )
    expect(screen.getByRole('status')).toHaveTextContent(liveCorrection.en.statusPostWriteIndeterminate)
  })
})
