import { AlertTriangle, CheckCircle2, Clock3, HelpCircle } from 'lucide-react'
import { useCallback } from 'react'
import { useTranslation } from 'react-i18next'
import { Alert, Button } from '../../components/ui'
import {
  ensurePriceWriteVerificationResources,
  type PriceWriteVerificationKey,
} from '../../i18n/priceWriteVerification'
import { sanitizeControlChars } from '../../overlay/sanitize'
import { iconSize, machined, typography } from '../../styles/tokens'
import { cn } from '../../utils/cn'

export type PriceWriteVerificationState =
  | { kind: 'unchanged_not_attempted' }
  | { kind: 'unchanged_still_empty' }
  | { kind: 'pending'; attempts: number; maxAttempts?: number }
  | { kind: 'matched'; observedText: string; userConfirmed: boolean }
  | { kind: 'mismatch'; observedText: string | null; reason: string }
  | { kind: 'indeterminate'; reason: string }

export interface PriceWriteVerificationCardProps {
  ephemeralTaskId: string
  quoteRevision: string
  itemCode: string
  expectedPriceDisplay: string
  targetSummary: string
  unsavedExternalForm: boolean
  supersededByUserAction?: boolean
  state: PriceWriteVerificationState
  onConfirmResult: (ephemeralTaskId: string) => Promise<void> | void
  onInspectTarget: (ephemeralTaskId: string) => Promise<void> | void
  onStartOver: (ephemeralTaskId: string) => Promise<void> | void
}

/**
 * Displays the independent post-write re-read classification (#14445, MK-LIVE-02.3).
 * - Never presents unobservable/indeterminate states as success.
 * - Separates automated target-value match from explicit human confirmation.
 * - Restricts mismatch/indeterminate recovery to Inspect Target and Start Over,
 *   never displaying the 5-second suggestion undo control on external writes.
 * - Suppresses stale verification cards when superseded by a subsequent user edit or close.
 */
