import { useQueryClient } from '@tanstack/react-query'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { requestAppRestart } from '../../../api/appLifecycle'
import { verifyChatHttpProvider } from '../../../api/client'
import type {
  AiReadinessReasonCode,
  ChatHttpVerificationStatus,
  FeatureCapabilitySnapshot,
} from '../../../api/contracts'
import { Alert, Button } from '../../../components/ui'
import { aiCapabilityReadiness } from '../../../features/aiReadiness'
import { invalidateAiReadinessSnapshotCache } from '../../../hooks/useAiReadinessSnapshot'
import { typography } from '../../../styles/tokens'
import { cn } from '../../../utils/cn'

/** `chat.http_api` blockers that one verification call can settle (#12530). */
const VERIFIABLE_REASONS: ReadonlySet<AiReadinessReasonCode> = new Set([
  'provider_invocation_unverified',
  'model_availability_unverified',
])

/** `failed` is a rejected invoke; the rest are backend statuses. */
export type VerificationOutcome = ChatHttpVerificationStatus | 'failed'

const OUTCOMES: Record<VerificationOutcome, { copyKey: string; variant: 'success' | 'warning' | 'error' }> = {
  verified: { copyKey: 'settingsAutomation.chatVerification.result.verified', variant: 'success' },
  not_configured: { copyKey: 'settingsAutomation.chatVerification.result.notConfigured', variant: 'warning' },
  consent_required: { copyKey: 'settingsAutomation.chatVerification.result.consentRequired', variant: 'warning' },
  restart_required: { copyKey: 'settingsAutomation.chatVerification.result.restartRequired', variant: 'warning' },
  budget_exhausted: { copyKey: 'settingsAutomation.chatVerification.result.budgetExhausted', variant: 'warning' },
  provider_error: { copyKey: 'settingsAutomation.chatVerification.result.providerError', variant: 'error' },
  timeout: { copyKey: 'settingsAutomation.chatVerification.result.timeout', variant: 'error' },
  failed: { copyKey: 'settingsAutomation.chatVerification.result.failed', variant: 'error' },
}

interface ChatHttpVerificationProps {
  snapshot: FeatureCapabilitySnapshot | null | undefined
  /** The backend verifies the saved configuration, so unsaved edits block the check. */
  hasUnsavedChanges: boolean
  /** Receives every finished check, so onboarding (#13734) can gate on the real result. */
  onOutcome?: (outcome: VerificationOutcome) => void
  className?: string
}

/**
 * Settles `chat.http_api` readiness with one user-started call. The backend
 * sends a fixed synthetic message, never user or screen content, and on
 * success records evidence that readiness reads; this refreshes readiness so
 * Chat can open the path without another setup step.
 */
export default function ChatHttpVerification({
  snapshot,
  hasUnsavedChanges,
  onOutcome,
  className,
}: ChatHttpVerificationProps) {
  const { t } = useTranslation()
  const queryClient = useQueryClient()
  const [pending, setPending] = useState(false)
  const [outcome, setOutcome] = useState<VerificationOutcome | null>(null)
  const [restarting, setRestarting] = useState(false)
  const [restartFailed, setRestartFailed] = useState(false)

  const verifiable = VERIFIABLE_REASONS.has(aiCapabilityReadiness(snapshot, 'chat.http_api').reason_code)
  // A result stays visible after success hides the button, so it can report it.
  if (!verifiable && outcome === null) return null

  const verify = async () => {
    setPending(true)
    setOutcome(null)
    let next: VerificationOutcome
    try {
      const { status } = await verifyChatHttpProvider()
      next = status
      if (status === 'verified') {
        invalidateAiReadinessSnapshotCache()
        void queryClient.invalidateQueries({ queryKey: ['feature-capabilities'] })
      }
    } catch {
      next = 'failed'
    }
    setOutcome(next)
    setPending(false)
    onOutcome?.(next)
  }

  // A saved provider applies at startup, so Maekon closes and opens again on its own (#14325).
  const restart = async () => {
    setRestarting(true)
    setRestartFailed(false)
    try {
      await requestAppRestart()
    } catch {
      setRestartFailed(true)
      setRestarting(false)
    }
  }

  return (
    <div
      className={cn('space-y-3 rounded-lg border border-muted bg-surface-muted/80 p-4', className)}
      data-testid="settings-chat-http-verification"
    >
      {verifiable && (
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div className="min-w-0 flex-1 space-y-1">
            <p className={`${typography.weight.medium} text-content-strong text-sm`}>
              {t('settingsAutomation.chatVerification.title')}
            </p>
            <p className="text-content-secondary text-sm">{t('settingsAutomation.chatVerification.description')}</p>
            {hasUnsavedChanges && (
              <p className="text-content-muted text-xs" data-testid="settings-chat-http-verification-save-first">
                {t('settingsAutomation.chatVerification.saveFirst')}
              </p>
            )}
          </div>
          <Button
            type="button"
            variant="secondary"
            size="sm"
            isLoading={pending}
            disabled={hasUnsavedChanges}
            onClick={() => void verify()}
            data-testid="settings-chat-http-verify"
          >
            {t(
              pending ? 'settingsAutomation.chatVerification.verifying' : 'settingsAutomation.chatVerification.action',
            )}
          </Button>
        </div>
      )}
      {outcome && (
        <Alert
          variant={OUTCOMES[outcome].variant}
          data-testid="settings-chat-http-verification-result"
          data-status={outcome}
        >
          {t(OUTCOMES[outcome].copyKey)}
        </Alert>
      )}
      {outcome === 'restart_required' && (
        <div className="flex flex-wrap items-center gap-3">
          <Button
            type="button"
            variant="secondary"
            size="sm"
            isLoading={restarting}
            // Restarting reloads this page, so unsaved edits would be lost.
            disabled={hasUnsavedChanges}
            onClick={() => void restart()}
            data-testid="settings-chat-http-restart"
          >
            {t('settingsAutomation.chatVerification.restartAction')}
          </Button>
          {hasUnsavedChanges && (
            <p className="text-content-muted text-xs" data-testid="settings-chat-http-restart-save-first">
              {t('settingsAutomation.chatVerification.restartSaveFirst')}
            </p>
          )}
        </div>
      )}
      {restartFailed && (
        <Alert variant="error" data-testid="settings-chat-http-restart-failed">
          {t('settingsAutomation.chatVerification.restartFailed')}
        </Alert>
      )}
    </div>
  )
}
