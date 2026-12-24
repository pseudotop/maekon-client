import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { type ActiveQuote, guidance } from '../../api/liveQuote'
import { createLiveVoiceTransport } from '../../api/liveVoice'
import type { PriceReply } from '../../api/priceCell'
import { Button, Card, CardContent } from '../../components/ui'
import type { LiveQuoteKey } from '../../i18n/liveQuote'
import type { PriceCellKey } from '../../i18n/priceCell'
import { typography } from '../../styles/tokens'
import { cn } from '../../utils/cn'
import { LivePushToTalk } from './LivePushToTalk'
import { PriceCellFinder } from './PriceCellFinder'
import PurchaseQuoteReviewPage, { type QuoteGuidanceSource } from './PurchaseQuoteReviewPage'

export function QuoteGuidance({ source }: { source: QuoteGuidanceSource }) {
  const { t } = useTranslation('liveQuote')
  const { t: cellText } = useTranslation('priceCell')
  const guideText = (key: LiveQuoteKey, values?: { seconds: number }) => t(key, values)
  const [active, setActive] = useState<(ActiveQuote & { deadline: number }) | null>(null)
  const [voiceGeneration, setVoiceGeneration] = useState(0)
  const [checking, setChecking] = useState(false)
  const [searching, setSearching] = useState(false)
  const id = useRef<string | null>(null)
  const epoch = useRef(0)
  const ended = useRef(false)

  const release = useCallback(() => {
    epoch.current++
    if (id.current) void guidance({ action: 'stop', session_id: id.current })
    id.current = null
  }, [])

  const end = useCallback(
    (reason: 'changed' | 'ended' | 'blocked' | 'unavailable' = 'ended') => {
      if (ended.current) return
      ended.current = true
      release()
      setActive(null)
      setVoiceGeneration(0)
      setChecking(false)
      source.clear(reason)
    },
    [release, source],
  )

  useEffect(() => release, [release])

  useEffect(() => {
    const leave = () => end()
    const onEscape = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && !event.isComposing) leave()
    }
    window.addEventListener('pagehide', leave)
    window.addEventListener('keydown', onEscape, true)
    return () => {
      window.removeEventListener('pagehide', leave)
      window.removeEventListener('keydown', onEscape, true)
    }
  }, [end])

  // During a search the user works in the chosen window, which may cover this one. The native
  // side ends the guidance if they go anywhere else.
  useEffect(() => {
    if (searching) return
    const leave = () => end()
    const visibility = () => {
      if (document.hidden) leave()
    }
    window.addEventListener('blur', leave)
    document.addEventListener('visibilitychange', visibility)
    return () => {
      window.removeEventListener('blur', leave)
      document.removeEventListener('visibilitychange', visibility)
    }
  }, [end, searching])

  // The native timer also runs with no renderer. Hide the card on schedule even
  // if the bridge never resolves. Polls cannot extend the native deadline.
  const deadline = active?.deadline
  useEffect(() => {
    if (deadline === undefined && !checking) return
    const timer = setTimeout(() => end(), deadline === undefined ? 60_000 : Math.max(0, deadline - performance.now()))
    return () => clearTimeout(timer)
  }, [deadline, checking, end])

  useEffect(() => {
    if (!active || checking || searching) return
    const revision = epoch.current
    const timer = setTimeout(async () => {
      if (revision !== epoch.current || ended.current) return
      const reply = await guidance({ action: 'status', session_id: active.session_id })
      if (revision !== epoch.current) return
      if (reply.state !== 'active') return end(reply.state)
      const now = performance.now()
      const remaining = Math.min(reply.remaining_ms, active.deadline - now)
      if (remaining <= 0) return end()
      setActive({ ...reply, remaining_ms: remaining, deadline: now + remaining })
    }, 1000)
    return () => clearTimeout(timer)
  }, [active, checking, searching, end])

  // Unlike a status poll, an answer about the search may bring more time: the user also
  // chooses a cell by pointing at it in the other window.
  const heard = useCallback(
    (reply: PriceReply) => {
      if (ended.current || reply.state === 'refused' || reply.state === 'unsupported') return
      if (!('session_id' in reply)) return end(reply.state)
      const { session_id, remaining_ms } = reply
      setActive({ state: 'active', session_id, remaining_ms, deadline: performance.now() + remaining_ms })
    },
    [end],
  )

  async function verify() {
    if (ended.current || checking) return
    const revision = ++epoch.current
    setChecking(true)
    const reply = await guidance(
      id.current
        ? { action: 'refresh', session_id: id.current }
        : { action: 'start', attempt_id: source.attemptId, source_id: source.sourceId },
    )
    if (revision !== epoch.current) {
      // A start can finish after Esc or navigation, before its ID was known.
      if (reply.state === 'active') void guidance({ action: 'stop', session_id: reply.session_id })
      return
    }
    if (reply.state !== 'active') {
      end(reply.state)
      return
    }
    const isNewSession = id.current !== reply.session_id
    id.current = reply.session_id
    if (isNewSession) {
      setVoiceGeneration((gen) => gen + 1)
    }
    setActive({ ...reply, deadline: performance.now() + reply.remaining_ms })
    setChecking(false)
  }

  const activeSessionId = active?.session_id ?? null
  const voiceTransport = useMemo(
    () => (activeSessionId ? createLiveVoiceTransport(activeSessionId) : null),
    [activeSessionId],
  )

  return (
    <Card variant="elevated">
      <CardContent className="space-y-3">
        <div className="flex flex-wrap items-baseline justify-between gap-2">
          <p role="status" aria-live="polite" className={typography.h3}>
            {guideText(checking ? 'checking' : active ? 'active' : 'offer')}
          </p>
          {active && (
            <span role="timer" aria-live="off" className={cn(typography.caption, 'tabular-nums')}>
              {guideText('remaining', { seconds: Math.ceil(active.remaining_ms / 1000) })}
            </span>
          )}
        </div>
        <div className={cn(typography.body, 'space-y-1 text-content-secondary')} id="quote-session-scope">
          <p>{guideText('files')}</p>
          <p>{guideText('rights')}</p>
          <p>{searching ? cellText('limits' satisfies PriceCellKey) : guideText('limits')}</p>
        </div>
        <div className="flex flex-wrap gap-2">
          <Button variant="secondary" onClick={() => end()} aria-keyshortcuts="Escape">
            {guideText(active || checking ? 'stop' : 'deny')}
          </Button>
          <Button aria-describedby="quote-session-scope" disabled={checking} onClick={verify}>
            {guideText(active ? 'refresh' : 'start')}
          </Button>
        </div>
        {active && (
          <PriceCellFinder
            session={active.session_id}
            price={source.price}
            disabled={checking}
            onSearch={setSearching}
            onReply={heard}
          />
        )}
        {active && voiceTransport && <LivePushToTalk sessionGeneration={voiceGeneration} transport={voiceTransport} />}
      </CardContent>
    </Card>
  )
}

export default function GuidedQuoteReviewPage() {
  return (
    <PurchaseQuoteReviewPage renderGuidance={(source) => <QuoteGuidance key={source.sourceId} source={source} />} />
  )
}
