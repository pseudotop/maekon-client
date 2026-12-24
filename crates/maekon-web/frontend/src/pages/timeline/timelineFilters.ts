import type { Frame, PaginatedResponse } from '../../api/client'
import type { AppSegment } from '../../api/contracts'

export type ImportanceFilter = 'all' | 'high' | 'medium' | 'low'

export interface TimelineFilterCriteria {
  appFilter: string
  importanceFilter: ImportanceFilter
  tagFilter: number | 'all'
}

export const DEFAULT_MIN_IMPORTANCE = 0.3
export const FILTER_FETCH_BATCH_SIZE = 500
export const MAX_FILTER_SCAN_FRAMES = 2000

/**
 * Map the UI importance filter to the backend `GET /api/frames` `min_importance`
 * query parameter so the server narrows frames before pagination.
 *
 * - `high` (>= 0.7): exact server pushdown (`min_importance=0.7`)
 * - `medium` (0.4..0.7): lower-bound pushdown (`min_importance=0.4`)
 * - `low` (< 0.4): lower bound `0` so frames below the 0.3 default are included
 * - `all`: preserve existing 0.3 default
 */
export function importanceMinThreshold(filter: ImportanceFilter): number {
  switch (filter) {
    case 'high':
      return 0.7
    case 'medium':
      return 0.4
    case 'low':
      return 0
    default:
      return DEFAULT_MIN_IMPORTANCE
  }
}

/**
 * Whether active filters require scanning beyond a single 50-frame server page
 * because `GET /api/frames` only supports `from`, `to`, `limit`, `offset`, and
 * `min_importance`.
 */
export function requiresCrossPageFilter(filters: TimelineFilterCriteria): boolean {
  return (
    filters.appFilter !== 'all' ||
    filters.tagFilter !== 'all' ||
    filters.importanceFilter === 'medium' ||
    filters.importanceFilter === 'low'
  )
}

export function matchesTimelineFilters(frame: Frame, filters: TimelineFilterCriteria): boolean {
  if (filters.appFilter !== 'all' && frame.app_name !== filters.appFilter) return false
  if (filters.importanceFilter === 'high' && frame.importance < 0.7) return false
  if (filters.importanceFilter === 'medium' && (frame.importance < 0.4 || frame.importance >= 0.7)) return false
  if (filters.importanceFilter === 'low' && frame.importance >= 0.4) return false
  if (filters.tagFilter !== 'all' && !(frame.tag_ids ?? []).includes(filters.tagFilter)) return false
  return true
}

export type FetchFramesPage = (
  from?: string,
  to?: string,
  limit?: number,
  offset?: number,
  minImportance?: number,
) => Promise<PaginatedResponse<Frame>>

export interface TimelineFramesResult {
  frames: Frame[]
  filteredFrames: Frame[]
  pagination: { total: number; has_more: boolean } | undefined
}

/**
 * Fetch timeline frames with server-side `min_importance` pushdown and
 * cross-page aggregation when app/tag/bounded-importance filters are active.
 */
export async function fetchTimelineFramesPage(options: {
  from?: string
  to?: string
  page: number
  pageSize: number
  filters: TimelineFilterCriteria
  fetchPage: FetchFramesPage
  includeUnfilteredForTargetFrame?: boolean
  batchSize?: number
  maxScanFrames?: number
}): Promise<TimelineFramesResult> {
  const {
    from,
    to,
    page,
    pageSize,
    filters,
    fetchPage,
    includeUnfilteredForTargetFrame = false,
    batchSize = FILTER_FETCH_BATCH_SIZE,
    maxScanFrames = MAX_FILTER_SCAN_FRAMES,
  } = options
  const minImportance =
    includeUnfilteredForTargetFrame && filters.importanceFilter === 'all'
      ? 0
      : importanceMinThreshold(filters.importanceFilter)

  if (!requiresCrossPageFilter(filters)) {
    const res =
      minImportance === DEFAULT_MIN_IMPORTANCE
        ? await fetchPage(from, to, pageSize, page * pageSize)
        : await fetchPage(from, to, pageSize, page * pageSize, minImportance)
    const data = res?.data ?? []
    const filtered = data.filter((frame) => matchesTimelineFilters(frame, filters))
    return {
      frames: data,
      filteredFrames: filtered,
      pagination: res?.pagination,
    }
  }

  const scanned: Frame[] = []
  let offset = 0

  while (scanned.length < maxScanFrames) {
    const remainingBudget = maxScanFrames - scanned.length
    const requestLimit = Math.min(batchSize, remainingBudget)
    const res = await fetchPage(from, to, requestLimit, offset, minImportance)
    const chunk = res?.data ?? []
    scanned.push(...chunk)

    const hasMore = Boolean(res?.pagination?.has_more)
    if (!hasMore || chunk.length === 0) {
      break
    }
    offset += chunk.length
  }

  const allMatching = scanned.filter((frame) => matchesTimelineFilters(frame, filters))
  const start = page * pageSize
  const pageSlice = allMatching.slice(start, start + pageSize)

  return {
    frames: scanned,
    filteredFrames: pageSlice,
    pagination: {
      total: allMatching.length,
      has_more: start + pageSlice.length < allMatching.length,
    },
  }
}

/**
 * Build the app-filter option list from BOTH the full-range timeline segments
 * and loaded frames so apps that only appear on later pages remain selectable.
 */
export function collectTimelineAppList(
  frames: Frame[],
  segments: AppSegment[] | undefined,
  activeAppFilter: string,
): string[] {
  const apps = new Set<string>()
  for (const seg of segments ?? []) {
    if (seg.app_name) apps.add(seg.app_name)
  }
  for (const frame of frames) {
    if (frame.app_name) apps.add(frame.app_name)
  }
  if (activeAppFilter !== 'all') {
    apps.add(activeAppFilter)
  }
  return Array.from(apps).sort()
}
