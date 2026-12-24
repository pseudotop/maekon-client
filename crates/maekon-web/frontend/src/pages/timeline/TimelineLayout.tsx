/**
 * Timeline layout — manages frames query, tags query, filter state, and view mode.
 * Child routes receive data via Outlet context.
 */

import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { Outlet, useSearchParams } from 'react-router-dom'
import {
  addTagToFrame,
  batchAddTag,
  type Frame,
  fetchFrames,
  fetchFrameTags,
  fetchSettings,
  fetchTags,
  fetchTimeline,
  removeTagFromFrame,
  TAGS_QUERY_KEY,
} from '../../api/client'
import { isStandaloneModeEnabled } from '../../api/standalone'
import DateRangePicker from '../../components/DateRangePicker'
import Lightbox from '../../components/Lightbox'
import SegmentNavigator from '../../components/SegmentNavigator'
import { ResponsiveSubTabs } from '../../components/shell/ResponsiveSubTabs'
import { Skeleton } from '../../components/ui'
import { useCaptureMutationRecovery } from '../../hooks/useCaptureMutationRecovery'
import { useKeyboardShortcuts } from '../../hooks/useKeyboardShortcuts'
import { addToast } from '../../hooks/useToast'
import { colors, typography } from '../../styles/tokens'
import { cn } from '../../utils/cn'
import { collectTimelineAppList, fetchTimelineFramesPage, type ImportanceFilter } from './timelineFilters'

export type ViewMode = 'grid' | 'list'
export type { ImportanceFilter }

export interface TimelineContext {
  frames: Frame[]
  filteredFrames: Frame[]
  pagination: { total: number; has_more: boolean } | undefined
  page: number
  setPage: (updater: number | ((prev: number) => number)) => void
  pageSize: number
  allTags: Awaited<ReturnType<typeof fetchTags>>
  selectedFrame: Frame | null
  setSelectedFrame: React.Dispatch<React.SetStateAction<Frame | null>>
  selectedIndex: number
  setSelectedIndex: React.Dispatch<React.SetStateAction<number>>
  selectedFrameTags: Awaited<ReturnType<typeof fetchFrameTags>>
  addTagMutation: ReturnType<typeof useMutation<void, Error, { frameId: number; tagId: number }>>
  removeTagMutation: ReturnType<typeof useMutation<void, Error, { frameId: number; tagId: number }>>
  batchTagMutation: ReturnType<
    typeof useMutation<{ tagged_count: number }, Error, { frameIds: number[]; tagId: number }>
  >
  viewMode: ViewMode
  setViewMode: React.Dispatch<React.SetStateAction<ViewMode>>
  appFilter: string
  setAppFilter: React.Dispatch<React.SetStateAction<string>>
  importanceFilter: ImportanceFilter
  setImportanceFilter: React.Dispatch<React.SetStateAction<ImportanceFilter>>
  tagFilter: number | 'all'
  setTagFilter: React.Dispatch<React.SetStateAction<number | 'all'>>
  appList: string[]
  selectMode: boolean
  setSelectMode: React.Dispatch<React.SetStateAction<boolean>>
  selectedFrames: Set<number>
  setSelectedFrames: React.Dispatch<React.SetStateAction<Set<number>>>
  toggleFrameSelection: (frameId: number) => void
  exitSelectMode: () => void
  selectAllFiltered: () => void
  selectFrame: (frame: Frame, index: number) => void
  goToPrev: () => void
  goToNext: () => void
  openLightbox: () => void
  handleCopyOcr: () => Promise<void>
  lightboxOpen: boolean
  setLightboxOpen: React.Dispatch<React.SetStateAction<boolean>>
  standaloneMode: boolean
  /**
   * Undefined while `/settings` is still loading; otherwise the last known
   * value of `capture_enabled`. Consumed by the AllFrames empty-state branch
   * that decides between "waiting" vs "capture disabled" messaging.
   */
  captureEnabled: boolean | undefined
}

