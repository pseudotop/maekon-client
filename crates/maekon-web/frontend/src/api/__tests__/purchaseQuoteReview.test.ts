import { beforeEach, describe, expect, it, vi } from 'vitest'
import { reviewPurchaseQuote } from '../purchaseQuoteReview'

const native = vi.hoisted(() => vi.fn())
vi.mock('@tauri-apps/api/core', () => ({ invoke: native }))

const attempt = '045b4613-2806-4562-a833-9644aa990421'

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
})
