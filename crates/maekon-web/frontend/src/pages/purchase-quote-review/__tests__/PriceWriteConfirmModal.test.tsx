import { act, cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import i18n from '../../../i18n'
import { priceWriteApproval } from '../../../i18n/priceWriteApproval'
import {
  PriceWriteConfirmModal,
  type PriceWriteDenyCause,
  type PriceWriteProposalSummary,
} from '../PriceWriteConfirmModal'

const sampleProposal: PriceWriteProposalSummary = {
  proposalId: 'prop-14443-1',
  sessionId: 'sess-1',
  sessionGeneration: 1,
  correctionTurn: 2,
  quoteRevision: 'v3',
  itemCode: 'B-208',
  month: { year: 2026, month: 12 },
  columnHeading: '확정 단가',
  unit: 'EA',
  currency: 'KRW',
  unitPrice: 14_800,
}

describe('PriceWriteConfirmModal (#14443)', () => {
  beforeEach(async () => {
    vi.useFakeTimers()
    await i18n.changeLanguage('ko')
  })

  afterEach(() => {
    cleanup()
    vi.useRealTimers()
  })

  it('focuses Deny initially and renders the before/after diff, no-save notice, and TTL separation in Korean and English', async () => {
    const denies: Array<[string, PriceWriteDenyCause]> = []
    const reselects: string[] = []
    const approvals: string[] = []

    const view = render(
      <PriceWriteConfirmModal
        proposal={sampleProposal}
        onDeny={(id, cause) => {
          denies.push([id, cause])
        }}
        onReselect={(id) => {
          reselects.push(id)
        }}
        onApprove={(id) => {
          approvals.push(id)
        }}
      />,
    )

    expect(screen.getByTestId('price-write-deny-button')).toHaveFocus()
    expect(screen.getByTestId('price-write-diff-summary')).toHaveTextContent(
      '견적 v3 · B-208 · 14,800원/EA → 12월 · B-208 · 확정 단가 · 빈칸 → 14,800원',
    )
    expect(screen.getByTestId('price-write-no-save-notice')).toHaveTextContent(priceWriteApproval.ko.noSaveNotice)
    expect(screen.getByTestId('price-write-status')).toHaveTextContent(priceWriteApproval.ko.statusProposed)
    expect(approvals).toHaveLength(0)

    // Switch to English and verify English before/after summary and labels.
    await act(async () => {
      await i18n.changeLanguage('en')
    })
    view.rerender(
      <PriceWriteConfirmModal
        proposal={{ ...sampleProposal, columnHeading: 'Confirmed price' }}
        onDeny={(id, cause) => {
          denies.push([id, cause])
        }}
        onReselect={(id) => {
          reselects.push(id)
        }}
        onApprove={(id) => {
          approvals.push(id)
        }}
      />,
    )
    expect(screen.getByTestId('price-write-diff-summary')).toHaveTextContent(
      'Quote v3 · B-208 · 14,800 KRW/EA → Dec 2026 · B-208 · Confirmed price · Empty → 14,800 KRW',
    )
    expect(screen.getByTestId('price-write-no-save-notice')).toHaveTextContent(priceWriteApproval.en.noSaveNotice)
    expect(denies).toHaveLength(0)
    expect(reselects).toHaveLength(0)
  })

  it('auto-denies on Escape, backdrop close, and 30-second timeout with zero approvals', async () => {
    const denies: Array<[string, PriceWriteDenyCause]> = []
    const approvals: string[] = []

    const view = render(
      <PriceWriteConfirmModal
        proposal={sampleProposal}
        onDeny={(id, cause) => {
          denies.push([id, cause])
        }}
        onReselect={vi.fn()}
        onApprove={(id) => {
          approvals.push(id)
        }}
      />,
    )

    // 1. Escape denies once and prevents subsequent Approve click.
    fireEvent.keyDown(document, { key: 'Escape' })
    expect(denies).toEqual([['prop-14443-1', 'escape']])
    expect(screen.getByTestId('price-write-status')).toHaveTextContent(priceWriteApproval.ko.statusCancelled)
    fireEvent.click(screen.getByTestId('price-write-approve-button'))
    expect(approvals).toHaveLength(0)

    // 2. Backdrop close on a new proposal denies with cause 'close'.
    view.rerender(
      <PriceWriteConfirmModal
        proposal={{ ...sampleProposal, proposalId: 'prop-14443-2' }}
        onDeny={(id, cause) => {
          denies.push([id, cause])
        }}
        onReselect={vi.fn()}
        onApprove={(id) => {
          approvals.push(id)
        }}
      />,
    )
    fireEvent.click(screen.getByTestId('price-write-confirm-backdrop'))
    expect(denies.at(-1)).toEqual(['prop-14443-2', 'close'])

    // 3. 30-second non-response triggers ui_timeout auto-deny and announces UI expiry.
    view.rerender(
      <PriceWriteConfirmModal
        proposal={{ ...sampleProposal, proposalId: 'prop-14443-3' }}
        onDeny={(id, cause) => {
          denies.push([id, cause])
        }}
        onReselect={vi.fn()}
        onApprove={(id) => {
          approvals.push(id)
        }}
      />,
    )
    await act(async () => {
      await vi.advanceTimersByTimeAsync(29_000)
    })
    expect(denies).toHaveLength(2)
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1_000)
    })
    expect(denies.at(-1)).toEqual(['prop-14443-3', 'ui_timeout'])
    expect(screen.getByTestId('price-write-status')).toHaveTextContent(priceWriteApproval.ko.statusUiExpired)
    expect(approvals).toHaveLength(0)
  })

  it('distinguishes reselect, single-flight explicit approve, ticket expiry, and catches planted missing-focus defect', async () => {
    const reselects: string[] = []
    const approvals: string[] = []

    const view = render(
      <PriceWriteConfirmModal
        proposal={sampleProposal}
        onDeny={vi.fn()}
        onReselect={(id) => {
          reselects.push(id)
        }}
        onApprove={(id) => {
          approvals.push(id)
        }}
      />,
    )

    await act(async () => {
      fireEvent.click(screen.getByTestId('price-write-reselect-button'))
    })
    expect(reselects).toEqual(['prop-14443-1'])
    expect(screen.getByTestId('price-write-status')).toHaveTextContent(priceWriteApproval.ko.statusReselect)

    // New proposal -> explicit Approve fires once even on rapid double-click.
    view.rerender(
      <PriceWriteConfirmModal
        proposal={{ ...sampleProposal, proposalId: 'prop-14443-4' }}
        onDeny={vi.fn()}
        onReselect={vi.fn()}
        onApprove={(id) => {
          approvals.push(id)
        }}
      />,
    )
    const approveBtn = screen.getByTestId('price-write-approve-button')
    await act(async () => {
      fireEvent.click(approveBtn)
      fireEvent.click(approveBtn)
    })
    expect(approvals).toEqual(['prop-14443-4'])

    // Post-approval ticket expiry renders distinct status from 30s UI timeout.
    view.rerender(
      <PriceWriteConfirmModal
        proposal={{ ...sampleProposal, proposalId: 'prop-14443-4' }}
        phase="ticket_expired"
        rejectionReason="source_hash_changed"
        onDeny={vi.fn()}
        onReselect={vi.fn()}
        onApprove={vi.fn()}
      />,
    )
    expect(screen.getByTestId('price-write-status')).toHaveTextContent(priceWriteApproval.ko.statusTicketExpired)
    expect(screen.getByTestId('price-write-error')).toHaveTextContent('source_hash_changed')

    // Positive planted-defect control: omitting initial focus leaves Deny unfocused.
    cleanup()
    render(
      <PriceWriteConfirmModal
        proposal={{ ...sampleProposal, proposalId: 'prop-planted' }}
        omitInitialDenyFocusForTest
        onDeny={vi.fn()}
        onReselect={vi.fn()}
        onApprove={vi.fn()}
      />,
    )
    expect(screen.getByTestId('price-write-deny-button')).not.toHaveFocus()
  })
})
