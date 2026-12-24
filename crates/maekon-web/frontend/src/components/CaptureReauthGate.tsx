/**
 * #8044: capture-history viewing re-authentication gate component.
 *
 * Wraps sensitive capture-history pages (timeline/replay): if an enabled
 * gate is unauthenticated, the children (the data-fetching pages) are
 * **not mounted** and a re-auth prompt is shown instead — since children
 * never mount, frame fetches never happen prematurely. The backend
 * `require_capture_reauth` (403 auth.reauth_required) is the
 * defense-in-depth backstop.
 *
 * Fail-closed: a failed/cancelled auth attempt never opens viewing. Hiding
 * the app does not lock the gate (#14323): the session runs out after the
 * idle timeout, and the page locks itself at that moment — whether it is
 * shown or comes back from the background later.
 */

import { Lock, ShieldCheck } from 'lucide-react'
import { createContext, type ReactNode, useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { useNavigate } from 'react-router-dom'
import { isApiErrorCode } from '../api/client'
import {
  authenticateCaptureHistory,
  getCaptureReauthStatus,
  lockCaptureReauth,
  type ReauthOutcome,
  type ReauthStatus,
} from '../api/reauth'
import { isStandaloneModeEnabled } from '../api/standalone'
import { iconSize, machined, typography } from '../styles/tokens'
import { minutesUpFromSeconds } from '../utils/formatters'
import { isTauriRuntime } from '../utils/platform'
import {
  Alert,
  Button,
  Card,
  CardContent,
  Dialog,
  DialogBody,
  DialogContent,
  DialogTitle,
  DuotoneIconTile,
  Input,
  Spinner,
  StatusIndicator,
} from './ui'

interface Props {
  children: ReactNode
}

/** Extra wait after the backend's expiry before re-checking, so the re-check lands past it. */
const EXPIRY_RECHECK_SLACK_MS = 1_000

/** Whole minutes for the "locks within N minutes" note (at least 1). */
function lockMinutes(idleTimeoutSecs: number): number {
  return Math.max(1, minutesUpFromSeconds(idleTimeoutSecs))
}

type TFunction = ReturnType<typeof useTranslation>['t']

/** The wrong-PIN wait message, in seconds under a minute and in minutes above. */
function pinLockedMessage(t: TFunction, seconds: number): string {
  return seconds < 60
    ? t('reauth.errors.pinLockedSeconds', { seconds })
    : t('reauth.errors.pinLockedMinutes', { minutes: minutesUpFromSeconds(seconds) })
}

type CaptureMutationRetry = () => void | Promise<void>

interface CaptureReauthRecoveryContextValue {
  /**
   * Handles the backend's idle-expiry backstop for an already-mounted
   * capture-history page. Returns `false` when the error is unrelated so the
   * caller can surface its normal mutation error.
   */
  requestCaptureReauth: (error: unknown, retry: CaptureMutationRetry) => Promise<boolean>
}

const CaptureReauthRecoveryContext = createContext<CaptureReauthRecoveryContextValue>({
  requestCaptureReauth: async () => false,
})

/** Recover a capture-history mutation rejected after its re-auth session expires. */
export function useCaptureReauthRecovery() {
  return useContext(CaptureReauthRecoveryContext)
}

interface CaptureReauthControlsProps {
  status: ReauthStatus
  onAuthenticated: () => void | Promise<void>
  onCancel: () => void
  onGoToSettings: () => void
  /** Localized reason for the OS biometric prompt. Defaults to viewing capture history. */
  reason?: string
}

/**
 * Reusable biometric/PIN controls for capture-history actions.
 *
 * Route gates and one-shot sensitive actions (for example, frame metadata
 * export) share the same fail-closed outcomes and PIN fallback instead of
 * implementing subtly different authentication behavior.
 */
export function CaptureReauthControls({
  status,
  onAuthenticated,
  onCancel,
  onGoToSettings,
  reason,
}: CaptureReauthControlsProps) {
  const { t } = useTranslation()
  const [submitting, setSubmitting] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [pin, setPin] = useState('')
  const [pinMode, setPinMode] = useState(false)
  // Set while PIN attempts are refused after too many wrong PINs (#14323).
  const [pinLocked, setPinLocked] = useState<number | null>(null)
  const mounted = useRef(true)

  useEffect(
    () => () => {
      mounted.current = false
    },
    [],
  )

  // Accept PIN attempts again once the wait is over.
  useEffect(() => {
    if (pinLocked === null) return
    const timer = setTimeout(() => {
      setPinLocked(null)
      setError(null)
    }, pinLocked * 1000)
    return () => clearTimeout(timer)
  }, [pinLocked])

  const applyOutcome = useCallback(
    async (outcome: ReauthOutcome, method: 'biometric' | 'pin') => {
      switch (outcome.outcome) {
        case 'authenticated':
          setError(null)
          await onAuthenticated()
          break
        case 'cancelled':
          setError(t('reauth.errors.cancelled'))
          break
        case 'unsupported':
          // No biometric support -> switch to the app PIN fallback.
          setPinMode(true)
          setError(t('reauth.errors.biometricUnavailable'))
          break
        case 'failed':
          // A PIN mismatch has one meaning; OS biometric failures carry the OS's own reason.
          setError(method === 'pin' ? t('reauth.errors.wrongPin') : outcome.detail || t('reauth.errors.failed'))
          break
        case 'locked_out':
          setPinLocked(outcome.detail)
          setError(pinLockedMessage(t, outcome.detail))
          break
      }
    },
    [onAuthenticated, t],
  )

  const runBiometric = useCallback(async () => {
    setSubmitting(true)
    setError(null)
    try {
      const outcome = await authenticateCaptureHistory({
        method: 'biometric',
        reason: reason ?? t('reauth.reason'),
      })
      await applyOutcome(outcome, 'biometric')
    } catch {
      setError(t('reauth.errors.failed'))
    } finally {
      if (mounted.current) setSubmitting(false)
    }
  }, [applyOutcome, reason, t])

  const runPin = useCallback(async () => {
    if (!pin.trim() || pinLocked !== null) return
    setSubmitting(true)
    setError(null)
    try {
      const outcome = await authenticateCaptureHistory({ method: 'pin', pin })
      await applyOutcome(outcome, 'pin')
      if (mounted.current) setPin('')
    } catch {
      setError(t('reauth.errors.failed'))
    } finally {
      if (mounted.current) setSubmitting(false)
    }
  }, [applyOutcome, pin, pinLocked, t])

  const showBiometric = status.biometric_available && !pinMode
  const canPin = status.pin_enrolled

  return (
    <>
      {error && (
        <Alert variant="error" role="alert">
          {error}
        </Alert>
      )}

      {showBiometric ? (
        <div className="space-y-3">
          <Button
            type="button"
            variant="primary"
            className="w-full"
            isLoading={submitting}
            disabled={submitting}
            onClick={() => void runBiometric()}
          >
            {t('reauth.useBiometric', {
              kind: status.biometric_kind ?? t('reauth.biometricGeneric'),
            })}
          </Button>
          {canPin && (
            <Button
              type="button"
              variant="ghost"
              className="w-full"
              disabled={submitting}
              onClick={() => setPinMode(true)}
            >
              {t('reauth.usePinInstead')}
            </Button>
          )}
        </div>
      ) : canPin ? (
        <form
          className="space-y-3"
          onSubmit={(e) => {
            e.preventDefault()
            void runPin()
          }}
        >
          <Input
            type="password"
            inputMode="numeric"
            autoComplete="off"
            aria-label={t('reauth.pinLabel')}
            placeholder={t('reauth.pinPlaceholder')}
            value={pin}
            onChange={(e) => setPin(e.target.value)}
            disabled={submitting}
            autoFocus
          />
          <Button
            type="submit"
            variant="primary"
            className="w-full"
            isLoading={submitting}
            disabled={submitting || !pin.trim() || pinLocked !== null}
          >
            {t('reauth.unlock')}
          </Button>
          {status.biometric_available && (
            <Button
              type="button"
              variant="ghost"
              className="w-full"
              disabled={submitting}
              onClick={() => {
                setPinMode(false)
                setError(null)
              }}
            >
              {t('reauth.useBiometricInstead')}
            </Button>
          )}
        </form>
      ) : (
        <Alert variant="warning" title={t('reauth.noMethodTitle')}>
          {t('reauth.noMethodBody')}
        </Alert>
      )}

      <div className="flex items-center justify-between gap-3 pt-1">
        {!canPin && !status.biometric_available && (
          <Button type="button" variant="secondary" className="flex-1" onClick={onGoToSettings}>
            {t('reauth.goToSettings')}
          </Button>
        )}
        <Button type="button" variant="ghost" className="flex-1" disabled={submitting} onClick={onCancel}>
          {t('reauth.cancel')}
        </Button>
      </div>
    </>
  )
}

interface CaptureReauthDialogProps {
  status: ReauthStatus | null
  onAuthenticated: () => void | Promise<void>
  onClose: () => void
  onGoToSettings: () => void
  /** Copy for a purpose other than viewing capture history (defaults to that purpose). */
  title?: string
  description?: string
  reason?: string
}

/**
 * Action-scoped re-auth dialog used by protected exports and by re-auth
 * settings changes that weaken the gate.
 */
export function CaptureReauthDialog({
  status,
  onAuthenticated,
  onClose,
  onGoToSettings,
  title,
  description,
  reason,
}: CaptureReauthDialogProps) {
  const { t } = useTranslation()

  return (
    <Dialog open={status !== null} onClose={onClose}>
      <DialogContent size="sm">
        <DialogTitle>{title ?? t('reauth.title')}</DialogTitle>
        <DialogBody className="space-y-4">
          <p>{description ?? t('reauth.description')}</p>
          {status && (
            <CaptureReauthControls
              status={status}
              onAuthenticated={onAuthenticated}
              onCancel={onClose}
              onGoToSettings={onGoToSettings}
              reason={reason}
            />
          )}
        </DialogBody>
      </DialogContent>
    </Dialog>
  )
}

export function CaptureReauthGate({ children }: Props) {
  const { t } = useTranslation()
  const navigate = useNavigate()

  const [status, setStatus] = useState<ReauthStatus | null>(null)
  const [recoveryStatus, setRecoveryStatus] = useState<ReauthStatus | null>(null)
  const [checking, setChecking] = useState(true)
  const mounted = useRef(true)
  const statusRef = useRef<ReauthStatus | null>(null)
  const pendingRetry = useRef<CaptureMutationRetry | null>(null)

  useEffect(() => {
    statusRef.current = status
  }, [status])

  const refreshStatus = useCallback(async () => {
    try {
      const next = await getCaptureReauthStatus()
      if (mounted.current) setStatus(next)
      return next
    } catch {
      // Handle a status-check failure. Outside a real Tauri runtime — the
      // standalone web-preview mode AND any non-Tauri host environment
      // (including jsdom/vitest, which every frontend-journey/unit test
      // renders under) — there is no real IPC backend for this gate to
      // protect at all, so it passes through. This is keyed on
      // `isTauriRuntime()` rather than the separate `isStandaloneModeEnabled()`
      // mock-data toggle, because that toggle defaults to "connected mode"
      // (false) even when there is no Tauri host to connect to (e.g. plain
      // browser preview or a test harness) — gating on it alone would
      // wrongly fail-closed in those environments.
      //
      // Inside the real Tauri desktop app, however, if the command
      // (rarely) fails, this is **fail-closed**: viewing stays blocked and
      // the re-auth prompt is shown (a subsequent successful
      // biometric/PIN attempt makes the next refreshStatus pass) — this
      // prevents a status-check failure from being mistaken for "viewing
      // allowed" and fail-opening the security gate.
      const passThrough = !isTauriRuntime() || isStandaloneModeEnabled()
      if (mounted.current) {
        setStatus(
          passThrough
            ? {
                enabled: false,
                idle_timeout_secs: 0,
                authenticated: true,
                biometric_available: false,
                biometric_kind: null,
                pin_enrolled: false,
              }
            : {
                enabled: true,
                idle_timeout_secs: 0,
                authenticated: false,
                biometric_available: true,
                biometric_kind: null,
                pin_enrolled: true,
              },
        )
      }
      return null
    }
  }, [])

  useEffect(() => {
    mounted.current = true
    void (async () => {
      await refreshStatus()
      if (mounted.current) setChecking(false)
    })()
    return () => {
      mounted.current = false
    }
  }, [refreshStatus])

  const requestCaptureReauth = useCallback(async (error: unknown, retry: CaptureMutationRetry) => {
    if (!isApiErrorCode(error, 'auth.reauth_required')) return false

    pendingRetry.current = retry
    try {
      const next = await getCaptureReauthStatus()
      if (!mounted.current) return true

      if (!next.enabled || next.authenticated) {
        pendingRetry.current = null
        await retry()
      } else {
        setRecoveryStatus(next)
      }
    } catch {
      if (!mounted.current) return true

      // The rejected mutation already proves that the backend gate is
      // locked. Reuse the last known capabilities so a transient status
      // read cannot hide the recovery prompt.
      const lastKnown = statusRef.current
      setRecoveryStatus(
        lastKnown
          ? { ...lastKnown, enabled: true, authenticated: false }
          : {
              enabled: true,
              idle_timeout_secs: 0,
              authenticated: false,
              biometric_available: true,
              biometric_kind: null,
              pin_enrolled: true,
            },
      )
    }
    return true
  }, [])

  const recoveryContextValue = useMemo(() => ({ requestCaptureReauth }), [requestCaptureReauth])

  const closeRecovery = useCallback(() => {
    pendingRetry.current = null
    setRecoveryStatus(null)
  }, [])

  const completeRecovery = useCallback(async () => {
    const retry = pendingRetry.current
    pendingRetry.current = null
    setRecoveryStatus(null)
    setStatus((current) => (current ? { ...current, authenticated: true } : current))
    await retry?.()
  }, [])

  // Hiding the app keeps the session (#14323); coming back re-checks it, so a
  // session that ran out while hidden shows the lock screen on return.
  useEffect(() => {
    function onVisibility() {
      if (!document.hidden) void refreshStatus()
    }
    document.addEventListener('visibilitychange', onVisibility)
    return () => document.removeEventListener('visibilitychange', onVisibility)
  }, [refreshStatus])

  // Lock the page when the session runs out while it is shown, instead of
  // waiting for the next request to be refused.
  useEffect(() => {
    if (!status?.enabled || !status.authenticated || status.expires_in_secs == null) return
    const timer = setTimeout(
      () => {
        void refreshStatus()
      },
      status.expires_in_secs * 1000 + EXPIRY_RECHECK_SLACK_MS,
    )
    return () => clearTimeout(timer)
  }, [status, refreshStatus])

  const [locking, setLocking] = useState(false)

  const handleLockNow = useCallback(async () => {
    setLocking(true)
    try {
      await lockCaptureReauth()
    } catch {
      // Fail-closed locally even if the IPC lock acknowledgement fails.
    } finally {
      if (mounted.current) {
        setStatus((current) => (current ? { ...current, authenticated: false } : current))
        setLocking(false)
      }
    }
  }, [])

  // Still loading.
  if (checking || status === null) {
    return (
      <div className="flex h-full min-h-[240px] items-center justify-center">
        <Spinner />
      </div>
    )
  }

  // Gate disabled or already authenticated → render the page as-is.
  if (!status.enabled || status.authenticated) {
    return (
      <CaptureReauthRecoveryContext.Provider value={recoveryContextValue}>
        {status.enabled && status.authenticated && (
          <div
            data-testid="reauth-unlocked-strip"
            className="mb-3 flex flex-wrap items-center justify-between gap-2 rounded-lg border border-muted bg-surface-subtle px-3 py-1.5"
          >
            <StatusIndicator
              tone="connected"
              label={t('reauth.unlockedStatus', { minutes: lockMinutes(status.idle_timeout_secs) })}
            />
            <Button
              type="button"
              variant="ghost"
              size="sm"
              disabled={locking}
              onClick={() => void handleLockNow()}
              data-testid="reauth-lock-now-btn"
            >
              <Lock className={`${iconSize.xs} mr-1`} aria-hidden="true" />
              {t('reauth.lockNow')}
            </Button>
          </div>
        )}
        {children}
        <CaptureReauthDialog
          status={recoveryStatus}
          onAuthenticated={completeRecovery}
          onClose={closeRecovery}
          onGoToSettings={() => {
            closeRecovery()
            navigate('/settings/privacy')
          }}
        />
      </CaptureReauthRecoveryContext.Provider>
    )
  }

  // Re-auth required — the friendly personal vault card (children stay unmounted to prevent early fetch).
  return (
    <div className="flex h-full min-h-[320px] items-center justify-center p-6">
      <Card className="w-full max-w-md" data-testid="reauth-vault-card">
        <CardContent className="space-y-4 p-6">
          <div className="flex flex-col items-center space-y-2 text-center">
            <DuotoneIconTile size="md" icon={<ShieldCheck className={iconSize.md} aria-hidden="true" />} />
            <StatusIndicator tone="neutral" label={t('reauth.vaultBadge')} />
            <h2 className={typography.h3}>{t('reauth.title')}</h2>
            <p className="text-content-secondary text-sm">{t('reauth.description')}</p>
          </div>

          <div
            data-testid="reauth-vault-reassurance"
            className={`${machined.well} px-3 py-2 text-center text-content-secondary text-xs`}
          >
            {t('reauth.vaultReassurance')}
          </div>

          <CaptureReauthControls
            status={status}
            onAuthenticated={async () => {
              await refreshStatus()
            }}
            onCancel={() => navigate('/')}
            onGoToSettings={() => navigate('/settings/privacy')}
          />
        </CardContent>
      </Card>
    </div>
  )
}

/**
 * Wraps a route component in the re-auth gate (used from route-tree).
 * Children stay unmounted until authenticated, preventing an early
 * capture-history fetch.
 */
export function withCaptureReauthGate<P extends object>(Inner: React.ComponentType<P>): React.ComponentType<P> {
  function Guarded(props: P) {
    return (
      <CaptureReauthGate>
        <Inner {...props} />
      </CaptureReauthGate>
    )
  }
  Guarded.displayName = `withCaptureReauthGate(${Inner.displayName ?? Inner.name ?? 'Component'})`
  return Guarded
}
