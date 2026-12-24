import { ShieldAlert } from 'lucide-react'
import { useCallback, useEffect, useId, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { TechnicalDetail } from '../../components/ui/TechnicalDetail'
import { iconSize, interaction, machined, motion, typography } from '../../styles/tokens'
import { cn } from '../../utils/cn'
import { sanitizeControlChars } from '../sanitize'
import type { PendingConfirmationDto } from '../types'

const AUTO_DENY_SECS = 30
const COUNTDOWN_SEGMENTS = Array.from({ length: AUTO_DENY_SECS }, (_, idx) => idx + 1)

const auditBadgeColors: Record<string, string> = {
  Critical: 'bg-semantic-error/20 text-semantic-error',
  Elevated: 'bg-semantic-warning/20 text-semantic-warning',
  Basic: 'bg-semantic-info/20 text-semantic-info',
}

interface AutomationConfirmModalProps {
  confirmation: PendingConfirmationDto
  onDismiss: () => void
}

export function AutomationConfirmModal({ confirmation, onDismiss }: AutomationConfirmModalProps) {
  const { t } = useTranslation()
  const [remaining, setRemaining] = useState(AUTO_DENY_SECS)
  const [submitting, setSubmitting] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const intervalRef = useRef<ReturnType<typeof setInterval> | null>(null)
  // a11y: stable ids for linking the dialog's title/description (aria-labelledby/aria-describedby)
  const titleId = useId()
  const descId = useId()
  // ref used to give initial focus to the Deny button, which is the safest action
  const denyButtonRef = useRef<HTMLButtonElement | null>(null)

  // Countdown timer — resets when a new confirmation arrives (keyed by command_id)
  const commandId = confirmation.command_id
  useEffect(() => {
    // commandId is read here to satisfy exhaustive-deps while acting as a reset trigger
    void commandId
    setRemaining(AUTO_DENY_SECS)
    intervalRef.current = setInterval(() => {
      setRemaining((prev) => {
        if (prev <= 1) {
          if (intervalRef.current) clearInterval(intervalRef.current)
          return 0
        }
        return prev - 1
      })
    }, 1000)
    return () => {
      if (intervalRef.current) clearInterval(intervalRef.current)
    }
  }, [commandId])

  const handleSubmit = useCallback(
    async (approved: boolean) => {
      if (submitting) return
      setSubmitting(true)
      setError(null)
      try {
        const { invoke } = await import('@tauri-apps/api/core')
        await invoke('confirm_automation_command', {
          commandId: confirmation.command_id,
          nonce: confirmation.nonce,
          approved,
        })
        onDismiss()
      } catch (e) {
        console.warn('confirm_automation_command failed:', e)
        setError(t('automation.confirmSubmitError', 'Could not submit confirmation.'))
        setSubmitting(false)
      }
    },
    [confirmation.command_id, confirmation.nonce, onDismiss, submitting, t],
  )

  // Auto-deny on timeout
  useEffect(() => {
    if (remaining === 0 && !submitting) {
      void handleSubmit(false)
    }
  }, [remaining, handleSubmit, submitting])

  // a11y: focus the Deny button (the safest action) when the modal opens for a new confirmation
  useEffect(() => {
    void commandId
    denyButtonRef.current?.focus()
  }, [commandId])

  // a11y: treat the Escape key as an explicit Deny — the safest action for security
  useEffect(() => {
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault()
        void handleSubmit(false)
      }
    }
    document.addEventListener('keydown', handleKeyDown)
    return () => document.removeEventListener('keydown', handleKeyDown)
  }, [handleSubmit])

  const cleanProcess = sanitizeControlChars(confirmation.process_name)
  const cleanAuditLevel = sanitizeControlChars(confirmation.audit_level)
  const cleanArgs = confirmation.args.map(sanitizeControlChars)
  const badgeColor = auditBadgeColors[confirmation.audit_level] ?? 'bg-surface-muted text-content-secondary'

  return (
    <div className="fixed inset-0 z-overlay flex items-center justify-center">
      {/* Backdrop */}
      <div className="absolute inset-0 bg-surface-sunken/60 backdrop-blur-sm" />

      {/* Modal */}
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        aria-describedby={descId}
        className="lumina-card-hero relative w-96 max-w-[calc(100vw-2rem)] rounded-xl border border-muted bg-surface-overlay p-6 shadow-2xl"
      >
        {/* Header */}
        <div className="mb-3 flex items-center justify-between gap-2">
          <div className="flex items-center gap-2">
            <ShieldAlert className={cn(iconSize.base, 'shrink-0 text-brand-text')} aria-hidden="true" />
            <h3 id={titleId} className={cn(typography.h4, 'text-content')}>
              {t('automation.confirmTitle', 'Automation Confirmation')}
            </h3>
          </div>
          <span className={cn('rounded-full px-2 py-0.5 text-[10px]', typography.weight.semibold, badgeColor)}>
            {cleanAuditLevel}
          </span>
        </div>

        {/* Everyday plain-language intent summary + progressive technical details */}
        <div id={descId} className="mb-3 space-y-2.5">
          <div className={cn('p-3', machined.well)}>
            <p className={cn(typography.body, typography.weight.medium, 'text-content')}>
              {t('luminaOverlay.confirmPlainSummary', 'Allow Maekon to run "{{process}}" on this device?', {
                process: cleanProcess,
              })}
            </p>
            <p className={cn('mt-1', typography.caption, 'text-content-secondary')}>
              {t(
                'luminaOverlay.confirmSafetyHint',
                'Nothing runs until you approve. Press Esc anytime to cancel safely.',
              )}
            </p>
            <div className="mt-2 flex items-center gap-2 border-muted border-t pt-2">
              <span className={cn(typography.caption, 'text-content-tertiary')}>
                {t('automation.confirmProcess', 'Process')}
              </span>
              <span className={cn(typography.label, 'text-content')}>{cleanProcess}</span>
            </div>
          </div>

          {cleanArgs.length > 0 && (
            <TechnicalDetail
              summary={t('luminaOverlay.confirmTechnicalArgs', 'Command details ({{count}})', {
                count: cleanArgs.length,
              })}
            >
              <code className={cn('block break-all text-[11px] text-content-secondary', typography.family.mono)}>
                {cleanArgs.join(' ')}
              </code>
            </TechnicalDetail>
          )}
        </div>

        {/* Error */}
        {error && <p className="mb-3 text-semantic-error text-xs">{error}</p>}

        {/* 30-Segment Precision Machined Countdown Strip */}
        <div
          data-testid="confirm-countdown-segments"
          aria-hidden="true"
          className="mb-4 grid gap-0.5"
          style={{ gridTemplateColumns: 'repeat(30, minmax(0, 1fr))' }}
        >
          {COUNTDOWN_SEGMENTS.map((segmentIndex) => {
            const active = segmentIndex <= remaining
            return (
              <span
                key={segmentIndex}
                className={cn(
                  'h-1.5 rounded-sm',
                  motion.colors,
                  active ? (remaining <= 5 ? 'bg-semantic-error' : 'bg-brand-signal') : 'bg-surface-muted',
                )}
              />
            )
          })}
        </div>

        {/* Actions */}
        <div className="flex items-center justify-between gap-2">
          <span className={cn(typography.caption, 'text-content-tertiary', machined.tabular)}>
            {t('automation.confirmAutoDeny', 'Auto-deny in {{seconds}}s', { seconds: remaining })}
          </span>
          <div className="flex gap-2">
            <button
              ref={denyButtonRef}
              type="button"
              disabled={submitting}
              onClick={() => void handleSubmit(false)}
              className={cn(
                'rounded-lg px-4 py-1.5 text-xs',
                typography.weight.medium,
                motion.colors,
                interaction.focusRing,
                'bg-semantic-error/15 text-semantic-error hover:bg-semantic-error/25',
                'disabled:cursor-not-allowed disabled:opacity-50',
              )}
            >
              {t('automation.confirmDeny', 'Deny')}
            </button>
            <button
              type="button"
              disabled={submitting}
              onClick={() => void handleSubmit(true)}
              className={cn(
                'rounded-lg px-4 py-1.5 text-xs',
                typography.weight.medium,
                motion.colors,
                interaction.focusRing,
                'bg-brand text-cta-ink hover:bg-brand-hover',
                'disabled:cursor-not-allowed disabled:opacity-50',
              )}
            >
              {t('automation.confirmApprove', 'Approve')}
            </button>
          </div>
        </div>
      </div>
    </div>
  )
}
