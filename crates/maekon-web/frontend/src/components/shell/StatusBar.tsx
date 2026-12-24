import { Camera, Cpu, HardDrive, Layers, Wifi, WifiOff, Zap, ZapOff } from 'lucide-react'
import { useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { useBackgroundTasks } from '../../contexts/BackgroundTasksContext'
import { useSSE } from '../../hooks/useSSE'
import { iconSize, interaction, layout, motion, typography } from '../../styles/tokens'
import { cn } from '../../utils/cn'
import { formatBytes, formatDateTime, formatTime } from '../../utils/formatters'

declare const __APP_VERSION__: string

/** Query automation status via Tauri IPC; fall back to SSE-derived status in browser mode. */
function useAutomationStatus(connected: boolean) {
  const [status, setStatus] = useState(connected)

  useEffect(() => {
    // A poll that settles after unmount must not set state: the component is
    // gone, and in tests the DOM environment may already be torn down (#12517).
    let disposed = false
    const poll = async () => {
      let next = connected
      try {
        const { invoke } = await import('@tauri-apps/api/core')
        next = await invoke<boolean>('get_automation_status')
      } catch {
        // Browser fallback — derive from SSE connection
      }
      if (!disposed) setStatus(next)
    }
    void poll()
    const id = setInterval(poll, 5_000)
    return () => {
      disposed = true
      clearInterval(id)
    }
  }, [connected])

  return status
}

export default function StatusBar() {
  const { t, i18n } = useTranslation()
  const { status, latestFrame, latestMetrics } = useSSE()
  const { activeCount, isOpen: isTaskDrawerOpen, toggleDrawer } = useBackgroundTasks()

  const connected = status === 'connected'
  const automationOn = useAutomationStatus(connected)
  const lastCaptureTimestamp = latestFrame?.timestamp ?? null
  const lastCaptureMs = lastCaptureTimestamp ? Date.parse(lastCaptureTimestamp) : Number.NaN
  const captureActive = Number.isFinite(lastCaptureMs) && Math.abs(Date.now() - lastCaptureMs) <= 2_000
  const captureStateLabel = captureActive ? t('statusBar.captureActive') : t('statusBar.captureWaiting')

  return (
    <div
      className={cn(
        'app-shell-statusbar flex select-none items-center justify-between px-2',
        layout.statusBar.height,
        layout.statusBar.bg,
        layout.statusBar.text,
      )}
    >
      <div className="flex items-center">
        <span className="flex items-center gap-1 px-1.5" aria-live="polite" aria-atomic="true">
          {connected ? (
            <>
              <Wifi className={iconSize.xs} aria-hidden="true" />
              <span>{t('shell.connected', 'Connected')}</span>
            </>
          ) : (
            <>
              <WifiOff className={cn(iconSize.xs, 'opacity-60')} aria-hidden="true" />
              <span>{t('shell.localMode', 'Local mode')}</span>
            </>
          )}
        </span>

        <div className={layout.statusBar.separator} />

        <output className="flex items-center gap-1 px-1.5" aria-live="polite" aria-atomic="true">
          {automationOn ? (
            <>
              <Zap className={iconSize.xs} aria-hidden="true" />
              <span>{t('shell.automationOn', 'Auto: ON')}</span>
            </>
          ) : (
            <>
              <ZapOff className={cn(iconSize.xs, 'opacity-60')} aria-hidden="true" />
              <span>{t('shell.automationOff', 'Auto: OFF')}</span>
            </>
          )}
        </output>

        <div className={layout.statusBar.separator} />

        <output className="flex min-w-0 items-center gap-1 px-1.5" aria-live="polite" aria-atomic="true">
          <span
            role="img"
            aria-label={captureStateLabel}
            title={captureStateLabel}
            className={cn(
              'h-2 w-2 shrink-0 rounded-full',
              captureActive ? 'bg-status-connected' : 'bg-status-connecting opacity-70',
            )}
          />
          <Camera className={iconSize.xs} aria-hidden="true" />
          {/* #13740: a local clock time like every other screen, not the raw ISO string or a "--" placeholder. */}
          {lastCaptureTimestamp && Number.isFinite(lastCaptureMs) ? (
            <time
              role="timer"
              aria-label={t('statusBar.lastCaptureTimestamp')}
              dateTime={lastCaptureTimestamp}
              title={formatDateTime(lastCaptureTimestamp, i18n.language)}
              className={cn('tabular-nums', typography.family.mono)}
            >
              {formatTime(lastCaptureTimestamp, i18n.language)}
            </time>
          ) : (
            <span>{t('statusBar.noCaptureYet')}</span>
          )}
        </output>
      </div>

      <div className="flex items-center">
        {/* #13740: no "--" while the first measurement is pending (or never comes in local mode); the cells appear with their values. */}
        {latestMetrics && (
          <>
            <span className="flex items-center gap-1 px-1.5">
              <Cpu className={iconSize.xs} aria-hidden="true" />
              <span>{`${latestMetrics.cpu_usage.toFixed(1)}%`}</span>
            </span>

            <div className={layout.statusBar.separator} />

            <span className="flex items-center gap-1 px-1.5">
              <HardDrive className={iconSize.xs} aria-hidden="true" />
              <span>{formatBytes(latestMetrics.memory_used)}</span>
            </span>

            <div className={layout.statusBar.separator} />
          </>
        )}

        <button
          type="button"
          data-testid="statusbar-tasks-trigger"
          aria-expanded={isTaskDrawerOpen}
          title={t('luminaShell.statusBarJobsHint', 'Background jobs (Ctrl+J)')}
          onClick={toggleDrawer}
          className={cn(
            'inline-flex items-center gap-1 rounded px-1.5 py-0.5 hover:bg-surface-base/15',
            interaction.focusRing,
            motion.colors,
          )}
        >
          <Layers className={iconSize.xs} aria-hidden="true" />
          <span>{t('luminaShell.statusBarJobs', 'Jobs')}</span>
          {activeCount > 0 && (
            <span
              className={cn('rounded-full bg-brand-signal px-1 text-cta-ink', typography.nano, typography.weight.bold)}
            >
              {activeCount}
            </span>
          )}
        </button>

        <div className={layout.statusBar.separator} />

        <span className="px-1.5 opacity-70">{__APP_VERSION__}</span>
      </div>
    </div>
  )
}

StatusBar.displayName = 'StatusBar'
