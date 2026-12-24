import { fireEvent, screen, waitFor } from '@testing-library/react'
import { Route, Routes, useOutletContext } from 'react-router-dom'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { renderWithProviders } from '../../__tests__/helpers/render-helpers'
import type { Frame } from '../../api/client'
import { ShellLayoutProvider } from '../../contexts/ShellLayoutContext'
import TimelineLayout, { type TimelineContext } from './TimelineLayout'

const mocks = vi.hoisted(() => ({
  fetchFrames: vi.fn(),
  fetchFrameTags: vi.fn(),
  fetchSettings: vi.fn(),
  fetchTags: vi.fn(),
  fetchTimeline: vi.fn(),
}))

vi.mock('../../api/client', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../api/client')>()),
  fetchFrames: (...args: unknown[]) => mocks.fetchFrames(...args),
  fetchFrameTags: (...args: unknown[]) => mocks.fetchFrameTags(...args),
  fetchSettings: (...args: unknown[]) => mocks.fetchSettings(...args),
  fetchTags: (...args: unknown[]) => mocks.fetchTags(...args),
  fetchTimeline: (...args: unknown[]) => mocks.fetchTimeline(...args),
}))

vi.mock('../../components/DateRangePicker', () => ({ default: () => null }))

function SelectedFrameProbe() {
  const { selectedFrame, selectedIndex, lightboxOpen, setAppFilter, openLightbox, appList } =
    useOutletContext<TimelineContext>()
  return (
    <div>
      <output data-testid="selected-frame-id">{selectedFrame ? String(selectedFrame.id) : 'none'}</output>
      <output data-testid="selected-frame-index">{String(selectedIndex)}</output>
      <output data-testid="lightbox-open-state">{String(lightboxOpen)}</output>
      <output data-testid="timeline-app-list">{appList.join(',')}</output>
      <button type="button" data-testid="open-lightbox-probe" onClick={openLightbox}>
        open lightbox
      </button>
      <button type="button" data-testid="filter-code-probe" onClick={() => setAppFilter('Code')}>
        filter code
      </button>
      <button type="button" data-testid="filter-excel-probe" onClick={() => setAppFilter('Excel')}>
        filter excel
      </button>
    </div>
  )
}

const sampleFrames: Frame[] = [
  {
    id: 41,
    timestamp: '2026-07-20T08:48:00.000Z',
    trigger_type: 'interval',
    app_name: 'Code',
    window_title: 'main.rs',
    importance: 0.7,
    resolution: '1920x1080',
    file_path: null,
    ocr_text: null,
    image_url: '/api/frames/41/image',
    tag_ids: [],
  },
  {
    id: 42,
    timestamp: '2026-07-20T08:49:00.000Z',
    trigger_type: 'interval',
    app_name: 'Excel',
    window_title: 'Q3 Invoice Summary.xlsx',
    importance: 0.91,
    resolution: '1920x1080',
    file_path: null,
    ocr_text: 'Invoice total 4200 USD',
    image_url: '/api/frames/42/image',
    tag_ids: [],
  },
]