export default function TimelineLayout() {
  const { t } = useTranslation()
  const queryClient = useQueryClient()
  const recoverTagMutation = useCaptureMutationRecovery(t('timeline.tagUpdateFailed'))
  const [selectedFrame, setSelectedFrame] = useState<Frame | null>(null)
  const [selectedIndex, setSelectedIndex] = useState<number>(-1)
  const [searchParams, setSearchParams] = useSearchParams()
  const page = Number(searchParams.get('page') || '0')
  const setPage = useCallback(
    (updater: number | ((prev: number) => number)) => {
      const next = typeof updater === 'function' ? updater(page) : updater
      setSearchParams(
        (prev) => {
          const p = new URLSearchParams(prev)
          if (next === 0) p.delete('page')
          else p.set('page', String(next))
          return p
        },
        { replace: true },
      )
    },
    [page, setSearchParams],
  )
  const [lightboxOpen, setLightboxOpen] = useState(false)
  const [viewMode, setViewMode] = useState<ViewMode>('grid')

  // #8078 (CJ-02-09): filter + date-range state lives in the URL search params
  // (like `page`) so it survives route re-entry. Defaults are omitted from the
  // URL to keep it clean.
  const appFilter = searchParams.get('app') ?? 'all'
  const importanceParam = searchParams.get('importance')
  const importanceFilter: ImportanceFilter =
    importanceParam === 'high' || importanceParam === 'medium' || importanceParam === 'low' ? importanceParam : 'all'
  const tagParam = searchParams.get('tag')
  const tagFilter: number | 'all' = tagParam && tagParam !== 'all' ? Number(tagParam) : 'all'
  const dateRange = {
    from: searchParams.get('from') ?? undefined,
    to: searchParams.get('to') ?? undefined,
  }
  // #9812: the drilled-into segment lives in the URL like every other filter
  // here, so a reload or a shared link lands on the same view. Keeping it in
  // component state would make "send me what you were looking at" impossible.
  const segmentStart = searchParams.get('seg')
  const segmentEnd = searchParams.get('segEnd')
  const targetFrameParam = searchParams.get('frame')
  const appliedTargetFrameRef = useRef<string | null>(null)

  // Frames are fetched for the segment when one is selected, the whole picked
  // range otherwise. Narrowing the QUERY rather than filtering the page is what
  // makes this useful: a 10-minute segment holds at most ~120 frames at the
  // default 5s throttle, so the existing pagination becomes the right size
  // instead of paging through the whole retention window.
  const effectiveRange = {
    from: segmentStart ?? dateRange.from,
    to: segmentEnd ?? dateRange.to,
  }

  const setAppFilter = useCallback<React.Dispatch<React.SetStateAction<string>>>(
    (updater) => {
      setSearchParams(
        (prev) => {
          const p = new URLSearchParams(prev)
          const current = p.get('app') ?? 'all'
          const next = typeof updater === 'function' ? updater(current) : updater
          if (next === 'all') p.delete('app')
          else p.set('app', next)
          if (next !== current) p.delete('page')
          return p
        },
        { replace: true },
      )
    },
    [setSearchParams],
  )

  const setImportanceFilter = useCallback<React.Dispatch<React.SetStateAction<ImportanceFilter>>>(
    (updater) => {
      setSearchParams(
        (prev) => {
          const p = new URLSearchParams(prev)
          const raw = p.get('importance')
          const current: ImportanceFilter = raw === 'high' || raw === 'medium' || raw === 'low' ? raw : 'all'
          const next = typeof updater === 'function' ? updater(current) : updater
          if (next === 'all') p.delete('importance')
          else p.set('importance', next)
          if (next !== current) p.delete('page')
          return p
        },
        { replace: true },
      )
    },
    [setSearchParams],
  )

  const setTagFilter = useCallback<React.Dispatch<React.SetStateAction<number | 'all'>>>(
    (updater) => {
      setSearchParams(
        (prev) => {
          const p = new URLSearchParams(prev)
          const raw = p.get('tag')
          const current: number | 'all' = raw && raw !== 'all' ? Number(raw) : 'all'
          const next = typeof updater === 'function' ? updater(current) : updater
          if (next === 'all') p.delete('tag')
          else p.set('tag', String(next))
          if (next !== current) p.delete('page')
          return p
        },
        { replace: true },
      )
    },
    [setSearchParams],
  )

  const pageSize = 50
  const standaloneMode = isStandaloneModeEnabled()
  const [selectMode, setSelectMode] = useState(false)
  const [selectedFrames, setSelectedFrames] = useState<Set<number>>(new Set())

  const toggleFrameSelection = useCallback((frameId: number) => {
    setSelectedFrames((prev) => {
      const next = new Set(prev)
      if (next.has(frameId)) next.delete(frameId)
      else next.add(frameId)
      return next
    })
  }, [])

  const exitSelectMode = useCallback(() => {
    setSelectMode(false)
    setSelectedFrames(new Set())
  }, [])

  const completeBatchTag = useCallback(
    (data: { tagged_count: number }) => {
      queryClient.invalidateQueries({ queryKey: ['frames'] })
      queryClient.invalidateQueries({ queryKey: ['frame-tags'] })
      addToast('success', t('timeline.batchTagged', { count: data.tagged_count }))
      exitSelectMode()
    },
    [exitSelectMode, queryClient, t],
  )

  const batchTagMutation = useMutation({
    mutationFn: ({ frameIds, tagId }: { frameIds: number[]; tagId: number }) => batchAddTag(frameIds, tagId),
    onSuccess: completeBatchTag,
    onError: (error, { frameIds, tagId }) => {
      void recoverTagMutation(error, async () => {
        const data = await batchAddTag(frameIds, tagId)
        completeBatchTag(data)
      })
    },
  })

  const handleRangeChange = useCallback(
    (from: string | undefined, to: string | undefined) => {
      setSearchParams(
        (prev) => {
          const p = new URLSearchParams(prev)
          const curFrom = p.get('from') ?? undefined
          const curTo = p.get('to') ?? undefined
          const changed = from !== curFrom || to !== curTo
          if (from) p.set('from', from)
          else p.delete('from')
          if (to) p.set('to', to)
          else p.delete('to')
          // Reset to the first page only on a genuine range change — the
          // DateRangePicker re-fires the same range on every mount, and we must
          // not clobber a persisted `page` on route re-entry (CJ-02-09).
          if (changed) p.delete('page')
          return p
        },
        { replace: true },
      )
    },
    [setSearchParams],
  )

  const { data: allTags = [] } = useQuery({
    queryKey: TAGS_QUERY_KEY,
    queryFn: fetchTags,
  })

  const { data: settings } = useQuery({
    queryKey: ['settings'],
    queryFn: fetchSettings,
    staleTime: Number.POSITIVE_INFINITY,
  })

  const { data: selectedFrameTags = [] } = useQuery({
    queryKey: ['frame-tags', selectedFrame?.id],
    queryFn: () => (selectedFrame ? fetchFrameTags(selectedFrame.id) : Promise.resolve([])),
    enabled: !!selectedFrame,
  })

  const invalidateFrameTags = useCallback(
    (frameId: number) => queryClient.invalidateQueries({ queryKey: ['frame-tags', frameId] }),
    [queryClient],
  )

  const addTagMutation = useMutation({
    mutationFn: ({ frameId, tagId }: { frameId: number; tagId: number }) => addTagToFrame(frameId, tagId),
    onSuccess: (_data, { frameId }) => {
      invalidateFrameTags(frameId)
    },
    onError: (error, { frameId, tagId }) => {
      void recoverTagMutation(error, async () => {
        await addTagToFrame(frameId, tagId)
        await invalidateFrameTags(frameId)
      })
    },
  })

  const removeTagMutation = useMutation({
    mutationFn: ({ frameId, tagId }: { frameId: number; tagId: number }) => removeTagFromFrame(frameId, tagId),
    onSuccess: (_data, { frameId }) => {
      invalidateFrameTags(frameId)
    },
    onError: (error, { frameId, tagId }) => {
      void recoverTagMutation(error, async () => {
        await removeTagFromFrame(frameId, tagId)
        await invalidateFrameTags(frameId)
      })
    },
  })

  // Segments come from the same `/api/timeline` the replay screen already uses
  // — no new endpoint. Scoped to the PICKED range, never the segment, or
  // drilling in would erase the axis you drilled from.
  const { data: timeline } = useQuery({
    queryKey: ['timeline-segments', dateRange.from, dateRange.to],
    queryFn: () => fetchTimeline({ from: dateRange.from, to: dateRange.to }),
    staleTime: 120_000,
    refetchOnWindowFocus: false,
  })

  const selectSegment = useCallback(
    (segment: { start: string; end: string } | null) => {
      setSearchParams(
        (prev) => {
          const p = new URLSearchParams(prev)
          if (segment) {
            p.set('seg', segment.start)
            p.set('segEnd', segment.end)
          } else {
            p.delete('seg')
            p.delete('segEnd')
          }
          // Page numbers do not survive a range change — page 7 of the whole
          // window is not page 7 of one segment, and leaving it would show an
          // empty list that looks like "no frames here".
          p.delete('page')
          return p
        },
        { replace: true },
      )
      setPage(0)
    },
    [setPage, setSearchParams],
  )

  const includeUnfilteredForTargetFrame = Boolean(targetFrameParam) && importanceFilter === 'all'

  const { data: framesResult, isLoading } = useQuery({
    queryKey: [
      'frames',
      page,
      effectiveRange.from,
      effectiveRange.to,
      appFilter,
      importanceFilter,
      tagFilter,
      includeUnfilteredForTargetFrame,
    ],
    queryFn: () =>
      fetchTimelineFramesPage({
        from: effectiveRange.from,
        to: effectiveRange.to,
        page,
        pageSize,
        filters: { appFilter, importanceFilter, tagFilter },
        fetchPage: fetchFrames,
        includeUnfilteredForTargetFrame,
      }),
    staleTime: 120_000,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
    placeholderData: (prev) => prev,
  })

  const frames = framesResult?.frames ?? []
  const filteredFrames = framesResult?.filteredFrames ?? []
  const pagination = framesResult?.pagination

  // Auto-select a frame deep-linked from `/search` (`?frame=<id>`) once loaded.
  useEffect(() => {
    if (!targetFrameParam || appliedTargetFrameRef.current === targetFrameParam) return
    const matchIndex = filteredFrames.findIndex((frame) => String(frame.id) === targetFrameParam)
    if (matchIndex >= 0) {
      appliedTargetFrameRef.current = targetFrameParam
      setSelectedFrame(filteredFrames[matchIndex])
      setSelectedIndex(matchIndex)
    }
  }, [filteredFrames, targetFrameParam])

  // Keep selectedFrame/selectedIndex aligned whenever filters or pagination
  // narrow filteredFrames; clear selection and close Lightbox if excluded.
  useEffect(() => {
    if (!selectedFrame) return
    const nextIndex = filteredFrames.findIndex((frame) => frame.id === selectedFrame.id)
    if (nextIndex === -1) {
      setSelectedFrame(null)
      setSelectedIndex(-1)
      setLightboxOpen(false)
    } else if (nextIndex !== selectedIndex) {
      setSelectedIndex(nextIndex)
    }
  }, [filteredFrames, selectedFrame, selectedIndex])

  const selectAllFiltered = useCallback(() => {
    setSelectedFrames(new Set(filteredFrames.map((f) => f.id)))
  }, [filteredFrames])

  const appList = useMemo(
    () => collectTimelineAppList(frames, timeline?.segments, appFilter),
    [frames, timeline?.segments, appFilter],
  )

  const selectFrame = useCallback((frame: Frame, index: number) => {
    setSelectedFrame(frame)
    setSelectedIndex(index)
  }, [])

  const goToPrev = useCallback(() => {
    if (selectedIndex > 0 && selectedIndex - 1 < filteredFrames.length) {
      const newIndex = selectedIndex - 1
      setSelectedFrame(filteredFrames[newIndex])
      setSelectedIndex(newIndex)
    }
  }, [selectedIndex, filteredFrames])

  const goToNext = useCallback(() => {
    if (selectedIndex >= 0 && selectedIndex < filteredFrames.length - 1) {
      const newIndex = selectedIndex + 1
      setSelectedFrame(filteredFrames[newIndex])
      setSelectedIndex(newIndex)
    }
  }, [selectedIndex, filteredFrames])

  const openLightbox = useCallback(() => {
    if (selectedFrame?.image_url) {
      setLightboxOpen(true)
    }
  }, [selectedFrame])

  const handleCopyOcr = useCallback(async () => {
    const ocrText = selectedFrame?.ocr_text
    if (!ocrText) {
      return
    }

    try {
      if (!navigator.clipboard?.writeText) {
        throw new Error('Clipboard API is unavailable')
      }

      await navigator.clipboard.writeText(ocrText)
      addToast('success', t('timeline.ocrCopied'))
    } catch {
      addToast('error', t('timeline.ocrCopyFailed'))
    }
  }, [selectedFrame, t])

  useKeyboardShortcuts({
    onEscape: () => {
      if (lightboxOpen) {
        setLightboxOpen(false)
      } else if (selectMode) {
        exitSelectMode()
      } else {
        setSelectedFrame(null)
        setSelectedIndex(-1)
      }
    },
    onArrowLeft: goToPrev,
    onArrowRight: goToNext,
    onEnter: openLightbox,
    onSpace: openLightbox,
  })

  if (isLoading) {
    const skeletonIds = Array.from({ length: 8 }, (_, index) => `timeline-skeleton-${index}`)

    return (
      <div className="min-h-full space-y-6 p-6">
        <Skeleton className="h-8 w-40" />
        <div className="flex gap-4">
          <Skeleton className="h-10 w-40" />
          <Skeleton className="h-10 w-40" />
          <Skeleton className="h-10 w-40" />
        </div>
        <div className="grid grid-cols-2 gap-4 md:grid-cols-3 lg:grid-cols-4">
          {skeletonIds.map((skeletonId) => (
            <Skeleton key={skeletonId} className="h-40 rounded-lg" />
          ))}
        </div>
      </div>
    )
  }

  // Empty-state UX is owned by AllFrames (the defaultChild) so that this
  // layout can always render <Outlet> — otherwise the index
  // <Navigate to="all" replace /> emitted by RouteRenderer would never fire
  // and `/timeline` would get stuck without redirecting to `/timeline/all`.
  // Same bug class as the AuditLayout empty-state regression.
  const ctx: TimelineContext = {
    frames,
    filteredFrames,
    pagination,
    page,
    setPage,
    pageSize,
    allTags,
    selectedFrame,
    setSelectedFrame,
    selectedIndex,
    setSelectedIndex,
    selectedFrameTags,
    addTagMutation,
    removeTagMutation,
    batchTagMutation,
    viewMode,
    setViewMode,
    appFilter,
    setAppFilter,
    importanceFilter,
    setImportanceFilter,
    tagFilter,
    setTagFilter,
    appList,
    selectMode,
    setSelectMode,
    selectedFrames,
    setSelectedFrames,
    toggleFrameSelection,
    exitSelectMode,
    selectAllFiltered,
    selectFrame,
    goToPrev,
    goToNext,
    openLightbox,
    handleCopyOcr,
    lightboxOpen,
    setLightboxOpen,
    standaloneMode,
    captureEnabled: settings?.capture_enabled,
  }

  return (
    <div className="min-h-full space-y-6 p-6">
      {/* Header */}
      <div className="flex flex-col justify-between gap-4 md:flex-row md:items-center">
        <div className="flex items-center space-x-4">
          <h1 className={cn(typography.h1, colors.text.pageTitle)}>{t('timeline.title')}</h1>
          <span className="text-content-secondary">
            {pagination ? `${pagination.total}${t('timeline.captures')}` : `${frames.length}${t('timeline.captures')}`}
            {filteredFrames.length !== frames.length && ` (${filteredFrames.length}${t('timeline.showing')})`}
          </span>
        </div>
        <DateRangePicker onRangeChange={handleRangeChange} initialFrom={dateRange.from} initialTo={dateRange.to} />
      </div>

      <ResponsiveSubTabs routePath="/timeline" />

      <div className="mb-4">
        <SegmentNavigator segments={timeline?.segments ?? []} selectedStart={segmentStart} onSelect={selectSegment} />
      </div>

      <Outlet context={ctx} />

      {/* Lightbox */}
      {lightboxOpen && selectedFrame?.image_url && (
        <Lightbox
          imageUrl={selectedFrame.image_url}
          alt={selectedFrame.window_title}
          onClose={() => setLightboxOpen(false)}
          onPrev={selectedIndex > 0 ? goToPrev : undefined}
          onNext={selectedIndex < filteredFrames.length - 1 ? goToNext : undefined}
          hasPrev={selectedIndex > 0}
          hasNext={selectedIndex < filteredFrames.length - 1}
        />
      )}
    </div>
  )
}
