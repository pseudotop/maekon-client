import { describe, expect, it, vi } from 'vitest'
import type { Frame } from '../../api/client'
import type { AppSegment } from '../../api/contracts'
import {
  collectTimelineAppList,
  fetchTimelineFramesPage,
  importanceMinThreshold,
  requiresCrossPageFilter,
} from './timelineFilters'

function makeFrame(id: number, overrides: Partial<Frame> = {}): Frame {
  return {
    id,
    timestamp: `2026-08-01T09:${String(id % 60).padStart(2, '0')}:00Z`,
    trigger_type: 'interval',
    app_name: 'Code',
    window_title: `Window ${id}`,
    importance: 0.6,
    resolution: '1920x1080',
    file_path: null,
    ocr_text: null,
    image_url: `/api/frames/${id}/image`,
    tag_ids: [],
    ...overrides,
  }
}

describe('timelineFilters (MK-LIFECYCLE-02.3)', () => {
  it('maps UI importance filters to backend min_importance thresholds', () => {
    expect(importanceMinThreshold('all')).toBe(0.3)
    expect(importanceMinThreshold('high')).toBe(0.7)
    expect(importanceMinThreshold('medium')).toBe(0.4)
    expect(importanceMinThreshold('low')).toBe(0)
  })

  it('pushes high-importance filtering directly to the server in a single page fetch', async () => {
    const highFrame = makeFrame(1, { importance: 0.85 })
    const fetchPage = vi.fn().mockResolvedValue({
      data: [highFrame],
      pagination: { total: 1, offset: 0, limit: 50, has_more: false },
    })

    const result = await fetchTimelineFramesPage({
      from: '2026-08-01T00:00:00Z',
      to: '2026-08-01T23:59:59Z',
      page: 0,
      pageSize: 50,
      filters: { appFilter: 'all', importanceFilter: 'high', tagFilter: 'all' },
      fetchPage,
    })

    expect(requiresCrossPageFilter({ appFilter: 'all', importanceFilter: 'high', tagFilter: 'all' })).toBe(false)
    expect(fetchPage).toHaveBeenCalledTimes(1)
    expect(fetchPage).toHaveBeenCalledWith('2026-08-01T00:00:00Z', '2026-08-01T23:59:59Z', 50, 0, 0.7)
    expect(result.filteredFrames).toEqual([highFrame])
  })

  it('requests min_importance=0 for low-importance filter so <0.3 frames are not silently dropped', async () => {
    const lowFrame = makeFrame(10, { importance: 0.15 })
    const midFrame = makeFrame(11, { importance: 0.5 })
    const fetchPage = vi.fn().mockResolvedValue({
      data: [lowFrame, midFrame],
      pagination: { total: 2, offset: 0, limit: 500, has_more: false },
    })

    const result = await fetchTimelineFramesPage({
      page: 0,
      pageSize: 50,
      filters: { appFilter: 'all', importanceFilter: 'low', tagFilter: 'all' },
      fetchPage,
    })

    expect(fetchPage).toHaveBeenCalledWith(undefined, undefined, 500, 0, 0)
    expect(result.filteredFrames).toEqual([lowFrame])
    expect(result.pagination).toEqual({ total: 1, has_more: false })
  })

  it('scans beyond the first 50-frame page when app or tag filters are active', async () => {
    // Falsification: Excel only appears after frame #50; single-page client filtering returned 0 results.
    const page1 = Array.from({ length: 60 }, (_, idx) => makeFrame(idx + 1, { app_name: 'Code' }))
    const page2 = [
      makeFrame(61, { app_name: 'Excel', tag_ids: [7] }),
      makeFrame(62, { app_name: 'Excel', tag_ids: [7] }),
    ]

    const fetchPage = vi
      .fn()
      .mockResolvedValueOnce({
        data: page1,
        pagination: { total: 62, offset: 0, limit: 60, has_more: true },
      })
      .mockResolvedValueOnce({
        data: page2,
        pagination: { total: 62, offset: 60, limit: 60, has_more: false },
      })

    const result = await fetchTimelineFramesPage({
      page: 0,
      pageSize: 50,
      filters: { appFilter: 'Excel', importanceFilter: 'all', tagFilter: 7 },
      fetchPage,
      batchSize: 60,
    })

    expect(fetchPage).toHaveBeenCalledTimes(2)
    expect(result.filteredFrames.map((f) => f.id)).toEqual([61, 62])
    expect(result.pagination).toEqual({ total: 2, has_more: false })
  })

  it('collects apps from full-range timeline segments in addition to the loaded frame slice', () => {
    const frames = [makeFrame(1, { app_name: 'Code' })]
    const segments: AppSegment[] = [
      { app_name: 'Code', start: '2026-08-01T09:00:00Z', end: '2026-08-01T09:30:00Z', color: '#3b82f6' },
      { app_name: 'Excel', start: '2026-08-01T09:30:00Z', end: '2026-08-01T10:00:00Z', color: '#22c55e' },
    ]

    expect(collectTimelineAppList(frames, segments, 'Slack')).toEqual(['Code', 'Excel', 'Slack'])
  })

  it('passes minImportance=0 when includeUnfilteredForTargetFrame is set with importanceFilter=all', async () => {
    const lowFrame = makeFrame(99, { importance: 0.12 })
    const fetchPage = vi.fn().mockResolvedValue({
      data: [lowFrame],
      pagination: { total: 1, offset: 0, limit: 50, has_more: false },
    })

    const result = await fetchTimelineFramesPage({
      page: 0,
      pageSize: 50,
      filters: { appFilter: 'all', importanceFilter: 'all', tagFilter: 'all' },
      fetchPage,
      includeUnfilteredForTargetFrame: true,
    })

    expect(fetchPage).toHaveBeenCalledWith(undefined, undefined, 50, 0, 0)
    expect(result.filteredFrames).toEqual([lowFrame])
  })
})
