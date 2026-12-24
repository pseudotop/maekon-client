import { ChevronDown, ChevronUp, Loader2, Lock, RefreshCw, RotateCcw } from 'lucide-react'
import type { CSSProperties } from 'react'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { AiReadinessNotice } from '../../components/AiReadinessNotice'
import { useAiReadinessSnapshot } from '../../hooks/useAiReadinessSnapshot'
import { useErrorDisplay } from '../../i18n/errorDisplay'
import { iconSize, interaction, machined, motion, radius, typography } from '../../styles/tokens'
import { cn } from '../../utils/cn'
import { handoffToMainWindow, navigateMainWindow } from '../mainWindowNavigation'
import { buildSuggestionReplayEvent, recordSuggestionReplayEvent } from '../suggestionReplay'
import type { SuggestionGuiAnchorPayload, SuggestionSurfacePlacement, SuggestionViewDto } from '../types'
import { SuggestionHistory } from './SuggestionHistory'
import { SuggestionItem } from './SuggestionItem'
import { SuggestionReplayTrail } from './SuggestionReplayTrail'
import { type LocalAnalysisStatus, LocalAnalysisStatusNotice, SuggestionStats } from './SuggestionStats'
import { showToast } from './Toast'

interface SuggestionsPanelProps {
  open: boolean
  suggestions: SuggestionViewDto[]
  onClose: () => void
  onRefresh: () => Promise<void> | void
  placement?: SuggestionSurfacePlacement
  anchor?: SuggestionGuiAnchorPayload | null
}

interface UndoReceiptState {
  suggestionId: string
  action: 'accept' | 'defer'
  remainingSec: number
}

const UNDO_WINDOW_SECONDS = 5
const SURFACE_MARGIN = 12
const PANEL_WIDTH = 320
const PANEL_MIN_HEIGHT = 260

function viewportWidth() {
  return typeof window === 'undefined' ? 1024 : window.innerWidth
}

function viewportHeight() {
  return typeof window === 'undefined' ? 768 : window.innerHeight
}

function clamp(value: number, min: number, max: number) {
  return Math.min(Math.max(value, min), Math.max(min, max))
}

function sideAwareLeft(preferredRight: number, sourceLeft: number) {
  const maxLeft = viewportWidth() - PANEL_WIDTH - SURFACE_MARGIN
  if (preferredRight <= maxLeft) {
    return clamp(preferredRight, SURFACE_MARGIN, maxLeft)
  }
  return clamp(sourceLeft - PANEL_WIDTH - SURFACE_MARGIN, SURFACE_MARGIN, maxLeft)
}

function targetBreadcrumb(anchor?: SuggestionGuiAnchorPayload | null) {
  if (!anchor) return null
  return `${anchor.active_app} > ${anchor.target_entity.label} ${anchor.target_entity.value}`.trim()
}

function suggestionMatchesAnchor(item: SuggestionViewDto, anchor?: SuggestionGuiAnchorPayload | null) {
  const scope = item.context_scope
  if (!anchor || !scope) return true

  if (scope.target_id && scope.target_id !== anchor.target_entity.entity_id) return false
  if (scope.app_name && scope.app_name !== anchor.active_app) return false
  if (scope.window_title && scope.window_title !== anchor.active_process.window_title) return false

  return true
}

function hasSuggestionScope(item: SuggestionViewDto) {
  const scope = item.context_scope
  return Boolean(scope?.target_id || scope?.app_name || scope?.window_title)
}

function placementStyle(
  placement: SuggestionSurfacePlacement,
  anchor?: SuggestionGuiAnchorPayload | null,
): CSSProperties | undefined {
  if (!anchor) return undefined
  if (placement === 'adjacent-popover') {
    const bounds = anchor.highlight.bounds
    const top = clamp(bounds.y - 8, SURFACE_MARGIN, viewportHeight() - PANEL_MIN_HEIGHT - SURFACE_MARGIN)
    return {
      left: sideAwareLeft(bounds.x + bounds.width + SURFACE_MARGIN, bounds.x),
      top,
    }
  }
  if (placement === 'window-side-panel') {
    const bounds = anchor.active_process.window_bounds
    const maxHeight = Math.min(Math.max(PANEL_MIN_HEIGHT, bounds.height), viewportHeight() - SURFACE_MARGIN * 2)
    return {
      left: sideAwareLeft(bounds.x + bounds.width + SURFACE_MARGIN, bounds.x),
      top: clamp(bounds.y, SURFACE_MARGIN, viewportHeight() - maxHeight - SURFACE_MARGIN),
      maxHeight,
    }
  }
  return undefined
}

