import { Sparkles } from 'lucide-react'
import { useTranslation } from 'react-i18next'
import { iconSize, interaction, machined, motion, typography } from '../../styles/tokens'
import { cn } from '../../utils/cn'
import type { SuggestionGuiAnchorPayload } from '../types'

interface SuggestionBadgeProps {
  count: number
  onClick: () => void
  anchor?: SuggestionGuiAnchorPayload | null
}

function anchorLabel(anchor: SuggestionGuiAnchorPayload) {
  return `${anchor.active_app} ${anchor.target_entity.label} ${anchor.target_entity.value}`.trim()
}

export function SuggestionBadge({ count, onClick, anchor }: SuggestionBadgeProps) {
  const { t } = useTranslation()
  if (count === 0) return null

  if (anchor) {
    const bounds = anchor.highlight.bounds
    return (
      <div
        data-testid="suggestion-contour-marker"
        className="pointer-events-none fixed z-50 rounded-lg border-2 border-brand/80 bg-brand/5 shadow-md"
        style={{
          left: bounds.x,
          top: bounds.y,
          width: bounds.width,
          height: bounds.height,
        }}
      >
        <button
          type="button"
          onClick={onClick}
          aria-live="polite"
          aria-atomic="true"
          aria-label={t('suggestions.targetBadgeLabel', 'new suggestions for {{target}}', {
            target: anchorLabel(anchor),
          })}
          className={cn(
            'pointer-events-auto absolute -top-3 -right-3 flex h-6 min-w-6 items-center justify-center rounded-full px-1.5',
            `bg-brand text-[11px] text-content-inverse ${typography.weight.semibold}`,
            'shadow-lg ring-2 ring-surface-base',
            `hover:bg-brand-hover ${motion.colors}`,
            interaction.focusRing,
          )}
        >
          {count}
        </button>
      </div>
    )
  }

  // Stage 1: Non-intrusive 40px Whisper Peek pill on the desktop corner
  return (
    <button
      type="button"
      data-testid="whisper-peek-badge"
      onClick={onClick}
      aria-live="polite"
      aria-atomic="true"
      aria-label={t('suggestions.badgeLabel', '{{count}} new suggestions', { count })}
      className={cn(
        'fixed top-4 right-4 z-50 h-10',
        'inline-flex cursor-pointer items-center gap-2 rounded-full border border-muted bg-surface-overlay px-3.5 text-content shadow-xl',
        'lumina-card-hero',
        machined.tactile,
        motion.colors,
        interaction.focusRing,
        'hover:bg-hover',
      )}
    >
      <span className="h-2 w-2 shrink-0 rounded-full bg-status-connected" aria-hidden="true" />
      <Sparkles className={cn(iconSize.sm, 'shrink-0 text-brand-text')} aria-hidden="true" />
      <span className={cn(typography.caption, typography.weight.semibold, machined.tabular)}>{count}</span>
      <span className={cn(typography.caption, typography.weight.medium, 'text-content-secondary')}>
        {t('suggestions.badgeNew', 'new')}
      </span>
    </button>
  )
}
