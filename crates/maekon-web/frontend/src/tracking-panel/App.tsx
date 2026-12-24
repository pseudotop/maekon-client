// Dynamic imports for @tauri-apps/* — graceful degradation outside Tauri (ADR-004)
import {
  Activity,
  Brain,
  Camera,
  ChevronRight,
  Clock,
  Crosshair,
  LayoutDashboard,
  Lightbulb,
  Plus,
  Power,
  Settings,
  ShieldCheck,
  Sparkles,
  WifiOff,
} from 'lucide-react'
import { useCallback, useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { ContextRecoveryPanel } from './ContextRecoveryPanel'

interface CaptureState {
  paused: boolean
  indicator_visible: boolean
  consent_granted: boolean
  permitted: boolean
}

interface ConnectionStatus {
  server: boolean
  llm: boolean
  cli: boolean
}

interface SceneAnalysisResult {
  app_name: string
  window_title: string
  accessibility?: { focused_element?: { role: string; label?: string }; element_count: number }
  ocr_regions: Array<{ text: string }>
  gui_elements: Array<{
    role: string
    label?: string
    bounds?: [number, number, number, number]
    type_confidence: number
  }>
  work_type?: string
}

/** Lazy-loaded invoke — graceful degradation outside Tauri (ADR-004). */
async function invoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  const { invoke: inv } = await import('@tauri-apps/api/core')
  return inv<T>(cmd, args)
}

const COLLAPSED_WIDTH = 260
const COLLAPSED_HEIGHT = 36
const COMPACT_CARD_WIDTH = 300
const EXPANDED_WIDTH = 320
const EXPANDED_HEIGHT = 430
const PRIVACY_HOVER_DELAY_MS = 1000
const TIMED_PAUSE_DURATION_SEC = 30 * 60
const PRE_RESUME_WARNING_SEC = 10
const FIRST_CLOSE_BANNER_DURATION_MS = 8000

export const TIMED_PAUSE_UNTIL_STORAGE_KEY = 'maekon.lumina.timedPauseUntilMs'
export const FIRST_CLOSE_GUIDE_STORAGE_KEY = 'maekon.lumina.firstCloseGuideShown'
export const MAIN_HIDDEN_TO_TRAY_EVENT = 'shell:main-hidden-to-tray'

function readStoredTimedPauseRemainingSec(): number {
  try {
    const raw = window.localStorage.getItem(TIMED_PAUSE_UNTIL_STORAGE_KEY)
    if (!raw) return 0
    const untilMs = Number(raw)
    if (!Number.isFinite(untilMs) || untilMs <= Date.now()) {
      window.localStorage.removeItem(TIMED_PAUSE_UNTIL_STORAGE_KEY)
      return 0
    }
    return Math.ceil((untilMs - Date.now()) / 1000)
  } catch {
    return 0
  }
}

function writeStoredTimedPauseUntilMs(durationSec: number): void {
  try {
    if (durationSec <= 0) {
      window.localStorage.removeItem(TIMED_PAUSE_UNTIL_STORAGE_KEY)
    } else {
      window.localStorage.setItem(TIMED_PAUSE_UNTIL_STORAGE_KEY, String(Date.now() + durationSec * 1000))
    }
  } catch {
    /* storage restricted fallback */
  }
}

interface PhysicalRect {
  position: { x: number; y: number }
  size: { width: number; height: number }
}

export function clampPanelPosition(
  position: { x: number; y: number },
  size: { width: number; height: number },
  workArea: PhysicalRect,
) {
  const maxX = Math.max(workArea.position.x, workArea.position.x + workArea.size.width - size.width)
  const maxY = Math.max(workArea.position.y, workArea.position.y + workArea.size.height - size.height)

  return {
    x: Math.min(Math.max(position.x, workArea.position.x), maxX),
    y: Math.min(Math.max(position.y, workArea.position.y), maxY),
  }
}

function formatRemainingDuration(seconds: number): string {
  if (seconds >= 60) {
    return `${Math.ceil(seconds / 60)}m`
  }
  return `${seconds}s`
}

