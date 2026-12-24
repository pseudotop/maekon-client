import { act, fireEvent, render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import i18n from '../../../i18n'
import type { LiveQuoteKey } from '../../../i18n/liveQuote'
import type { PriceCellKey } from '../../../i18n/priceCell'
import { QuoteGuidance } from '../GuidedQuoteReviewPage'

const invoke = vi.hoisted(() => vi.fn())
vi.mock('@tauri-apps/api/core', () => ({ invoke }))

const session = '12000000-ffff-4343-8111-e5d1507001da'
const price = { item: 'B-208', amount: 14_800, currency: 'KRW', unit: 'EA', cell: 'Quote!H18' }
const source = { attemptId: 'review', sourceId: 'choice', price, clear: vi.fn() }
const erp = { id: 'erp', app: 'Browser', title: 'Purchasing' }
const untitled = { id: 'other', app: 'Browser', title: '' }
const cell = (row: number, now: object = { kind: 'empty' }, table = 0) => ({
  spot: { table, row, column: 7 },
  item: 'B-208',
  headings: ['December 2026', 'Confirmed price'],
  now,
})
const nothing = { scene: 1, outline: 'off', reason: null, target: null, candidates: [] }
const target = cell(4, { kind: 'other', price: 15_200 })
const outlined = { scene: 2, outline: 'on', reason: null, target, candidates: [target] }

/** The native side of the guidance. A look waits until the test has news for it. */
let office: {
  commands: { action: string; [field: string]: unknown }[]
  answer: Record<string, object>
  looks: ((reply: object) => void)[]
}
const running = (remaining_ms = 60_000) => ({ session_id: session, remaining_ms })
const searching = (seen: number, view: object | null, remaining_ms?: number) => ({
  state: 'searching',
  ...running(remaining_ms),
  seen,
  view,
})

const cellText = (key: PriceCellKey, values?: object) => i18n.t(`priceCell:${key}`, { ...values })
const guideText = (key: LiveQuoteKey) => i18n.t(`liveQuote:${key}`)
const button = (name: string | RegExp) => screen.getByRole('button', { name })
const status = () => screen.getByTestId('price-cell-status')
const actions = () => office.commands.map(({ action }) => action)
const row = (label: PriceCellKey) => {
  const heading = screen.getByRole('rowheader', { name: cellText(label) })
  return within(heading.closest('tr') as HTMLElement)
    .getAllByRole('cell')
    .map((entry) => entry.textContent)
}
async function click(name: string | RegExp) {
  await act(async () => {
    fireEvent.click(button(name))
  })
}
/** Answers the oldest look that still waits. */
async function news(reply: object) {
  await act(async () => office.looks.shift()?.(reply))
}
async function start() {
  const page = render(<QuoteGuidance source={source} />)
  await click(guideText('start'))
  return page
}
async function choose(id = erp.id, month = '2026-12') {
  await click(cellText('list'))
  fireEvent.change(screen.getByLabelText(cellText('month')), { target: { value: month } })
  fireEvent.change(screen.getByLabelText(cellText('window')), { target: { value: id } })
}
async function search() {
  const page = await start()
  await choose()
  await click(cellText('find'))
  return page
}

describe('finding the price field in another app', () => {
  beforeEach(async () => {
    office = {
      commands: [],
      answer: {
        start: { state: 'active', ...running() },
        status: { state: 'active', ...running() },
        refresh: { state: 'active', ...running() },
        windows: { state: 'windows', ...running(), windows: [untitled, erp] },
        find: searching(0, null),
        pick: searching(3, outlined),
        stop: { state: 'ended' },
      },
      looks: [],
    }
    invoke.mockReset().mockImplementation(async (_, { request: { command } }) => {
      office.commands.push(command)
      const reply =
        command.action === 'look'
          ? await new Promise((resolve) => office.looks.push(resolve))
          : office.answer[command.action]
      return { outcome: 'guidance', session: reply }
    })
    source.clear.mockReset()
    await i18n.changeLanguage('en')
  })
  afterEach(() => {
    vi.useRealTimers()
  })

  it('asks for nothing until the user wants the list, and chooses nothing for them', async () => {
    await start()
    expect(actions()).toEqual(['start'])
    expect(screen.queryByRole('combobox')).toBeNull()
    expect(screen.getByText(cellText('scope'))).toBeVisible()
    await click(cellText('list'))
    expect(screen.getByLabelText(cellText('month'))).toHaveValue('')
    const list = screen.getByLabelText(cellText('window'))
    expect(list).toHaveDisplayValue(cellText('choose'))
    const names = within(list).getAllByRole('option')
    expect(names.map((name) => name.textContent)).toEqual([
      'Choose a window',
      'Browser (window 1)',
      'Purchasing (Browser)',
    ])
    expect(button(cellText('find'))).toBeDisabled()
    expect(button(cellText('find'))).toHaveAccessibleDescription(cellText('scope'))
    expect(actions()).toEqual(['start', 'windows'])
  })

  it.each([
    ['', '2026-12'],
    [erp.id, ''],
  ])('needs a window and a month (%s, %s)', async (id, month) => {
    await start()
    await choose(id, month)
    expect(button(cellText('find'))).toBeDisabled()
  })

  it('compares the quote with the field and says where it is', async () => {
    await search()
    expect(office.commands.slice(2)).toEqual([
      { action: 'find', session_id: session, window: 'erp', month: { year: 2026, month: 12 } },
      { action: 'look', session_id: session, seen: 0 },
    ])
    expect(status()).toHaveTextContent(cellText('reading'))
    expect(screen.queryByRole('table')).toBeNull()
    await news(searching(1, { ...outlined, outline: 'off', target: null }))
    expect(status()).toHaveTextContent(cellText('point'))
    expect(row('item')).toEqual(['B-208', '–'])
    await news(searching(2, outlined))
    expect(status()).toHaveTextContent(cellText('on'))
    expect(row('item')).toEqual(['B-208', 'B-208'])
    expect(row('price')).toEqual(['14,800 KRW/EA', '15,200, 400 more than the quote'])
    expect(row('place')).toEqual(['Quote!H18', 'Row 5: December 2026 › Confirmed price'])
    expect(office.commands.at(-1)).toEqual({ action: 'look', session_id: session, seen: 2 })
  })

  it.each([
    [{ kind: 'empty' }, 'Empty'],
    [{ kind: 'same' }, '14,800, the same as the quote'],
    [{ kind: 'other', price: 14_000 }, '14,000, 800 less than the quote'],
    [{ kind: 'not_a_number' }, 'Not a whole number'],
  ])('puts the difference into words %#', async (now, words) => {
    await search()
    await news(searching(1, { ...outlined, target: cell(4, now) }))
    expect(row('price')[1]).toBe(words)
  })

  it.each(['waiting', 'failed'] as const)('says when the outline is not on the screen (%s)', async (outline) => {
    await search()
    await news(searching(1, { ...outlined, outline }))
    expect(status()).toHaveTextContent(cellText(outline))
  })

  it.each(['en', 'ko', 'ja', 'es', 'zh-CN'])('gives the reason in the language of the app (%s)', async (language) => {
    await i18n.changeLanguage(language)
    await search()
    await news(searching(1, { ...nothing, reason: 'other_month' }))
    expect(status()).toHaveTextContent(cellText('other_month'))
    await news(searching(2, nothing))
    expect(status()).toHaveTextContent(cellText('between'))
    expect(status().textContent).not.toMatch(/priceCell|between/)
  })

  it('lets the keyboard choose one of several fields', async () => {
    const user = userEvent.setup()
    await search()
    const candidates = [cell(4), cell(6, { kind: 'same' })]
    await news(searching(1, { ...nothing, reason: 'several_rows', candidates }))
    const list = screen.getByRole('list', { name: cellText('matches') })
    const fields = within(list).getAllByRole('button')
    expect(fields.map((field) => field.textContent)).toEqual([
      'Row 5: December 2026 › Confirmed price · Empty',
      'Row 7: December 2026 › Confirmed price · 14,800, the same as the quote',
    ])
    for (const field of fields) expect(field).toHaveAttribute('aria-pressed', 'false')
    office.answer.pick = searching(2, { ...outlined, target: candidates[1], candidates })
    fields[0].focus()
    await user.tab()
    await user.keyboard('[Enter]')
    const { spot } = candidates[1]
    expect(office.commands.at(-1)).toEqual({ action: 'pick', session_id: session, scene: 1, spot })
    expect(fields[1]).toHaveAttribute('aria-pressed', 'true')
    expect(fields[0]).toHaveAttribute('aria-pressed', 'false')
    expect(fields[1]).toHaveFocus()
    // The look that was already waiting brings an older answer.
    await news(searching(1, { ...nothing, reason: 'several_rows', candidates }))
    expect(fields[1]).toHaveAttribute('aria-pressed', 'true')
  })

  it('names the table when several have a matching field', async () => {
    await search()
    await news(searching(1, { ...nothing, candidates: [cell(4), cell(4, undefined, 2)] }))
    const names = screen.getAllByRole('button', { name: /Confirmed price/ }).map((field) => field.textContent)
    expect(names[0]).toMatch(/^Table 1, row 5:/)
    expect(names[1]).toMatch(/^Table 3, row 5:/)
  })

  it('lets the user work in the other window while the native side watches', async () => {
    vi.useFakeTimers()
    await search()
    expect(screen.getByText(cellText('limits'))).toBeVisible()
    fireEvent.blur(window)
    vi.spyOn(document, 'hidden', 'get').mockReturnValue(true)
    fireEvent(document, new Event('visibilitychange'))
    expect(source.clear).not.toHaveBeenCalled()
    // Looks tell how much time is left, so nothing else asks for it.
    await act(() => vi.advanceTimersByTimeAsync(5000))
    expect(actions()).not.toContain('status')
    await news(searching(1, outlined, 12_000))
    expect(screen.getByRole('timer')).toHaveTextContent('12')
    // Pointing at the field in the other window starts the idle time again.
    await act(() => vi.advanceTimersByTimeAsync(11_000))
    await news(searching(2, outlined, 60_000))
    await act(() => vi.advanceTimersByTimeAsync(59_999))
    expect(source.clear).not.toHaveBeenCalled()
    await act(() => vi.advanceTimersByTimeAsync(1))
    expect(source.clear).toHaveBeenCalledWith('ended')
  })

  it('already lets the user go while both files are checked', async () => {
    await start()
    await choose()
    let answer!: (reply: object) => void
    office.answer.find = new Promise((resolve) => {
      answer = resolve
    })
    await click(cellText('find'))
    expect(status()).toHaveTextContent(cellText('finding'))
    expect(button(cellText('find'))).toBeDisabled()
    fireEvent.blur(window)
    expect(source.clear).not.toHaveBeenCalled()
    await act(async () => answer(searching(0, null)))
    expect(status()).toHaveTextContent(cellText('reading'))
  })

  it('waits for a recheck of the price before it looks for a window', async () => {
    await start()
    await choose()
    office.answer.refresh = new Promise(() => {})
    await click(guideText('refresh'))
    expect(button(cellText('listAgain'))).toBeDisabled()
    expect(button(cellText('find'))).toBeDisabled()
    expect(screen.getByLabelText(cellText('window'))).toBeDisabled()
    expect(screen.getByLabelText(cellText('month'))).toBeDisabled()
  })

  it('ends as before when the user leaves without a search', async () => {
    await start()
    await choose()
    fireEvent.blur(window)
    expect(source.clear).toHaveBeenCalledWith('ended')
    expect(actions().at(-1)).toBe('stop')
  })

  it.each(['pagehide', 'Escape', 'stop'])('can always be stopped during a search (%s)', async (way) => {
    await search()
    if (way === 'stop') await click(guideText('stop'))
    else if (way === 'Escape') fireEvent.keyDown(window, { key: way })
    else fireEvent(window, new Event(way))
    expect(source.clear).toHaveBeenCalledWith('ended')
    expect(actions().filter((action) => action === 'stop')).toHaveLength(1)
  })

  it.each([
    [{ state: 'blocked' }, 'blocked'],
    [{ state: 'changed' }, 'changed'],
    [{ state: 'ended' }, 'ended'],
    [{ state: 'searching', ...running() }, 'unavailable'],
  ])('ends with the reason of a look %#', async (reply, reason) => {
    await search()
    await news(reply)
    expect(source.clear).toHaveBeenCalledWith(reason)
  })

  it.each([
    ['refused', 'refused'],
    ['unsupported', 'unsupported'],
  ] as const)('stays with the quote when no window can be read (%s)', async (state, note) => {
    vi.useFakeTimers()
    office.answer.windows = { state }
    await start()
    await click(cellText('list'))
    expect(screen.getByRole('alert')).toHaveTextContent(cellText(note))
    expect(screen.queryByRole('button', { name: cellText('list') })).toEqual(
      state === 'refused' ? button(cellText('list')) : null,
    )
    expect(screen.getByText(guideText('limits'))).toBeVisible()
    await act(() => vi.advanceTimersByTimeAsync(1000))
    expect(actions().at(-1)).toBe('status')
    expect(source.clear).not.toHaveBeenCalled()
  })

  it('says that there is no other window', async () => {
    office.answer.windows = { state: 'windows', ...running(), windows: [] }
    await start()
    await click(cellText('list'))
    expect(screen.getByRole('alert')).toHaveTextContent(cellText('none'))
    expect(screen.queryByRole('combobox')).toBeNull()
  })

  it('goes back to the rules for one window when the chosen one is refused', async () => {
    office.answer.find = { state: 'refused' }
    await search()
    expect(screen.getByRole('alert')).toHaveTextContent(cellText('refused'))
    expect(status()).toBeEmptyDOMElement()
    expect(screen.getByText(guideText('limits'))).toBeVisible()
    fireEvent.blur(window)
    expect(source.clear).toHaveBeenCalledWith('ended')
  })

  it('keeps the running search when another window is refused, and follows a new one from the start', async () => {
    await search()
    await news(searching(7, outlined))
    office.answer.find = { state: 'refused' }
    await click(cellText('listAgain'))
    expect(screen.getByLabelText(cellText('window'))).toHaveDisplayValue(cellText('choose'))
    expect(button(cellText('find'))).toBeDisabled()
    fireEvent.change(screen.getByLabelText(cellText('window')), { target: { value: untitled.id } })
    await click(cellText('find'))
    expect(status()).toHaveTextContent(cellText('on'))
    fireEvent.blur(window)
    expect(source.clear).not.toHaveBeenCalled()
    await news(searching(8, nothing))
    expect(status()).toHaveTextContent(cellText('between'))

    office.answer.find = searching(0, null)
    await click(cellText('find'))
    expect(status()).toHaveTextContent(cellText('reading'))
    expect(office.commands.at(-1)).toEqual({ action: 'look', session_id: session, seen: 0 })
    expect(office.looks).toHaveLength(2)
    // The look of the old search ends without a trace.
    await news(searching(9, outlined))
    expect(status()).toHaveTextContent(cellText('reading'))
    await news(searching(1, { ...nothing, reason: 'no_table' }))
    expect(status()).toHaveTextContent(cellText('no_table'))
  })

  it('stops looking when the page goes away', async () => {
    const page = await search()
    page.unmount()
    const before = office.commands.length
    await news(searching(1, outlined))
    expect(office.commands).toHaveLength(before)
    expect(actions().at(-1)).toBe('stop')
  })
})
