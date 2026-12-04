/**
 * EventLog incremental rendering (#9633).
 *
 * A session easily reaches 1,000+ items; the log used to render every row at
 * once, flattening the page into an endless scroll. These tests pin the two
 * halves of the fix: rows render in chunks behind a "Show more" control, and
 * the window auto-extends to the active row so playback can jump anywhere.
 */

import { act, fireEvent, render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import type { TimelineItem } from '../api/contracts'
import i18n from '../i18n'
import EventLog from './EventLog'

const scrollIntoView = vi.fn()

beforeAll(() => {
  // jsdom does not implement scrollIntoView (used to follow the active row).
  Element.prototype.scrollIntoView = scrollIntoView
})

beforeEach(async () => {
  scrollIntoView.mockClear()
  await i18n.changeLanguage('en')
})

function makeItems(count: number): TimelineItem[] {
  return Array.from({ length: count }, (_, i) => ({
    type: 'Frame' as const,
    id: i,
    timestamp: new Date(Date.UTC(2026, 6, 30, 10, 0, i)).toISOString(),
    app_name: `App ${i}`,
    window_title: `window ${i}`,
    importance: 0.5,
    image_url: `/api/frames/${i}/image`,
    ocr_text: null,
  }))
}

function showMoreButton(remaining: number): HTMLElement {
  // #13877: select one stable candidate before checking its actual accessible
  // role/name, visibility and state. A global role/name query computes names
  // for every event row and made the unchanged 450-item test exceed 5000ms.
  const button = screen.getByTestId('event-log-show-more')
  expect(button).toHaveRole('button')
  expect(button).toHaveAccessibleName(`${i18n.t('replay.showMore')} (${remaining})`)
  expect(button).toBeVisible()
  expect(button).toBeEnabled()
  return button
}

describe('EventLog incremental rendering (#9633)', () => {
  it('renders only the first chunk of a large list, with a Show more control', () => {
    const items = makeItems(450)
    render(<EventLog items={items} currentTime={new Date(Date.UTC(2026, 6, 30, 10, 0, 0))} onItemClick={vi.fn()} />)

    // First chunk (200) rendered; the tail is not in the DOM.
    expect(screen.getByText('App 0')).toBeInTheDocument()
    expect(screen.getByText('App 199')).toBeInTheDocument()
    expect(screen.queryByText('App 200')).not.toBeInTheDocument()

    // Show more reveals the next chunk and reports the remainder.
    const showMore = showMoreButton(250)
    expect(showMore).toHaveTextContent('250')
    fireEvent.click(showMore)
    expect(screen.getByText('App 399')).toBeInTheDocument()
    expect(screen.queryByText('App 400')).not.toBeInTheDocument()
    expect(showMoreButton(50)).toHaveTextContent('50')
  })

  it('auto-extends the rendered window to the active playback row', () => {
    const items = makeItems(450)
    // currentTime points at item 420 — beyond the initial 200-row window.
    render(<EventLog items={items} currentTime={new Date(Date.UTC(2026, 6, 30, 10, 0, 420))} onItemClick={vi.fn()} />)

    expect(screen.getByText('App 420')).toBeInTheDocument()
    expect(scrollIntoView.mock.contexts.at(-1)).toHaveTextContent('App 420')
  })

  it('renders small lists without a Show more control', () => {
    render(
      <EventLog items={makeItems(5)} currentTime={new Date(Date.UTC(2026, 6, 30, 10, 0, 0))} onItemClick={vi.fn()} />,
    )
    expect(screen.queryByTestId('event-log-show-more')).not.toBeInTheDocument()
    expect(screen.getByText('App 4')).toBeInTheDocument()
  })

  it.each([0, 200])('renders a %i-item list without an unnecessary pagination control', (count) => {
    render(
      <EventLog items={makeItems(count)} currentTime={new Date(Date.UTC(2026, 6, 30, 10))} onItemClick={vi.fn()} />,
    )
    expect(screen.queryByTestId('event-log-show-more')).not.toBeInTheDocument()
    if (count === 0) {
      expect(screen.getByTestId('event-log-list')).toHaveTextContent(i18n.t('common.noData'))
      expect(screen.queryByText('App 0')).not.toBeInTheDocument()
    } else {
      expect(screen.getByText('App 199')).toBeInTheDocument()
    }
  })

  it.each([
    ['en', '{Enter}'],
    ['en', ' '],
    ['ko', '{Enter}'],
    ['ko', ' '],
  ])('expands the last chunk with %s keyboard input %j and retains focus', async (language, key) => {
    await act(async () => {
      await i18n.changeLanguage(language)
    })
    const user = userEvent.setup()
    render(<EventLog items={makeItems(201)} currentTime={new Date(Date.UTC(2026, 6, 30, 10))} onItemClick={vi.fn()} />)
    expect(screen.queryByText('App 200')).not.toBeInTheDocument()
    const button = showMoreButton(1)
    button.focus()
    expect(button).toHaveFocus()
    await user.keyboard(key)
    expect(screen.getByText('App 200')).toBeInTheDocument()
    expect(screen.queryByTestId('event-log-show-more')).not.toBeInTheDocument()
    expect(screen.getByTestId('event-log-list')).toHaveFocus()
  })

  it('preserves expansion after refetch and resets it for a new dataset', () => {
    const items = makeItems(450)
    const currentTime = new Date(Date.UTC(2026, 6, 30, 10))
    const onItemClick = vi.fn()
    const { rerender } = render(<EventLog items={items} currentTime={currentTime} onItemClick={onItemClick} />)
    fireEvent.click(showMoreButton(250))
    expect(screen.getByText('App 399')).toBeInTheDocument()

    rerender(
      <EventLog items={items.map((item) => ({ ...item }))} currentTime={currentTime} onItemClick={onItemClick} />,
    )
    expect(screen.getByText('App 399')).toBeInTheDocument()
    expect(screen.queryByText('App 400')).not.toBeInTheDocument()
    showMoreButton(50)

    const replacement = makeItems(450).map((item): TimelineItem => {
      if (item.type !== 'Frame') throw new Error('Expected the frame fixture')
      return { ...item, id: item.id + 1000, app_name: `Replacement ${item.id}` }
    })
    rerender(<EventLog items={replacement} currentTime={currentTime} onItemClick={onItemClick} />)
    expect(screen.queryByText('App 0')).not.toBeInTheDocument()
    expect(screen.getByText('Replacement 199')).toBeInTheDocument()
    expect(screen.queryByText('Replacement 200')).not.toBeInTheDocument()
    showMoreButton(250)
  })

  it('keeps event rows keyboard actionable with their actual timestamp', async () => {
    const user = userEvent.setup()
    const onItemClick = vi.fn()
    const timestamp = new Date(Date.UTC(2026, 6, 30, 10))
    render(<EventLog items={makeItems(5)} currentTime={timestamp} onItemClick={onItemClick} />)
    const row = screen.getByText('App 0').closest('button')
    expect(row).toHaveRole('button')
    expect(row).not.toBeNull()
    row?.focus()
    expect(row).toHaveFocus()
    await user.keyboard('{Enter}')
    expect(onItemClick).toHaveBeenCalledExactlyOnceWith(timestamp)
  })
})
