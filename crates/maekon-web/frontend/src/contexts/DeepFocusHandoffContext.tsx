import { Check, Copy, MessageSquarePlus, Sparkles, X } from 'lucide-react'
import { createContext, type ReactNode, useCallback, useContext, useEffect, useMemo, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { useInRouterContext, useNavigate } from 'react-router-dom'
import {
  DEEP_FOCUS_HANDOFF_CHANNEL,
  DEEP_FOCUS_HANDOFF_DOM_EVENT,
  DEEP_FOCUS_HANDOFF_STORAGE_KEY,
  type DeepFocusHandoffPayload,
  isDeepFocusHandoffPayload,
} from '../overlay/mainWindowNavigation'
import { colors, iconSize, interaction, machined, motion, radius, typography } from '../styles/tokens'
import { cn } from '../utils/cn'

export const CHAT_DRAFT_PREFILL_STORAGE_KEY = 'maekon.lumina.chatDraftPrefill'
export const CHAT_DRAFT_PREFILL_DOM_EVENT = 'maekon:chat-draft-prefill'

export interface DeepFocusHandoffContextValue {
  handoff: DeepFocusHandoffPayload | null
  updateDraftText: (draftText: string) => void
  clearHandoff: () => void
}

const noop = () => {}

const FALLBACK_HANDOFF_CONTEXT: DeepFocusHandoffContextValue = {
  handoff: null,
  updateDraftText: noop,
  clearHandoff: noop,
}

const DeepFocusHandoffContext = createContext<DeepFocusHandoffContextValue | null>(null)

function readStoredHandoff(): DeepFocusHandoffPayload | null {
  if (typeof window === 'undefined') {
    return null
  }
  try {
    const raw = window.localStorage.getItem(DEEP_FOCUS_HANDOFF_STORAGE_KEY)
    if (!raw) return null
    const parsed: unknown = JSON.parse(raw)
    return isDeepFocusHandoffPayload(parsed) ? parsed : null
  } catch {
    return null
  }
}

export function DeepFocusHandoffProvider({ children }: { children: ReactNode }) {
  const [handoff, setHandoff] = useState<DeepFocusHandoffPayload | null>(readStoredHandoff)

  const clearHandoff = useCallback(() => {
    setHandoff(null)
    if (typeof window !== 'undefined') {
      try {
        window.localStorage.removeItem(DEEP_FOCUS_HANDOFF_STORAGE_KEY)
      } catch {
        // Ignore storage errors.
      }
    }
  }, [])

  const updateDraftText = useCallback((draftText: string) => {
    setHandoff((prev) => {
      if (!prev) return null
      const next = { ...prev, draftText }
      try {
        window.localStorage.setItem(DEEP_FOCUS_HANDOFF_STORAGE_KEY, JSON.stringify(next))
      } catch {
        // Ignore storage errors.
      }
      return next
    })
  }, [])

  useEffect(() => {
    if (typeof window === 'undefined') {
      return
    }

    const handleDomEvent = (event: Event) => {
      const custom = event as CustomEvent<unknown>
      if (isDeepFocusHandoffPayload(custom.detail)) {
        setHandoff(custom.detail)
      }
    }

    const handleStorage = (event: StorageEvent) => {
      if (event.key !== DEEP_FOCUS_HANDOFF_STORAGE_KEY) return
      if (!event.newValue) {
        setHandoff(null)
        return
      }
      try {
        const parsed: unknown = JSON.parse(event.newValue)
        if (isDeepFocusHandoffPayload(parsed)) {
          setHandoff(parsed)
        }
      } catch {
        // Ignore malformed payloads.
      }
    }

    window.addEventListener(DEEP_FOCUS_HANDOFF_DOM_EVENT, handleDomEvent)
    window.addEventListener('storage', handleStorage)

    let channel: BroadcastChannel | null = null
    if (typeof BroadcastChannel === 'function') {
      try {
        channel = new BroadcastChannel(DEEP_FOCUS_HANDOFF_CHANNEL)
        channel.onmessage = (event: MessageEvent<unknown>) => {
          if (isDeepFocusHandoffPayload(event.data)) {
            setHandoff(event.data)
          }
        }
      } catch {
        channel = null
      }
    }

    return () => {
      window.removeEventListener(DEEP_FOCUS_HANDOFF_DOM_EVENT, handleDomEvent)
      window.removeEventListener('storage', handleStorage)
      try {
        channel?.close()
      } catch {
        // Ignore close errors.
      }
    }
  }, [])

  const value = useMemo<DeepFocusHandoffContextValue>(
    () => ({
      handoff,
      updateDraftText,
      clearHandoff,
    }),
    [handoff, updateDraftText, clearHandoff],
  )

  return <DeepFocusHandoffContext.Provider value={value}>{children}</DeepFocusHandoffContext.Provider>
}

export function useDeepFocusHandoff(): DeepFocusHandoffContextValue {
  return useContext(DeepFocusHandoffContext) ?? FALLBACK_HANDOFF_CONTEXT
}

function RouterContinueInChatButton({ label, onPrepareDraft }: { label: string; onPrepareDraft: () => void }) {
  const navigate = useNavigate()
  return (
    <button
      type="button"
      data-testid="deep-focus-continue-chat"
      onClick={() => {
        onPrepareDraft()
        navigate('/chat')
      }}
      className={cn(
        'inline-flex items-center gap-1 bg-brand px-2.5 py-1 text-content-inverse hover:bg-brand-hover',
        radius.md,
        typography.caption,
        typography.weight.medium,
        interaction.focusRing,
        motion.colors,
      )}
    >
      <MessageSquarePlus className={iconSize.xs} aria-hidden="true" />
      <span>{label}</span>
    </button>
  )
}

export function DeepFocusHandoffBanner() {
  const { t } = useTranslation()
  const { handoff, updateDraftText, clearHandoff } = useDeepFocusHandoff()
  const [copied, setCopied] = useState(false)
  const inRouter = useInRouterContext()

  if (!handoff) {
    return null
  }

  const prepareChatPrefill = () => {
    const promptText = (handoff.draftText?.trim() || handoff.title || handoff.focusTargetId).trim()
    if (typeof window !== 'undefined' && promptText) {
      try {
        window.sessionStorage.setItem(CHAT_DRAFT_PREFILL_STORAGE_KEY, promptText)
      } catch {
        // Ignore storage errors.
      }
      window.dispatchEvent(
        new CustomEvent<{ text: string }>(CHAT_DRAFT_PREFILL_DOM_EVENT, {
          detail: { text: promptText },
        }),
      )
    }
    clearHandoff()
  }

  const handleCopy = async () => {
    const textToCopy = handoff.draftText ?? handoff.title ?? ''
    if (!textToCopy) return
    try {
      await navigator.clipboard?.writeText(textToCopy)
      setCopied(true)
      window.setTimeout(() => setCopied(false), 2000)
    } catch {
      // Ignore clipboard permission errors in non-secure test contexts.
    }
  }

  return (
    <section
      data-testid="deep-focus-handoff-banner"
      data-focus-target-id={handoff.focusTargetId}
      aria-label={t('luminaOverlay.handoffBannerLabel', 'Continued from desktop whisper')}
      className={cn(
        'mx-4 mt-3 border border-brand-signal/40 p-4 ring-2 ring-brand-signal/20',
        radius.lg,
        machined.hero,
      )}
    >
      <div className="flex items-start justify-between gap-3">
        <div className="flex min-w-0 items-center gap-2">
          <Sparkles className={cn(iconSize.base, 'shrink-0 text-brand-text')} aria-hidden="true" />
          <div className="min-w-0">
            <p className={cn(typography.overline, 'text-brand-text')}>
              {t('luminaOverlay.handoffBadge', 'Continued from desktop suggestion')}
            </p>
            <h2 className={cn('truncate', typography.label, colors.text.primary)}>
              {handoff.title ?? handoff.focusTargetId}
            </h2>
          </div>
        </div>

        <div className="flex shrink-0 items-center gap-1.5">
          {inRouter ? (
            <RouterContinueInChatButton
              label={t('luminaOverlay.handoffContinueInChat', 'Continue in AI Chat')}
              onPrepareDraft={prepareChatPrefill}
            />
          ) : (
            <button
              type="button"
              data-testid="deep-focus-continue-chat"
              onClick={() => {
                prepareChatPrefill()
                if (typeof window !== 'undefined') {
                  window.history.pushState({}, '', '/chat')
                }
              }}
              className={cn(
                'inline-flex items-center gap-1 bg-brand px-2.5 py-1 text-content-inverse hover:bg-brand-hover',
                radius.md,
                typography.caption,
                typography.weight.medium,
                interaction.focusRing,
                motion.colors,
              )}
            >
              <MessageSquarePlus className={iconSize.xs} aria-hidden="true" />
              <span>{t('luminaOverlay.handoffContinueInChat', 'Continue in AI Chat')}</span>
            </button>
          )}
          {handoff.draftText !== undefined && (
            <button
              type="button"
              data-testid="deep-focus-copy-draft"
              onClick={() => void handleCopy()}
              className={cn(
                'inline-flex items-center gap-1 px-2.5 py-1',
                radius.md,
                typography.caption,
                typography.weight.medium,
                machined.card,
                machined.tactile,
                interaction.focusRing,
                motion.colors,
                'text-content-secondary hover:bg-hover hover:text-content',
              )}
            >
              {copied ? (
                <Check className={iconSize.xs} aria-hidden="true" />
              ) : (
                <Copy className={iconSize.xs} aria-hidden="true" />
              )}
              <span>
                {copied
                  ? t('luminaOverlay.handoffCopied', 'Copied')
                  : t('luminaOverlay.handoffCopyDraft', 'Copy draft')}
              </span>
            </button>
          )}
          <button
            type="button"
            data-testid="deep-focus-dismiss"
            onClick={clearHandoff}
            aria-label={t('common.dismiss', 'Dismiss')}
            className={cn(
              'rounded p-1 text-content-muted hover:bg-hover hover:text-content',
              interaction.focusRing,
              motion.colors,
            )}
          >
            <X className={iconSize.base} aria-hidden="true" />
          </button>
        </div>
      </div>

      {handoff.draftText !== undefined && (
        <div className="mt-3">
          <textarea
            data-testid="deep-focus-draft-editor"
            rows={3}
            value={handoff.draftText}
            onChange={(event) => updateDraftText(event.target.value)}
            aria-label={t('luminaOverlay.handoffDraftLabel', 'Editable suggestion draft')}
            className={cn(
              'w-full resize-y p-3 text-content outline-none',
              machined.well,
              typography.body,
              interaction.focusRing,
            )}
          />
        </div>
      )}
    </section>
  )
}
