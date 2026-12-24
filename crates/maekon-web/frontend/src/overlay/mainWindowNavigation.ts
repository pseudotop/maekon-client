export type DeepFocusDrawerMode = 'refine' | 'inspect' | 'chat'

export interface DeepFocusHandoffPayload {
  path: string
  focusTargetId: string
  drawerMode?: DeepFocusDrawerMode
  title?: string
  draftText?: string
  handedOffAt?: string
}

export const DEEP_FOCUS_HANDOFF_STORAGE_KEY = 'maekon-deep-focus-handoff'
export const DEEP_FOCUS_HANDOFF_DOM_EVENT = 'maekon:deep-focus-handoff'
export const DEEP_FOCUS_HANDOFF_CHANNEL = 'maekon-lumina-handoff'

export function isDeepFocusHandoffPayload(value: unknown): value is DeepFocusHandoffPayload {
  if (typeof value !== 'object' || value === null) {
    return false
  }
  const obj = value as Record<string, unknown>
  return (
    typeof obj.path === 'string' &&
    obj.path.startsWith('/') &&
    typeof obj.focusTargetId === 'string' &&
    obj.focusTargetId.length > 0 &&
    (obj.drawerMode === undefined ||
      obj.drawerMode === 'refine' ||
      obj.drawerMode === 'inspect' ||
      obj.drawerMode === 'chat') &&
    (obj.title === undefined || typeof obj.title === 'string') &&
    (obj.draftText === undefined || typeof obj.draftText === 'string')
  )
}

export function dispatchLocalDeepFocusHandoff(payload: DeepFocusHandoffPayload): void {
  const stamped: DeepFocusHandoffPayload = {
    ...payload,
    handedOffAt: payload.handedOffAt ?? new Date().toISOString(),
  }
  if (typeof window !== 'undefined') {
    try {
      window.localStorage.setItem(DEEP_FOCUS_HANDOFF_STORAGE_KEY, JSON.stringify(stamped))
    } catch {
      // Ignore storage write errors in restricted contexts.
    }
    window.dispatchEvent(new CustomEvent<DeepFocusHandoffPayload>(DEEP_FOCUS_HANDOFF_DOM_EVENT, { detail: stamped }))
  }
  if (typeof BroadcastChannel === 'function') {
    try {
      const ch = new BroadcastChannel(DEEP_FOCUS_HANDOFF_CHANNEL)
      ch.postMessage(stamped)
      ch.close()
    } catch {
      // Ignore BroadcastChannel errors.
    }
  }
}

/** Restore the primary Tauri window before routing its React tree. */
export async function navigateMainWindow(route: string): Promise<void> {
  const [{ invoke }, { emit }] = await Promise.all([import('@tauri-apps/api/core'), import('@tauri-apps/api/event')])
  await invoke('show_main_window')
  await emit('navigate', route)
}

/**
 * Restore the primary Studio window and deliver a structured Deep-Focus Handoff
 * payload over the existing `navigate` channel + cross-WebView storage bridge
 * so the user lands directly on the target card/draft without visual hunting.
 */
export async function handoffToMainWindow(payload: DeepFocusHandoffPayload): Promise<void> {
  const stamped: DeepFocusHandoffPayload = {
    ...payload,
    handedOffAt: payload.handedOffAt ?? new Date().toISOString(),
  }
  dispatchLocalDeepFocusHandoff(stamped)
  const [{ invoke }, { emit }] = await Promise.all([import('@tauri-apps/api/core'), import('@tauri-apps/api/event')])
  await invoke('show_main_window')
  await emit('navigate', stamped)
}
