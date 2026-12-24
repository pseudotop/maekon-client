import { useCallback, useEffect, useId, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import {
  type CellNow,
  type OpenWindow,
  type PriceField,
  type PriceReply,
  type PriceView,
  priceCell,
  type Spot,
} from '../../api/priceCell'
import { Button, Input, Select } from '../../components/ui'
import type { PriceCellKey } from '../../i18n/priceCell'
import { form, typography } from '../../styles/tokens'
import { cn } from '../../utils/cn'
import type { QuotePrice } from './PurchaseQuoteReviewPage'

interface FinderProps {
  session: string
  price: QuotePrice
  disabled: boolean
  /** While it searches, the native side decides which windows the user may go to. */
  onSearch: (searching: boolean) => void
  onReply: (reply: PriceReply) => void
}

const sameSpot = (a: Spot, b?: Spot) => a.table === b?.table && a.row === b.row && a.column === b.column
const refusal = ({ state }: PriceReply) => (state === 'refused' || state === 'unsupported' ? state : undefined)
/** A browser without month fields lets the user type anything. */
const isMonth = (value: string) => /^20\d\d-(0[1-9]|1[0-2])$/.test(value)

/**
 * Shows where the checked price goes in another app (#14442). The native side reads the window,
 * decides which field it is and draws the outline. Here the user chooses, compares and reads why
 * nothing is outlined.
 */
export function PriceCellFinder({ session, price, disabled, onSearch, onReply }: FinderProps) {
  const { t, i18n } = useTranslation('priceCell')
  const text = (key: PriceCellKey, values?: Record<string, string | number>) => t(key, values)
  const number = new Intl.NumberFormat(i18n.resolvedLanguage)
  const ids = useId()
  const [month, setMonth] = useState('')
  const [windows, setWindows] = useState<OpenWindow[]>([])
  const [chosen, setChosen] = useState('')
  const [note, setNote] = useState<'none' | 'refused' | 'unsupported'>()
  const [busy, setBusy] = useState<'list' | 'find'>()
  const [search, setSearch] = useState(0)
  const [view, setView] = useState<PriceView | null>(null)
  const seen = useRef(0)

  const show = useCallback(
    (reply: PriceReply) => {
      onReply(reply)
      // Two answers can overtake each other. The older one is not news.
      if (reply.state !== 'searching' || reply.seen < seen.current) return
      seen.current = reply.seen
      setView(reply.view)
    },
    [onReply],
  )

  // Each look waits for news, and the native side sets the pace.
  useEffect(() => {
    if (!search) return
    let replaced = false
    const follow = async () => {
      while (!replaced) {
        const reply = await priceCell({ action: 'look', session_id: session, seen: seen.current })
        if (replaced) return
        show(reply)
        if (reply.state !== 'searching') return
      }
    }
    void follow()
    return () => {
      replaced = true
    }
  }, [search, session, show])

  async function list() {
    setBusy('list')
    setNote(undefined)
    const reply = await priceCell({ action: 'windows', session_id: session })
    const open = reply.state === 'windows' ? reply.windows : []
    setBusy(undefined)
    setChosen('')
    setWindows(open)
    setNote(reply.state === 'windows' && !open.length ? 'none' : refusal(reply))
    onReply(reply)
  }

  async function find() {
    const [year, monthOfYear] = month.split('-').map(Number)
    setBusy('find')
    setNote(undefined)
    onSearch(true)
    const reply = await priceCell({
      action: 'find',
      session_id: session,
      window: chosen,
      month: { year, month: monthOfYear },
    })
    const found = reply.state === 'searching'
    setBusy(undefined)
    setNote(refusal(reply))
    if (found) {
      seen.current = 0
      setView(null)
      setSearch((count) => count + 1)
    }
    // After a refusal, a search that was running before goes on.
    onSearch(found || search > 0)
    onReply(reply)
  }

  async function pick(scene: number, spot: Spot) {
    show(await priceCell({ action: 'pick', session_id: session, scene, spot }))
  }

  function describe(now: CellNow) {
    if (now.kind === 'other') {
      const difference = now.price - price.amount
      return text(difference > 0 ? 'more' : 'less', {
        price: number.format(now.price),
        difference: number.format(Math.abs(difference)),
      })
    }
    if (now.kind === 'same') return text('same', { price: number.format(price.amount) })
    return text(now.kind === 'empty' ? 'empty' : 'notANumber')
  }

  const candidates = view?.candidates ?? []
  const inOneTable = candidates.every(({ spot }) => spot.table === candidates[0].spot.table)
  const place = ({ spot, headings }: PriceField) =>
    text(inOneTable ? 'row' : 'tableRow', {
      table: spot.table + 1,
      row: spot.row + 1,
      column: headings.join(' › '),
    })

  function status(): PriceCellKey | undefined {
    if (busy === 'find') return 'finding'
    if (!search) return undefined
    if (!view) return 'reading'
    if (view.outline !== 'off') return view.outline
    return view.reason ?? (candidates.length > 0 ? 'point' : 'between')
  }
  const now = status()
  const target = view?.target ?? undefined
  const rows: [PriceCellKey, string, string | undefined][] = [
    ['item', price.item, target?.item],
    ['price', `${number.format(price.amount)} ${price.currency}/${price.unit}`, target && describe(target.now)],
    ['place', price.cell, target && place(target)],
  ]

  return (
    <section aria-labelledby={`${ids}-title`} className="space-y-3 border-muted border-t pt-3">
      <h3 id={`${ids}-title`} className={typography.h4}>
        {text('title')}
      </h3>
      <p id={`${ids}-scope`} className={cn(typography.body, 'text-content-secondary')}>
        {text('scope')}
      </p>
      {note !== 'unsupported' && (
        <div className="grid gap-3 sm:grid-cols-2">
          <div>
            <label htmlFor={`${ids}-month`} className={form.label}>
              {text('month')}
            </label>
            <Input
              id={`${ids}-month`}
              type="month"
              min="2000-01"
              max="2099-12"
              value={month}
              disabled={disabled || busy === 'find'}
              onChange={(event) => setMonth(event.target.value)}
            />
          </div>
          {windows.length > 0 && (
            <div>
              <label htmlFor={`${ids}-window`} className={form.label}>
                {text('window')}
              </label>
              <Select
                id={`${ids}-window`}
                value={chosen}
                disabled={disabled || Boolean(busy)}
                onChange={(event) => setChosen(event.target.value)}
              >
                <option value="" disabled>
                  {text('choose')}
                </option>
                {windows.map(({ id, app, title }, index) => (
                  <option key={id} value={id}>
                    {title ? `${title} (${app})` : text('untitled', { app, number: index + 1 })}
                  </option>
                ))}
              </Select>
            </div>
          )}
        </div>
      )}
      {note !== 'unsupported' && (
        <div className="flex flex-wrap gap-2">
          <Button variant="secondary" disabled={disabled || Boolean(busy)} onClick={list}>
            {text(windows.length > 0 ? 'listAgain' : 'list')}
          </Button>
          {windows.length > 0 && (
            <Button
              aria-describedby={`${ids}-scope`}
              disabled={disabled || Boolean(busy) || !chosen || !isMonth(month)}
              onClick={find}
            >
              {text('find')}
            </Button>
          )}
        </div>
      )}
      {note && (
        <p role="alert" className={typography.body}>
          {text(note)}
        </p>
      )}
      <p role="status" aria-live="polite" data-testid="price-cell-status" className={typography.label}>
        {now && text(now)}
      </p>
      {view && (
        <>
          <table className={cn(typography.body, 'w-full table-fixed text-start')}>
            <caption className="sr-only">{text('compare')}</caption>
            <thead>
              <tr>
                <td className="p-2" />
                {(['quote', 'field'] as const).map((side) => (
                  <th key={side} scope="col" className="p-2 text-start">
                    {text(side)}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {rows.map(([label, source, current]) => (
                <tr key={label} className="border-muted border-t">
                  <th scope="row" className="p-2 text-start">
                    {text(label)}
                  </th>
                  <td className="break-words p-2">{source}</td>
                  <td className="break-words p-2">{current ?? '–'}</td>
                </tr>
              ))}
            </tbody>
          </table>
          {candidates.length > 0 && (
            <div>
              <p id={`${ids}-matches`} className={typography.label}>
                {text('matches')}
              </p>
              <ul aria-labelledby={`${ids}-matches`} className="mt-2 max-h-48 space-y-2 overflow-y-auto">
                {candidates.map((field) => (
                  <li key={`${field.spot.table}-${field.spot.row}-${field.spot.column}`}>
                    <Button
                      variant="secondary"
                      size="sm"
                      aria-pressed={sameSpot(field.spot, target?.spot)}
                      onClick={() => pick(view.scene, field.spot)}
                    >
                      {place(field)} · {describe(field.now)}
                    </Button>
                  </li>
                ))}
              </ul>
            </div>
          )}
        </>
      )}
    </section>
  )
}