/**
 * Focus management: Overlay panels run in compact Tauri WebView windows.
 * - Escape key dismisses the panel (global keydown listener).
 * - No focus trap needed — the panel IS the entire window content.
 * - Interactive elements use standard tab order within the panel.
 */
export function SuggestionsPanel({
  open,
  suggestions,
  onClose,
  onRefresh,
  placement = 'window-side-panel',
  anchor,
}: SuggestionsPanelProps) {
  const { t } = useTranslation()
  const describeError = useErrorDisplay()
  const aiReadinessSnapshot = useAiReadinessSnapshot()
  const suggestionLoadError = t('suggestions.loadError', 'Could not load suggestions.')
  const [error, setError] = useState<string | null>(null)
  const [refreshing, setRefreshing] = useState(false)
  const refreshingRef = useRef(false)
  const recordedProposalKeyRef = useRef<string | null>(null)
  const [activeTab, setActiveTab] = useState<'active' | 'history' | 'stats'>('active')
  const [latestLocalAnalysis, setLatestLocalAnalysis] = useState<LocalAnalysisStatus | null>(null)
  const [peekCollapsed, setPeekCollapsed] = useState(false)
  const [undoReceipt, setUndoReceipt] = useState<UndoReceiptState | null>(null)

  useEffect(() => {
    if (!undoReceipt) return
    const timer = window.setInterval(() => {
      setUndoReceipt((prev) => {
        if (!prev) return null
        if (prev.remainingSec <= 1) return null
        return { ...prev, remainingSec: prev.remainingSec - 1 }
      })
    }, 1000)
    return () => window.clearInterval(timer)
  }, [undoReceipt])

  const handleReadinessAction = useCallback(
    async (route: string) => {
      try {
        await navigateMainWindow(route)
        onClose()
      } catch (e) {
        const display = describeError(e)
        showToast(display.text, 'error', undefined, display.detail)
      }
    },
    [describeError, onClose],
  )

  const handleHandoffToStudio = useCallback(
    async (item: SuggestionViewDto, draftText: string) => {
      try {
        await handoffToMainWindow({
          path: '/tasks',
          focusTargetId: item.id,
          drawerMode: 'refine',
          title: item.title,
          draftText,
        })
        onClose()
      } catch (e) {
        const display = describeError(e)
        showToast(display.text, 'error', undefined, display.detail)
      }
    },
    [describeError, onClose],
  )

  // Source filter with localStorage persistence
  const [sourceFilter, setSourceFilter] = useState<Set<string>>(() => {
    try {
      const saved = localStorage.getItem('suggestion-source-filter')
      if (saved) {
        const parsed = JSON.parse(saved) as string[]
        // Migrate: old filters without 'rule' get it appended
        if (!parsed.includes('rule')) {
          parsed.push('rule')
          localStorage.setItem('suggestion-source-filter', JSON.stringify(parsed))
        }
        return new Set(parsed)
      }
      return new Set(['server', 'local', 'rule'])
    } catch {
      return new Set(['server', 'local', 'rule'])
    }
  })

  const filteredSuggestions = useMemo(() => {
    const sourceFiltered = suggestions.filter((s) => sourceFilter.has(s.source))
    if (!anchor) return sourceFiltered

    const scopedAnchorMatches = sourceFiltered.filter(
      (s) => hasSuggestionScope(s) && suggestionMatchesAnchor(s, anchor),
    )
    if (scopedAnchorMatches.length > 0) return scopedAnchorMatches

    return sourceFiltered.filter((s) => suggestionMatchesAnchor(s, anchor))
  }, [suggestions, sourceFilter, anchor])

  const primarySuggestion = filteredSuggestions[0]

  const toggleSource = (source: string) => {
    setSourceFilter((prev) => {
      const next = new Set(prev)
      if (next.has(source)) next.delete(source)
      else next.add(source)
      localStorage.setItem('suggestion-source-filter', JSON.stringify([...next]))
      return next
    })
  }

  const refreshSuggestions = useCallback(async () => {
    if (refreshingRef.current) return
    refreshingRef.current = true
    setRefreshing(true)
    try {
      await Promise.resolve(onRefresh())
      setError(null)
      try {
        const { invoke } = await import('@tauri-apps/api/core')
        const stats = await invoke<{ latest_local_analysis?: LocalAnalysisStatus | null }>('get_suggestion_stats')
        setLatestLocalAnalysis(stats?.latest_local_analysis ?? null)
      } catch (_e) {
        console.warn('Local analysis status refresh failed')
      }
    } catch (_e) {
      console.warn('SuggestionsPanel refresh failed')
      setError(suggestionLoadError)
    } finally {
      refreshingRef.current = false
      setRefreshing(false)
    }
  }, [onRefresh, suggestionLoadError])

  useEffect(() => {
    if (!open) return
    void refreshSuggestions()
  }, [open, refreshSuggestions])

  useEffect(() => {
    function onKey(e: KeyboardEvent) {
      if (e.key === 'Escape' && open) onClose()
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [open, onClose])

  useEffect(() => {
    if (!open || !anchor || !primarySuggestion) return
    const key = `${placement}:${anchor.target_entity.entity_id}:${primarySuggestion.id}`
    if (recordedProposalKeyRef.current === key) return
    recordedProposalKeyRef.current = key
    void recordSuggestionReplayEvent(
      buildSuggestionReplayEvent({
        phase: 'proposal_visible',
        placement,
        anchor,
        suggestion: primarySuggestion,
      }),
    )
  }, [anchor, open, placement, primarySuggestion])

  async function handleUndoReceipt() {
    if (!undoReceipt) return
    const targetId = undoReceipt.suggestionId
    setUndoReceipt(null)
    try {
      const { invoke } = await import('@tauri-apps/api/core')
      await invoke('submit_suggestion_feedback', { suggestionId: targetId, action: 'undo' })
      await Promise.resolve(onRefresh())
      showToast(t('luminaOverlay.toastUndone', 'Action undone'), 'info')
    } catch (e) {
      const display = describeError(e)
      showToast(display.text, 'error', undefined, display.detail)
    }
  }

  async function handleAction(
    id: string,
    action: 'accept' | 'reject' | 'defer' | 'explain',
    snoozeMinutes?: number,
    editedText?: string,
  ) {
    const actedSuggestion = filteredSuggestions.find((item) => item.id === id)
    if (action === 'explain') {
      try {
        const { invoke } = await import('@tauri-apps/api/core')
        await invoke('explain_suggestion_in_chat', { suggestionId: id })
        showToast(t('suggestions.openingInChat', 'Opening in chat...'), 'info')
      } catch (e) {
        const display = describeError(e)
        showToast(display.text, 'error', undefined, display.detail)
      }
      return
    }
    try {
      const { invoke } = await import('@tauri-apps/api/core')
      // Tauri v2 auto-converts camelCase JS -> snake_case Rust params
      const feedbackPayload: Record<string, unknown> = { suggestionId: id, action, snoozeMinutes }
      if (editedText !== undefined) {
        feedbackPayload.editedText = editedText
      }
      await invoke('submit_suggestion_feedback', feedbackPayload)
      await recordSuggestionReplayEvent(
        buildSuggestionReplayEvent({
          phase: 'feedback_submitted',
          placement,
          anchor,
          suggestion: actedSuggestion ?? null,
          action,
        }),
      )
      setError(null)
      if (action === 'accept' || action === 'defer') {
        setUndoReceipt({ suggestionId: id, action, remainingSec: UNDO_WINDOW_SECONDS })
      }
      await Promise.resolve(onRefresh())
      showToast(
        action === 'accept'
          ? t('suggestions.toastAccepted', 'Suggestion accepted')
          : action === 'reject'
            ? t('suggestions.toastRejected', 'Suggestion rejected')
            : t('suggestions.toastSnoozed', 'Snoozed'),
        'success',
      )
    } catch (e) {
      console.warn('Feedback failed:', e)
      setError(null)
      const display = describeError(e)
      showToast(
        `${t('suggestions.feedbackFailed', 'Feedback failed:')} ${display.text}`,
        'error',
        undefined,
        display.detail,
      )
    }
  }

  const breadcrumb = targetBreadcrumb(anchor)

  const undoReceiptBar = undoReceipt ? (
    <div data-testid="whisper-undo-receipt" className="border-muted border-b bg-surface-inset px-3 py-2">
      <div className="flex items-center justify-between gap-2">
        <span className={cn(typography.caption, 'text-content-secondary', machined.tabular)}>
          {undoReceipt.action === 'accept'
            ? t('luminaOverlay.undoReceiptAccepted', 'Accepted · {{seconds}}s left', {
                seconds: undoReceipt.remainingSec,
              })
            : t('luminaOverlay.undoReceiptSnoozed', 'Snoozed · {{seconds}}s left', {
                seconds: undoReceipt.remainingSec,
              })}
        </span>
        <button
          type="button"
          data-testid="whisper-undo-btn"
          onClick={() => void handleUndoReceipt()}
          className={cn(
            'inline-flex items-center gap-1 px-2 py-0.5 text-brand-text hover:bg-hover',
            radius.sm,
            typography.caption,
            typography.weight.semibold,
            motion.colors,
            interaction.focusRing,
          )}
        >
          <RotateCcw className={iconSize.xs} aria-hidden="true" />
          <span>{t('luminaOverlay.undoAction', 'Undo')}</span>
        </button>
      </div>
      <div className="mt-1.5 h-1 w-full overflow-hidden rounded-full bg-surface-muted">
        <div
          className={cn('h-full rounded-full bg-brand-signal', motion.all)}
          style={{ width: `${(undoReceipt.remainingSec / UNDO_WINDOW_SECONDS) * 100}%` }}
        />
      </div>
    </div>
  ) : null

  if (placement === 'bottom-dock') {
    const primary = primarySuggestion
    return (
      <aside
        aria-label={t('suggestions.panelLabel', 'Suggestions panel')}
        data-placement={placement}
        data-testid="suggestion-bottom-dock"
        className={cn(
          'fixed bottom-5 left-1/2 z-panel w-[min(760px,calc(100vw-2rem))] -translate-x-1/2 rounded-xl border border-DEFAULT bg-surface-overlay px-3 py-2 text-content shadow-2xl',
          motion.transform,
          open ? 'translate-y-0 opacity-100' : 'translate-y-[calc(100%+2rem)] opacity-0',
        )}
      >
        {undoReceiptBar && <div className="mb-2 overflow-hidden rounded-lg border border-muted">{undoReceiptBar}</div>}
        <AiReadinessNotice
          snapshot={aiReadinessSnapshot}
          capabilityIds={['ocr.suggestion_analysis']}
          onAction={(route) => void handleReadinessAction(route)}
          compact
          className="mb-2"
        />
        <LocalAnalysisStatusNotice status={latestLocalAnalysis} />
        <div className="flex items-center gap-3">
          <span className="shrink-0 rounded-full border border-muted bg-surface-muted px-2 py-1 text-content-secondary text-xs">
            {breadcrumb ?? t('suggestions.currentTarget', 'Current target')}
          </span>
          <div className="min-w-0 flex-1">
            <div className={cn('truncate text-content text-sm', typography.weight.medium)}>
              {primary?.title ?? t('suggestions.noSuggestions', 'No suggestions yet')}
            </div>
            <div className="flex items-center gap-1.5 text-[11px] text-content-tertiary">
              <Lock className={iconSize.xs} />
              <span>{t('suggestions.noAutoAction', 'No auto action')}</span>
            </div>
          </div>
          {primary && (
            <div className="flex shrink-0 items-center gap-1.5">
              <button
                type="button"
                onClick={() => void handleAction(primary.id, 'accept')}
                className={cn(
                  'rounded-md bg-brand px-2 py-1 text-content-inverse text-xs hover:bg-brand-hover',
                  motion.colors,
                )}
              >
                {t('suggestions.accept')}
              </button>
              <button
                type="button"
                onClick={() => void handleAction(primary.id, 'explain')}
                className={cn(
                  'rounded-md border border-muted bg-surface-muted px-2 py-1 text-content-secondary text-xs hover:bg-active hover:text-content',
                  motion.colors,
                )}
              >
                {t('suggestions.explain')}
              </button>
              <button
                type="button"
                onClick={() => void handleAction(primary.id, 'defer', 30)}
                className={cn('rounded-md bg-surface-muted px-2 py-1 text-content-secondary text-xs', motion.colors)}
              >
                {t('suggestions.later')}
              </button>
            </div>
          )}
        </div>
        <SuggestionReplayTrail compact anchor={anchor} suggestion={primary} />
      </aside>
    )
  }

  return (
    <aside
      aria-label={t('suggestions.panelLabel', 'Suggestions panel')}
      data-placement={placement}
      style={placementStyle(placement, anchor)}
      className={cn(
        'fixed z-panel max-h-[calc(100vh-6rem)] w-80 max-w-[calc(100vw-2rem)] transform rounded-xl border border-DEFAULT bg-surface-overlay text-content shadow-2xl',
        placement === 'window-side-panel' && anchor
          ? 'rounded-l-none border-l-DEFAULT'
          : placement === 'adjacent-popover' && anchor
            ? ''
            : 'top-20 right-4',
        motion.transform,
        open ? 'translate-x-0' : 'translate-x-[calc(100%+1rem)]',
      )}
    >
      {/* Header */}
      <div className="flex items-center justify-between border-muted border-b px-4 py-3">
        <span className={cn('text-content-secondary text-xs uppercase tracking-wider', typography.weight.semibold)}>
          {t('suggestions.panelTitle', 'Suggestions ({{count}})', { count: filteredSuggestions.length })}
        </span>
        <div className="flex items-center gap-1.5">
          <button
            type="button"
            data-testid="whisper-peek-toggle"
            aria-pressed={peekCollapsed}
            onClick={() => setPeekCollapsed((prev) => !prev)}
            title={
              peekCollapsed
                ? t('luminaOverlay.whisperExpand', 'Expand suggestions')
                : t('luminaOverlay.whisperPeekMode', 'Minimize to Whisper Peek')
            }
            className={cn(
              'rounded p-1 text-content-tertiary hover:bg-hover hover:text-content',
              motion.colors,
              interaction.focusRing,
            )}
          >
            {peekCollapsed ? (
              <ChevronDown className={iconSize.xs} aria-hidden="true" />
            ) : (
              <ChevronUp className={iconSize.xs} aria-hidden="true" />
            )}
          </button>
          <button
            type="button"
            onClick={onClose}
            aria-label={t('suggestions.closePanelLabel', 'Close suggestions panel')}
            className={cn('text-content-tertiary text-sm hover:text-content', motion.colors)}
          >
            &times;
          </button>
        </div>
      </div>

      {/* Stage 3: 5-Second Undo Receipt Bar */}
      {undoReceiptBar}

      {/* Stage 1: Compact 40px Whisper Peek mode */}
      {peekCollapsed ? (
        <div data-testid="whisper-peek-bar" className="flex h-10 items-center justify-between gap-2 px-4">
          <span className="truncate text-content-secondary text-xs">
            {primarySuggestion
              ? t('luminaOverlay.whisperPeekReady', '{{count}} suggestion ready when you are', {
                  count: filteredSuggestions.length,
                })
              : t('suggestions.noSuggestions', 'No suggestions yet')}
          </span>
          <button
            type="button"
            data-testid="whisper-peek-expand"
            onClick={() => setPeekCollapsed(false)}
            className={cn(
              'shrink-0 px-2 py-1 text-brand-text hover:bg-hover',
              radius.sm,
              typography.caption,
              typography.weight.medium,
              motion.colors,
              interaction.focusRing,
            )}
          >
            {t('luminaOverlay.whisperExpandShort', 'View')}
          </button>
        </div>
      ) : (
        <>
          <AiReadinessNotice
            snapshot={aiReadinessSnapshot}
            capabilityIds={['ocr.suggestion_analysis']}
            onAction={(route) => void handleReadinessAction(route)}
            compact
            className="m-3"
          />

          <div className="px-3 pb-3">
            <LocalAnalysisStatusNotice status={latestLocalAnalysis} />
          </div>

          {breadcrumb && (
            <div className="border-muted border-b px-4 py-2">
              <span className="rounded-full border border-muted bg-surface-muted px-2 py-1 text-content-secondary text-xs">
                {breadcrumb}
              </span>
            </div>
          )}

          <SuggestionReplayTrail anchor={anchor} suggestion={primarySuggestion} />

          {/* Tab bar */}
          <div className="flex border-muted border-b">
            <button
              type="button"
              className={cn(
                'flex-1 py-2 text-xs',
                typography.weight.medium,
                motion.colors,
                activeTab === 'active'
                  ? 'border-content border-b-2 text-content'
                  : 'text-content-secondary hover:text-content-primary',
              )}
              onClick={() => setActiveTab('active')}
            >
              {t('suggestions.tabActive', 'Active ({{count}})', { count: filteredSuggestions.length })}
            </button>
            <button
              type="button"
              className={cn(
                'flex-1 py-2 text-xs',
                typography.weight.medium,
                motion.colors,
                activeTab === 'history'
                  ? 'border-content border-b-2 text-content'
                  : 'text-content-secondary hover:text-content-primary',
              )}
              onClick={() => setActiveTab('history')}
            >
              {t('suggestions.tabHistory', 'History')}
            </button>
            <button
              type="button"
              className={cn(
                'flex-1 py-2 text-xs',
                typography.weight.medium,
                motion.colors,
                activeTab === 'stats'
                  ? 'border-content border-b-2 text-content'
                  : 'text-content-secondary hover:text-content-primary',
              )}
              onClick={() => setActiveTab('stats')}
            >
              {t('suggestions.tabStats', 'Stats')}
            </button>
          </div>

          {/* Content */}
          <div className="max-h-[calc(100vh-14rem)] overflow-y-auto">
            {error && (
              <div className="flex items-center justify-between gap-3 border-muted border-b px-4 py-2 text-xs">
                <span className="text-semantic-error">{error}</span>
                <button
                  type="button"
                  aria-label={
                    refreshing ? t('suggestions.retryPending', 'Refreshing...') : t('suggestions.retryLoad', 'Retry')
                  }
                  disabled={refreshing}
                  onClick={() => void refreshSuggestions()}
                  className={cn(
                    'inline-flex shrink-0 items-center gap-1 rounded-md bg-brand/10 px-2 py-1 text-brand hover:bg-brand/20 disabled:cursor-not-allowed disabled:opacity-60',
                    motion.colors,
                  )}
                >
                  {refreshing ? (
                    <Loader2 className={cn(iconSize.xs, 'animate-spin')} />
                  ) : (
                    <RefreshCw className={iconSize.xs} />
                  )}
                  <span>
                    {refreshing ? t('suggestions.retryPending', 'Refreshing...') : t('suggestions.retryLoad', 'Retry')}
                  </span>
                </button>
              </div>
            )}
            {refreshing && !error && (
              <div className="flex items-center gap-2 border-muted border-b px-4 py-2 text-content-secondary text-xs">
                <Loader2 className={cn(iconSize.xs, 'animate-spin')} />
                <span>{t('suggestions.refreshing', 'Refreshing suggestions...')}</span>
              </div>
            )}
            {activeTab === 'active' ? (
              <>
                {/* Source filter toggles */}
                <div className="flex gap-1.5 px-3 py-1.5">
                  {(['server', 'local', 'rule'] as const).map((src) => (
                    <button
                      key={src}
                      type="button"
                      className={cn(
                        'rounded-full px-2 py-0.5 text-[10px]',
                        typography.weight.medium,
                        motion.colors,
                        sourceFilter.has(src)
                          ? 'border border-DEFAULT bg-surface-muted text-content-secondary'
                          : 'border border-transparent bg-transparent text-content-tertiary hover:bg-surface-muted',
                      )}
                      aria-pressed={sourceFilter.has(src)}
                      onClick={() => toggleSource(src)}
                    >
                      {src === 'server'
                        ? t('suggestions.sourceServer', 'Server')
                        : src === 'local'
                          ? t('suggestions.sourceLocal', 'Local')
                          : t('suggestions.sourceRules', 'Rules')}
                    </button>
                  ))}
                </div>
                {filteredSuggestions.length > 0 ? (
                  <ul className="list-none">
                    {filteredSuggestions.map((s) => (
                      <SuggestionItem
                        key={s.id}
                        item={s}
                        onAction={handleAction}
                        onRan={refreshSuggestions}
                        onHandoff={handleHandoffToStudio}
                      />
                    ))}
                  </ul>
                ) : (
                  <div className="px-4 py-8 text-center text-content-tertiary text-xs">
                    {t('suggestions.noSuggestions', 'No suggestions yet')}
                  </div>
                )}
              </>
            ) : activeTab === 'history' ? (
              <SuggestionHistory />
            ) : (
              <SuggestionStats />
            )}
          </div>
        </>
      )}
    </aside>
  )
}