export function PriceWriteVerificationCard({
  ephemeralTaskId,
  quoteRevision,
  itemCode,
  expectedPriceDisplay,
  targetSummary,
  unsavedExternalForm,
  supersededByUserAction = false,
  state,
  onConfirmResult,
  onInspectTarget,
  onStartOver,
}: PriceWriteVerificationCardProps) {
  ensurePriceWriteVerificationResources()
  const { t } = useTranslation('priceWriteVerification')
  const text = useCallback(
    (key: PriceWriteVerificationKey, values?: Record<string, string | number>) => t(key, values),
    [t],
  )

  if (supersededByUserAction) {
    return null
  }

  const cleanRevision = sanitizeControlChars(quoteRevision)
  const cleanItem = sanitizeControlChars(itemCode)
  const cleanExpected = sanitizeControlChars(expectedPriceDisplay)
  const cleanTarget = sanitizeControlChars(targetSummary)

  const observedSummary = (() => {
    switch (state.kind) {
      case 'unchanged_not_attempted':
      case 'unchanged_still_empty':
        return text('observedEmpty', { targetSummary: cleanTarget })
      case 'matched':
        return text('observedValue', {
          targetSummary: cleanTarget,
          observedDisplay: sanitizeControlChars(state.observedText),
        })
      case 'mismatch':
        return state.observedText && state.observedText.length > 0
          ? text('observedValue', {
              targetSummary: cleanTarget,
              observedDisplay: sanitizeControlChars(state.observedText),
            })
          : text('observedEmpty', { targetSummary: cleanTarget })
      case 'pending':
      case 'indeterminate':
        return text('observedUnknown', { targetSummary: cleanTarget })
    }
  })()

  const statusAnnouncement = (() => {
    switch (state.kind) {
      case 'unchanged_not_attempted':
        return text('statusUnchangedNotAttempted')
      case 'unchanged_still_empty':
        return text('statusUnchangedStillEmpty')
      case 'pending':
        return text('statusPending', {
          attempts: state.attempts,
          maxAttempts: state.maxAttempts ?? 3,
        })
      case 'matched':
        return state.userConfirmed ? text('statusMatchedHumanConfirmed') : text('statusMatchedPendingHuman')
      case 'mismatch':
        return text('statusMismatch', { reason: sanitizeControlChars(state.reason) })
      case 'indeterminate':
        return text('indeterminateCheckCell')
    }
  })()

  const isSuccess = state.kind === 'matched'
  const isFailureOrUncertain =
    state.kind === 'mismatch' || state.kind === 'indeterminate' || state.kind === 'unchanged_still_empty'

  return (
    <section
      data-testid="price-write-verification-card"
      data-verification-kind={state.kind}
      className="rounded-xl border border-muted bg-surface-elevated p-4 shadow-sm"
    >
      <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-2">
          {isSuccess ? (
            <CheckCircle2 className={cn(iconSize.base, 'shrink-0 text-semantic-success')} aria-hidden="true" />
          ) : state.kind === 'pending' ? (
            <Clock3 className={cn(iconSize.base, 'shrink-0 text-brand-text')} aria-hidden="true" />
          ) : state.kind === 'indeterminate' ? (
            <HelpCircle className={cn(iconSize.base, 'shrink-0 text-semantic-warning')} aria-hidden="true" />
          ) : (
            <AlertTriangle className={cn(iconSize.base, 'shrink-0 text-semantic-warning')} aria-hidden="true" />
          )}
          <h4 className={cn(typography.h4, 'text-content')}>{text('title')}</h4>
        </div>

        <div className="flex flex-wrap items-center gap-1.5">
          {unsavedExternalForm && (
            <span
              data-testid="price-write-unsaved-badge"
              className={cn(
                'rounded-full bg-semantic-warning/20 px-2 py-0.5 text-[10px] text-semantic-warning',
                typography.weight.semibold,
              )}
            >
              {text('unsavedBadge')}
            </span>
          )}
          {state.kind === 'matched' && state.userConfirmed && (
            <span
              data-testid="price-write-user-confirmed-badge"
              className={cn(
                'rounded-full bg-semantic-success/20 px-2 py-0.5 text-[10px] text-semantic-success',
                typography.weight.semibold,
              )}
            >
              {text('confirmedBadge')}
            </span>
          )}
        </div>
      </div>

      <div className={cn('mb-3 space-y-1.5 p-3', machined.well)}>
        <div className="flex flex-wrap justify-between gap-2">
          <span className={cn(typography.caption, 'text-content-tertiary')}>{text('sourceLabel')}</span>
          <span data-testid="price-write-source-summary" className={cn(typography.caption, 'text-content')}>
            {text('sourceValue', {
              quoteRevision: cleanRevision,
              itemCode: cleanItem,
              expectedPrice: cleanExpected,
            })}
          </span>
        </div>
        <div className="flex flex-wrap justify-between gap-2 border-muted border-t pt-1.5">
          <span className={cn(typography.caption, 'text-content-tertiary')}>{text('observedLabel')}</span>
          <span data-testid="price-write-observed-summary" className={cn(typography.caption, 'text-content')}>
            {observedSummary}
          </span>
        </div>
      </div>

      <div role="status" aria-live="polite" data-testid="price-write-verification-status" className="mb-3">
        {isFailureOrUncertain ? (
          <Alert variant="warning">{statusAnnouncement}</Alert>
        ) : (
          <p className={cn(typography.caption, 'text-content-secondary')}>{statusAnnouncement}</p>
        )}
      </div>

      {unsavedExternalForm && (
        <p
          data-testid="price-write-unsaved-notice"
          className={cn('mb-1.5', typography.caption, 'text-content-secondary')}
        >
          {text('unsavedNotice')}
        </p>
      )}
      <p data-testid="price-write-no-undo-notice" className={cn('mb-3', typography.caption, 'text-content-tertiary')}>
        {text('noExternalUndoNotice')}
      </p>

      <div className="flex flex-wrap justify-end gap-2" data-testid="price-write-verification-actions">
        {state.kind === 'matched' && !state.userConfirmed && (
          <Button
            type="button"
            variant="primary"
            data-testid="price-write-confirm-result-button"
            onClick={() => void onConfirmResult(ephemeralTaskId)}
          >
            {text('confirmResultButton')}
          </Button>
        )}

        {(state.kind === 'mismatch' || state.kind === 'indeterminate' || state.kind === 'unchanged_still_empty') && (
          <>
            <Button
              type="button"
              variant="secondary"
              data-testid="price-write-inspect-target-button"
              onClick={() => void onInspectTarget(ephemeralTaskId)}
            >
              {text('inspectTargetButton')}
            </Button>
            <Button
              type="button"
              variant="secondary"
              data-testid="price-write-start-over-button"
              onClick={() => void onStartOver(ephemeralTaskId)}
            >
              {text('startOverButton')}
            </Button>
          </>
        )}

        {state.kind === 'unchanged_not_attempted' && (
          <Button
            type="button"
            variant="secondary"
            data-testid="price-write-start-over-button"
            onClick={() => void onStartOver(ephemeralTaskId)}
          >
            {text('startOverButton')}
          </Button>
        )}
      </div>
    </section>
  )
}
