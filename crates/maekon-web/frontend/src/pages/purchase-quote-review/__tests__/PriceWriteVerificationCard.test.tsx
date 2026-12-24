import { act, cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import i18n from '../../../i18n'
import { priceWriteVerification } from '../../../i18n/priceWriteVerification'
import { PriceWriteVerificationCard } from '../PriceWriteVerificationCard'

describe('PriceWriteVerificationCard (#14445)', () => {
  beforeEach(async () => {
    await i18n.changeLanguage('ko')
  })

  afterEach(() => {
    cleanup()
  })

  it('separates target match from explicit human confirmation and shows unsaved notice in Korean and English', async () => {
    const confirmed: string[] = []

    const view = render(
      <PriceWriteVerificationCard
        ephemeralTaskId="task-02-3-match"
        quoteRevision="v3"
        itemCode="B-208"
        expectedPriceDisplay="14,800원/EA"
        targetSummary="12월 · B-208 · 확정 단가"
        unsavedExternalForm={true}
        state={{ kind: 'matched', observedText: '14,800원', userConfirmed: false }}
        onConfirmResult={(id) => {
          confirmed.push(id)
        }}
        onInspectTarget={vi.fn()}
        onStartOver={vi.fn()}
      />,
    )

    expect(screen.getByRole('status')).toHaveTextContent(priceWriteVerification.ko.statusMatchedPendingHuman)
    expect(screen.getByTestId('price-write-unsaved-badge')).toHaveTextContent(priceWriteVerification.ko.unsavedBadge)
    expect(screen.queryByTestId('price-write-user-confirmed-badge')).toBeNull()
    expect(screen.queryByTestId('suggestion-undo-button')).toBeNull()

    fireEvent.click(screen.getByTestId('price-write-confirm-result-button'))
    expect(confirmed).toEqual(['task-02-3-match'])

    await act(async () => {
      await i18n.changeLanguage('en')
    })
    view.rerender(
      <PriceWriteVerificationCard
        ephemeralTaskId="task-02-3-match"
        quoteRevision="v3"
        itemCode="B-208"
        expectedPriceDisplay="14,800 KRW/EA"
        targetSummary="Dec 2026 · B-208 · Confirmed price"
        unsavedExternalForm={true}
        state={{ kind: 'matched', observedText: '14,800', userConfirmed: true }}
        onConfirmResult={vi.fn()}
        onInspectTarget={vi.fn()}
        onStartOver={vi.fn()}
      />,
    )

    expect(screen.getByRole('status')).toHaveTextContent(priceWriteVerification.en.statusMatchedHumanConfirmed)
    expect(screen.getByTestId('price-write-user-confirmed-badge')).toHaveTextContent(
      priceWriteVerification.en.confirmedBadge,
    )
    expect(screen.queryByTestId('price-write-confirm-result-button')).toBeNull()
  })

  it('offers only Inspect Target and Start Over on mismatch without suggestion 5-second undo or confirm', () => {
    const inspected: string[] = []
    const restarted: string[] = []

    render(
      <PriceWriteVerificationCard
        ephemeralTaskId="task-02-3-mismatch"
        quoteRevision="v3"
        itemCode="B-208"
        expectedPriceDisplay="14,800원/EA"
        targetSummary="12월 · B-208 · 확정 단가"
        unsavedExternalForm={true}
        state={{ kind: 'mismatch', observedText: '1,480', reason: 'numeric_value_mismatch' }}
        onConfirmResult={vi.fn()}
        onInspectTarget={(id) => {
          inspected.push(id)
        }}
        onStartOver={(id) => {
          restarted.push(id)
        }}
      />,
    )

    expect(screen.getByTestId('price-write-verification-card')).toHaveAttribute('data-verification-kind', 'mismatch')
    expect(screen.queryByTestId('price-write-confirm-result-button')).toBeNull()
    expect(screen.queryByTestId('price-write-user-confirmed-badge')).toBeNull()
    expect(screen.getByTestId('price-write-no-undo-notice')).toHaveTextContent(
      priceWriteVerification.ko.noExternalUndoNotice,
    )

    fireEvent.click(screen.getByTestId('price-write-inspect-target-button'))
    fireEvent.click(screen.getByTestId('price-write-start-over-button'))
    expect(inspected).toEqual(['task-02-3-mismatch'])
    expect(restarted).toEqual(['task-02-3-mismatch'])
  })

  it('renders exact manual-check guidance for indeterminate state, never marks it as success, and suppresses superseded results', async () => {
    const view = render(
      <PriceWriteVerificationCard
        ephemeralTaskId="task-02-3-indet"
        quoteRevision="v3"
        itemCode="B-208"
        expectedPriceDisplay="14,800원/EA"
        targetSummary="12월 · B-208 · 확정 단가"
        unsavedExternalForm={true}
        state={{ kind: 'indeterminate', reason: 'write_reply_lost_and_unobservable' }}
        onConfirmResult={vi.fn()}
        onInspectTarget={vi.fn()}
        onStartOver={vi.fn()}
      />,
    )

    expect(screen.getByRole('status')).toHaveTextContent('입력됐을 수 있습니다. 해당 칸을 확인하세요')
    expect(screen.getByTestId('price-write-verification-card')).toHaveAttribute(
      'data-verification-kind',
      'indeterminate',
    )
    expect(screen.queryByTestId('price-write-confirm-result-button')).toBeNull()

    await act(async () => {
      await i18n.changeLanguage('en')
    })
    view.rerender(
      <PriceWriteVerificationCard
        ephemeralTaskId="task-02-3-indet"
        quoteRevision="v3"
        itemCode="B-208"
        expectedPriceDisplay="14,800 KRW/EA"
        targetSummary="Dec 2026 · B-208 · Confirmed price"
        unsavedExternalForm={true}
        state={{ kind: 'indeterminate', reason: 'write_reply_lost_and_unobservable' }}
        onConfirmResult={vi.fn()}
        onInspectTarget={vi.fn()}
        onStartOver={vi.fn()}
      />,
    )
    expect(screen.getByRole('status')).toHaveTextContent('The value may have been entered. Check the cell directly.')

    view.rerender(
      <PriceWriteVerificationCard
        ephemeralTaskId="task-02-3-indet"
        quoteRevision="v3"
        itemCode="B-208"
        expectedPriceDisplay="14,800 KRW/EA"
        targetSummary="Dec 2026 · B-208 · Confirmed price"
        unsavedExternalForm={true}
        supersededByUserAction={true}
        state={{ kind: 'matched', observedText: '14,800', userConfirmed: false }}
        onConfirmResult={vi.fn()}
        onInspectTarget={vi.fn()}
        onStartOver={vi.fn()}
      />,
    )
    expect(screen.queryByTestId('price-write-verification-card')).toBeNull()
  })
})
