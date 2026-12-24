import { invoke } from '@tauri-apps/api/core'

type Command =
  | { action: 'start'; attempt_id: string; source_id: string }
  | { action: 'status' | 'refresh' | 'stop'; session_id: string }

export type ActiveQuote = { state: 'active'; session_id: string; remaining_ms: number }
type Reply = ActiveQuote | { state: 'ended' | 'changed' | 'blocked' | 'unavailable' }
/** An answer of the native guidance. Nothing in it has been checked. */
export type RawReply = { [field: string]: unknown }
const sessionId = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i

/** The native side owns the session. `undefined` when it gave no answer. */
export async function askGuidance(command: { action: string }): Promise<RawReply | undefined> {
  try {
    const reply = await invoke<{ outcome: unknown; session: RawReply }>('review_purchase_quote', {
      request: { action: 'guidance', command },
    })
    if (reply?.outcome === 'guidance' && reply.session) return reply.session
  } catch {
    // Native errors may include local file details. Fail closed without logging the payload.
  }
  return undefined
}

/** The session an answer says is still running. `expected` refuses the answer to another one. */
export function activeSession(reply: RawReply | undefined, expected?: string): Omit<ActiveQuote, 'state'> | undefined {
  const { session_id, remaining_ms } = reply ?? {}
  if (
    typeof session_id === 'string' &&
    sessionId.test(session_id) &&
    (expected === undefined || expected === session_id) &&
    typeof remaining_ms === 'number' &&
    Number.isSafeInteger(remaining_ms) &&
    remaining_ms > 0 &&
    remaining_ms <= 60_000
  )
    return { session_id, remaining_ms }
  return undefined
}

export async function guidance(command: Command): Promise<Reply> {
  const reply = await askGuidance(command)
  const state = reply?.state
  if (state === 'ended' || state === 'changed' || state === 'blocked') return { state }
  if (state === 'active' && command.action !== 'stop') {
    const session = activeSession(reply, command.action === 'start' ? undefined : command.session_id)
    if (session) return { state, ...session }
  }
  return { state: 'unavailable' }
}
