import { ShieldAlert } from 'lucide-react'
import { useCallback, useEffect, useId, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { Alert, Button } from '../../components/ui'
import { ensurePriceWriteApprovalResources, type PriceWriteApprovalKey } from '../../i18n/priceWriteApproval'
import { sanitizeControlChars } from '../../overlay/sanitize'
import { iconSize, machined, motion, typography } from '../../styles/tokens'
import { cn } from '../../utils/cn'

export const DEFAULT_CONFIRM_UI_SECS = 30
export const DEFAULT_TICKET_TTL_SECS = 15

const ENGLISH_MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'] as const

export type PriceWriteDenyCause = 'button' | 'escape' | 'close' | 'ui_timeout'

export type PriceWriteLifecyclePhase =
  | 'proposed'
  | 'approved'
  | 'cancelled'
  | 'reselect'
  | 'ui_expired'
  | 'ticket_expired'

export interface PriceWriteProposalSummary {
  proposalId: string
  sessionId: string
  sessionGeneration: number
  correctionTurn: number
  quoteRevision: string
  itemCode: string
  month: { year: number; month: number }
  columnHeading: string
  unit: 'EA' | 'BOX'
  currency: 'KRW'
  unitPrice: number
  uiTtlSecs?: number
  ticketTtlSecs?: number
}

export interface PriceWriteConfirmModalProps {
  proposal: PriceWriteProposalSummary
  phase?: PriceWriteLifecyclePhase
  ticketRemainingSecs?: number
  rejectionReason?: string | null
  onDeny: (proposalId: string, cause: PriceWriteDenyCause) => Promise<void> | void
  onReselect: (proposalId: string) => Promise<void> | void
  onApprove: (proposalId: string) => Promise<void> | void
  /** Test-only planted-defect toggle omitting initial focus on Deny. */
  omitInitialDenyFocusForTest?: boolean
}

function formatPriceForLanguage(amount: number, currency: string, language: string): string {
  const formatted = new Intl.NumberFormat('en-US', { maximumFractionDigits: 0 }).format(amount)
  if (currency === 'KRW' && language.startsWith('ko')) {
    return `${formatted}원`
  }
  return `${formatted} ${currency}`
}

function formatMonthForLanguage(month: { year: number; month: number }, language: string): string {
  const m = Math.min(12, Math.max(1, Math.trunc(month.month)))
  if (language.startsWith('ko')) return `${m}월`
  if (language.startsWith('ja') || language.startsWith('zh')) return `${month.year}年${m}月`
  return `${ENGLISH_MONTHS[m - 1]} ${month.year}`
}

/**
 * Default-deny confirmation dialog for a single empty price-cell write (#14443, MK-LIVE-02.1).
 * Keeps initial focus on Deny, auto-denies on Escape, close, or 30-second UI non-response,
 * separates the 30-second UI confirmation deadline from post-approval ticket expiry, and
 * presents the exact reviewed-quote -> empty-target before/after preview without saving/submitting.
 */
export function PriceWriteConfirmModal({
  proposal,
  phase = 'proposed',
  ticketRemainingSecs = DEFAULT_TICKET_TTL_SECS,
  rejectionReason = null,
  onDeny,
  onReselect,
  onApprove,
  omitInitialDenyFocusForTest = false,
}: PriceWriteConfirmModalProps) {
  ensurePriceWriteApprovalResources()
  const { t, i18n } = useTranslation('priceWriteApproval')
  const text = useCallback(
    (key: PriceWriteApprovalKey, values?: Record<string, string | number>) => t(key, values),
    [t],
  )

  const uiMaxSecs = Math.min(DEFAULT_CONFIRM_UI_SECS, Math.max(1, proposal.uiTtlSecs ?? DEFAULT_CONFIRM_UI_SECS))
  const ticketMaxSecs = Math.max(1, proposal.ticketTtlSecs ?? DEFAULT_TICKET_TTL_SECS)

  const [uiRemaining, setUiRemaining] = useState(uiMaxSecs)
  const [submitting, setSubmitting] = useState(false)
  const [localPhase, setLocalPhase] = useState<PriceWriteLifecyclePhase>(phase)
  const settledProposalRef = useRef<string | null>(null)
  const denyButtonRef = useRef<HTMLButtonElement | null>(null)
  const titleId = useId()
  const descId = useId()

  useEffect(() => {
    setLocalPhase(phase)
  }, [phase])

  // Reset countdown and focus Deny whenever a new proposal arrives.
  const proposalId = proposal.proposalId
  useEffect(() => {
    void proposalId
    settledProposalRef.current = null
    setSubmitting(false)
    setUiRemaining(uiMaxSecs)
    setLocalPhase(phase)
    if (!omitInitialDenyFocusForTest && phase === 'proposed') {
      denyButtonRef.current?.focus()
    }
  }, [omitInitialDenyFocusForTest, phase, proposalId, uiMaxSecs])

  const triggerDenyOnce = useCallback(
    async (cause: PriceWriteDenyCause) => {
      if (settledProposalRef.current === proposal.proposalId) return
      settledProposalRef.current = proposal.proposalId
      setSubmitting(true)
      setLocalPhase(cause === 'ui_timeout' ? 'ui_expired' : 'cancelled')
      await onDeny(proposal.proposalId, cause)
      setSubmitting(false)
    },
    [onDeny, proposal.proposalId],
  )

  useEffect(() => {
    void proposalId
    if (localPhase !== 'proposed') return
    const timer = setInterval(() => {
      setUiRemaining((prev) => (prev <= 1 ? 0 : prev - 1))
    }, 1000)
    return () => clearInterval(timer)
  }, [localPhase, proposalId])

  useEffect(() => {
    if (localPhase === 'proposed' && uiRemaining === 0) {
      void triggerDenyOnce('ui_timeout')
    }
  }, [localPhase, triggerDenyOnce, uiRemaining])

  useEffect(() => {
    if (localPhase !== 'proposed') return
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && !event.isComposing) {
        event.preventDefault()
        event.stopPropagation()
        void triggerDenyOnce('escape')
      }
    }
    document.addEventListener('keydown', onKeyDown)
    return () => document.removeEventListener('keydown', onKeyDown)
  }, [localPhase, triggerDenyOnce])

  const handleReselect = async () => {
    if (submitting || settledProposalRef.current === proposal.proposalId || localPhase !== 'proposed') return
    settledProposalRef.current = proposal.proposalId
    setSubmitting(true)
    setLocalPhase('reselect')
    await onReselect(proposal.proposalId)
    setSubmitting(false)
  }

  const handleApprove = async () => {
    if (submitting || settledProposalRef.current === proposal.proposalId || localPhase !== 'proposed') return
    settledProposalRef.current = proposal.proposalId
    setSubmitting(true)
    try {
      await onApprove(proposal.proposalId)
    } finally {
      setSubmitting(false)
    }
  }

  const lang = i18n.language || 'en'
  const cleanRevision = sanitizeControlChars(proposal.quoteRevision)
  const cleanItem = sanitizeControlChars(proposal.itemCode)
  const cleanHeading = sanitizeControlChars(proposal.columnHeading)
  const priceDisplay = formatPriceForLanguage(proposal.unitPrice, proposal.currency, lang)
  const priceWithUnit = `${priceDisplay}/${proposal.unit}`
  const monthLabel = formatMonthForLanguage(proposal.month, lang)

  const summaryValues = {
    quoteRevision: cleanRevision,
    itemCode: cleanItem,
    priceWithUnit,
    monthLabel,
    columnHeading: cleanHeading,
    priceDisplay,
  }

  const statusLine = (() => {
    switch (localPhase) {
      case 'approved':
        return text('statusApproved', { turn: proposal.correctionTurn, seconds: ticketRemainingSecs })
      case 'cancelled':
        return text('statusCancelled')
      case 'reselect':
        return text('statusReselect')
      case 'ui_expired':
        return text('statusUiExpired')
      case 'ticket_expired':
        return text('statusTicketExpired')
      default:
        return text('statusProposed')
    }
  })()

  const segments = Array.from({ length: uiMaxSecs }, (_, idx) => idx + 1)
  const actionDisabled = submitting || localPhase !== 'proposed'

  return (
    <div className="fixed inset-0 z-overlay flex items-center justify-center" data-testid="price-write-confirm-layer">
      <button
        type="button"
        tabIndex={-1}
        aria-label={text('denyButton')}
        className="absolute inset-0 bg-surface-sunken/60 backdrop-blur-sm"
        data-testid="price-write-confirm-backdrop"
        onClick={() => {
          if (localPhase === 'proposed') void triggerDenyOnce('close')
        }}
      />

      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        aria-describedby={descId}
        data-testid="price-write-confirm-dialog"
        className="lumina-card-hero relative w-[30rem] max-w-[calc(100vw-2rem)] rounded-xl border border-muted bg-surface-overlay p-6 shadow-2xl"
      >
        <div className="mb-3 flex items-center justify-between gap-2">
          <div className="flex items-center gap-2">
            <ShieldAlert className={cn(iconSize.base, 'shrink-0 text-brand-text')} aria-hidden="true" />
            <h3 id={titleId} className={cn(typography.h4, 'text-content')}>
              {text('title')}
            </h3>
          </div>
          <span
            className={cn(
              'rounded-full bg-semantic-warning/20 px-2 py-0.5 text-[10px] text-semantic-warning',
              typography.weight.semibold,
            )}
          >
            {text('badge')}
          </span>
        </div>

        <div id={descId} className="mb-4 space-y-3">
          <div className={cn('space-y-2 p-3', machined.well)}>
            <p
              data-testid="price-write-diff-summary"
              className={cn(typography.body, typography.weight.medium, 'text-content')}
            >
              {text('diffSummary', summaryValues)}
            </p>
            <div className="space-y-1 border-muted border-t pt-2">
              <div className="flex flex-wrap justify-between gap-2">
                <span className={cn(typography.caption, 'text-content-tertiary')}>{text('sourceLabel')}</span>
                <span className={cn(typography.caption, 'text-content')}>{text('sourceDetail', summaryValues)}</span>
              </div>
              <div className="flex flex-wrap justify-between gap-2">
                <span className={cn(typography.caption, 'text-content-tertiary')}>{text('targetLabel')}</span>
                <span className={cn(typography.caption, 'text-content')}>{text('targetDetail', summaryValues)}</span>
              </div>
            </div>
          </div>

          <p data-testid="price-write-no-save-notice" className={cn(typography.caption, 'text-content-secondary')}>
            {text('noSaveNotice')}
          </p>
          <p className={cn(typography.caption, 'text-content-tertiary')}>
            {text('defaultDenyHint', { seconds: uiMaxSecs })}
          </p>
          <p data-testid="price-write-ttl-separation" className={cn(typography.caption, 'text-content-tertiary')}>
            {text('ticketTtlSeparation', { uiSeconds: uiMaxSecs, ticketSeconds: ticketMaxSecs })}
          </p>
        </div>

        <div
          role="status"
          aria-live="polite"
          data-testid="price-write-status"
          className={cn('mb-3', typography.caption, 'text-content-secondary')}
        >
          {statusLine}
        </div>

        {rejectionReason && (
          <div className="mb-3">
            <Alert variant="warning" data-testid="price-write-error">
              {text('errorSubmit', { reason: sanitizeControlChars(rejectionReason) })}
            </Alert>
          </div>
        )}

        <div
          data-testid="price-write-countdown-segments"
          aria-hidden="true"
          className="mb-4 grid gap-0.5"
          style={{ gridTemplateColumns: `repeat(${uiMaxSecs}, minmax(0, 1fr))` }}
        >
          {segments.map((idx) => {
            const active = localPhase === 'proposed' && idx <= uiRemaining
            return (
              <span
                key={idx}
                className={cn(
                  'h-1.5 rounded-sm',
                  motion.colors,
                  active ? (uiRemaining <= 5 ? 'bg-semantic-error' : 'bg-brand-signal') : 'bg-surface-muted',
                )}
              />
            )
          })}
        </div>

        <div className="flex flex-wrap items-center justify-between gap-2">
          <span
            data-testid="price-write-ui-countdown"
            className={cn(typography.caption, 'text-content-tertiary', machined.tabular)}
          >
            {text('uiCountdown', { seconds: uiRemaining })}
          </span>
          <div className="flex flex-wrap gap-2">
            <button
              ref={denyButtonRef}
              type="button"
              data-testid="price-write-deny-button"
              disabled={actionDisabled}
              onClick={() => void triggerDenyOnce('button')}
              className={cn(
                'rounded-lg border border-muted bg-surface-elevated px-3 py-1.5 text-content hover:bg-surface-muted disabled:opacity-50',
                motion.colors,
                typography.label,
              )}
            >
              {text('denyButton')}
            </button>
            <Button
              type="button"
              variant="secondary"
              data-testid="price-write-reselect-button"
              disabled={actionDisabled}
              onClick={() => void handleReselect()}
            >
              {text('reselectButton')}
            </Button>
            <Button
              type="button"
              variant="primary"
              data-testid="price-write-approve-button"
              disabled={actionDisabled}
              onClick={() => void handleApprove()}
            >
              {submitting ? text('verifyingButton') : text('approveButton')}
            </Button>
          </div>
        </div>
      </div>
    </div>
  )
}
