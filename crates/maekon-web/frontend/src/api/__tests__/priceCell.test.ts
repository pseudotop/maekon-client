import { beforeEach, describe, expect, it, vi } from 'vitest'
import { priceCell } from '../priceCell'

const native = vi.hoisted(() => vi.fn())
vi.mock('@tauri-apps/api/core', () => ({ invoke: native }))

const session = '12000000-ffff-4343-8111-e5d1507001da'
const window = '45000000-ffff-4343-8111-e5d1507001da'
const running = { session_id: session, remaining_ms: 41_000 }
const spot = { table: 0, row: 4, column: 7 }
const field = { spot, item: 'B-208', headings: ['December 2026', 'Confirmed price'], now: { kind: 'empty' } }
const view = { scene: 3, outline: 'on', reason: null, target: field, candidates: [field] }
const look = { action: 'look', session_id: session, seen: 2 } as const

function answers(reply: unknown) {
  native.mockResolvedValue({ outcome: 'guidance', session: reply })
}
const searching = (shown: unknown) => ({ state: 'searching', ...running, seen: 3, view: shown })

describe('price cell IPC', () => {
  beforeEach(() => {
    native.mockReset()
  })

  it('names the session, a listed window, a month and a place, and nothing from the quote', async () => {
    const commands = [
      { action: 'windows', session_id: session },
      { action: 'find', session_id: session, window, month: { year: 2026, month: 12 } },
      look,
      { action: 'pick', session_id: session, scene: 3, spot },
    ] as const
    answers({ state: 'refused' })
    for (const command of commands) await expect(priceCell(command)).resolves.toEqual({ state: 'refused' })
    expect(native.mock.calls).toEqual(
      commands.map((command) => ['review_purchase_quote', { request: { action: 'guidance', command } }]),
    )
  })

  it('passes on the windows, the view and the time that is left', async () => {
    const windows = [{ id: window, app: 'Browser', title: '' }]
    for (const reply of [
      { state: 'windows', ...running, windows },
      searching(null),
      searching(view),
      searching({ ...view, outline: 'off', reason: 'other_month', target: null, candidates: [] }),
      { state: 'active', ...running },
    ]) {
      answers(reply)
      await expect(priceCell(look)).resolves.toEqual(reply)
    }
  })

  it('leaves out what nobody asked for', async () => {
    const extra = { area: { left: 1 }, text: 'private', document: 'https://erp.example/?token=1' }
    const noisy = { ...field, ...extra, spot: { ...spot, ...extra } }
    answers({ ...searching({ ...view, ...extra, target: noisy, candidates: [noisy] }), ...extra })
    await expect(priceCell(look)).resolves.toEqual(searching(view))
    answers({ state: 'windows', ...running, windows: [{ id: window, app: 'a', title: 't', native_id: 40 }] })
    await expect(priceCell(look)).resolves.toEqual({
      state: 'windows',
      ...running,
      windows: [{ id: window, app: 'a', title: 't' }],
    })
  })

  it('does not compare a number it cannot hold exactly', async () => {
    const now = (value: unknown) => searching({ ...view, target: { ...field, now: value } })
    for (const price of [0, 15_200, Number.MAX_SAFE_INTEGER]) {
      answers(now({ kind: 'other', price }))
      await expect(priceCell(look)).resolves.toEqual(now({ kind: 'other', price }))
    }
    for (const price of [Number.MAX_SAFE_INTEGER + 1, 1.5, -1, '15200', undefined]) {
      answers(now({ kind: 'other', price }))
      await expect(priceCell(look)).resolves.toEqual(now({ kind: 'not_a_number' }))
    }
  })

  it.each(['ended', 'changed', 'blocked', 'unsupported', 'unavailable'])('keeps the final state %s', async (state) => {
    answers({ state, private: 'detail' })
    await expect(priceCell(look)).resolves.toEqual({ state })
  })

  it.each([
    null,
    {},
    { state: 'searching' },
    { state: 'windows', ...running },
    { state: 'windows', ...running, windows: [{ id: window, app: 'a' }] },
    { state: 'windows', ...running, windows: [null] },
    { ...searching(view), session_id: window },
    { ...searching(view), remaining_ms: 0 },
    { ...searching(view), remaining_ms: 60_001 },
    { ...searching(view), seen: -1 },
    { ...searching(view), seen: undefined },
    searching(undefined),
    searching([]),
    searching({ ...view, scene: '3' }),
    searching({ ...view, outline: 'drawn' }),
    searching({ ...view, reason: 'because' }),
    searching({ ...view, reason: undefined }),
    searching({ ...view, target: undefined }),
    searching({ ...view, target: { ...field, spot: { table: 0, row: 4 } } }),
    searching({ ...view, target: { ...field, item: 208 } }),
    searching({ ...view, target: { ...field, now: { kind: 'guess' } } }),
    searching({ ...view, candidates: undefined }),
    searching({ ...view, candidates: [field, { ...field, headings: [1] }] }),
    { state: 'granted', ...running },
  ])('ends the guidance on an incomplete answer %#', async (reply) => {
    answers(reply)
    await expect(priceCell(look)).resolves.toEqual({ state: 'unavailable' })
  })

  it('does not expose native transport diagnostics', async () => {
    native.mockRejectedValue(new Error('C:/private.xlsx'))
    await expect(priceCell(look)).resolves.toEqual({ state: 'unavailable' })
  })
})
