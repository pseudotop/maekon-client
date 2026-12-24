import { Mic, MicOff, OctagonX } from 'lucide-react'
import { type FormEvent, useCallback, useEffect, useId, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { Alert, Button } from '../../components/ui'
import { ensureLiveCorrectionResources, type LiveCorrectionKey } from '../../i18n/liveCorrection'
import { sanitizeControlChars } from '../../overlay/sanitize'
import { iconSize, machined, typography } from '../../styles/tokens'
import { cn } from '../../utils/cn'

export type LiveCorrectionUiState =
  | { kind: 'pre_plan'; detail: string }
  | { kind: 'awaiting_approval'; revision: number; target: string }
  | { kind: 'held_superseded' }
  | { kind: 'ambiguous_once'; reason: string }
  | { kind: 'source_conflict'; reason: string }
  | { kind: 'stopped' }
  | { kind: 'post_write_indeterminate' }

export type ImmediateStopCause = 'button' | 'escape'

export interface LiveCorrectionBarProps {
  turnNumber: number
  recordingActive: boolean
  uiState: LiveCorrectionUiState
  onBeginEdit?: () => void
  onSubmitTextInstruction: (text: string) => Promise<void> | void
  onImmediateStop: (cause: ImmediateStopCause) => Promise<void> | void
}

/**
 * Unified keyboard + push-to-talk Korean correction and immediate stop control (#14448, MK-LIVE-03.2).
 * - Keyboard text submission, Stop button, and Escape remain active even when voice capture is inactive.
 * - Explicitly communicates that spoken stop works only while push-to-talk recording is active.
 * - Begins an edit turn as soon as the user types a correction so pending approvals hold immediately.
 */
export function LiveCorrectionBar({
  turnNumber,
  recordingActive,
  uiState,
  onBeginEdit,
  onSubmitTextInstruction,
  onImmediateStop,
}: LiveCorrectionBarProps) {
  ensureLiveCorrectionResources()
  const { t } = useTranslation('liveCorrection')
  const text = useCallback((key: LiveCorrectionKey, values?: Record<string, string | number>) => t(key, values), [t])

  const [draft, setDraft] = useState('')
  const [editNotified, setEditNotified] = useState(false)
  const inputId = useId()

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && !event.isComposing) {
        event.preventDefault()
        event.stopPropagation()
        void onImmediateStop('escape')
      }
    }
    document.addEventListener('keydown', onKeyDown)
    return () => document.removeEventListener('keydown', onKeyDown)
  }, [onImmediateStop])

  const handleDraftChange = (nextValue: string) => {
    setDraft(nextValue)
    if (!editNotified && nextValue.trim().length > 0) {
      setEditNotified(true)
      onBeginEdit?.()
    }
  }

  const handleSubmit = async (event: FormEvent) => {
    event.preventDefault()
    const trimmed = draft.trim()
    if (!trimmed) return
    setDraft('')
    setEditNotified(false)
    await onSubmitTextInstruction(trimmed)
  }

  const statusMessage = (() => {
    switch (uiState.kind) {
      case 'pre_plan':
        return text('statusPrePlan', { detail: sanitizeControlChars(uiState.detail) })
      case 'awaiting_approval':
        return text('statusAwaitingApproval', {
          revision: uiState.revision,
          target: sanitizeControlChars(uiState.target),
        })
      case 'held_superseded':
        return text('statusHeldSuperseded')
      case 'ambiguous_once':
        return text('statusAmbiguousOnce', { reason: sanitizeControlChars(uiState.reason) })
      case 'source_conflict':
        return text('statusSourceConflict', { reason: sanitizeControlChars(uiState.reason) })
      case 'stopped':
        return text('statusStopped')
      case 'post_write_indeterminate':
        return text('statusPostWriteIndeterminate')
    }
  })()

  const isWarningState =
    uiState.kind === 'ambiguous_once' ||
    uiState.kind === 'source_conflict' ||
    uiState.kind === 'post_write_indeterminate'

  return (
    <section
      data-testid="live-correction-bar"
      data-correction-state={uiState.kind}
      className="rounded-xl border border-muted bg-surface-elevated p-4 shadow-sm"
    >
      <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-2">
          {recordingActive ? (
            <Mic className={cn(iconSize.base, 'shrink-0 text-semantic-error')} aria-hidden="true" />
          ) : (
            <MicOff className={cn(iconSize.base, 'shrink-0 text-content-tertiary')} aria-hidden="true" />
          )}
          <h4 className={cn(typography.h4, 'text-content')}>{text('title')}</h4>
        </div>

        <span
          data-testid="live-correction-turn-badge"
          className={cn(
            'rounded-full bg-surface-muted px-2.5 py-0.5 text-[11px] text-content-secondary',
            machined.tabular,
          )}
        >
          {text('turnBadge', { turn: turnNumber })}
        </span>
      </div>

      <p
        data-testid="live-correction-voice-stop-hint"
        data-recording-active={recordingActive ? 'true' : 'false'}
        className={cn('mb-2', typography.caption, 'text-content-secondary')}
      >
        {recordingActive ? text('voiceStopActiveHint') : text('voiceStopInactiveHint')}
      </p>

      <p
        data-testid="live-correction-approval-notice"
        className={cn('mb-3', typography.caption, 'text-content-tertiary')}
      >
        {text('explicitApprovalNotice')}
      </p>

      <form onSubmit={(e) => void handleSubmit(e)} className="mb-3 flex flex-wrap items-center gap-2">
        <label htmlFor={inputId} className="sr-only">
          {text('inputLabel')}
        </label>
        <input
          id={inputId}
          type="text"
          value={draft}
          onChange={(e) => handleDraftChange(e.target.value)}
          placeholder={text('inputPlaceholder')}
          data-testid="live-correction-text-input"
          className={cn(
            'min-w-[14rem] flex-1 rounded-lg border border-muted bg-surface px-3 py-1.5 text-content',
            typography.body,
          )}
        />
        <Button type="submit" variant="secondary" data-testid="live-correction-submit-button">
          {text('submitButton')}
        </Button>
        <Button
          type="button"
          variant="secondary"
          data-testid="live-correction-stop-button"
          onClick={() => void onImmediateStop('button')}
        >
          <OctagonX className={cn(iconSize.sm, 'mr-1 inline-block')} aria-hidden="true" />
          {text('stopButton')}
        </Button>
      </form>

      <div role="status" aria-live="polite" data-testid="live-correction-status">
        {isWarningState ? (
          <Alert variant="warning">{statusMessage}</Alert>
        ) : (
          <div className={cn('p-2.5', machined.well, typography.caption, 'text-content-secondary')}>
            {statusMessage}
          </div>
        )}
      </div>
    </section>
  )
}
