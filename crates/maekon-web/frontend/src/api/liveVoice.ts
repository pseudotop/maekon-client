import { invoke } from '@tauri-apps/api/core'
import type {
  LiveVoiceAbortReason,
  LiveVoiceOutcome,
  LiveVoiceTransport,
  LiveVoiceUnavailableReason,
} from '../pages/purchase-quote-review/LivePushToTalk'

type RawVoiceReply = { [field: string]: unknown }

const abortReasons: readonly LiveVoiceAbortReason[] = [
  'escape',
  'pointer_cancel',
  'missing_key_up',
  'focus_lost',
  'device_disconnected',
  'system_sleep',
  'permission_revoked',
  'capture_paused',
  'max_duration_reached',
  'session_ended',
  'model_unavailable',
  'view_closed',
]

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function isPositiveInt(value: unknown): value is number {
  return typeof value === 'number' && Number.isSafeInteger(value) && value > 0
}

function isAbortReason(value: unknown): value is LiveVoiceAbortReason {
  return typeof value === 'string' && (abortReasons as readonly string[]).includes(value)
}

function mapUnavailableReason(raw: unknown): LiveVoiceUnavailableReason {
  switch (raw) {
    case 'model_not_installed':
      return 'model_not_installed'
    case 'cloud_fallback_forbidden':
      return 'cloud_fallback_forbidden'
    case 'capture_paused':
    case 'system_sleeping':
      return 'capture_paused'
    case 'window_unfocused':
    case 'session_inactive':
    case 'consent_required':
      return 'window_unfocused'
    default:
      return 'device_unavailable'
  }
}

function parseOutcome(raw: unknown): LiveVoiceOutcome {
  if (!isRecord(raw) || typeof raw.kind !== 'string') {
    return { kind: 'device_error' }
  }
  switch (raw.kind) {
    case 'transcript':
      return typeof raw.text === 'string' ? { kind: 'transcript', text: raw.text } : { kind: 'recognition_error' }
    case 'silence':
      return { kind: 'silence' }
    case 'cancelled':
      return { kind: 'cancelled', reason: isAbortReason(raw.reason) ? raw.reason : 'session_ended' }
    case 'recognition_error':
      return { kind: 'recognition_error' }
    default:
      return { kind: 'device_error' }
  }
}

async function askVoice(command: Record<string, unknown>): Promise<RawVoiceReply | undefined> {
  try {
    const reply = await invoke<{ outcome: unknown; voice: RawVoiceReply }>('review_purchase_quote', {
      request: { action: 'voice', command },
    })
    if (reply?.outcome === 'voice' && isRecord(reply.voice)) {
      return reply.voice
    }
  } catch {
    // Fail closed without logging local voice or session payloads.
  }
  return undefined
}

/**
 * Native IPC transport binding `LivePushToTalk` to `review_purchase_quote` (`action: 'voice'`).
 * Emits zero IPC requests until the user explicitly holds push-to-talk after consenting.
 */
export function createLiveVoiceTransport(sessionId: string): LiveVoiceTransport {
  const nativeTurns = new Map<string, number>()
  let openedAny = false

  return {
    async open(sessionGeneration: number, turnNumber: number) {
      openedAny = true
      const reply = await askVoice({
        action: 'open',
        session_id: sessionId,
        voice_consented: true,
      })
      if (reply?.state === 'opened' && isPositiveInt(reply.turn_number)) {
        nativeTurns.set(`${sessionGeneration}:${turnNumber}`, reply.turn_number)
        return { ok: true }
      }
      if (reply?.state === 'rejected') {
        return { ok: false, reason: mapUnavailableReason(reply.reason) }
      }
      return { ok: false, reason: 'device_unavailable' }
    },

    async release(sessionGeneration: number, turnNumber: number) {
      const key = `${sessionGeneration}:${turnNumber}`
      const nativeTurn = nativeTurns.get(key)
      nativeTurns.delete(key)
      if (nativeTurn === undefined) {
        return { kind: 'cancelled', reason: 'session_ended' }
      }
      const reply = await askVoice({
        action: 'release',
        session_id: sessionId,
        turn_number: nativeTurn,
        voice_consented: true,
      })
      if (reply?.state === 'completed') {
        return parseOutcome(reply.outcome)
      }
      return { kind: 'device_error' }
    },

    async abort(sessionGeneration: number, turnNumber: number, reason: LiveVoiceAbortReason) {
      nativeTurns.delete(`${sessionGeneration}:${turnNumber}`)
      if (!openedAny) return
      await askVoice({ action: 'abort', reason })
    },

    async teardown() {
      nativeTurns.clear()
      if (!openedAny) return
      openedAny = false
      await askVoice({ action: 'teardown' })
    },
  }
}
