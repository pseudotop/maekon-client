import { Clock, Copy, FileText, Maximize2 } from 'lucide-react'
import type { ReactNode } from 'react'
import { useTranslation } from 'react-i18next'
import type { SearchResult } from '../../api/client'
import type { SemanticSearchResult } from '../../api/contracts'
import FrameImage from '../../components/FrameImage'
import { TagBadge } from '../../components/TagBadge'
import { Badge, Button, Card } from '../../components/ui'
import { iconSize, typography } from '../../styles/tokens'
import { cn } from '../../utils/cn'
import { escapeRegex, formatDateTime, formatDuration } from '../../utils/formatters'
import { localCalendarDateFromValue, localDayBoundaryIso } from '../../utils/localDate'

const TIMELINE_JUMP_WINDOW_MS = 15 * 60 * 1000

export function highlightText(text: string, query: string): JSX.Element {
  if (!query || !text) return <>{text}</>

  const parts = text.split(new RegExp(`(${escapeRegex(query)})`, 'gi'))
  const elements: ReactNode[] = []
  let offset = 0
  for (const part of parts) {
    const key = `${offset}-${part.length}`
    if (part.toLowerCase() === query.toLowerCase()) {
      elements.push(
        <mark key={key} className="rounded bg-semantic-warning/25 px-0.5">
          {part}
        </mark>,
      )
    } else {
      elements.push(<span key={key}>{part}</span>)
    }
    offset += part.length
  }
  return <>{elements}</>
}

export interface TimelineJumpTarget {
  timestamp?: string | null
  segmentStart?: string | null
  segmentEnd?: string | null
  frameId?: string | null
}

/**
 * Build a `/timeline/all` URL centered on a search result's timestamp.
 *
 * Sets `from`/`to` to the local calendar day (matching `DateRangePicker`'s
 * boundary normalization so mount doesn't clobber the URL) and sets
 * `seg`/`segEnd` to the narrow window around the hit so the exact frame lands
 * on page 0 even in dense capture days. When `frameId` is numeric, `frame`
 * tells `TimelineLayout` to auto-select that frame once loaded.
 */
export function buildTimelineJumpUrl(target: TimelineJumpTarget): string {
  const params = new URLSearchParams()
  const anchorIso = target.segmentStart || target.timestamp || undefined
  const calDate = localCalendarDateFromValue(anchorIso)

  if (calDate) {
    const dayStart = localDayBoundaryIso(calDate, 'start')
    const dayEnd = localDayBoundaryIso(calDate, 'end')
    if (dayStart) params.set('from', dayStart)
    if (dayEnd) params.set('to', dayEnd)
  }

  if (target.segmentStart && target.segmentEnd) {
    const startMs = Date.parse(target.segmentStart)
    const endMs = Date.parse(target.segmentEnd)
    if (Number.isFinite(startMs) && Number.isFinite(endMs) && endMs >= startMs) {
      params.set('seg', new Date(startMs).toISOString())
      params.set('segEnd', new Date(endMs).toISOString())
    }
  } else if (target.timestamp) {
    const tsMs = Date.parse(target.timestamp)
    if (Number.isFinite(tsMs)) {
      params.set('seg', new Date(tsMs - TIMELINE_JUMP_WINDOW_MS).toISOString())
      params.set('segEnd', new Date(tsMs + TIMELINE_JUMP_WINDOW_MS).toISOString())
    }
  }

  if (target.frameId && /^\d+$/.test(target.frameId)) {
    params.set('frame', target.frameId)
  }

  const qs = params.toString()
  return qs ? `/timeline/all?${qs}` : '/timeline/all'
}

export interface SearchResultCardProps {
  result: SearchResult
  query: string
  onTagClick: (tagId: number) => void
  selectedTagIds: number[]
  onOpenLightbox: (result: SearchResult) => void
  onJumpToTimeline: (target: TimelineJumpTarget) => void
  onCopyOcr: (text: string) => void
}