describe('TimelineLayout deep-link & responsive sub-tabs (MK-LIFECYCLE-02.3)', () => {
  beforeEach(() => {
    mocks.fetchFrames.mockReset().mockResolvedValue({
      data: sampleFrames,
      pagination: { total: 2, offset: 0, limit: 50, has_more: false },
    })
    mocks.fetchFrameTags.mockReset().mockResolvedValue([])
    mocks.fetchSettings.mockReset().mockResolvedValue({ capture_enabled: true })
    mocks.fetchTags.mockReset().mockResolvedValue([])
    mocks.fetchTimeline.mockReset().mockResolvedValue({
      session: { duration_secs: 3600, total_events: 0, total_frames: 2, total_idle_secs: 0 },
      items: [],
      segments: [
        { app_name: 'Code', start: '2026-07-20T08:00:00Z', end: '2026-07-20T08:30:00Z', color: '#3b82f6' },
        { app_name: 'Slack', start: '2026-07-20T08:30:00Z', end: '2026-07-20T09:00:00Z', color: '#22c55e' },
      ],
    })
  })

  it('auto-selects ?frame=42 from search jump, merges segment apps into appList, and renders inline sub-tabs when collapsed', async () => {
    renderWithProviders(
      <ShellLayoutProvider sidebarCollapsed={true}>
        <Routes>
          <Route path="/timeline" element={<TimelineLayout />}>
            <Route path="all" element={<SelectedFrameProbe />} />
          </Route>
        </Routes>
      </ShellLayoutProvider>,
      { routerProps: { initialEntries: ['/timeline/all?frame=42'] } },
    )

    await waitFor(() => expect(screen.getByTestId('selected-frame-id')).toHaveTextContent('42'))
    await waitFor(() => expect(screen.getByTestId('timeline-app-list')).toHaveTextContent('Code,Excel,Slack'))
    expect(screen.getByTestId('responsive-subtabs-timeline')).toBeInTheDocument()
    expect(screen.getAllByRole('tab')).toHaveLength(2)
  })

  it('requests minImportance=0 when ?frame=<id> targets a low-importance (<0.3) frame so it is fetched and auto-selected', async () => {
    const lowImportanceFrame: Frame = {
      id: 99,
      timestamp: '2026-07-20T08:50:00.000Z',
      trigger_type: 'app_switch',
      app_name: 'Notepad',
      window_title: 'Scratchpad.txt',
      importance: 0.12,
      resolution: '1920x1080',
      file_path: null,
      ocr_text: 'brief note',
      image_url: '/api/frames/99/image',
      tag_ids: [],
    }
    mocks.fetchFrames.mockImplementation(
      async (_from?: string, _to?: string, _limit?: number, _offset?: number, minImportance = 0.3) => {
        const all = [...sampleFrames, lowImportanceFrame]
        const data = all.filter((f) => f.importance >= minImportance)
        return {
          data,
          pagination: { total: data.length, offset: 0, limit: 50, has_more: false },
        }
      },
    )

    renderWithProviders(
      <Routes>
        <Route path="/timeline" element={<TimelineLayout />}>
          <Route path="all" element={<SelectedFrameProbe />} />
        </Route>
      </Routes>,
      { routerProps: { initialEntries: ['/timeline/all?frame=99'] } },
    )

    await waitFor(() => expect(screen.getByTestId('selected-frame-id')).toHaveTextContent('99'))
    expect(mocks.fetchFrames).toHaveBeenCalledWith(undefined, undefined, 50, 0, 0)
  })

  it('clears selection and closes lightbox when a filter excludes the selected frame, and re-syncs index when retained', async () => {
    renderWithProviders(
      <Routes>
        <Route path="/timeline" element={<TimelineLayout />}>
          <Route path="all" element={<SelectedFrameProbe />} />
        </Route>
      </Routes>,
      { routerProps: { initialEntries: ['/timeline/all?frame=42'] } },
    )

    await waitFor(() => expect(screen.getByTestId('selected-frame-id')).toHaveTextContent('42'))
    expect(screen.getByTestId('selected-frame-index')).toHaveTextContent('1')

    // Filtering to Excel keeps frame 42 but shifts its index from 1 -> 0
    fireEvent.click(screen.getByTestId('filter-excel-probe'))
    await waitFor(() => expect(screen.getByTestId('selected-frame-index')).toHaveTextContent('0'))
    expect(screen.getByTestId('selected-frame-id')).toHaveTextContent('42')

    // Open lightbox, then filter to Code which excludes frame 42 -> clears selection and closes lightbox
    fireEvent.click(screen.getByTestId('open-lightbox-probe'))
    await waitFor(() => expect(screen.getByTestId('lightbox-open-state')).toHaveTextContent('true'))

    fireEvent.click(screen.getByTestId('filter-code-probe'))
    await waitFor(() => expect(screen.getByTestId('selected-frame-id')).toHaveTextContent('none'))
    expect(screen.getByTestId('selected-frame-index')).toHaveTextContent('-1')
    expect(screen.getByTestId('lightbox-open-state')).toHaveTextContent('false')
  })
})
