import { type ActiveQuote, activeSession, askGuidance } from './liveQuote'

/** Why the native guidance outlines nothing. */
const reasons = [
  'unreadable',
  'no_table',
  'other_column',
  'subtotal',
  'other_item',
  'heading_unclear',
  'other_month',
  'month_unknown',
  'other_unit',
  'unit_unknown',
  'password',
  'read_only',
  'merged',
  'not_visible',
  'several_rows',
  'several_columns',
  'changed',
] as const
const outlines = ['off', 'waiting', 'on', 'failed'] as const
const kinds = ['empty', 'same', 'other', 'not_a_number'] as const
/** After the first two the guidance goes on without the search. */
const withoutSession = ['refused', 'unsupported', 'ended', 'changed', 'blocked'] as const

export type HoldReason = (typeof reasons)[number]
/** The place of a cell in one scene. It means nothing in another one. */
export type Spot = { table: number; row: number; column: number }
export type CellNow = { kind: 'empty' | 'same' | 'not_a_number' } | { kind: 'other'; price: number }
export type PriceField = { spot: Spot; item: string; headings: string[]; now: CellNow }
export type PriceView = {
  scene: number
  outline: (typeof outlines)[number]
  reason: HoldReason | null
  target: PriceField | null
  candidates: PriceField[]
}
export type OpenWindow = { id: string; app: string; title: string }

type Session = Omit<ActiveQuote, 'state'>
export type PriceReply =
  | ActiveQuote
  | (Session & { state: 'windows'; windows: OpenWindow[] })
  | (Session & { state: 'searching'; seen: number; view: PriceView | null })
  | { state: (typeof withoutSession)[number] | 'unavailable' }

type Command =
  | { action: 'windows'; session_id: string }
  | { action: 'find'; session_id: string; window: string; month: { year: number; month: number } }
  | { action: 'look'; session_id: string; seen: number }
  | { action: 'pick'; session_id: string; scene: number; spot: Spot }

function record(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}
function count(value: unknown): value is number {
  return typeof value === 'number' && Number.isSafeInteger(value) && value >= 0
}
function oneOf<T extends string>(list: readonly T[], value: unknown): value is T {
  return list.some((known) => known === value)
}
function list<T>(value: unknown, read: (entry: unknown) => T | undefined): T[] | undefined {
  if (!Array.isArray(value)) return undefined
  const entries = value.map(read)
  return entries.every((entry) => entry !== undefined) ? (entries as T[]) : undefined
}
const text = (value: unknown) => (typeof value === 'string' ? value : undefined)

function openWindow(value: unknown): OpenWindow | undefined {
  if (!record(value)) return undefined
  const { id, app, title } = value
  if (typeof id !== 'string' || typeof app !== 'string' || typeof title !== 'string') return undefined
  return { id, app, title }
}

function now(value: unknown): CellNow | undefined {
  if (!record(value) || !oneOf(kinds, value.kind)) return undefined
  if (value.kind !== 'other') return { kind: value.kind }
  // Too large to be compared here, and no price either.
  return count(value.price) ? { kind: 'other', price: value.price } : { kind: 'not_a_number' }
}

function field(value: unknown): PriceField | undefined {
  if (!record(value) || !record(value.spot) || typeof value.item !== 'string') return undefined
  const { table, row, column } = value.spot
  const headings = list(value.headings, text)
  const current = now(value.now)
  if (!count(table) || !count(row) || !count(column) || !headings || !current) return undefined
  return { spot: { table, row, column }, item: value.item, headings, now: current }
}

function view(value: unknown): PriceView | undefined {
  if (!record(value)) return undefined
  const { scene, outline, reason } = value
  const target = value.target === null ? null : field(value.target)
  const candidates = list(value.candidates, field)
  if (!count(scene) || !oneOf(outlines, outline) || target === undefined || !candidates) return undefined
  if (reason !== null && !oneOf(reasons, reason)) return undefined
  return { scene, outline, reason, target, candidates }
}

/** Anything that is not a complete answer for this session ends the guidance. */
export async function priceCell(command: Command): Promise<PriceReply> {
  const reply = await askGuidance(command)
  const state = reply?.state
  if (oneOf(withoutSession, state)) return { state }
  const session = activeSession(reply, command.session_id)
  if (reply && session) {
    if (state === 'active') return { state, ...session }
    const windows = state === 'windows' && list(reply.windows, openWindow)
    if (windows) return { state: 'windows', ...session, windows }
    const shown = reply.view === null ? null : view(reply.view)
    if (state === 'searching' && count(reply.seen) && shown !== undefined)
      return { state, ...session, seen: reply.seen, view: shown }
  }
  return { state: 'unavailable' }
}
