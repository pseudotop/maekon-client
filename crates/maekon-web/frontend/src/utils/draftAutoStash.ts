import type { AssignmentEmailDraft } from '../api/assignmentEmailDraft'

export const DRAFT_AUTO_STASH_STORAGE_KEY = 'maekon:lumina:auto-stash:v1'
export const DRAFT_AUTO_STASH_EVENT = 'maekon:auto-stash-changed'
const MAX_STASHED_DRAFTS = 8

export interface StashedEmailDraftEntry {
  id: string
  kind: 'assignment-email'
  targetPath: string
  draftId: string
  draftHash: string
  assignmentHash: string
  revision: number
  recipientAddress: string
  title: string
  preview: string
  subject: string
  body: string
  updatedAt: string
}

export interface StashedWbsDraftEntry {
  id: string
  kind: 'wbs-xlsx'
  targetPath: string
  receiptId: string
  title: string
  preview: string
  updatedAt: string
}

export type StashedDraftEntry = StashedEmailDraftEntry | StashedWbsDraftEntry

function defaultStorage(): Storage | null {
  if (typeof window === 'undefined') return null
  try {
    return window.sessionStorage
  } catch {
    return null
  }
}

function notifyStashChanged(): void {
  if (typeof window === 'undefined') return
  window.dispatchEvent(new CustomEvent(DRAFT_AUTO_STASH_EVENT))
}

function isValidEntry(candidate: unknown): candidate is StashedDraftEntry {
  if (!candidate || typeof candidate !== 'object') return false
  const entry = candidate as Record<string, unknown>
  if (
    typeof entry.id !== 'string' ||
    typeof entry.targetPath !== 'string' ||
    typeof entry.title !== 'string' ||
    typeof entry.preview !== 'string' ||
    typeof entry.updatedAt !== 'string'
  ) {
    return false
  }
  if (entry.kind === 'assignment-email') {
    return (
      typeof entry.draftId === 'string' &&
      typeof entry.draftHash === 'string' &&
      typeof entry.assignmentHash === 'string' &&
      typeof entry.revision === 'number' &&
      typeof entry.recipientAddress === 'string' &&
      typeof entry.subject === 'string' &&
      typeof entry.body === 'string'
    )
  }
  if (entry.kind === 'wbs-xlsx') {
    return typeof entry.receiptId === 'string'
  }
  return false
}

export function listStashedDrafts(storage: Storage | null = defaultStorage()): StashedDraftEntry[] {
  if (!storage) return []
  const raw = storage.getItem(DRAFT_AUTO_STASH_STORAGE_KEY)
  if (!raw) return []
  try {
    const parsed = JSON.parse(raw)
    if (!Array.isArray(parsed)) return []
    return parsed
      .filter(isValidEntry)
      .sort((a, b) => b.updatedAt.localeCompare(a.updatedAt))
      .slice(0, MAX_STASHED_DRAFTS)
  } catch {
    storage.removeItem(DRAFT_AUTO_STASH_STORAGE_KEY)
    return []
  }
}

function writeEntries(entries: StashedDraftEntry[], storage: Storage | null = defaultStorage()): void {
  if (!storage) return
  if (entries.length === 0) {
    storage.removeItem(DRAFT_AUTO_STASH_STORAGE_KEY)
  } else {
    storage.setItem(DRAFT_AUTO_STASH_STORAGE_KEY, JSON.stringify(entries.slice(0, MAX_STASHED_DRAFTS)))
  }
  notifyStashChanged()
}

export function emailStashId(draftId: string): string {
  return `assignment-email:${draftId}`
}

export const WBS_RECEIPT_STASH_ID = 'wbs-xlsx:active'

export function upsertStashedDraft(entry: StashedDraftEntry, storage: Storage | null = defaultStorage()): void {
  const existing = listStashedDrafts(storage).filter((item) => item.id !== entry.id)
  const next = [entry, ...existing].sort((a, b) => b.updatedAt.localeCompare(a.updatedAt))
  writeEntries(next, storage)
}

