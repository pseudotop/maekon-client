import { CheckCircle2, Layers, Trash2, X } from 'lucide-react'
import { useTranslation } from 'react-i18next'
import { useNavigate } from 'react-router-dom'
import { type BackgroundTaskStatus, useBackgroundTasks } from '../../contexts/BackgroundTasksContext'
import { colors, iconSize, interaction, machined, motion, radius, typography } from '../../styles/tokens'
import { cn } from '../../utils/cn'
import { StatusIndicator, type StatusTone } from '../ui'

function statusToneForTask(status: BackgroundTaskStatus): StatusTone {
  switch (status) {
    case 'running':
      return 'connecting'
    case 'completed':
      return 'connected'
    case 'failed':
      return 'error'
  }
}

/**
 * Non-modal Background Task & Activity Drawer (`Ctrl+J` or StatusBar trigger).
 *
 * Anchored at the bottom-right above the StatusBar WITHOUT a full-screen modal
 * backdrop so users can keep reading, scrolling, and clicking their workspace
 * while exports, diagnostics, or sync tasks run in the background.
 */
export default function BackgroundTaskDrawer() {
  const { t } = useTranslation()
  const navigate = useNavigate()
  const { tasks, activeCount, completedCount, isOpen, closeDrawer, dismissTask, clearCompleted } = useBackgroundTasks()

  if (!isOpen) {
    return null
  }

  return (
    <section
      aria-label={t('luminaShell.taskDrawerTitle', 'Background tasks')}
      data-testid="background-task-drawer"
      className={cn(
        'fixed right-4 bottom-8 z-panel flex w-96 max-w-[calc(100vw-2rem)] flex-col overflow-hidden border border-muted bg-surface-overlay shadow-2xl',
        radius.lg,
        'lumina-card-hero',
      )}
    >
      {/* Header */}
      <div className="flex items-center justify-between gap-2 border-muted border-b bg-surface-elevated px-4 py-3">
        <div className="flex min-w-0 items-center gap-2">
          <Layers className={cn(iconSize.base, 'shrink-0 text-brand-text')} aria-hidden="true" />
          <h2 className={cn(typography.label, colors.text.primary)}>
            {t('luminaShell.taskDrawerTitle', 'Background tasks')}
          </h2>
          {activeCount > 0 && (
            <span
              className={cn(
                'inline-flex items-center rounded-full bg-brand-signal/20 px-2 py-0.5 text-brand-text',
                typography.micro,
                typography.weight.semibold,
                machined.tabular,
              )}
            >
              {activeCount}
            </span>
          )}
        </div>

        <div className="flex items-center gap-1">
          {completedCount > 0 && (
            <button
              type="button"
              data-testid="task-drawer-clear-completed"
              onClick={clearCompleted}
              className={cn(
                'inline-flex items-center gap-1 px-2 py-1',
                radius.sm,
                typography.caption,
                interaction.focusRing,
                motion.colors,
                'text-content-secondary hover:bg-hover hover:text-content',
              )}
            >
              <Trash2 className={iconSize.xs} aria-hidden="true" />
              <span>{t('luminaShell.taskDrawerClearCompleted', 'Clear finished')}</span>
            </button>
          )}
          <button
            type="button"
            data-testid="task-drawer-close"
            onClick={closeDrawer}
            aria-label={t('common.close', 'Close')}
            className={cn(
              'rounded p-1 text-content-muted hover:bg-hover hover:text-content',
              interaction.focusRing,
              motion.colors,
            )}
          >
            <X className={iconSize.base} aria-hidden="true" />
          </button>
        </div>
      </div>

      {/* Body */}
      <div className="max-h-80 overflow-y-auto p-3">
        {tasks.length === 0 ? (
          <div className="lumina-well flex flex-col items-center justify-center gap-2 rounded-lg px-4 py-6 text-center">
            <CheckCircle2 className={cn(iconSize.lg, 'text-content-muted')} aria-hidden="true" />
            <p className={cn(typography.label, colors.text.primary)}>
              {t('luminaShell.taskDrawerEmptyTitle', 'No background tasks running')}
            </p>
            <p className={cn(typography.caption, colors.text.secondary)}>
              {t(
                'luminaShell.taskDrawerEmptyHint',
                'Exports, diagnostics, and sync jobs appear here without blocking your screen.',
              )}
            </p>
          </div>
        ) : (
          <ul className="space-y-2">
            {tasks.map((task) => {
              const statusLabel =
                task.status === 'running'
                  ? t('luminaShell.taskStatusRunning', 'Running')
                  : task.status === 'completed'
                    ? t('luminaShell.taskStatusCompleted', 'Completed')
                    : t('luminaShell.taskStatusFailed', 'Attention needed')

              return (
                <li
                  key={task.id}
                  data-testid={`background-task-item-${task.id}`}
                  className={cn('space-y-2 p-3', radius.md, machined.card)}
                >
                  <div className="flex items-start justify-between gap-2">
                    <div className="min-w-0 flex-1">
                      <p className={cn('truncate', typography.label, colors.text.primary)}>{task.title}</p>
                      {task.detail && (
                        <p className={cn('mt-0.5', typography.caption, colors.text.secondary)}>{task.detail}</p>
                      )}
                    </div>
                    {task.status !== 'running' && (
                      <button
                        type="button"
                        data-testid={`background-task-dismiss-${task.id}`}
                        onClick={() => dismissTask(task.id)}
                        aria-label={t('common.dismiss', 'Dismiss')}
                        className={cn(
                          'rounded p-0.5 text-content-muted hover:bg-hover hover:text-content',
                          interaction.focusRing,
                          motion.colors,
                        )}
                      >
                        <X className={iconSize.xs} aria-hidden="true" />
                      </button>
                    )}
                  </div>

                  {task.progress !== undefined && (
                    <div className="h-1.5 w-full overflow-hidden rounded-full bg-surface-inset">
                      <div
                        className="h-full rounded-full bg-brand-signal"
                        style={{ width: `${Math.round(task.progress)}%` }}
                      />
                    </div>
                  )}

                  <div className="flex items-center justify-between gap-2">
                    <StatusIndicator
                      tone={statusToneForTask(task.status)}
                      pulse={task.status === 'running'}
                      label={statusLabel}
                      value={task.progress !== undefined ? `${Math.round(task.progress)}%` : undefined}
                    />
                    {task.actionPath && task.actionLabel && (
                      <button
                        type="button"
                        onClick={() => {
                          if (task.actionPath) {
                            navigate(task.actionPath)
                          }
                        }}
                        className={cn(
                          'px-2 py-0.5',
                          radius.sm,
                          typography.caption,
                          typography.weight.medium,
                          interaction.focusRing,
                          motion.colors,
                          'text-brand-text hover:bg-hover',
                        )}
                      >
                        {task.actionLabel}
                      </button>
                    )}
                  </div>
                </li>
              )
            })}
          </ul>
        )}
      </div>
    </section>
  )
}

BackgroundTaskDrawer.displayName = 'BackgroundTaskDrawer'