export function App() {
  const { t } = useTranslation()
  const [state, setState] = useState<CaptureState>({
    paused: true,
    indicator_visible: true,
    consent_granted: false,
    permitted: false,
  })
  const [conn, setConn] = useState<ConnectionStatus>({ server: false, llm: false, cli: false })
  const [expanded, setExpanded] = useState(false)
  const [recoveryActive, setRecoveryActive] = useState(false)
  const [feedback, setFeedback] = useState<string | null>(null)
  const [sceneResult, setSceneResult] = useState<SceneAnalysisResult | null>(null)
  const [pendingSuggestionCount, setPendingSuggestionCount] = useState(0)
  const [captureCount, setCaptureCount] = useState(0)
  const [privacyCardOpen, setPrivacyCardOpen] = useState(false)
  const [firstCloseGuideOpen, setFirstCloseGuideOpen] = useState(false)
  const [timedPauseRemainingSec, setTimedPauseRemainingSec] = useState<number>(readStoredTimedPauseRemainingSec)
  const positionSaveTimer = useRef<number | null>(null)
  const feedbackTimer = useRef<number | null>(null)
  const firstCloseTimer = useRef<number | null>(null)
  const privacyHoverTimer = useRef<number | null>(null)
  const collapsedPosition = useRef<{ x: number; y: number } | null>(null)
  const compactAnchorPosition = useRef<{ x: number; y: number } | null>(null)
  const prevCompactExtraHeight = useRef<number>(0)
  const statePausedRef = useRef<boolean>(state.paused)
  statePausedRef.current = state.paused

  const showFeedback = useCallback((msg: string) => {
    setFeedback(msg)
    if (feedbackTimer.current) clearTimeout(feedbackTimer.current)
    feedbackTimer.current = window.setTimeout(() => setFeedback(null), 3500)
  }, [])

  const clearPrivacyHoverTimer = useCallback(() => {
    if (privacyHoverTimer.current !== null) {
      window.clearTimeout(privacyHoverTimer.current)
      privacyHoverTimer.current = null
    }
  }, [])

  const handleHaloMouseEnter = useCallback(() => {
    clearPrivacyHoverTimer()
    privacyHoverTimer.current = window.setTimeout(() => {
      setPrivacyCardOpen(true)
      privacyHoverTimer.current = null
    }, PRIVACY_HOVER_DELAY_MS)
  }, [clearPrivacyHoverTimer])

  const handleHaloMouseLeave = useCallback(() => {
    clearPrivacyHoverTimer()
  }, [clearPrivacyHoverTimer])

  useEffect(() => {
    return () => {
      clearPrivacyHoverTimer()
      if (firstCloseTimer.current !== null) {
        window.clearTimeout(firstCloseTimer.current)
        firstCloseTimer.current = null
      }
    }
  }, [clearPrivacyHoverTimer])

  // Explicit drag initiation — backup for data-tauri-drag-region
  const handleDragMouseDown = useCallback(async (e: React.MouseEvent) => {
    if ((e.target as HTMLElement).closest('button')) return
    try {
      const { getCurrentWindow } = await import('@tauri-apps/api/window')
      getCurrentWindow().startDragging()
    } catch (err) {
      console.debug('startDragging failed:', err)
    }
  }, [])

  useEffect(() => {
    let disposed = false
    let suggestionCountRequest = 0
    const unlistens: Array<() => void> = []

    const refreshPendingSuggestionCount = async () => {
      const request = ++suggestionCountRequest
      try {
        const count = await invoke<number>('get_pending_suggestion_count')
        if (disposed || request !== suggestionCountRequest) return
        setPendingSuggestionCount(Number.isSafeInteger(count) && count >= 0 ? count : 0)
      } catch (e) {
        if (disposed || request !== suggestionCountRequest) return
        console.warn('get_pending_suggestion_count failed:', e)
        setPendingSuggestionCount(0)
      }
    }

    ;(async () => {
      const { listen: listenAsync } = await import('@tauri-apps/api/event')
      if (disposed) return

      unlistens.push(
        await listenAsync<CaptureState>('overlay:capture-state-changed', (e) => {
          setState(e.payload)
          if (!e.payload.paused) {
            writeStoredTimedPauseUntilMs(0)
            setTimedPauseRemainingSec(0)
          }
        }),
      )
      if (disposed) {
        unlistens.forEach((fn) => {
          fn()
        })
        return
      }

      unlistens.push(
        await listenAsync(MAIN_HIDDEN_TO_TRAY_EVENT, () => {
          try {
            if (window.localStorage.getItem(FIRST_CLOSE_GUIDE_STORAGE_KEY) === '1') {
              return
            }
            window.localStorage.setItem(FIRST_CLOSE_GUIDE_STORAGE_KEY, '1')
          } catch {
            /* storage restricted fallback */
          }
          setFirstCloseGuideOpen(true)
          if (firstCloseTimer.current !== null) {
            window.clearTimeout(firstCloseTimer.current)
          }
          firstCloseTimer.current = window.setTimeout(() => {
            setFirstCloseGuideOpen(false)
            firstCloseTimer.current = null
          }, FIRST_CLOSE_BANNER_DURATION_MS)
        }),
      )
      if (disposed) {
        unlistens.forEach((fn) => {
          fn()
        })
        return
      }

      unlistens.push(
        await listenAsync<ConnectionStatus>('overlay:connection-changed', (e) => {
          setConn(e.payload)
        }),
      )
      if (disposed) {
        unlistens.forEach((fn) => {
          fn()
        })
        return
      }

      unlistens.push(
        await listenAsync('overlay:suggestions-changed', () => {
          void refreshPendingSuggestionCount()
        }),
      )
      if (disposed) {
        unlistens.forEach((fn) => {
          fn()
        })
        return
      }

      void refreshPendingSuggestionCount()
    })()

    ;(async () => {
      try {
        const { invoke: inv } = await import('@tauri-apps/api/core')
        inv<CaptureState>('get_capture_status')
          .then((snapshot) => {
            setState(snapshot)
            if (!snapshot.paused) {
              writeStoredTimedPauseUntilMs(0)
              setTimedPauseRemainingSec(0)
            }
          })
          .catch((e) => {
            console.warn('get_capture_status failed:', e)
            showFeedback(t('trackingPanel.statusUnavailable'))
          })
        inv<ConnectionStatus>('get_connection_status')
          .then(setConn)
          .catch((e) => {
            console.warn('get_connection_status failed:', e)
            showFeedback(t('trackingPanel.connectionUnavailable'))
          })
        // Restore saved position
        const pos = await inv<string | null>('get_panel_position').catch(() => null)
        if (pos) {
          const [x, y] = pos.split(',').map(Number)
          if (Number.isFinite(x) && Number.isFinite(y)) {
            const { getCurrentWindow } = await import('@tauri-apps/api/window')
            const { LogicalPosition } = await import('@tauri-apps/api/dpi')
            getCurrentWindow()
              .setPosition(new LogicalPosition(x, y))
              .catch((e) => console.debug('setPosition failed:', e))
          }
        }
      } catch {
        /* not in Tauri */
      }
    })()

    return () => {
      disposed = true
      unlistens.forEach((fn) => {
        fn()
      })
    }
  }, [showFeedback, t])

  // Save position on window move (debounced)
  useEffect(() => {
    let unlisten: (() => void) | undefined
    ;(async () => {
      try {
        const { listen: listenMove } = await import('@tauri-apps/api/event')
        unlisten = await listenMove('tauri://move', (e) => {
          if (positionSaveTimer.current) clearTimeout(positionSaveTimer.current)
          const payload = e.payload as { x?: number; y?: number } | undefined
          if (payload && typeof payload.x === 'number' && typeof payload.y === 'number') {
            positionSaveTimer.current = window.setTimeout(async () => {
              try {
                const { invoke: inv } = await import('@tauri-apps/api/core')
                await inv('save_panel_position', { x: payload.x, y: payload.y })
              } catch (err) {
                console.debug('save_panel_position failed:', err)
              }
            }, 1000)
          }
        })
      } catch {
        /* not in Tauri */
      }
    })()
    return () => unlisten?.()
  }, [])

  const handleToggleCapturePause = useCallback(async () => {
    try {
      const nextState = await invoke<CaptureState>('toggle_capture_pause')
      if (nextState) {
        setState(nextState)
        if (!nextState.paused) {
          writeStoredTimedPauseUntilMs(0)
          setTimedPauseRemainingSec(0)
        }
      }
    } catch (e) {
      console.debug('toggle_capture_pause failed:', e)
    }
  }, [])

  const handleStartTimedPause = useCallback(async (durationSec = TIMED_PAUSE_DURATION_SEC) => {
    writeStoredTimedPauseUntilMs(durationSec)
    setTimedPauseRemainingSec(durationSec)
    if (!statePausedRef.current) {
      try {
        const nextState = await invoke<CaptureState>('toggle_capture_pause')
        if (nextState) {
          setState(nextState)
        } else {
          setState((prev) => ({ ...prev, paused: true }))
        }
      } catch (e) {
        console.debug('timed pause toggle_capture_pause failed:', e)
      }
    }
  }, [])

  const handleResumeTimedPauseNow = useCallback(async () => {
    writeStoredTimedPauseUntilMs(0)
    setTimedPauseRemainingSec(0)
    if (statePausedRef.current) {
      try {
        const nextState = await invoke<CaptureState>('toggle_capture_pause')
        if (nextState) {
          setState(nextState)
        } else {
          setState((prev) => ({ ...prev, paused: false }))
        }
      } catch (e) {
        console.debug('resume toggle_capture_pause failed:', e)
      }
    }
  }, [])

  // Countdown tick for timed 30m pause (including 10s pre-resume warning & auto-resume at 0)
  useEffect(() => {
    if (timedPauseRemainingSec <= 0) return
    const timer = window.setInterval(() => {
      setTimedPauseRemainingSec((prev) => {
        if (prev <= 1) {
          void handleResumeTimedPauseNow()
          return 0
        }
        return prev - 1
      })
    }, 1000)
    return () => window.clearInterval(timer)
  }, [timedPauseRemainingSec, handleResumeTimedPauseNow])

  const handleOpenPrivacyControls = useCallback(async () => {
    try {
      const { emit } = await import('@tauri-apps/api/event')
      await invoke('show_main_window')
      await emit('navigate', '/privacy/data')
      setPrivacyCardOpen(false)
    } catch (e) {
      console.warn('open privacy controls failed:', e)
    }
  }, [])

  const toggleExpanded = useCallback(async () => {
    const next = !expanded
    setExpanded(next)
    const w = next ? EXPANDED_WIDTH : COLLAPSED_WIDTH
    const h = next ? EXPANDED_HEIGHT : COLLAPSED_HEIGHT
    const heightDiff = EXPANDED_HEIGHT - COLLAPSED_HEIGHT

    try {
      const { currentMonitor, getCurrentWindow } = await import('@tauri-apps/api/window')
      const { LogicalPosition, LogicalSize } = await import('@tauri-apps/api/dpi')
      const win = getCurrentWindow()
      const scale = await win.scaleFactor()

      if (next) {
        const pos = await win.outerPosition()
        collapsedPosition.current = { x: pos.x / scale, y: pos.y / scale }
        const monitor = await currentMonitor()
        const desired = { x: pos.x, y: pos.y - heightDiff * scale }
        const clamped = monitor
          ? clampPanelPosition(desired, { width: w * scale, height: h * scale }, monitor.workArea)
          : desired
        await win.setPosition(new LogicalPosition(clamped.x / scale, clamped.y / scale))
        await win.setSize(new LogicalSize(w, h))
      } else {
        await win.setSize(new LogicalSize(w, h))
        const savedPosition = collapsedPosition.current
        if (savedPosition) {
          await win.setPosition(new LogicalPosition(savedPosition.x, savedPosition.y))
          collapsedPosition.current = null
        } else {
          const pos = await win.outerPosition()
          await win.setPosition(new LogicalPosition(pos.x / scale, pos.y / scale + heightDiff))
        }
      }
    } catch (e) {
      console.warn('toggleExpanded failed:', e)
    }
  }, [expanded])

  const handleManualCapture = useCallback(async () => {
    try {
      await invoke('trigger_manual_capture')
      setCaptureCount((count) => count + 1)
      showFeedback(t('trackingPanel.captured'))
    } catch (e) {
      console.warn('trigger_manual_capture failed:', e)
      showFeedback(t('trackingPanel.captureFailed'))
    }
  }, [showFeedback, t])

  const handleSceneAnalysis = useCallback(async () => {
    try {
      showFeedback(t('trackingPanel.analyzing'))
      const result = await invoke<SceneAnalysisResult>('analyze_current_scene')
      setSceneResult(result)
      showFeedback(`${result.app_name} — ${result.accessibility?.element_count ?? 0} ${t('trackingPanel.elements')}`)
      // Auto-dismiss scene result after 10s
      setTimeout(() => setSceneResult(null), 10000)
    } catch (e) {
      console.warn('analyze_current_scene failed:', e)
      showFeedback(t('trackingPanel.analysisFailed'))
    }
  }, [showFeedback, t])

  const handleToggleFocus = useCallback(async () => {
    try {
      const status = await invoke<{ active: boolean }>('get_focus_mode_status')
      await invoke('toggle_focus_mode', { active: !status.active, durationMinutes: 25 })
      showFeedback(status.active ? t('trackingPanel.focusOff') : t('trackingPanel.focus25m'))
    } catch (e) {
      console.warn('toggle_focus_mode failed:', e)
      showFeedback(t('trackingPanel.focusToggleFailed'))
    }
  }, [showFeedback, t])

  const handleSuggestions = useCallback(async () => {
    try {
      const { emit } = await import('@tauri-apps/api/event')
      await emit('overlay:set-suggestions-panel', { open: true })
      try {
        await invoke('toggle_suggestions_panel', { open: true })
      } catch (e) {
        console.debug('toggle_suggestions_panel fallback failed:', e)
      }
      showFeedback(t('trackingPanel.suggestionsOpened'))
    } catch (e) {
      console.warn('open suggestions panel failed:', e)
      showFeedback(t('trackingPanel.suggestionsUnavailable'))
    }
  }, [showFeedback, t])

  const handleFindNextStep = useCallback(() => {
    setExpanded(true)
    setRecoveryActive(true)
  }, [])

  const handleOpenMaekon = useCallback(async () => {
    await invoke('show_main_window')
  }, [])

  const handleOpenChat = useCallback(async () => {
    try {
      const { emit } = await import('@tauri-apps/api/event')
      await invoke('show_main_window')
      await emit('navigate:chat', {})
      showFeedback(t('trackingPanel.chatOpened'))
    } catch (e) {
      console.warn('open chat failed:', e)
      showFeedback(t('trackingPanel.connectionUnavailable'))
    }
  }, [showFeedback, t])

  const handleQuit = useCallback(async () => {
    try {
      await invoke('request_app_quit')
      showFeedback(t('trackingPanel.quitRequested'))
    } catch (e) {
      console.warn('quit request failed:', e)
      showFeedback(t('trackingPanel.quitUnavailable'))
    }
  }, [showFeedback, t])

  const showPreResumeWarning = timedPauseRemainingSec > 0 && timedPauseRemainingSec <= PRE_RESUME_WARNING_SEC
  const compactExtraHeight =
    expanded || !state.indicator_visible
      ? 0
      : (showPreResumeWarning ? 36 : 0) + (firstCloseGuideOpen ? 72 : 0) + (privacyCardOpen ? 116 : 0)

  // Dynamically grow/restore the native Tauri window when collapsed Halo cards open
  // so 1s privacy hover, 10s pre-resume warning, and first-close guide never clip at 36px.
  useEffect(() => {
    if (expanded) {
      prevCompactExtraHeight.current = 0
      compactAnchorPosition.current = null
      return
    }
    const prevExtra = prevCompactExtraHeight.current
    if (compactExtraHeight === prevExtra) {
      return
    }
    prevCompactExtraHeight.current = compactExtraHeight

    ;(async () => {
      try {
        const { currentMonitor, getCurrentWindow } = await import('@tauri-apps/api/window')
        const { LogicalPosition, LogicalSize } = await import('@tauri-apps/api/dpi')
        const win = getCurrentWindow()
        const scale = await win.scaleFactor()

        if (compactExtraHeight > 0) {
          if (!compactAnchorPosition.current) {
            const pos = await win.outerPosition()
            compactAnchorPosition.current = { x: pos.x / scale, y: pos.y / scale }
          }
          const anchor = compactAnchorPosition.current
          const targetW = COMPACT_CARD_WIDTH
          const targetH = COLLAPSED_HEIGHT + compactExtraHeight
          const widthShift = (targetW - COLLAPSED_WIDTH) / 2
          const desired = {
            x: (anchor.x - widthShift) * scale,
            y: (anchor.y - compactExtraHeight) * scale,
          }
          const monitor = await currentMonitor()
          const clamped = monitor
            ? clampPanelPosition(desired, { width: targetW * scale, height: targetH * scale }, monitor.workArea)
            : desired
          await win.setPosition(new LogicalPosition(clamped.x / scale, clamped.y / scale))
          await win.setSize(new LogicalSize(targetW, targetH))
        } else {
          await win.setSize(new LogicalSize(COLLAPSED_WIDTH, COLLAPSED_HEIGHT))
          const savedAnchor = compactAnchorPosition.current
          if (savedAnchor) {
            await win.setPosition(new LogicalPosition(savedAnchor.x, savedAnchor.y))
            compactAnchorPosition.current = null
          }
        }
      } catch (e) {
        console.debug('compact halo resize skipped:', e)
      }
    })()
  }, [compactExtraHeight, expanded])

  if (!state.indicator_visible) return null

  const connCount = [conn.server, conn.llm, conn.cli].filter(Boolean).length
  const allConnected = connCount === 3
  const isLocalMode = connCount === 0
  const expandedStatusMessage = feedback ?? (isLocalMode ? t('trackingPanel.offlineMessage') : null)
  const captureNeedsConsent = !state.consent_granted
  const captureActive = state.consent_granted && state.permitted && !state.paused
  const runningLabel = captureNeedsConsent
    ? t('trackingPanel.consentRequired')
    : captureActive
      ? t('trackingPanel.screenContextReady')
      : t('trackingPanel.screenContextPaused')
  const compactCaptureLabel = captureNeedsConsent
    ? t('trackingPanel.consentRequired')
    : captureActive
      ? (feedback ?? t('trackingPanel.capturing'))
      : t('trackingPanel.paused')
  const captureVisualState = captureNeedsConsent ? 'consent-required' : captureActive ? 'capturing' : 'paused'

  return (
    // biome-ignore lint/a11y/noStaticElementInteractions: hover timer triggers non-essential privacy glance card; keyboard users have explicit halo-privacy-trigger button
    <div
      data-tauri-drag-region
      data-visual-region="floating-bar-anchor"
      onMouseEnter={handleHaloMouseEnter}
      onMouseLeave={handleHaloMouseLeave}
      className={`lumina-card-hero flex select-none flex-col overflow-hidden rounded-xl border border-muted bg-surface-overlay/95 text-content text-xs backdrop-blur-md ${!captureActive ? '' : 'animate-panel-glow'}`}
      style={
        !captureActive
          ? {
              boxShadow: 'inset 0 0 12px 3px rgb(var(--content-muted) / 0.2)',
            }
          : undefined
      }
    >
      {/* Collapsed Halo Pill */}
      <div
        key={captureVisualState}
        role="toolbar"
        data-tauri-drag-region
        onMouseDown={handleDragMouseDown}
        className="flex cursor-move items-center gap-1.5 px-3 py-2"
      >
        <span
          className={`h-2 w-2 shrink-0 rounded-full ${!captureActive ? 'bg-status-connecting' : 'bg-status-connected'}`}
        />
        {!allConnected && (
          <span
            data-testid="halo-lane-indicator"
            className={`h-2 w-2 shrink-0 rounded-full ${isLocalMode ? 'bg-content-tertiary' : 'bg-status-connecting'}`}
            title={t('trackingPanel.serviceLanesConnected', { count: connCount, total: 3 })}
          />
        )}
        <span
          key={captureVisualState}
          data-tauri-drag-region
          data-visual-region="screen-context-status"
          data-capture-state={captureVisualState}
          aria-live="polite"
          className="flex-1 truncate font-medium"
        >
          {compactCaptureLabel}
        </span>

        {timedPauseRemainingSec > 0 && (
          <span
            data-testid="halo-pause-countdown"
            className="lumina-tabular rounded bg-surface-muted px-1.5 py-0.5 text-[10px] text-content-secondary"
          >
            {formatRemainingDuration(timedPauseRemainingSec)}
          </span>
        )}

        <button
          type="button"
          data-testid="halo-privacy-trigger"
          aria-expanded={privacyCardOpen}
          onClick={() => setPrivacyCardOpen((prev) => !prev)}
          className="rounded p-1 text-content-secondary transition-colors hover:bg-hover hover:text-content"
          title={t('luminaOverlay.haloPrivacyTitle', 'Privacy & pause controls')}
        >
          <ShieldCheck size={11} />
        </button>

        <button
          type="button"
          onClick={handleSuggestions}
          aria-label={`${pendingSuggestionCount} ${t('trackingPanel.aiSuggestions')}`}
          data-visual-region="collapsed-suggestion-count"
          className="inline-flex min-w-7 items-center justify-center gap-1 rounded-full bg-surface-muted px-1.5 py-0.5 text-[10px] text-content transition-colors hover:bg-hover"
          title={t('trackingPanel.aiSuggestions')}
        >
          <Lightbulb size={10} />
          <span>{pendingSuggestionCount}</span>
        </button>
        <button
          type="button"
          onClick={() => void handleToggleCapturePause()}
          disabled={captureNeedsConsent}
          className="rounded px-1.5 py-0.5 text-content-secondary transition-colors hover:bg-hover hover:text-content disabled:cursor-not-allowed disabled:opacity-50"
          title={
            captureNeedsConsent
              ? t('trackingPanel.consentRequired')
              : state.paused
                ? t('trackingPanel.resume')
                : t('trackingPanel.pause')
          }
        >
          {state.paused ? '\u25B6' : '\u23F8'}
        </button>
        <button
          type="button"
          onClick={toggleExpanded}
          className="rounded px-1.5 py-0.5 text-content-secondary transition-colors hover:bg-hover hover:text-content"
          title={expanded ? t('trackingPanel.collapse') : t('trackingPanel.expand')}
        >
          {expanded ? '\u2501' : '\u229E'}
        </button>
        <button
          type="button"
          onClick={() =>
            void invoke('set_indicator_visible', { visible: false }).catch((e) =>
              console.debug('set_indicator_visible failed:', e),
            )
          }
          className="rounded px-1 py-0.5 text-content-tertiary transition-colors hover:bg-hover hover:text-content"
          title={t('trackingPanel.hide')}
        >
          {'\u2715'}
        </button>
      </div>

      {/* 1-Time Surviving First-Close Location Guide Banner */}
      {firstCloseGuideOpen && (
        <div
          data-testid="halo-first-close-guide"
          className="space-y-1.5 border-muted border-t bg-surface-elevated px-3 py-2 text-[11px] text-content"
        >
          <p className="text-[10px] text-content-secondary">{t('luminaOnboarding.firstCloseToast')}</p>
          <div className="flex items-center justify-end gap-1.5">
            <button
              type="button"
              data-testid="halo-first-close-reopen"
              onClick={() => {
                setFirstCloseGuideOpen(false)
                void invoke('show_main_window').catch((e) => console.debug('show_main_window failed:', e))
              }}
              className="rounded border border-muted bg-surface-base px-2 py-0.5 font-medium text-[10px] text-content hover:bg-hover"
            >
              {t('luminaOnboarding.firstCloseReopen')}
            </button>
            <button
              type="button"
              data-testid="halo-first-close-dismiss"
              onClick={() => setFirstCloseGuideOpen(false)}
              className="rounded bg-brand px-2 py-0.5 font-medium text-[10px] text-cta-ink hover:bg-brand-hover"
            >
              {t('luminaOnboarding.firstCloseDismiss')}
            </button>
          </div>
        </div>
      )}

      {/* 10-Second Pre-Resume Warning Strip */}
      {showPreResumeWarning && (
        <div
          data-testid="halo-resume-warning"
          className="flex items-center justify-between gap-2 border-muted border-t bg-semantic-warning/15 px-3 py-1.5 text-[11px] text-content"
        >
          <span className="lumina-tabular truncate">
            {t('luminaOverlay.haloResumeSoon', 'Resuming in {{seconds}}s', {
              seconds: timedPauseRemainingSec,
            })}
          </span>
          <button
            type="button"
            data-testid="halo-extend-30m"
            onClick={() => void handleStartTimedPause(TIMED_PAUSE_DURATION_SEC)}
            className="shrink-0 rounded bg-surface-elevated px-2 py-0.5 font-medium text-[10px] text-content hover:bg-hover"
          >
            {t('luminaOverlay.haloExtend30m', '+30m')}
          </button>
        </div>
      )}

      {/* 1-Second Privacy Hover & Timed Pause Card */}
      {privacyCardOpen && (
        <div
          data-testid="halo-privacy-hover-card"
          className="space-y-2 border-muted border-t bg-surface-inset px-3 py-2.5 text-[11px]"
        >
          <div className="flex items-start justify-between gap-2">
            <div className="flex items-center gap-1.5 font-medium text-content">
              <ShieldCheck size={12} className="shrink-0 text-brand-text" />
              <span>{t('luminaOverlay.haloPrivacyTitle', 'Privacy & pause controls')}</span>
            </div>
            <button
              type="button"
              data-testid="halo-privacy-close"
              onClick={() => setPrivacyCardOpen(false)}
              className="rounded px-1 text-content-tertiary hover:text-content"
            >
              &times;
            </button>
          </div>
          <p className="text-[10px] text-content-secondary">
            {t('luminaOverlay.haloPrivacyAssurance', 'Sensitive windows and passwords stay local and protected.')}
          </p>
          <div className="flex flex-wrap items-center gap-1.5">
            {timedPauseRemainingSec > 0 ? (
              <button
                type="button"
                data-testid="halo-resume-now"
                onClick={() => void handleResumeTimedPauseNow()}
                className="inline-flex items-center gap-1 rounded-md bg-brand px-2 py-1 font-medium text-[10px] text-cta-ink hover:bg-brand-hover"
              >
                <span>{t('luminaOverlay.haloResumeNow', 'Resume now')}</span>
              </button>
            ) : (
              <button
                type="button"
                data-testid="halo-pause-30m"
                disabled={captureNeedsConsent}
                onClick={() => void handleStartTimedPause(TIMED_PAUSE_DURATION_SEC)}
                className="inline-flex items-center gap-1 rounded-md border border-muted bg-surface-elevated px-2 py-1 font-medium text-[10px] text-content hover:bg-hover disabled:cursor-not-allowed disabled:opacity-50"
              >
                <Clock size={10} />
                <span>{t('luminaOverlay.haloPause30m', 'Pause 30m')}</span>
              </button>
            )}
            <button
              type="button"
              data-testid="halo-open-privacy"
              onClick={() => void handleOpenPrivacyControls()}
              className="inline-flex items-center gap-1 rounded-md border border-muted bg-surface-elevated px-2 py-1 font-medium text-[10px] text-content-secondary hover:bg-hover hover:text-content"
            >
              <span>{t('luminaOverlay.haloOpenPrivacy', 'Exclusion rules')}</span>
            </button>
          </div>
        </div>
      )}

      {/* Expanded panel — recovery vertical (#8892) or the command menu */}
      {expanded && recoveryActive && (
        <div className="border-muted border-t">
          <ContextRecoveryPanel onBack={() => setRecoveryActive(false)} />
        </div>
      )}
      {expanded && !recoveryActive && (
        <section
          data-tauri-drag-region
          aria-label={t('trackingPanel.floatingMenu')}
          data-visual-region="keyboard-a11y-action"
          className="flex max-h-[calc(100vh-2.5rem)] cursor-move flex-col gap-2 overflow-y-auto border-muted border-t px-3 pt-2 pb-3"
        >
          <MenuSection title={t('trackingPanel.running')}>
            <CommandMenuItem
              icon={<Activity size={14} />}
              label={runningLabel}
              meta={isLocalMode ? t('trackingPanel.localMode') : t('trackingPanel.captureServicesReady')}
            />
            {expandedStatusMessage && (
              <output aria-live="polite" className="flex items-center gap-1.5 px-2 text-[10px] text-semantic-warning">
                {isLocalMode && !feedback && <WifiOff size={10} />}
                <span>{expandedStatusMessage}</span>
              </output>
            )}
          </MenuSection>

          <MenuSection title={t('trackingPanel.pinned')}>
            <CommandMenuItem
              icon={<Sparkles size={14} />}
              label={t('trackingPanel.findNextStep', 'Find my next step')}
              meta={t('trackingPanel.findNextStepMeta', 'Read the current screen and propose a reviewable next step')}
              onClick={handleFindNextStep}
              visualRegion="context-recovery-entry"
            />
            <CommandMenuItem
              icon={<Camera size={14} />}
              label={t('trackingPanel.manualCapture')}
              meta={t('trackingPanel.captureCurrentContextMeta')}
              onClick={handleManualCapture}
            />
          </MenuSection>

          <MenuSection title={t('trackingPanel.recent')}>
            <CommandMenuItem
              icon={<Brain size={14} />}
              label={t('trackingPanel.reviewCurrentWindow')}
              meta={t('trackingPanel.reviewCurrentWindowMeta')}
              onClick={handleSceneAnalysis}
            />
            <CommandMenuItem
              icon={<Lightbulb size={14} />}
              label={t('trackingPanel.aiSuggestions')}
              meta={t('trackingPanel.aiSuggestionsMeta')}
              onClick={handleSuggestions}
            />
            <CommandMenuItem
              icon={<Crosshair size={14} />}
              label={t('trackingPanel.focusMode')}
              meta={t('trackingPanel.focusModeMeta')}
              onClick={handleToggleFocus}
            />
          </MenuSection>

          <MenuSection title={t('trackingPanel.usage')}>
            <UsageRow label={t('trackingPanel.captureUsage', { count: captureCount })} />
            <UsageRow label={t('trackingPanel.serviceLanesConnected', { count: connCount, total: 3 })} />
            <div
              data-tauri-drag-region
              data-visual-region="provider-health-dots"
              className="flex items-center justify-between px-2 text-[10px] text-content-secondary"
            >
              <div className="flex items-center gap-3">
                <StatusDot connected={conn.server} label={t('trackingPanel.server')} />
                <StatusDot connected={conn.llm} label="LLM" />
                <StatusDot connected={conn.cli} label="CLI" />
              </div>
              <button
                type="button"
                onClick={handleOpenMaekon}
                className="rounded p-0.5 text-content-secondary transition-colors hover:bg-hover hover:text-content"
                title={t('trackingPanel.openSettings')}
              >
                <Settings size={10} />
              </button>
            </div>
          </MenuSection>

          {/* Scene analysis result (auto-dismisses after 10s) */}
          {sceneResult && (
            <div className="lumina-well mt-1 rounded-lg border border-muted px-3 py-2 text-[10px]">
              <div className="flex items-center justify-between">
                <span className="truncate font-medium text-content">
                  {sceneResult.app_name} — {sceneResult.window_title}
                </span>
                <button
                  type="button"
                  onClick={() => setSceneResult(null)}
                  className="ml-1 text-content-tertiary hover:text-content"
                >
                  &times;
                </button>
              </div>
              <div className="mt-1 flex gap-3 text-content-secondary">
                <span>
                  {sceneResult.accessibility?.element_count ?? 0} {t('trackingPanel.elements')}
                </span>
                <span>{sceneResult.ocr_regions.length} OCR</span>
                {sceneResult.work_type && <span>{sceneResult.work_type}</span>}
              </div>
              {sceneResult.accessibility?.focused_element && (
                <div className="mt-0.5 truncate text-content-tertiary">
                  {t('trackingPanel.focus')}: {sceneResult.accessibility.focused_element.role}
                  {sceneResult.accessibility.focused_element.label &&
                    ` "${sceneResult.accessibility.focused_element.label}"`}
                </div>
              )}
            </div>
          )}

          <div data-tauri-drag-region data-visual-region="quick-actions" className="mt-0.5 border-muted border-t pt-1">
            <CommandMenuItem icon={<Plus size={14} />} label={t('trackingPanel.newChat')} onClick={handleOpenChat} />
            <CommandMenuItem
              icon={<LayoutDashboard size={14} />}
              label={t('trackingPanel.openMaekon')}
              onClick={handleOpenMaekon}
            />
            <CommandMenuItem
              icon={<Power size={14} />}
              label={t('trackingPanel.quitMaekon')}
              onClick={handleQuit}
              danger
            />
          </div>
        </section>
      )}
    </div>
  )
}

