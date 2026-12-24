import { ArrowUpRight, FileEdit, Lock, Play, ShieldCheck } from 'lucide-react'
import { memo, useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { useErrorDisplay } from '../../i18n/errorDisplay'
import { iconSize, interaction, machined, motion, radius, typography } from '../../styles/tokens'
import { cn } from '../../utils/cn'
import type { SuggestionViewDto } from '../types'
import { SnoozePopover } from './SnoozePopover'
import { showToast } from './Toast'

interface SuggestionItemProps {
  item: SuggestionViewDto
  onAction: (
    id: string,
    action: 'accept' | 'reject' | 'defer' | 'explain',
    snoozeMinutes?: number,
    editedText?: string,
  ) => void
  /** Called after a successful one-click run so the parent can refresh the list. */
  onRan?: () => void | Promise<void>
  /** Optional Deep-Focus Handoff callback to continue editing in Maekon Studio. */
  onHandoff?: (item: SuggestionViewDto, draftText: string) => void | Promise<void>
}

const priorityClasses: Record<string, string> = {
  critical: 'bg-semantic-error/20 text-semantic-error',
  high: 'bg-semantic-warning/20 text-semantic-warning',
  medium: 'bg-surface-muted text-content-secondary',
  low: 'bg-surface-muted text-content-tertiary',
}

const secondaryActionClass =
  'inline-flex min-w-0 items-center justify-center whitespace-nowrap rounded-md border border-muted bg-surface-muted px-2 py-1.5 text-content-secondary text-xs hover:bg-active hover:text-content'

const primaryActionClass =
  'inline-flex min-w-0 items-center justify-center whitespace-nowrap rounded-md bg-brand px-2 py-1.5 text-content-inverse text-xs hover:bg-brand-hover'

export const SuggestionItem = memo(function SuggestionItem({ item, onAction, onRan, onHandoff }: SuggestionItemProps) {
  const { t, i18n } = useTranslation()
  const describeError = useErrorDisplay()
  const [showSnooze, setShowSnooze] = useState(false)
  const [running, setRunning] = useState(false)
  const [previewExpanded, setPreviewExpanded] = useState(false)
  const [draftText, setDraftText] = useState(item.body)

  useEffect(() => {
    setDraftText(item.body)
  }, [item.body])

  const badgeClass = priorityClasses[item.priority] ?? priorityClasses.low
  const requiresClarification = item.category === 'clarification-required'
  // #7917: present only on bound, live pending items (never on history/unbound).
  const action = item.action ?? null
  const isDraftEdited = draftText.trim() !== item.body.trim()
  const editedPayload = isDraftEdited && draftText.trim().length > 0 ? draftText.trim() : undefined
  const sourceLabel =
    item.source === 'server'
      ? t('suggestions.sourceServer')
      : item.source === 'local'
        ? t('suggestions.sourceLocal')
        : item.source === 'rule'
          ? t('suggestions.sourceRules')
          : item.source
  const createdAt = new Date(item.created_at)
  const createdAtLabel = Number.isNaN(createdAt.getTime())
    ? item.created_at
    : new Intl.DateTimeFormat(i18n.language, {
        dateStyle: 'medium',
        timeStyle: 'short',
      }).format(createdAt)

  async function handleRun() {
    if (running || !action) return
    setRunning(true)
    try {
      const { invoke } = await import('@tauri-apps/api/core')
      // The command re-derives the preset server-side from the suggestion id —
      // the client never supplies a preset id (ADR-027). Any inline draft edit
      // is recorded only on post-run acceptance feedback/history.
      await invoke(
        'run_suggestion_action',
        editedPayload ? { suggestionId: item.id, editedText: editedPayload } : { suggestionId: item.id },
      )
      showToast(t('suggestions.toastActionRan', 'Action ran'), 'success')
      await Promise.resolve(onRan?.())
    } catch (e) {
      // Distinguishes policy-denied / disabled / error via the localized wire code.
      const display = describeError(e)
      showToast(
        `${t('suggestions.actionFailed', 'Could not run action:')} ${display.text}`,
        'error',
        undefined,
        display.detail,
      )
    } finally {
      setRunning(false)
    }
  }

  return (
    <li
      aria-label={t('suggestions.suggestionLabel', { title: item.title })}
      className="list-none border-muted border-b px-4 py-4"
    >
      <div className="flex items-start justify-between gap-2">
        <span className={cn('text-content text-sm leading-tight', typography.weight.medium)}>{item.title}</span>
        <span
          className={cn(
            'inline-flex shrink-0 items-center rounded px-1.5 py-0.5 text-[10px]',
            typography.weight.semibold,
            badgeClass,
          )}
        >
          {item.priority}
        </span>
      </div>
      <p className="mt-1 line-clamp-2 text-content-secondary text-xs">{item.body}</p>

      {/* Stage 2: Inline Preview / Diff & Studio Deep-Focus Handoff */}
      <div className="mt-2">
        <button
          type="button"
          data-testid="suggestion-inline-preview-toggle"
          aria-expanded={previewExpanded}
          onClick={() => setPreviewExpanded((prev) => !prev)}
          className={cn(
            'inline-flex items-center gap-1 px-1.5 py-0.5 text-content-tertiary hover:text-content',
            typography.micro,
            typography.weight.medium,
            radius.sm,
            motion.colors,
            interaction.focusRing,
          )}
        >
          <FileEdit className={iconSize.xs} aria-hidden="true" />
          <span>
            {previewExpanded
              ? t('luminaOverlay.hideInlinePreview', 'Hide inline preview')
              : t('luminaOverlay.showInlinePreview', 'Preview & refine note')}
          </span>
        </button>

        {previewExpanded && (
          <div data-testid="suggestion-inline-diff" className={cn('mt-2 space-y-2 p-2.5', machined.well)}>
            {isDraftEdited && (
              <div className="rounded bg-surface-elevated/80 px-2 py-1 text-[11px] text-content-tertiary line-through">
                {item.body}
              </div>
            )}
            <textarea
              data-testid="suggestion-inline-editor"
              rows={2}
              value={draftText}
              onChange={(event) => setDraftText(event.target.value)}
              aria-label={t('luminaOverlay.inlineEditorLabel', 'Edit suggestion note')}
              className={cn(
                'w-full resize-y rounded border border-muted bg-surface-elevated p-2 text-content text-xs outline-none',
                interaction.focusRing,
              )}
            />
            {onHandoff && (
              <div className="flex items-center justify-between gap-2">
                <span className="text-[10px] text-content-tertiary">
                  {isDraftEdited
                    ? t('luminaOverlay.inlineDiffModified', 'Modified locally')
                    : t('luminaOverlay.inlineDiffOriginal', 'Original suggestion')}
                </span>
                <button
                  type="button"
                  data-testid="suggestion-handoff-studio"
                  onClick={() => void onHandoff(item, draftText)}
                  className={cn(
                    'inline-flex items-center gap-1 px-2 py-1 text-brand-text hover:bg-hover',
                    radius.sm,
                    typography.micro,
                    typography.weight.semibold,
                    motion.colors,
                    interaction.focusRing,
                  )}
                >
                  <span>{t('luminaOverlay.refineInStudio', 'Open in Studio')}</span>
                  <ArrowUpRight className={iconSize.xs} aria-hidden="true" />
                </button>
              </div>
            )}
          </div>
        )}
      </div>

      {action ? (
        // Bound item: policy-neutral gate copy — never promises a prompt, since
        // the user's confirmation policy (Auto/Confirm/Block) governs the run.
        <div className="mt-2 flex items-start gap-1.5 text-[11px] text-content-tertiary leading-4">
          <ShieldCheck className={cn(iconSize.xs, 'mt-0.5 shrink-0 text-content-secondary')} />
          <span className="min-w-0">
            {t('suggestions.gateNotice', 'Runs through the automation gate — your confirmation settings apply.')}
          </span>
        </div>
      ) : (
        <div className="mt-2 flex items-center gap-1.5 text-[11px] text-content-tertiary">
          <Lock className={cn(iconSize.xs, 'shrink-0')} />
          <span>{t('suggestions.noAutoAction', 'No auto action')}</span>
        </div>
      )}
      <div className="mt-3 space-y-1.5">
        {action && (
          <button
            type="button"
            data-testid="run-suggestion-action"
            disabled={running}
            aria-busy={running}
            onClick={handleRun}
            className={cn(
              primaryActionClass,
              'w-full gap-1.5 disabled:cursor-not-allowed disabled:opacity-60',
              motion.colors,
            )}
          >
            <Play className={cn(iconSize.xs, 'shrink-0')} />
            <span className="truncate">
              {running
                ? t('suggestions.runActionPending', 'Running…')
                : t('suggestions.runAction', 'Run {{label}}', { label: action.label })}
            </span>
          </button>
        )}
        <div data-testid="suggestion-review-actions" className="grid grid-cols-2 gap-1.5">
          {!requiresClarification && (
            <button
              type="button"
              onClick={() => onAction(item.id, 'accept', undefined, editedPayload)}
              className={cn(action ? secondaryActionClass : primaryActionClass, motion.colors)}
            >
              {t('suggestions.accept')}
            </button>
          )}
          <button
            type="button"
            onClick={() => onAction(item.id, 'reject')}
            className={cn(secondaryActionClass, motion.colors)}
          >
            {t('suggestions.reject')}
          </button>
          {!requiresClarification && (
            <div className="relative min-w-0">
              <button
                type="button"
                onClick={() => setShowSnooze(!showSnooze)}
                className={cn(secondaryActionClass, 'w-full', motion.colors)}
              >
                {t('suggestions.later')}
              </button>
              {showSnooze && (
                <SnoozePopover
                  onSelect={(minutes) => {
                    onAction(item.id, 'defer', minutes, editedPayload)
                    setShowSnooze(false)
                  }}
                  onCancel={() => setShowSnooze(false)}
                />
              )}
            </div>
          )}
          <button
            type="button"
            onClick={() => onAction(item.id, 'explain')}
            className={cn(requiresClarification ? primaryActionClass : secondaryActionClass, motion.colors)}
          >
            {t('suggestions.explain')}
          </button>
        </div>
      </div>
      <div className="mt-2 flex justify-end text-[10px] text-content-tertiary">
        <span>
          {Math.round(item.confidence_score * 100)}% &middot; {sourceLabel} &middot;{' '}
          <time data-testid="suggestion-created-at" dateTime={item.created_at} title={createdAtLabel}>
            {createdAtLabel}
          </time>
        </span>
      </div>
    </li>
  )
})