export function removeStashedDraft(id: string, storage: Storage | null = defaultStorage()): void {
  const current = listStashedDrafts(storage)
  const filtered = current.filter((item) => item.id !== id)
  if (filtered.length === current.length) return
  writeEntries(filtered, storage)
}

export function clearAllStashedDrafts(storage: Storage | null = defaultStorage()): void {
  writeEntries([], storage)
}

export function stashEmailDraftEdit(
  draft: AssignmentEmailDraft,
  subject: string,
  body: string,
  storage: Storage | null = defaultStorage(),
): void {
  if (draft.stale) return
  if (/[\r\n]/u.test(subject)) return
  const unchanged = subject === draft.subject && body === draft.body
  const id = emailStashId(draft.draft_id)
  if (unchanged) {
    removeStashedDraft(id, storage)
    return
  }
  upsertStashedDraft(
    {
      id,
      kind: 'assignment-email',
      targetPath: `/assignment-email-draft?draft=${encodeURIComponent(draft.draft_id)}`,
      draftId: draft.draft_id,
      draftHash: draft.draft_hash,
      assignmentHash: draft.assignment_hash,
      revision: draft.revision,
      recipientAddress: draft.recipient.address,
      title: subject.trim() || draft.subject,
      preview: body.trim().slice(0, 120),
      subject,
      body,
      updatedAt: new Date().toISOString(),
    },
    storage,
  )
}

export function loadStashedEmailDraft(
  draft: AssignmentEmailDraft,
  storage: Storage | null = defaultStorage(),
): StashedEmailDraftEntry | null {
  const id = emailStashId(draft.draft_id)
  const match = listStashedDrafts(storage).find(
    (item): item is StashedEmailDraftEntry => item.kind === 'assignment-email' && item.id === id,
  )
  if (!match) return null
  const sameSource =
    !draft.stale &&
    match.draftId === draft.draft_id &&
    match.draftHash === draft.draft_hash &&
    match.assignmentHash === draft.assignment_hash &&
    match.revision === draft.revision &&
    match.recipientAddress === draft.recipient.address
  if (!sameSource) {
    removeStashedDraft(id, storage)
    return null
  }
  return match
}

export function stashWbsReceiptDraft(receiptId: string, storage: Storage | null = defaultStorage()): void {
  const trimmed = receiptId.trim()
  if (!trimmed || /[\r\n]/u.test(trimmed)) {
    removeStashedDraft(WBS_RECEIPT_STASH_ID, storage)
    return
  }
  upsertStashedDraft(
    {
      id: WBS_RECEIPT_STASH_ID,
      kind: 'wbs-xlsx',
      targetPath: `/wbs-xlsx-draft?receipt=${encodeURIComponent(trimmed)}`,
      receiptId: trimmed,
      title: trimmed,
      preview: trimmed,
      updatedAt: new Date().toISOString(),
    },
    storage,
  )
}

export function loadStashedWbsReceipt(storage: Storage | null = defaultStorage()): StashedWbsDraftEntry | null {
  return (
    listStashedDrafts(storage).find(
      (item): item is StashedWbsDraftEntry => item.kind === 'wbs-xlsx' && item.id === WBS_RECEIPT_STASH_ID,
    ) ?? null
  )
}

export function subscribeDraftAutoStash(onChange: () => void): () => void {
  if (typeof window === 'undefined') return () => {}
  const handleCustom = () => onChange()
  const handleStorage = (event: StorageEvent) => {
    if (event.key === null || event.key === DRAFT_AUTO_STASH_STORAGE_KEY) {
      onChange()
    }
  }
  window.addEventListener(DRAFT_AUTO_STASH_EVENT, handleCustom)
  window.addEventListener('storage', handleStorage)
  return () => {
    window.removeEventListener(DRAFT_AUTO_STASH_EVENT, handleCustom)
    window.removeEventListener('storage', handleStorage)
  }
}
