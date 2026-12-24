import { invoke } from '@tauri-apps/api/core'

/** The native picker owns the files. The WebView never supplies a price, path or digest. */
const nativeReasons = [
  'unreadable',
  'too_large',
  'unsupported_format',
  'unsupported_currency',
  'unsupported_unit',
  'missing_evidence',
  'ambiguous_evidence',
  'untrusted_formula',
  'invalid_number',
  'overflow',
  'case_mismatch',
  'item_mismatch',
  'invalid_request',
  'arithmetic_mismatch',
] as const

export type ReviewFailure = (typeof nativeReasons)[number] | 'invalid_response' | 'bridge_unavailable'
export type FieldSources = {
  sheet: string
  code: string
  quantity: string
  unit: string
  unit_price: string
  amount: string
}
export type TotalSource = { sheet: string; cell: string }
export type QuoteLine = {
  item_code: string
  quantity: number
  unit: 'EA' | 'BOX'
  unit_price: number
  amount: number
  request_source: FieldSources
  quote_source: FieldSources
}
export interface QuoteReview {
  case_id: string
  request_revision: string
  quote_revision: string
  request_sha256: string
  quote_sha256: string
  currency: 'KRW'
  lines: QuoteLine[]
  subtotal: number
  tax: number
  total: number
  request_total: number
  request_total_source: TotalSource
  claimed_total: number
  claimed_total_source: TotalSource
  difference: number
  status: 'match' | 'mismatch'
}
export type QuoteOutcome =
  | { outcome: 'cancelled' }
  | { outcome: 'superseded' }
  | { outcome: 'unverified'; reason: ReviewFailure }
  | { outcome: 'reviewed'; review: QuoteReview; guidance?: { attemptId: string; durationMs: number } }

function record(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}
function text(value: unknown): value is string {
  return typeof value === 'string' && value.trim().length > 0
}
function natural(value: unknown): value is number {
  return typeof value === 'number' && Number.isSafeInteger(value) && value >= 0
}
function digest(value: unknown): value is string {
  return typeof value === 'string' && /^[a-f0-9]{64}$/.test(value)
}
function cell(value: unknown): value is string {
  if (typeof value !== 'string') return false
  const parts = /^([A-Z]{1,3})([1-9][0-9]{0,6})$/.exec(value)
  return parts !== null && (parts[1].length < 3 || parts[1] <= 'XFD') && Number(parts[2]) <= 1048576
}
function totalSource(value: unknown): value is TotalSource {
  return record(value) && text(value.sheet) && cell(value.cell)
}
function fieldSources(value: unknown): value is FieldSources {
  return (
    record(value) &&
    text(value.sheet) &&
    ['code', 'quantity', 'unit', 'unit_price', 'amount'].every((key) => cell(value[key]))
  )
}
function line(value: unknown): value is QuoteLine {
  return (
    record(value) &&
    text(value.item_code) &&
    (value.unit === 'EA' || value.unit === 'BOX') &&
    natural(value.quantity) &&
    value.quantity > 0 &&
    natural(value.unit_price) &&
    natural(value.amount) &&
    fieldSources(value.request_source) &&
    fieldSources(value.quote_source)
  )
}
function reviewed(value: unknown): value is QuoteReview {
  if (
    !record(value) ||
    !text(value.case_id) ||
    !text(value.request_revision) ||
    !text(value.quote_revision) ||
    !digest(value.request_sha256) ||
    !digest(value.quote_sha256) ||
    value.currency !== 'KRW' ||
    !Array.isArray(value.lines) ||
    !value.lines.length ||
    !value.lines.every(line) ||
    !natural(value.subtotal) ||
    !natural(value.tax) ||
    !natural(value.total) ||
    !natural(value.request_total) ||
    !natural(value.claimed_total) ||
    !totalSource(value.request_total_source) ||
    !totalSource(value.claimed_total_source)
  )
    return false
  return (
    value.difference === value.claimed_total - value.total &&
    value.status === (value.difference === 0 ? 'match' : 'mismatch')
  )
}

export async function reviewPurchaseQuote(
  action: 'select' | 'select_for_guidance' | 'cancel',
  attemptId: string,
): Promise<QuoteOutcome> {
  let response: unknown
  try {
    response = await invoke<unknown>('review_purchase_quote', { request: { action, attempt_id: attemptId } })
  } catch {
    return { outcome: 'unverified', reason: 'bridge_unavailable' }
  }
  if (record(response)) {
    if (response.outcome === 'cancelled' || response.outcome === 'superseded') return { outcome: response.outcome }
    if (response.outcome === 'unverified') {
      const reason = nativeReasons.find((nativeReason) => nativeReason === response.reason)
      if (reason) return { outcome: 'unverified', reason }
    }
    if (action !== 'cancel' && response.outcome === 'reviewed' && reviewed(response.review)) {
      if (action === 'select_for_guidance' && response.review.status === 'match') {
        const durationMs = response.guidance_ms
        if (!natural(durationMs) || durationMs === 0 || durationMs > 300_000) {
          return { outcome: 'unverified', reason: 'invalid_response' }
        }
        return { outcome: 'reviewed', review: response.review, guidance: { attemptId, durationMs } }
      }
      return { outcome: 'reviewed', review: response.review }
    }
  }
  return { outcome: 'unverified', reason: 'invalid_response' }
}

const sourceIdPattern = /^[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$/i

/** A source ID identifies one native row. It never authorizes external input. */
export async function verifyUnitPrice(
  attemptId: string,
  rowIndex: number,
  sourceId?: string,
): Promise<{ sourceId: string } | 'changed' | null> {
  if (!natural(rowIndex) || rowIndex > 0xffff_ffff) return null
  if (sourceId !== undefined && !sourceIdPattern.test(sourceId)) return null
  const request = sourceId
    ? { action: 'recheck_price', attempt_id: attemptId, source_id: sourceId }
    : { action: 'choose_price', attempt_id: attemptId, row_index: rowIndex }
  try {
    const reply = await invoke<unknown>('review_purchase_quote', { request })
    if (record(reply) && reply.outcome === 'unverified' && reply.reason === 'saved_copy_changed') return 'changed'
    if (
      record(reply) &&
      reply.outcome === 'price_ready' &&
      reply.row_index === rowIndex &&
      text(reply.source_id) &&
      sourceIdPattern.test(reply.source_id) &&
      (sourceId === undefined || reply.source_id === sourceId)
    ) {
      return { sourceId: reply.source_id }
    }
  } catch {
    // A native error may contain sensitive file or workbook details.
    return null
  }
  return null
}