export function SearchResultCard({
  result,
  query,
  onTagClick,
  selectedTagIds,
  onOpenLightbox,
  onJumpToTimeline,
  onCopyOcr,
}: SearchResultCardProps) {
  const { t } = useTranslation()
  const isFrame = result.result_type === 'frame'
  const imageAlt = result.window_title || result.app_name || t('search.screenshot')
  const matchedText = result.matched_text

  return (
    <Card padding="md" className="flex gap-4" data-testid={`search-result-card-${result.result_type}-${result.id}`}>
      {isFrame && result.image_url && (
        <div className="h-16 w-24 flex-shrink-0 overflow-hidden rounded bg-hover">
          <FrameImage
            imageUrl={result.image_url}
            alt={imageAlt}
            imgClassName="h-full w-full object-cover"
            compact
            lazy
            onImageClick={() => onOpenLightbox(result)}
            data-testid={`search-result-image-${result.id}`}
          />
        </div>
      )}

      {!isFrame && (
        <div className="flex h-16 w-16 flex-shrink-0 items-center justify-center rounded bg-hover">
          <FileText className="h-8 w-8 text-content-secondary" aria-hidden="true" />
        </div>
      )}

      <div className="min-w-0 flex-1">
        <div className="mb-1 flex flex-wrap items-center gap-2">
          <Badge color={isFrame ? 'info' : 'primary'} size="sm">
            {isFrame ? t('search.screenshot') : t('search.event')}
          </Badge>
          <span className="text-content-secondary text-sm">{formatDateTime(result.timestamp)}</span>
          {isFrame && result.importance != null && (
            <span className="text-content-tertiary text-sm">
              {t('search.importance')} {((result.importance ?? 0) * 100).toFixed(0)}%
            </span>
          )}
        </div>

        <div className={`truncate ${typography.weight.medium} text-content`}>
          {result.app_name && highlightText(result.app_name, query)}
          {result.app_name && result.window_title && ' - '}
          {result.window_title && highlightText(result.window_title, query)}
        </div>

        {matchedText && (
          <div className="mt-1 line-clamp-2 text-content-secondary text-sm">{highlightText(matchedText, query)}</div>
        )}

        {result.tags && result.tags.length > 0 && (
          <div className="mt-2 flex flex-wrap gap-1">
            {result.tags.map((tag) => (
              <TagBadge
                key={tag.id}
                name={tag.name}
                color={tag.color}
                size="sm"
                selected={selectedTagIds.includes(tag.id)}
                onClick={() => onTagClick(tag.id)}
              />
            ))}
          </div>
        )}

        <div className="mt-3 flex flex-wrap items-center gap-2">
          {isFrame && result.image_url && (
            <Button
              type="button"
              variant="secondary"
              size="sm"
              data-testid={`search-result-enlarge-${result.id}`}
              onClick={() => onOpenLightbox(result)}
            >
              <Maximize2 className={cn('mr-1', iconSize.xs)} aria-hidden="true" />
              {t('timeline.enlarge')}
            </Button>
          )}
          <Button
            type="button"
            variant="secondary"
            size="sm"
            data-testid={`search-result-timeline-${result.id}`}
            onClick={() =>
              onJumpToTimeline({
                timestamp: result.timestamp,
                frameId: isFrame ? result.id : undefined,
              })
            }
          >
            <Clock className={cn('mr-1', iconSize.xs)} aria-hidden="true" />
            {t('search.browseTimeline')}
          </Button>
          {matchedText && (
            <Button
              type="button"
              variant="secondary"
              size="sm"
              data-testid={`search-result-copy-ocr-${result.id}`}
              onClick={() => onCopyOcr(matchedText)}
            >
              <Copy className={cn('mr-1', iconSize.xs)} aria-hidden="true" />
              {t('timeline.copyOcr')}
            </Button>
          )}
        </div>
      </div>
    </Card>
  )
}

export interface SemanticResultCardProps {
  result: SemanticSearchResult
  onJumpToTimeline: (target: TimelineJumpTarget) => void
  onCopyOcr: (text: string) => void
}

function scoreColor(score: number): string {
  if (score >= 0.8) return 'text-semantic-success'
  if (score >= 0.5) return 'text-semantic-warning'
  return 'text-content-secondary'
}

