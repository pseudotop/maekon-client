import { act, fireEvent, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { renderWithProviders } from '../../../__tests__/helpers/render-helpers'
import CommandPalette from '../../../components/shell/CommandPalette'
import i18n from '../../../i18n'
import { routeTree } from '../../../routes/route-tree'
import PurchaseQuoteReviewPage from '../PurchaseQuoteReviewPage'

const native = vi.hoisted(() => vi.fn())
vi.mock('@tauri-apps/api/core', () => ({
  invoke: (command: string, args: unknown) =>
    command === 'review_purchase_quote' ? native(command, args) : Promise.resolve(undefined),
}))

function reviewed(revision: 'R1' | 'R2') {
  const matched = revision === 'R2'
  const source = (sheet: string, row: number) => ({
    sheet,
    code: `A${row}`,
    quantity: `C${row}`,
    unit: `D${row}`,
    unit_price: `E${row}`,
    amount: `F${row}`,
  })
  return {
    outcome: 'reviewed',
    review: {
      case_id: 'QC-001',
      request_revision: 'REQ-1',
      quote_revision: revision,
      request_sha256: 'a'.repeat(64),
      quote_sha256: 'b'.repeat(64),
      currency: 'KRW',
      lines: [
        {
          item_code: 'QC-JIG-A',
          quantity: 12,
          unit: 'EA',
          unit_price: 12500,
          amount: 150000,
          request_source: source('구매품의', 8),
          quote_source: source('견적', 5),
        },
        {
          item_code: 'QC-PAD-B',
          quantity: 3,
          unit: 'BOX',
          unit_price: 40000,
          amount: 120000,
          request_source: source('구매품의', 9),
          quote_source: source('견적', 6),
        },
      ],
      subtotal: 270000,
      tax: 27000,
      total: 297000,
      request_total: 297000,
      request_total_source: { sheet: '구매품의', cell: 'F13' },
      claimed_total: matched ? 297000 : 287000,
      claimed_total_source: { sheet: '견적', cell: 'F11' },
      difference: matched ? 0 : -10000,
      status: matched ? 'match' : 'mismatch',
    },
  }
}

function renderPage() {
  return renderWithProviders(<PurchaseQuoteReviewPage />)
}
function selectionButton() {
  return screen.getAllByRole('button')[0]
}
async function expectResult(title: string) {
  await waitFor(() => expect(screen.getByRole('heading', { level: 2 })).toHaveTextContent(title))
}
function select() {
  fireEvent.click(selectionButton())
}
function agree() {
  fireEvent.click(screen.getByRole('checkbox'))
}
function deferred<T>() {
  let resolve!: (value: T) => void
  const promise = new Promise<T>((settle) => {
    resolve = settle
  })
  return { promise, resolve }
}

describe('local purchase-quote review', () => {
  beforeEach(async () => {
    native.mockReset()
    vi.stubGlobal('isTauri', true)
    await i18n.changeLanguage('en')
  })
  afterEach(() => vi.unstubAllGlobals())

  it('is a named command-palette destination and cannot start before consent or in a plain browser', () => {
    const route = routeTree.find((r) => r.path === '/purchase-quote-review')
    expect(route?.labelKey).toBe('nav.purchaseQuoteReview')
    expect(route?.icon).toBeDefined()
    vi.stubGlobal('isTauri', false)
    renderPage()
    expect(selectionButton()).toBeDisabled()
    expect(native).not.toHaveBeenCalled()
  })

  it('shows a recoverable empty selection without inferring why the native picker returned no files', async () => {
    native.mockResolvedValue({ outcome: 'cancelled' })
    renderPage()
    agree()
    select()
    await waitFor(() => expect(screen.getByRole('status')).toHaveTextContent('No files were selected'))
    expect(screen.queryByText('QC-001')).toBeNull()
    expect(selectionButton()).toBeEnabled()
  })

  it('finds the new page in the real command palette', async () => {
    const user = userEvent.setup()
    renderWithProviders(<CommandPalette isOpen onClose={() => {}} onToggleSidebar={() => {}} />)
    await user.type(screen.getByRole('combobox'), 'Review purchase quote')
    const results = screen.getAllByRole('option')
    expect(results).toHaveLength(1)
    expect(results[0]).toHaveTextContent('Review purchase quote')
  })

  it('supports keyboard consent, selection and clearing', async () => {
    const user = userEvent.setup()
    native.mockResolvedValue(reviewed('R2'))
    renderPage()
    await user.tab()
    expect(screen.getByRole('checkbox')).toHaveFocus()
    await user.keyboard('[Space]')
    await user.tab()
    expect(selectionButton()).toHaveAccessibleName('Select purchase request and quote')
    expect(selectionButton()).toHaveFocus()
    await user.keyboard('[Enter]')
    await expectResult('Claimed total matches')
    await user.tab()
    const clear = screen.getAllByRole('button')[1]
    expect(clear).toHaveAccessibleName('Clear review')
    expect(clear).toHaveFocus()
    await user.keyboard('[Enter]')
    expect(screen.queryByText('QC-001')).toBeNull()
  })

  it.each([
    'R1',
    'R2',
  ] as const)('presents the native %s comparison with both independently located cells', async (rev) => {
    native.mockResolvedValue(reviewed(rev))
    renderPage()
    expect(selectionButton()).toBeDisabled()
    agree()
    select()
    await expectResult(rev === 'R1' ? 'Claimed total differs' : 'Claimed total matches')
    const table = screen.getByRole('table')
    expect(within(table).getByText('구매품의!C8')).toBeVisible()
    expect(within(table).getByText('견적!C5')).toBeVisible()
    expect(screen.getByText('견적!F11')).toBeVisible()
    expect(screen.getByText('구매품의!F13')).toBeVisible()
    expect(screen.getByText('a'.repeat(64))).toBeVisible()
    expect(screen.getByText('b'.repeat(64))).toBeVisible()
    expect(screen.getByText(rev)).toBeVisible()
    if (rev === 'R1') expect(screen.getByText(/-10,000/)).toBeVisible()
    agree()
    expect(screen.queryByText('QC-001')).toBeNull()
  })

  it.each(['en', 'ko', 'es', 'ja', 'zh-CN'])('has translated controls and recovery messages for %s', async (locale) => {
    await i18n.loadLanguages(locale)
    const original = i18n.getResource('en', 'translation', 'purchaseQuoteReview')
    const local = i18n.getResource(locale, 'translation', 'purchaseQuoteReview')
    expect(Object.keys(local).sort()).toEqual(Object.keys(original).sort())
    expect(Object.keys(local.errors).sort()).toEqual(Object.keys(original.errors).sort())
    for (const value of [
      ...Object.values(local).filter((v) => typeof v === 'string'),
      ...Object.values(local.errors),
    ]) {
      expect(value).toEqual(expect.stringMatching(/\S/u))
    }
  })

  it('does not expose native error details and focuses the recoverable error', async () => {
    native.mockRejectedValueOnce(new Error('sensitive-test-path.xlsx'))
    renderPage()
    agree()
    select()
    expect(await screen.findByRole('alert')).toHaveFocus()
    expect(screen.queryByText(/sensitive-test-path/)).toBeNull()
  })

  it('replaces an outstanding picker, dismisses its late result and clears data on cancellation', async () => {
    const first = deferred<unknown>(),
      second = deferred<unknown>()
    let count = 0
    native.mockImplementation((_cmd, { request }) =>
      request.action === 'cancel'
        ? Promise.resolve({ outcome: 'cancelled' })
        : ++count === 1
          ? first.promise
          : second.promise,
    )
    renderPage()
    agree()
    select()
    await waitFor(() => expect(native).toHaveBeenCalledTimes(1))
    expect(screen.queryByRole('alert')).toBeNull()
    select()
    await waitFor(() => expect(native).toHaveBeenCalledTimes(3))
    const calls = native.mock.calls.map(([, args]) => args.request)
    expect(calls[1]).toEqual({ action: 'cancel', attempt_id: calls[0].attempt_id })
    expect(calls[2].attempt_id).not.toBe(calls[0].attempt_id)
    await act(() => first.resolve(reviewed('R1')))
    expect(screen.queryByText('QC-001')).toBeNull()
    const cancel = screen.getAllByRole('button')[1]
    expect(cancel).toHaveAccessibleName('Cancel review')
    fireEvent.click(cancel)
    await waitFor(() => expect(native).toHaveBeenCalledTimes(4))
    await act(() => second.resolve(reviewed('R2')))
    expect(screen.queryByText('QC-001')).toBeNull()
  })

  it('cancels the pending native attempt when leaving the page', async () => {
    const pending = deferred<unknown>()
    native.mockImplementation((_cmd, { request }) =>
      request.action === 'cancel' ? Promise.resolve({ outcome: 'cancelled' }) : pending.promise,
    )
    const page = renderPage()
    agree()
    select()
    await waitFor(() => expect(native).toHaveBeenCalledOnce())
    page.unmount()
    await waitFor(() => expect(native).toHaveBeenCalledTimes(2))
    expect(native.mock.calls[1][1].request).toEqual({ ...native.mock.calls[0][1].request, action: 'cancel' })
    await act(() => pending.resolve(reviewed('R2')))
  })

  it.each([
    [
      'zero quantity',
      (r: ReturnType<typeof reviewed>) => {
        r.review.lines[0].quantity = 0
      },
    ],
    [
      'out-of-sheet cell',
      (r: ReturnType<typeof reviewed>) => {
        r.review.claimed_total_source.cell = 'XFE1048577'
      },
    ],
    [
      'inconsistent verdict',
      (r: ReturnType<typeof reviewed>) => {
        r.review.status = 'mismatch'
      },
    ],
    [
      'missing hash',
      (r: ReturnType<typeof reviewed>) => {
        r.review.quote_sha256 = 'f'
      },
    ],
  ] as const)('suppresses private values after a malformed %s', async (_name, breakReceipt) => {
    const result = reviewed('R2')
    breakReceipt(result)
    native.mockResolvedValue(result)
    renderPage()
    agree()
    select()
    expect(await screen.findByRole('alert')).toHaveFocus()
    expect(screen.queryByText('QC-001')).toBeNull()
    expect(screen.queryByRole('table')).toBeNull()
  })

  it('never restores old data after withdrawal and a new consent', async () => {
    const late = deferred<unknown>()
    native
      .mockImplementationOnce(() => late.promise)
      .mockResolvedValueOnce({ outcome: 'cancelled' })
      .mockResolvedValueOnce(reviewed('R2'))
    renderPage()
    agree()
    select()
    await waitFor(() => expect(native).toHaveBeenCalledOnce())
    agree()
    agree()
    select()
    await expectResult('Claimed total matches')
    await act(() => late.resolve(reviewed('R1')))
    expect(screen.queryByText('R1')).toBeNull()
    expect(screen.getByText('R2')).toBeVisible()
  })

  it('removes the old result before a malformed receipt and allows a fresh selection', async () => {
    const malformed = reviewed('R2')
    malformed.review.lines[0].quantity = Number.MAX_SAFE_INTEGER + 1
    native.mockResolvedValueOnce(reviewed('R1')).mockResolvedValueOnce(malformed).mockResolvedValueOnce(reviewed('R2'))
    renderPage()
    agree()
    select()
    await expectResult('Claimed total differs')
    select()
    await screen.findByRole('alert')
    expect(screen.queryByText('QC-001')).toBeNull()
    select()
    await expectResult('Claimed total matches')
  })

  it('generates an RFC 4122 v4 attempt_id via getRandomValues when randomUUID is absent', async () => {
    const getRandomValues = vi.fn((target: Uint8Array) => {
      for (let i = 0; i < target.length; i++) target[i] = i * 17
      return target
    })
    vi.stubGlobal('crypto', { getRandomValues })
    native.mockResolvedValueOnce(reviewed('R2'))
    renderPage()
    agree()
    select()
    await expectResult('Claimed total matches')
    expect(getRandomValues).toHaveBeenCalledOnce()
    const attemptId = native.mock.calls[0][1].request.attempt_id
    expect(attemptId).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/)
  })

  it('reports bridge_unavailable without invoking native when no Web Crypto source exists', async () => {
    vi.stubGlobal('crypto', {})
    renderPage()
    agree()
    select()
    expect(await screen.findByRole('alert')).toHaveFocus()
    expect(native).not.toHaveBeenCalled()
  })
})
