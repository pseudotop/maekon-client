import { useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import {
  type FieldSources,
  type QuoteOutcome,
  type QuoteReview,
  reviewPurchaseQuote,
} from '../../api/purchaseQuoteReview'
import { Alert, Button, Card, CardContent, Checkbox } from '../../components/ui'
import { typography } from '../../styles/tokens'
import { cn } from '../../utils/cn'
import { isTauriRuntime } from '../../utils/platform'

type ReviewState = QuoteOutcome | { outcome: 'idle' | 'selecting' | 'cancelling' }

function ReviewResult({ review }: { review: QuoteReview }) {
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
  const facts = [
    ['case', review.case_id],
    ['requestRevision', review.request_revision],
    ['requestHash', review.request_sha256],
    ['quoteRevision', review.quote_revision],
    ['quoteHash', review.quote_sha256],
    ['requestTotal', money(review.request_total)],
    ['requestTotalSource', `${review.request_total_source.sheet}!${review.request_total_source.cell}`],
    ['subtotal', money(review.subtotal)],
    ['tax', money(review.tax)],
    ['total', money(review.total)],
    ['claimed', money(review.claimed_total)],
    ['claimedSource', `${review.claimed_total_source.sheet}!${review.claimed_total_source.cell}`],
    ['difference', money(review.difference)],
  ]
  return (
    <section aria-labelledby="quote-review-result" className="space-y-4">
      <h2 id="quote-review-result" className={typography.h2}>
        {t(`purchaseQuoteReview.${review.status}`)}
      </h2>
      <dl className="grid gap-3 sm:grid-cols-2">
        {facts.map(([label, value]) => (
          <div key={label}>
            <dt className={cn(typography.label, 'text-content-secondary')}>{t(`purchaseQuoteReview.${label}`)}</dt>
            <dd className="break-all">{value}</dd>
          </div>
        ))}
      </dl>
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
          {review.lines.map((row) => (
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
                  <td className="p-2">{at(row.quote_source, key)}</td>
                </tr>
              ))}
            </tbody>
          ))}
        </table>
      </div>
    </section>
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

export default function PurchaseQuoteReviewPage() {
  const { t } = useTranslation()
  const [consent, setConsent] = useState(false)
  const [state, setState] = useState<ReviewState>({ outcome: 'idle' })
  const active = useRef<string | null>(null)
  const version = useRef(0)
  const feedback = useRef<HTMLDivElement>(null)
  const desktop = isTauriRuntime()

  useEffect(
    () => () => {
      version.current++
      if (active.current) void reviewPurchaseQuote('cancel', active.current)
      active.current = null
    },
    [],
  )

  useEffect(() => {
    if (state.outcome === 'unverified') feedback.current?.focus()
  }, [state])

  function cancel() {
    const id = active.current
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
  async function select() {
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
    const result = await reviewPurchaseQuote('select', id)
    if (epoch !== version.current) return
    active.current = null
    setState(result)
  }
  return (
    <div className="space-y-6">
      <header>
        <h1 className={typography.h1}>{t('nav.purchaseQuoteReview')}</h1>
        <p className={cn(typography.body, 'mt-2 text-content-secondary')}>{t('purchaseQuoteReview.description')}</p>
      </header>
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
            <Button disabled={!desktop || !consent} onClick={select}>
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
        </CardContent>
      </Card>
      {!desktop && <Alert variant="info">{t('purchaseQuoteReview.desktop')}</Alert>}
      {state.outcome === 'unverified' ? (
        <Alert ref={feedback} tabIndex={-1} variant="error" title={t('purchaseQuoteReview.failed')}>
          {t(`purchaseQuoteReview.errors.${state.reason}`)} {t('purchaseQuoteReview.retry')}
        </Alert>
      ) : (
        <div role="status" aria-live="polite">
          {['selecting', 'cancelling', 'cancelled', 'superseded'].includes(state.outcome) &&
            t(`purchaseQuoteReview.${state.outcome}`)}
          {state.outcome === 'reviewed' && (
            <span className="sr-only">{t(`purchaseQuoteReview.${state.review.status}`)}</span>
          )}
        </div>
      )}
      {state.outcome === 'reviewed' && <ReviewResult review={state.review} />}
    </div>
  )
}