function MenuSection({ title, children }: { title: string; children: React.ReactNode }) {
  return (
    <section data-tauri-drag-region className="border-muted border-b pb-1 last:border-b-0">
      <h2 data-tauri-drag-region className="px-2 pb-0.5 font-medium text-[10px] text-content-tertiary">
        {title}
      </h2>
      <div data-tauri-drag-region className="flex flex-col gap-0.5">
        {children}
      </div>
    </section>
  )
}

function CommandMenuItem({
  icon,
  label,
  meta,
  onClick,
  disabled,
  danger,
  visualRegion,
}: {
  icon: React.ReactNode
  label: string
  meta?: string
  onClick?: () => void
  disabled?: boolean
  danger?: boolean
  visualRegion?: string
}) {
  const { t } = useTranslation()
  if (!onClick) {
    return (
      <div
        data-tauri-drag-region
        data-visual-region={visualRegion}
        className="flex items-start gap-2 rounded-md px-2 py-1 text-left text-content"
      >
        <span className="mt-0.5 flex w-5 items-center justify-center text-content-secondary">{icon}</span>
        <span className="min-w-0 flex-1">
          <span className="block truncate">{label}</span>
          {meta && <span className="block truncate text-[10px] text-content-tertiary">{meta}</span>}
        </span>
      </div>
    )
  }

  return (
    <button
      type="button"
      onClick={onClick}
      disabled={disabled}
      aria-label={label}
      data-visual-region={visualRegion}
      className={`flex items-start gap-2 rounded-md px-2 py-1 text-left transition-colors ${
        disabled ? 'cursor-not-allowed opacity-40' : 'hover:bg-hover active:bg-active'
      } ${danger ? 'text-semantic-error' : 'text-content'}`}
      title={disabled ? t('trackingPanel.comingSoon') : label}
    >
      <span className="mt-0.5 flex w-5 items-center justify-center">{icon}</span>
      <span className="min-w-0 flex-1">
        <span className="block truncate">{label}</span>
        {meta && <span className="block truncate text-[10px] text-content-tertiary">{meta}</span>}
      </span>
      <ChevronRight size={12} className="mt-1 text-content-muted" />
    </button>
  )
}

function UsageRow({ label }: { label: string }) {
  return (
    <div data-tauri-drag-region className="px-2 py-0.5 text-[10px] text-content-secondary">
      {label}
    </div>
  )
}

function StatusDot({ connected, label }: { connected: boolean; label: string }) {
  return (
    <span className="flex items-center gap-1">
      <span className={`h-1.5 w-1.5 rounded-full ${connected ? 'bg-status-connected' : 'bg-status-error'}`} />
      {label}
    </span>
  )
}
