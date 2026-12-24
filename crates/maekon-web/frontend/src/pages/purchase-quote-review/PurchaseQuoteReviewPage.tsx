import { type ReactNode, useCallback, useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import {
  type FieldSources,
  type QuoteOutcome,
  type QuoteReview,
  reviewPurchaseQuote,
  verifyUnitPrice,
} from '../../api/purchaseQuoteReview'
import { DRAFT_SIBLING_TABS, ResponsiveSubTabs } from '../../components/shell/ResponsiveSubTabs'
import { Alert, Button, Card, CardContent, Checkbox, TechnicalDetail } from '../../components/ui'
import { typography } from '../../styles/tokens'
import { cn } from '../../utils/cn'
import { isTauriRuntime } from '../../utils/platform'

type EndReason = 'ended' | 'changed' | 'blocked' | 'unavailable'
type ReviewState =
  | QuoteOutcome
  | { outcome: 'idle' | 'selecting' | 'cancelling' | 'source_ended' }
  | { outcome: 'source_error'; reason: Exclude<EndReason, 'ended'> | 'expired' }
/** The checked unit price, as the quote shows it. */
export interface QuotePrice {
  item: string
  amount: number
  currency: string
  unit: string
  cell: string
}
export interface QuoteGuidanceSource {
  attemptId: string
  sourceId: string
  price: QuotePrice
  clear: (reason?: EndReason) => void
}

interface PageProps {
  renderGuidance?: (source: QuoteGuidanceSource) => ReactNode
}

function ReviewResult({
  review,
  renderPriceAction,
}: {
  review: QuoteReview
  renderPriceAction?: (row: number) => ReactNode
}) {
  const { t, i18n } = useTranslation()
  const format = new Intl.NumberFormat(i18n.resolvedLanguage)
  const money = (value: number) => `${format.format(value)} ${review.currency}`
  const fields = [
    ['code', 'item_code'],
    ['quantity', 'quantity'],
    ['unit', 'unit'],
    ['unit_price', 'unit_price'],
    ['amount', 'amount'],
  ] as const
  const at = (source: FieldSources, field: keyof Omit<FieldSources, 'sheet'>) => `${source.sheet}!${source[field]}`
  const primaryFacts = [
    ['case', review.case_id],
    ['requestTotal', money(review.request_total)],
    ['subtotal', money(review.subtotal)],
    ['tax', money(review.tax)],
    ['total', money(review.total)],
    ['claimed', money(review.claimed_total)],
    ['difference', money(review.difference)],
  ] as const
  const technicalFacts = [
    ['requestRevision', review.request_revision],
    ['requestHash', review.request_sha256],
    ['quoteRevision', review.quote_revision],
    ['quoteHash', review.quote_sha256],
    ['requestTotalSource', `${review.request_total_source.sheet}!${review.request_total_source.cell}`],
    ['claimedSource', `${review.claimed_total_source.sheet}!${review.claimed_total_source.cell}`],
  ] as const
  return (
    <section aria-labelledby="quote-review-result" className="space-y-4">
      <h2 id="quote-review-result" className={typography.h2}>
        {t(`purchaseQuoteReview.${review.status}`)}
      </h2>
      <dl className="grid gap-3 sm:grid-cols-2" data-testid="quote-review-plain-facts">
        {primaryFacts.map(([label, value]) => (
          <div key={label}>
            <dt className={cn(typography.label, 'text-content-secondary')}>{t(`purchaseQuoteReview.${label}`)}</dt>
            <dd className="break-all">{value}</dd>
          </div>
        ))}
      </dl>
      <TechnicalDetail
        defaultOpen
        summary={t('luminaHubs.drafts.quoteTechnicalSummary', 'File hashes & cell coordinates')}
      >
        <dl className="grid gap-3 sm:grid-cols-2">
          {technicalFacts.map(([label, value]) => (
            <div key={label}>
              <dt className={cn(typography.label, 'text-content-secondary')}>{t(`purchaseQuoteReview.${label}`)}</dt>
              <dd className="break-all">{value}</dd>
            </div>
          ))}
        </dl>
      </TechnicalDetail>
      <div className="overflow-x-auto">
        <table className={cn(typography.body, 'w-full text-start')}>
          <caption className={cn(typography.h3, 'pb-2 text-start')}>{t('purchaseQuoteReview.evidence')}</caption>
          <thead>
            <tr>
              {['item', 'field', 'value', 'requestCell', 'quoteCell'].map((label) => (
                <th className="p-2 text-start" scope="col" key={label}>
                  {t(`purchaseQuoteReview.${label}`)}
                </th>
              ))}
            </tr>
          </thead>
          {review.lines.map((row, rowIndex) => (
            <tbody key={row.item_code}>
              {fields.map(([key, property], index) => (
                <tr key={key} className="border-muted border-t">
                  {index === 0 && (
                    <th scope="rowgroup" rowSpan={fields.length} className="p-2 text-start align-top">
                      {row.item_code}
                    </th>
                  )}
                  <th scope="row" className="p-2 text-start">
                    {t(`purchaseQuoteReview.${key}`)}
                  </th>
                  <td className="p-2">
                    {typeof row[property] === 'number' ? format.format(Number(row[property])) : row[property]}
                  </td>
                  <td className="p-2">{at(row.request_source, key)}</td>
                  <td className="p-2">
                    {at(row.quote_source, key)}
                    {key === 'unit_price' && renderPriceAction?.(rowIndex)}
                  </td>
                </tr>
              ))}
            </tbody>
          ))}
        </table>
      </div>
    </section>
  )
}

function GuidedReview({
  review,
  attemptId,
  durationMs,
  renderGuidance,
  isCurrent,
  finish,
}: PageProps & {
  review: QuoteReview
  attemptId: string
  durationMs: number
  isCurrent: (id: string) => boolean
  finish: (id: string, reason?: EndReason | 'expired') => void
}) {
  const { t, i18n } = useTranslation()
  const { t: sourceText } = useTranslation('quoteSource')
  const [checking, setChecking] = useState(false)
  const [choice, setChoice] = useState<{ index: number; source: QuoteGuidanceSource }>()
  const summary = useRef<HTMLElement>(null)

  useEffect(() => {
    const timer = setTimeout(() => finish(attemptId, 'expired'), durationMs)
    return () => clearTimeout(timer)
  }, [attemptId, durationMs, finish])

  useEffect(() => {
    if (choice) summary.current?.focus()
  }, [choice])

  async function choose(index: number) {
    if (checking || !isCurrent(attemptId)) return
    setChecking(true)
    const result = await verifyUnitPrice(attemptId, index, choice?.source.sourceId)
    if (!isCurrent(attemptId)) return
    setChecking(false)
    if (!result || result === 'changed') {
      finish(attemptId, result ?? 'unavailable')
      return
    }
    const { item_code, unit_price, unit, quote_source } = review.lines[index]
    const price = {
      item: item_code,
      amount: unit_price,
      currency: review.currency,
      unit,
      cell: `${quote_source.sheet}!${quote_source.unit_price}`,
    }
    const { sourceId } = result
    setChoice({ index, source: { attemptId, sourceId, price, clear: (reason) => finish(attemptId, reason) } })
  }

  const selected = choice && review.lines[choice.index]
  return (
    <>
      {checking && <p role="status">{sourceText('checking')}</p>}
      {selected && choice && (
        <section
          ref={summary}
          aria-labelledby="quote-source-heading"
          data-testid="quote-selected-source"
          tabIndex={-1}
          className="space-y-3"
        >
          <h2 id="quote-source-heading" className={typography.h2}>
            {sourceText('verified')}
          </h2>
          <div className={cn(typography.h3, 'break-all')}>
            {selected.item_code} · {new Intl.NumberFormat(i18n.resolvedLanguage).format(selected.unit_price)}{' '}
            {review.currency}/{selected.unit}
          </div>
          <p className={cn(typography.body, 'break-all')}>
            {t('purchaseQuoteReview.quoteRevision')} {review.quote_revision} · {selected.quote_source.sheet}!
            {selected.quote_source.unit_price}
          </p>
          <p className={cn(typography.caption, 'text-content-secondary')}>{sourceText('saved')}</p>
          {renderGuidance ? (
            renderGuidance(choice.source)
          ) : (
            <Button
              variant="secondary"
              data-testid="quote-recheck-source"
              disabled={checking}
              onClick={() => choose(choice.index)}
            >
              {sourceText('checkAgain')}
            </Button>
          )}
        </section>
      )}
      <ReviewResult
        review={review}
        renderPriceAction={(index) =>
          !choice && (
            <Button
              variant="secondary"
              size="sm"
              className="ms-2"
              data-testid="quote-choose-unit-price"
              disabled={checking}
              aria-label={sourceText('chooseItem', { item: review.lines[index].item_code })}
              onClick={() => choose(index)}
            >
              {sourceText('choose')}
            </Button>
          )
        }
      />
    </>
  )
}

function createAttemptId(): string | null {
  const api = globalThis.crypto
  if (typeof api?.randomUUID === 'function') return api.randomUUID()
  if (typeof api?.getRandomValues !== 'function') return null
  const bytes = api.getRandomValues(new Uint8Array(16))
  bytes[6] = (bytes[6] & 0x0f) | 0x40
  bytes[8] = (bytes[8] & 0x3f) | 0x80
  const hex = Array.from(bytes, (byte) => byte.toString(16).padStart(2, '0')).join('')
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`
}

export default function PurchaseQuoteReviewPage({ renderGuidance }: PageProps = {}) {
  const { t } = useTranslation()
  const { t: sourceText } = useTranslation('quoteSource')
  const [consent, setConsent] = useState(false)
  const [state, setState] = useState<ReviewState>({ outcome: 'idle' })
  const active = useRef<string | null>(null)
  const version = useRef(0)
  const feedback = useRef<HTMLDivElement>(null)
  const desktop = isTauriRuntime()
  const isCurrent = useCallback((id: string) => active.current === id, [])
  const finish = useCallback((id: string, reason?: EndReason | 'expired') => {
    if (active.current !== id) return
    active.current = null
    version.current++
    void reviewPurchaseQuote('cancel', id)
    if (!reason || reason === 'ended') setState({ outcome: reason ? 'source_ended' : 'idle' })
    else setState({ outcome: 'source_error', reason })
  }, [])

  useEffect(
    () => () => {
      version.current++
      if (active.current) void reviewPurchaseQuote('cancel', active.current)
      active.current = null
    },
    [],
  )

  useEffect(() => {
    if (state.outcome === 'unverified' || state.outcome === 'source_error') {
      feedback.current?.focus()
    }
  }, [state])

  function cancel() {
    const id = active.current
    if (id && state.outcome === 'reviewed') {
      finish(id)
      return
    }
    const epoch = ++version.current
    active.current = null
    if (!id) {
      setState({ outcome: 'idle' })
      return
    }
    setState({ outcome: 'cancelling' })
    void reviewPurchaseQuote('cancel', id).then((result) => {
      if (epoch === version.current) setState(result)
    })
  }
  async function select(action: 'select' | 'select_for_guidance') {
    if (!consent || !desktop) return
    const epoch = ++version.current
    const previous = active.current
    if (previous) void reviewPurchaseQuote('cancel', previous)
    const id = createAttemptId()
    if (!id) {
      active.current = null
      setState({ outcome: 'unverified', reason: 'bridge_unavailable' })
      return
    }
    active.current = id
    setState({ outcome: 'selecting' })
    const result = await reviewPurchaseQuote(action, id)
    if (epoch !== version.current) return
    if (result.outcome !== 'reviewed' || !result.guidance) {
      active.current = null
      if (action === 'select_for_guidance' && result.outcome === 'unverified') {
        void reviewPurchaseQuote('cancel', id)
      }
    }
    setState(result)
  }
  return (
    <div className="space-y-6">
      <header>
        <h1 className={typography.h1}>{t('nav.purchaseQuoteReview')}</h1>
        <p className={cn(typography.body, 'mt-2 text-content-secondary')}>{t('purchaseQuoteReview.description')}</p>
      </header>
      <ResponsiveSubTabs
        items={DRAFT_SIBLING_TABS}
        ariaLabelKey="luminaShell.hubs.automate.tabs.drafts"
        idBase="drafts"
      />
      <Card>
        <CardContent className="space-y-4">
          <p className={typography.body}>{t('purchaseQuoteReview.supported')}</p>
          <Checkbox
            label={t('purchaseQuoteReview.consent')}
            checked={consent}
            disabled={!desktop}
            onChange={(event) => {
              setConsent(event.target.checked)
              if (!event.target.checked) cancel()
            }}
          />
          <div className="flex flex-wrap gap-2">
            <Button disabled={!desktop || !consent} onClick={() => select('select')}>
              {t('purchaseQuoteReview.select')}
            </Button>
            {state.outcome === 'selecting' && (
              <Button variant="secondary" onClick={cancel}>
                {t('purchaseQuoteReview.cancel')}
              </Button>
            )}
            {state.outcome === 'reviewed' && (
              <Button variant="secondary" onClick={cancel}>
                {t('purchaseQuoteReview.clear')}
              </Button>
            )}
          </div>
          {desktop && !['selecting', 'cancelling', 'reviewed'].includes(state.outcome) && (
            <div className="space-y-2">
              <p id="quote-guidance-scope" className={cn(typography.caption, 'text-content-secondary')}>
                {sourceText('scope')}
              </p>
              <Button
                variant="secondary"
                aria-describedby="quote-guidance-scope"
                data-testid="quote-select-for-guidance"
                disabled={!consent}
                onClick={() => select('select_for_guidance')}
              >
                {sourceText('optIn')}
              </Button>
            </div>
          )}
        </CardContent>
      </Card>
      {!desktop && <Alert variant="info">{t('purchaseQuoteReview.desktop')}</Alert>}
      {state.outcome === 'unverified' ? (
        <Alert ref={feedback} tabIndex={-1} variant="error" title={t('purchaseQuoteReview.failed')}>
          {t(`purchaseQuoteReview.errors.${state.reason}`)} {t('purchaseQuoteReview.retry')}
        </Alert>
      ) : (
        <div role="status" aria-live="polite">
          {state.outcome === 'source_ended' && sourceText('ended')}
          {['selecting', 'cancelling', 'cancelled', 'superseded'].includes(state.outcome) &&
            t(`purchaseQuoteReview.${state.outcome}`)}
          {state.outcome === 'reviewed' && (
            <span className="sr-only">{t(`purchaseQuoteReview.${state.review.status}`)}</span>
          )}
        </div>
      )}
      {state.outcome === 'source_error' && (
        <Alert ref={feedback} tabIndex={-1} variant="error">
          {sourceText(state.reason)}
        </Alert>
      )}
      {state.outcome === 'reviewed' &&
        (state.guidance ? (
          <GuidedReview
            key={state.guidance.attemptId}
            review={state.review}
            {...state.guidance}
            isCurrent={isCurrent}
            finish={finish}
            renderGuidance={renderGuidance}
          />
        ) : (
          <ReviewResult review={state.review} />
        ))}
    </div>
  )
}
