import { type FormEvent, type KeyboardEvent, useCallback, useEffect, useId, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { Alert, Button, Card, CardContent, Checkbox, Input, StatusIndicator } from '../../components/ui'
import { ensureLiveVoiceResources, type LiveVoiceKey } from '../../i18n/liveVoice'
import { form, typography } from '../../styles/tokens'
import { cn } from '../../utils/cn'

export type LiveVoiceAbortReason =
  | 'escape'
  | 'pointer_cancel'
  | 'missing_key_up'
  | 'focus_lost'
  | 'device_disconnected'
  | 'system_sleep'
  | 'permission_revoked'
  | 'capture_paused'
  | 'max_duration_reached'
  | 'session_ended'
  | 'model_unavailable'
  | 'view_closed'

export type LiveVoiceUnavailableReason =
  | 'model_not_installed'
  | 'device_unavailable'
  | 'capture_paused'
  | 'window_unfocused'
  | 'cloud_fallback_forbidden'

export type LiveVoiceOutcome =
  | { kind: 'transcript'; text: string }
  | { kind: 'silence' }
  | { kind: 'cancelled'; reason: LiveVoiceAbortReason }
  | { kind: 'device_error' }
  | { kind: 'recognition_error' }

export interface LiveVoiceHandoff {
  sessionGeneration: number
  turnNumber: number
  outcome: LiveVoiceOutcome
}

export type LiveVoiceOpenReply = { ok: true } | { ok: false; reason: LiveVoiceUnavailableReason }

export interface LiveVoiceTransport {
  open: (sessionGeneration: number, turnNumber: number) => Promise<LiveVoiceOpenReply> | LiveVoiceOpenReply
  release: (sessionGeneration: number, turnNumber: number) => Promise<LiveVoiceOutcome> | LiveVoiceOutcome
  abort: (sessionGeneration: number, turnNumber: number, reason: LiveVoiceAbortReason) => Promise<void> | void
  teardown?: () => Promise<void> | void
}

export interface LivePushToTalkProps {
  sessionGeneration: number
  transport: LiveVoiceTransport
  modelReady?: boolean
  deviceConnected?: boolean
  capturePaused?: boolean
  cloudConfigured?: boolean
  maxDurationMs?: number
  missingKeyUpMs?: number
  partialPreview?: { sessionGeneration: number; turnNumber: number; text: string } | null
  onFinalHandoff?: (handoff: LiveVoiceHandoff) => void
  onTextSubmit?: (text: string) => void
}

type Phase = 'idle' | 'starting' | 'recording' | 'transcribing'

const DEFAULT_MAX_DURATION_MS = 15_000
const DEFAULT_MISSING_KEY_UP_MS = 4_000
const isHoldKey = (key: string) => key === ' ' || key === 'Spacebar' || key === 'Enter'

/**
 * Push-to-talk local voice control for an active guidance session (#14446, MK-LIVE-03.1).
 * Opens the local microphone only while held after explicit voice consent, closes capture
 * before recognition, aborts immediately on revocation/disconnect/focus-loss/Escape/15s cap,
 * and always preserves text input and pointer operation without cloud fallback or auto-download.
 */
export function LivePushToTalk({
  sessionGeneration,
  transport,
  modelReady = true,
  deviceConnected = true,
  capturePaused = false,
  cloudConfigured = false,
  maxDurationMs = DEFAULT_MAX_DURATION_MS,
  missingKeyUpMs = DEFAULT_MISSING_KEY_UP_MS,
  partialPreview = null,
  onFinalHandoff,
  onTextSubmit,
}: LivePushToTalkProps) {
  ensureLiveVoiceResources()
  const { t } = useTranslation('liveVoice')
  const text = useCallback((key: LiveVoiceKey, values?: Record<string, string>) => t(key, values), [t])
  const fallbackInputId = useId()

  const [consented, setConsented] = useState(false)
  const [phase, setPhase] = useState<Phase>('idle')
  const [notice, setNotice] = useState<
    | { type: 'unavailable'; reason: LiveVoiceUnavailableReason | 'device_error' | 'recognition_error' }
    | { type: 'cancelled'; reason: LiveVoiceAbortReason }
    | { type: 'ready'; text: string }
    | { type: 'silence' }
    | null
  >(null)
  const [fallbackText, setFallbackText] = useState('')

  const phaseRef = useRef<Phase>('idle')
  const sessionRef = useRef(sessionGeneration)
  const turnCounterRef = useRef(0)
  const activeTurnRef = useRef<number | null>(null)
  const finalizedKeyRef = useRef<string | null>(null)
  const holdSourceRef = useRef<'pointer' | 'keyboard' | null>(null)
  const maxTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null)
  const keyWatchdogRef = useRef<ReturnType<typeof setTimeout> | null>(null)
  const transportRef = useRef(transport)
  transportRef.current = transport

  const clearTimers = useCallback(() => {
    if (maxTimerRef.current !== null) {
      clearTimeout(maxTimerRef.current)
      maxTimerRef.current = null
    }
    if (keyWatchdogRef.current !== null) {
      clearTimeout(keyWatchdogRef.current)
      keyWatchdogRef.current = null
    }
  }, [])

  const setLivePhase = useCallback((next: Phase) => {
    phaseRef.current = next
    setPhase(next)
  }, [])

  const deliverOnce = useCallback(
    (generation: number, turn: number, outcome: LiveVoiceOutcome) => {
      if (generation <= 0 || generation !== sessionRef.current) return
      const key = `${generation}:${turn}`
      if (finalizedKeyRef.current === key) return
      finalizedKeyRef.current = key
      onFinalHandoff?.({ sessionGeneration: generation, turnNumber: turn, outcome })
    },
    [onFinalHandoff],
  )

  const abortActive = useCallback(
    (reason: LiveVoiceAbortReason, generationOverride?: number) => {
      const turn = activeTurnRef.current
      const currentPhase = phaseRef.current
      if (turn === null || currentPhase === 'idle') return
      clearTimers()
      activeTurnRef.current = null
      holdSourceRef.current = null
      setLivePhase('idle')
      const gen = generationOverride ?? sessionRef.current
      void transportRef.current.abort(gen, turn, reason)
      if (reason !== 'view_closed') {
        setNotice({ type: 'cancelled', reason })
      }
      if (gen > 0 && gen === sessionRef.current && reason !== 'view_closed') {
        deliverOnce(gen, turn, { kind: 'cancelled', reason })
      }
    },
    [clearTimers, deliverOnce, setLivePhase],
  )

  // Session generation transitions invalidate prior turns and close any active capture.
  useEffect(() => {
    const previous = sessionRef.current
    if (previous !== sessionGeneration) {
      if (activeTurnRef.current !== null) {
        const turn = activeTurnRef.current
        clearTimers()
        activeTurnRef.current = null
        holdSourceRef.current = null
        setLivePhase('idle')
        void transportRef.current.abort(previous, turn, 'session_ended')
        setNotice({ type: 'cancelled', reason: 'session_ended' })
      }
      sessionRef.current = sessionGeneration
      turnCounterRef.current = 0
      finalizedKeyRef.current = null
    }
  }, [clearTimers, sessionGeneration, setLivePhase])

  // Immediate revocation reactions while recording or transcribing.
  useEffect(() => {
    if (phaseRef.current === 'idle') return
    if (!deviceConnected) {
      abortActive('device_disconnected')
    } else if (capturePaused) {
      abortActive('capture_paused')
    } else if (!modelReady || cloudConfigured) {
      abortActive('model_unavailable')
    }
  }, [abortActive, capturePaused, cloudConfigured, deviceConnected, modelReady])

  // Window focus loss, visibility loss (sleep/background), Escape, and unmount teardown.
  useEffect(() => {
    const onWindowBlur = () => abortActive('focus_lost')
    const onVisibility = () => {
      if (document.visibilityState === 'hidden') {
        abortActive('system_sleep')
      }
    }
    const onWindowKeyDown = (event: globalThis.KeyboardEvent) => {
      if (event.key === 'Escape' && activeTurnRef.current !== null) {
        event.preventDefault()
        abortActive('escape')
      }
    }
    window.addEventListener('blur', onWindowBlur)
    document.addEventListener('visibilitychange', onVisibility)
    window.addEventListener('keydown', onWindowKeyDown)
    return () => {
      window.removeEventListener('blur', onWindowBlur)
      document.removeEventListener('visibilitychange', onVisibility)
      window.removeEventListener('keydown', onWindowKeyDown)
    }
  }, [abortActive])

  useEffect(
    () => () => {
      clearTimers()
      const turn = activeTurnRef.current
      if (turn !== null) {
        activeTurnRef.current = null
        holdSourceRef.current = null
        phaseRef.current = 'idle'
        void transportRef.current.abort(sessionRef.current, turn, 'view_closed')
      }
      void transportRef.current.teardown?.()
    },
    [clearTimers],
  )

  const armKeyUpWatchdog = useCallback(() => {
    if (keyWatchdogRef.current !== null) {
      clearTimeout(keyWatchdogRef.current)
    }
    keyWatchdogRef.current = setTimeout(() => {
      if (holdSourceRef.current === 'keyboard' && phaseRef.current === 'recording') {
        abortActive('missing_key_up')
      }
    }, missingKeyUpMs)
  }, [abortActive, missingKeyUpMs])

  const beginHold = useCallback(
    async (source: 'pointer' | 'keyboard') => {
      if (sessionRef.current <= 0 || !consented) return
      if (phaseRef.current !== 'idle' || activeTurnRef.current !== null) return

      if (cloudConfigured) {
        setNotice({ type: 'unavailable', reason: 'cloud_fallback_forbidden' })
        return
      }
      if (!modelReady) {
        setNotice({ type: 'unavailable', reason: 'model_not_installed' })
        return
      }
      if (!deviceConnected) {
        setNotice({ type: 'unavailable', reason: 'device_unavailable' })
        return
      }
      if (capturePaused) {
        setNotice({ type: 'unavailable', reason: 'capture_paused' })
        return
      }
      if (typeof document.hasFocus === 'function' && !document.hasFocus()) {
        setNotice({ type: 'unavailable', reason: 'window_unfocused' })
        return
      }

      const generation = sessionRef.current
      const turn = ++turnCounterRef.current
      activeTurnRef.current = turn
      holdSourceRef.current = source
      setNotice(null)
      setLivePhase('starting')

      const reply = await transportRef.current.open(generation, turn)
      if (activeTurnRef.current !== turn || sessionRef.current !== generation) {
        return
      }
      if (!reply.ok) {
        activeTurnRef.current = null
        holdSourceRef.current = null
        setLivePhase('idle')
        setNotice({ type: 'unavailable', reason: reply.reason })
        return
      }

      setLivePhase('recording')
      maxTimerRef.current = setTimeout(() => {
        abortActive('max_duration_reached')
      }, maxDurationMs)
      if (source === 'keyboard') {
        armKeyUpWatchdog()
      }
    },
    [
      abortActive,
      armKeyUpWatchdog,
      capturePaused,
      cloudConfigured,
      consented,
      deviceConnected,
      maxDurationMs,
      modelReady,
      setLivePhase,
    ],
  )

  const finishHold = useCallback(
    async (source: 'pointer' | 'keyboard') => {
      const turn = activeTurnRef.current
      const generation = sessionRef.current
      if (turn === null || holdSourceRef.current !== source) return
      if (phaseRef.current !== 'recording' && phaseRef.current !== 'starting') return

      clearTimers()
      holdSourceRef.current = null
      setLivePhase('transcribing')

      const outcome = await transportRef.current.release(generation, turn)
      if (activeTurnRef.current !== turn || sessionRef.current !== generation) {
        return
      }
      activeTurnRef.current = null
      setLivePhase('idle')

      if (outcome.kind === 'transcript') {
        const trimmed = outcome.text.trim()
        if (trimmed.length === 0) {
          setNotice({ type: 'silence' })
          deliverOnce(generation, turn, { kind: 'silence' })
        } else {
          setNotice({ type: 'ready', text: trimmed })
          deliverOnce(generation, turn, { kind: 'transcript', text: trimmed })
        }
      } else if (outcome.kind === 'silence') {
        setNotice({ type: 'silence' })
        deliverOnce(generation, turn, outcome)
      } else if (outcome.kind === 'cancelled') {
        setNotice({ type: 'cancelled', reason: outcome.reason })
        deliverOnce(generation, turn, outcome)
      } else {
        setNotice({ type: 'unavailable', reason: outcome.kind })
        deliverOnce(generation, turn, outcome)
      }
    },
    [clearTimers, deliverOnce, setLivePhase],
  )

  const handleKeyDown = (event: KeyboardEvent<HTMLButtonElement>) => {
    if (event.key === 'Escape') {
      event.preventDefault()
      abortActive('escape')
      return
    }
    if (!isHoldKey(event.key)) return
    event.preventDefault()
    if (event.repeat) {
      if (holdSourceRef.current === 'keyboard' && phaseRef.current === 'recording') {
        armKeyUpWatchdog()
      }
      return
    }
    void beginHold('keyboard')
  }

  const handleKeyUp = (event: KeyboardEvent<HTMLButtonElement>) => {
    if (!isHoldKey(event.key)) return
    event.preventDefault()
    void finishHold('keyboard')
  }

  const handleFallbackSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    const trimmed = fallbackText.trim()
    if (!trimmed) return
    onTextSubmit?.(trimmed)
    setFallbackText('')
  }

  const sessionActive = sessionGeneration > 0
  const preflightWarning: LiveVoiceUnavailableReason | null = cloudConfigured
    ? 'cloud_fallback_forbidden'
    : !modelReady
      ? 'model_not_installed'
      : !deviceConnected
        ? 'device_unavailable'
        : capturePaused
          ? 'capture_paused'
          : null

  const activePreview =
    partialPreview &&
    partialPreview.sessionGeneration === sessionGeneration &&
    partialPreview.turnNumber === activeTurnRef.current &&
    partialPreview.text.trim().length > 0
      ? partialPreview.text.trim()
      : null

  const statusMessage = (() => {
    if (phase === 'recording' || phase === 'starting') return text('statusRecording')
    if (phase === 'transcribing') return text('statusTranscribing')
    if (notice?.type === 'ready') return text('statusReady', { text: notice.text })
    if (notice?.type === 'silence') return text('statusSilence')
    if (notice?.type === 'cancelled') return text(`statusCancelled_${notice.reason}`)
    if (!sessionActive) return text('statusSessionInactive')
    if (!consented) return text('statusConsentNeeded')
    return text('statusIdle')
  })()

  const statusTone =
    phase === 'recording' || phase === 'starting' ? 'connected' : phase === 'transcribing' ? 'connecting' : 'neutral'

  const alertReason = notice?.type === 'unavailable' ? notice.reason : preflightWarning

  return (
    <Card data-testid="live-ptt-card">
      <CardContent className="space-y-4">
        <div className="space-y-1">
          <h3 className={typography.h3}>{text('heading')}</h3>
          <p className={cn(typography.caption, 'text-content-secondary')}>{text('scope')}</p>
        </div>

        <Checkbox
          data-testid="live-ptt-consent"
          label={text('consent')}
          checked={consented}
          disabled={!sessionActive}
          onChange={(event) => {
            const next = event.target.checked
            setConsented(next)
            if (!next) {
              abortActive('permission_revoked')
            }
          }}
        />

        <div className="flex flex-wrap items-center gap-3">
          <Button
            type="button"
            variant={phase === 'recording' ? 'primary' : 'secondary'}
            data-testid="live-ptt-button"
            aria-pressed={phase === 'recording'}
            disabled={!sessionActive || !consented || phase === 'transcribing' || preflightWarning !== null}
            onPointerDown={(event) => {
              if (typeof event.button === 'number' && event.button !== 0) return
              void beginHold('pointer')
            }}
            onPointerUp={() => {
              void finishHold('pointer')
            }}
            onPointerCancel={() => abortActive('pointer_cancel')}
            onLostPointerCapture={() => {
              if (holdSourceRef.current === 'pointer') abortActive('pointer_cancel')
            }}
            onKeyDown={handleKeyDown}
            onKeyUp={handleKeyUp}
            onBlur={() => {
              if (phaseRef.current === 'recording' || phaseRef.current === 'starting') {
                abortActive('focus_lost')
              }
            }}
          >
            {phase === 'recording' || phase === 'starting'
              ? text('holdingButton')
              : phase === 'transcribing'
                ? text('recognizingButton')
                : text('holdButton')}
          </Button>
          <StatusIndicator tone={statusTone} pulse={phase === 'recording'} label={statusMessage} />
        </div>

        {(phase === 'recording' || phase === 'starting') && (
          <p data-testid="live-ptt-stop-hint" className={cn(typography.caption, 'text-content-secondary')}>
            {text('stopHint')}
          </p>
        )}

        <div role="status" aria-live="polite" aria-atomic="true" data-testid="live-ptt-status" className="sr-only">
          {statusMessage}
        </div>

        {activePreview && (
          <p data-testid="live-ptt-partial" className={cn(typography.body, 'text-content-secondary')}>
            {text('partialLabel', { text: activePreview })}
          </p>
        )}

        {alertReason && (
          <Alert variant="info" data-testid="live-ptt-fallback-notice">
            {text(`unavailable_${alertReason}`)}
          </Alert>
        )}

        <form onSubmit={handleFallbackSubmit} className="space-y-2" data-testid="live-ptt-fallback-form">
          <label htmlFor={fallbackInputId} className={form.label}>
            {text('fallbackLabel')}
          </label>
          <div className="flex flex-wrap gap-2">
            <Input
              id={fallbackInputId}
              data-testid="live-ptt-fallback-input"
              value={fallbackText}
              placeholder={text('fallbackPlaceholder')}
              onChange={(event) => setFallbackText(event.target.value)}
            />
            <Button
              type="submit"
              variant="secondary"
              data-testid="live-ptt-fallback-submit"
              disabled={fallbackText.trim().length === 0}
            >
              {text('fallbackSubmit')}
            </Button>
          </div>
        </form>
      </CardContent>
    </Card>
  )
}