export function SemanticResultCard({ result, onJumpToTimeline, onCopyOcr }: SemanticResultCardProps) {
  const { t } = useTranslation()
  const scorePercent = Math.round(result.score * 100)
  const copyableText = result.original_text || result.llm_summary

  return (
    <Card padding="md" className="flex gap-4">
      <div className="flex flex-shrink-0 flex-col items-center justify-center gap-1">
        <span className={cn('text-xl', typography.weight.bold, scoreColor(result.score))}>{scorePercent}%</span>
        <span className="text-content-tertiary text-xs">{t('search.relevance')}</span>
      </div>

      <div className="min-w-0 flex-1">
        <div className="mb-1 flex flex-wrap items-center gap-2">
          <Badge color="primary" size="sm">
            {result.content_type}
          </Badge>
          {result.regime_label && (
            <Badge color="info" size="sm">
              {result.regime_label}
            </Badge>
          )}
          {result.duration_secs != null && result.duration_secs > 0 && (
            <span className="flex items-center gap-1 text-content-tertiary text-xs">
              <Clock className={iconSize.xs} aria-hidden="true" />
              {formatDuration(result.duration_secs)}
            </span>
          )}
          {result.timestamp && (
            <span className="text-content-secondary text-sm">{formatDateTime(result.timestamp)}</span>
          )}
        </div>

        {result.content_label && (
          <div className={cn('truncate text-content', typography.weight.medium)}>{result.content_label}</div>
        )}

        {result.llm_summary && (
          <div className="mt-1 line-clamp-2 text-content-secondary text-sm">{result.llm_summary}</div>
        )}

        {!result.llm_summary && result.original_text && (
          <div className="mt-1 line-clamp-2 text-content-secondary text-sm">{result.original_text}</div>
        )}

        <div className="mt-2 flex flex-wrap items-center gap-3 text-content-tertiary text-xs">
          <span>
            {t('search.similarity')}: {Math.round(result.similarity * 100)}%
          </span>
          <span>
            {t('search.timeDecay')}: {result.time_decay.toFixed(2)}
          </span>
        </div>

        {(result.timestamp || result.segment_start || copyableText) && (
          <div className="mt-3 flex flex-wrap items-center gap-2">
            {(result.timestamp || result.segment_start) && (
              <Button
                type="button"
                variant="secondary"
                size="sm"
                data-testid={`semantic-result-timeline-${result.segment_id}`}
                onClick={() =>
                  onJumpToTimeline({
                    timestamp: result.timestamp,
                    segmentStart: result.segment_start,
                    segmentEnd: result.segment_end,
                  })
                }
              >
                <Clock className={cn('mr-1', iconSize.xs)} aria-hidden="true" />
                {t('search.browseTimeline')}
              </Button>
            )}
            {copyableText && (
              <Button
                type="button"
                variant="secondary"
                size="sm"
                data-testid={`semantic-result-copy-${result.segment_id}`}
                onClick={() => onCopyOcr(copyableText)}
              >
                <Copy className={cn('mr-1', iconSize.xs)} aria-hidden="true" />
                {t('timeline.copyOcr')}
              </Button>
            )}
          </div>
        )}
      </div>
    </Card>
  )
}

export interface KeywordResultCardProps {
  result: SemanticSearchResult
  rank: number
  query: string
  onJumpToTimeline: (target: TimelineJumpTarget) => void
  onCopyOcr: (text: string) => void
}

export function KeywordResultCard({ result, rank, query, onJumpToTimeline, onCopyOcr }: KeywordResultCardProps) {
  const { t } = useTranslation()
  const body = result.llm_summary || result.original_text

  return (
    <Card padding="md" className="flex gap-4">
      <div className="flex flex-shrink-0 flex-col items-center justify-center gap-1">
        <span className={cn('text-xl', typography.weight.bold, 'text-brand-text')}>#{rank}</span>
        <span className="text-content-tertiary text-xs">{t('search.relevance')}</span>
      </div>

      <div className="min-w-0 flex-1">
        <div className="mb-1 flex flex-wrap items-center gap-2">
          <Badge color="primary" size="sm">
            {result.dominant_category || result.content_type}
          </Badge>
          {result.duration_secs != null && result.duration_secs > 0 && (
            <span className="flex items-center gap-1 text-content-tertiary text-xs">
              <Clock className={iconSize.xs} aria-hidden="true" />
              {formatDuration(result.duration_secs)}
            </span>
          )}
          {result.timestamp && (
            <span className="text-content-secondary text-sm">{formatDateTime(result.timestamp)}</span>
          )}
        </div>

        {result.content_label && (
          <div className={cn('truncate text-content', typography.weight.medium)}>{result.content_label}</div>
        )}

        {body && <div className="mt-1 line-clamp-3 text-content-secondary text-sm">{highlightText(body, query)}</div>}

        {(result.timestamp || result.segment_start || body) && (
          <div className="mt-3 flex flex-wrap items-center gap-2">
            {(result.timestamp || result.segment_start) && (
              <Button
                type="button"
                variant="secondary"
                size="sm"
                data-testid={`keyword-result-timeline-${result.segment_id}`}
                onClick={() =>
                  onJumpToTimeline({
                    timestamp: result.timestamp,
                    segmentStart: result.segment_start,
                    segmentEnd: result.segment_end,
                  })
                }
              >
                <Clock className={cn('mr-1', iconSize.xs)} aria-hidden="true" />
                {t('search.browseTimeline')}
              </Button>
            )}
            {body && (
              <Button
                type="button"
                variant="secondary"
                size="sm"
                data-testid={`keyword-result-copy-${result.segment_id}`}
                onClick={() => onCopyOcr(body)}
              >
                <Copy className={cn('mr-1', iconSize.xs)} aria-hidden="true" />
                {t('timeline.copyOcr')}
              </Button>
            )}
          </div>
        )}
      </div>
    </Card>
  )
}
