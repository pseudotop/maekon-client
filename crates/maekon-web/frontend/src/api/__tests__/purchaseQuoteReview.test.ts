import { beforeEach, describe, expect, it, vi } from 'vitest'
import { reviewPurchaseQuote, verifyUnitPrice } from '../purchaseQuoteReview'

const native = vi.hoisted(() => vi.fn())
vi.mock('@tauri-apps/api/core', () => ({ invoke: native }))

const attempt = '045b4613-2806-4562-a833-9644aa990421'
const source = 'f88f4970-abd5-43ca-970b-c0f2894e641b'

describe('purchase quote review IPC', () => {
  beforeEach(() => {
    native.mockReset()
  })

  it.each(['select', 'cancel'] as const)('sends only the action and attempt ID for %s', async (action) => {
    native.mockResolvedValue({ outcome: 'cancelled' })
    await expect(reviewPurchaseQuote(action, attempt)).resolves.toEqual({ outcome: 'cancelled' })
    expect(native).toHaveBeenCalledWith('review_purchase_quote', { request: { action, attempt_id: attempt } })
  })

  it('preserves a native failure code and a superseded acknowledgement', async () => {
    native.mockResolvedValueOnce({ outcome: 'unverified', reason: 'arithmetic_mismatch' })
    await expect(reviewPurchaseQuote('select', attempt)).resolves.toEqual({
      outcome: 'unverified',
      reason: 'arithmetic_mismatch',
    })
    native.mockResolvedValueOnce({ outcome: 'superseded' })
    await expect(reviewPurchaseQuote('cancel', attempt)).resolves.toEqual({ outcome: 'superseded' })
  })

  it.each([
    null,
    {},
    { outcome: 'reviewed', review: { case_id: 'private-case' } },
    { outcome: 'unverified', reason: '/private.xlsx' },
  ])('returns a value-free receipt for an invalid reply', async (reply) => {
    native.mockResolvedValue(reply)
    await expect(reviewPurchaseQuote('select', attempt)).resolves.toEqual({
      outcome: 'unverified',
      reason: 'invalid_response',
    })
  })

  it('does not expose native transport diagnostics', async () => {
    native.mockRejectedValue(new Error('/private.xlsx'))
    await expect(reviewPurchaseQuote('select', attempt)).resolves.toEqual({
      outcome: 'unverified',
      reason: 'bridge_unavailable',
    })
  })

  it('only sends the native attempt plus a row index or an opaque reference', async () => {
    native.mockResolvedValue({ outcome: 'price_ready', source_id: source, row_index: 1 })
    await expect(verifyUnitPrice(attempt, 1)).resolves.toEqual({ sourceId: source })
    await expect(verifyUnitPrice(attempt, 1, source)).resolves.toEqual({ sourceId: source })
    expect(native.mock.calls).toEqual([
      ['review_purchase_quote', { request: { action: 'choose_price', attempt_id: attempt, row_index: 1 } }],
      ['review_purchase_quote', { request: { action: 'recheck_price', attempt_id: attempt, source_id: source } }],
    ])
  })

  it('rejects an invalid index, unrelated source, superseded attempt or transport failure', async () => {
    for (const row of [-1, 0.5, Number.MAX_SAFE_INTEGER, Number.NaN]) {
      await expect(verifyUnitPrice(attempt, row)).resolves.toBeNull()
    }
    await expect(verifyUnitPrice(attempt, 0, 'not-an-id')).resolves.toBeNull()
    expect(native).not.toHaveBeenCalled()
    native
      .mockResolvedValueOnce({ outcome: 'price_ready', source_id: source, row_index: 1 })
      .mockResolvedValueOnce({ outcome: 'price_ready', source_id: attempt, row_index: 0 })
      .mockResolvedValueOnce({ outcome: 'price_ready', source_id: 'bad value', row_index: 0 })
      .mockResolvedValueOnce({ outcome: 'superseded' })
      .mockResolvedValueOnce({ outcome: 'unverified', reason: 'saved_copy_changed' })
      .mockRejectedValueOnce(new Error('sensitive path'))
    for (let i = 0; i < 4; i++) await expect(verifyUnitPrice(attempt, 0, source)).resolves.toBeNull()
    await expect(verifyUnitPrice(attempt, 0, source)).resolves.toBe('changed')
    await expect(verifyUnitPrice(attempt, 0, source)).resolves.toBeNull()
  })
})
