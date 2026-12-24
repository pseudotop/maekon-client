import { createContext, type ReactNode, useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react'

export type Theme = 'dark' | 'light'
export type LuminaThemeId = 'warm' | 'daylight' | 'mist' | 'obsidian'
export type LuminaThemePreference = 'system' | LuminaThemeId

export const LUMINA_THEMES: readonly LuminaThemeId[] = ['warm', 'daylight', 'mist', 'obsidian'] as const
export const LUMINA_PREFERENCES: readonly LuminaThemePreference[] = [
  'system',
  'warm',
  'daylight',
  'mist',
  'obsidian',
] as const

export interface UiPreferencesSnapshot {
  showShortcutHints: boolean
  showTechnicalDetails: boolean
}

export interface UiPreferencesBroadcastPayload {
  sourceId: string
  themePreference: LuminaThemePreference
  showShortcutHints: boolean
  showTechnicalDetails: boolean
}

export interface ThemeContextType {
  /** Effective polarity ('light' | 'dark') kept backward-compatible for all existing callers. */
  theme: Theme
  /** Active resolved Lumina studio theme ('warm' | 'daylight' | 'mist' | 'obsidian'). */
  themeId: LuminaThemeId
  /** Saved user preference ('system' | LuminaThemeId). */
  themePreference: LuminaThemePreference
  toggleTheme: () => void
  setTheme: (theme: Theme | LuminaThemePreference) => void
  setThemePreference: (preference: LuminaThemePreference) => void
  /** Progressive disclosure: show keyboard shortcut caps (<ShortcutHint>). Default false for non-IT clarity. */
  showShortcutHints: boolean
  setShowShortcutHints: (show: boolean) => void
  /** Progressive disclosure: expand technical diagnostics (<TechnicalDetail>) by default. Default false. */
  showTechnicalDetails: boolean
  setShowTechnicalDetails: (show: boolean) => void
}

const ThemeContext = createContext<ThemeContextType | undefined>(undefined)

export const LEGACY_THEME_STORAGE_KEY = 'maekon-theme'
export const THEME_PREFERENCE_STORAGE_KEY = 'maekon-theme-preference'
export const UI_PREFERENCES_STORAGE_KEY = 'maekon-ui-preferences'
export const TAURI_UI_PREFERENCES_EVENT = 'ui:preferences-changed'
export const LUMINA_BROADCAST_CHANNEL = 'maekon-lumina-preferences'

function isLuminaThemeId(value: unknown): value is LuminaThemeId {
  return value === 'warm' || value === 'daylight' || value === 'mist' || value === 'obsidian'
}

function isLuminaThemePreference(value: unknown): value is LuminaThemePreference {
  return value === 'system' || isLuminaThemeId(value)
}

function readOsLightPreference(): boolean {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') {
    return false
  }
  return window.matchMedia('(prefers-color-scheme: light)').matches
}

export function resolveLuminaThemeId(preference: LuminaThemePreference, osPrefersLight: boolean): LuminaThemeId {
  if (preference === 'system') {
    return osPrefersLight ? 'warm' : 'obsidian'
  }
  return preference
}

export function themePolarityOf(themeId: LuminaThemeId): Theme {
  return themeId === 'obsidian' ? 'dark' : 'light'
}

function readInitialThemePreference(): LuminaThemePreference {
  if (typeof window === 'undefined') {
    return 'system'
  }
  try {
    const savedPref = localStorage.getItem(THEME_PREFERENCE_STORAGE_KEY)
    if (isLuminaThemePreference(savedPref)) {
      return savedPref
    }
    const legacy = localStorage.getItem(LEGACY_THEME_STORAGE_KEY)
    if (isLuminaThemePreference(legacy)) {
      return legacy
    }
    if (legacy === 'light') {
      return 'warm'
    }
    if (legacy === 'dark') {
      return 'obsidian'
    }
  } catch {
    // Ignore storage access errors in restricted sandbox contexts.
  }
  return 'system'
}

function readInitialUiPreferences(): UiPreferencesSnapshot {
  if (typeof window === 'undefined') {
    return { showShortcutHints: false, showTechnicalDetails: false }
  }
  try {
    const raw = localStorage.getItem(UI_PREFERENCES_STORAGE_KEY)
    if (!raw) {
      return { showShortcutHints: false, showTechnicalDetails: false }
    }
    const parsed = JSON.parse(raw) as Partial<UiPreferencesSnapshot>
    return {
      showShortcutHints: parsed.showShortcutHints === true,
      showTechnicalDetails: parsed.showTechnicalDetails === true,
    }
  } catch {
    return { showShortcutHints: false, showTechnicalDetails: false }
  }
}

function hasTauriEventPlugin(forceEnable?: boolean): boolean {
  if (typeof window === 'undefined') {
    return false
  }
  if (forceEnable) {
    return true
  }
  const win = window as unknown as Record<string, unknown>
  if (!('__TAURI_INTERNALS__' in win)) {
    return false
  }
  const eventInternals = win.__TAURI_EVENT_PLUGIN_INTERNALS__ as Record<string, unknown> | undefined
  return typeof eventInternals?.unregisterListener === 'function'
}

export interface ThemeProviderProps {
  children: ReactNode
  /** Explicitly opt into Tauri IPC event sync when testing with mocked @tauri-apps/api/event. */
  enableTauriEventSync?: boolean
}

export function ThemeProvider({ children, enableTauriEventSync }: ThemeProviderProps) {
  const sourceIdRef = useRef<string>(`lumina-${Math.random().toString(36).slice(2, 10)}`)
  const broadcastChannelRef = useRef<BroadcastChannel | null>(null)
  const [themePreference, setThemePreferenceState] = useState<LuminaThemePreference>(readInitialThemePreference)
  const [osPrefersLight, setOsPrefersLight] = useState<boolean>(readOsLightPreference)
  const [uiPreferences, setUiPreferences] = useState<UiPreferencesSnapshot>(readInitialUiPreferences)
  const lastLightThemeRef = useRef<Exclude<LuminaThemeId, 'obsidian'>>('warm')

  const themeId = useMemo(
    () => resolveLuminaThemeId(themePreference, osPrefersLight),
    [themePreference, osPrefersLight],
  )
  const theme = useMemo(() => themePolarityOf(themeId), [themeId])

  if (themeId !== 'obsidian') {
    lastLightThemeRef.current = themeId
  }

  // Track OS prefers-color-scheme changes in real time while preference === 'system'.
  useEffect(() => {
    if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') {
      return
    }
    const mql = window.matchMedia('(prefers-color-scheme: light)')
    const handleMediaChange = (event: MediaQueryListEvent) => {
      setOsPrefersLight(event.matches)
    }
    if (typeof mql.addEventListener === 'function') {
      mql.addEventListener('change', handleMediaChange)
      return () => mql.removeEventListener('change', handleMediaChange)
    }
    return undefined
  }, [])

  // Apply resolved theme tokens & classes to <html> and persist to localStorage.
  useEffect(() => {
    const root = document.documentElement
    root.dataset.theme = themeId
    root.dataset.themePreference = themePreference
    if (theme === 'dark') {
      root.classList.add('dark')
      root.classList.remove('light')
      root.style.colorScheme = 'dark'
    } else {
      root.classList.add('light')
      root.classList.remove('dark')
      root.style.colorScheme = 'light'
    }
    try {
      localStorage.setItem(LEGACY_THEME_STORAGE_KEY, theme)
      localStorage.setItem(THEME_PREFERENCE_STORAGE_KEY, themePreference)
    } catch {
      // Ignore storage write errors.
    }
  }, [theme, themeId, themePreference])

  // Persist progressive-disclosure UI preferences.
  useEffect(() => {
    try {
      localStorage.setItem(UI_PREFERENCES_STORAGE_KEY, JSON.stringify(uiPreferences))
    } catch {
      // Ignore storage write errors.
    }
  }, [uiPreferences])

  const broadcastPreferences = useCallback(
    (nextPref: LuminaThemePreference, nextUi: UiPreferencesSnapshot) => {
      const payload: UiPreferencesBroadcastPayload = {
        sourceId: sourceIdRef.current,
        themePreference: nextPref,
        showShortcutHints: nextUi.showShortcutHints,
        showTechnicalDetails: nextUi.showTechnicalDetails,
      }
      try {
        broadcastChannelRef.current?.postMessage(payload)
      } catch {
        // Ignore closed or unsupported BroadcastChannel errors.
      }
      if (!hasTauriEventPlugin(enableTauriEventSync)) {
        return
      }
      void import('@tauri-apps/api/event')
        .then(({ emit }) => emit(TAURI_UI_PREFERENCES_EVENT, payload))
        .catch(() => {
          // Ignore Tauri event errors outside desktop shell.
        })
    },
    [enableTauriEventSync],
  )

  // Listen for cross-WebView updates via StorageEvent, BroadcastChannel, and Tauri IPC event bus.
  useEffect(() => {
    const applyInboundPayload = (payload: UiPreferencesBroadcastPayload | undefined) => {
      if (!payload || payload.sourceId === sourceIdRef.current) {
        return
      }
      if (isLuminaThemePreference(payload.themePreference)) {
        setThemePreferenceState(payload.themePreference)
      }
      setUiPreferences({
        showShortcutHints: payload.showShortcutHints === true,
        showTechnicalDetails: payload.showTechnicalDetails === true,
      })
    }

    const handleStorage = (event: StorageEvent) => {
      if (event.key === THEME_PREFERENCE_STORAGE_KEY && isLuminaThemePreference(event.newValue)) {
        setThemePreferenceState(event.newValue)
      } else if (event.key === LEGACY_THEME_STORAGE_KEY && !localStorage.getItem(THEME_PREFERENCE_STORAGE_KEY)) {
        if (event.newValue === 'light') setThemePreferenceState('warm')
        if (event.newValue === 'dark') setThemePreferenceState('obsidian')
      } else if (event.key === UI_PREFERENCES_STORAGE_KEY && event.newValue) {
        try {
          const parsed = JSON.parse(event.newValue) as Partial<UiPreferencesSnapshot>
          setUiPreferences({
            showShortcutHints: parsed.showShortcutHints === true,
            showTechnicalDetails: parsed.showTechnicalDetails === true,
          })
        } catch {
          // Ignore malformed JSON.
        }
      }
    }

    window.addEventListener('storage', handleStorage)

    let channel: BroadcastChannel | null = null
    if (typeof BroadcastChannel === 'function') {
      try {
        channel = new BroadcastChannel(LUMINA_BROADCAST_CHANNEL)
        broadcastChannelRef.current = channel
        channel.onmessage = (event: MessageEvent<UiPreferencesBroadcastPayload>) => {
          applyInboundPayload(event.data)
        }
      } catch {
        channel = null
      }
    }

    let disposed = false
    let unlistenFn: (() => void) | null = null

    const safeUnlisten = (fn: (() => void) | null) => {
      if (!fn) return
      try {
        void Promise.resolve(fn()).catch(() => {
          // Ignore partial Tauri stub teardown errors.
        })
      } catch {
        // Ignore synchronous teardown errors.
      }
    }

    if (hasTauriEventPlugin(enableTauriEventSync)) {
      void import('@tauri-apps/api/event')
        .then(({ listen }) =>
          listen<UiPreferencesBroadcastPayload>(TAURI_UI_PREFERENCES_EVENT, (event) => {
            applyInboundPayload(event.payload)
          }),
        )
        .then((unlisten) => {
          if (disposed) {
            safeUnlisten(unlisten)
          } else {
            unlistenFn = unlisten
          }
        })
        .catch(() => {
          // Ignore Tauri event setup errors in web-only mode.
        })
    }

    return () => {
      disposed = true
      window.removeEventListener('storage', handleStorage)
      broadcastChannelRef.current = null
      try {
        channel?.close()
      } catch {
        // Ignore BroadcastChannel close errors.
      }
      safeUnlisten(unlistenFn)
    }
  }, [enableTauriEventSync])

  const setThemePreference = useCallback(
    (preference: LuminaThemePreference) => {
      setThemePreferenceState(preference)
      broadcastPreferences(preference, uiPreferences)
    },
    [broadcastPreferences, uiPreferences],
  )

  const setTheme = useCallback(
    (newTheme: Theme | LuminaThemePreference) => {
      let resolvedPref: LuminaThemePreference
      if (newTheme === 'dark') {
        resolvedPref = 'obsidian'
      } else if (newTheme === 'light') {
        resolvedPref = lastLightThemeRef.current
      } else {
        resolvedPref = newTheme
      }
      setThemePreferenceState(resolvedPref)
      broadcastPreferences(resolvedPref, uiPreferences)
    },
    [broadcastPreferences, uiPreferences],
  )

  const toggleTheme = useCallback(() => {
    const nextPref: LuminaThemePreference = theme === 'dark' ? lastLightThemeRef.current : 'obsidian'
    setThemePreferenceState(nextPref)
    broadcastPreferences(nextPref, uiPreferences)
  }, [broadcastPreferences, theme, uiPreferences])

  const setShowShortcutHints = useCallback(
    (show: boolean) => {
      setUiPreferences((prev) => {
        const next = { ...prev, showShortcutHints: show }
        broadcastPreferences(themePreference, next)
        return next
      })
    },
    [broadcastPreferences, themePreference],
  )

  const setShowTechnicalDetails = useCallback(
    (show: boolean) => {
      setUiPreferences((prev) => {
        const next = { ...prev, showTechnicalDetails: show }
        broadcastPreferences(themePreference, next)
        return next
      })
    },
    [broadcastPreferences, themePreference],
  )

  const contextValue = useMemo<ThemeContextType>(
    () => ({
      theme,
      themeId,
      themePreference,
      toggleTheme,
      setTheme,
      setThemePreference,
      showShortcutHints: uiPreferences.showShortcutHints,
      setShowShortcutHints,
      showTechnicalDetails: uiPreferences.showTechnicalDetails,
      setShowTechnicalDetails,
    }),
    [
      theme,
      themeId,
      themePreference,
      toggleTheme,
      setTheme,
      setThemePreference,
      uiPreferences.showShortcutHints,
      setShowShortcutHints,
      uiPreferences.showTechnicalDetails,
      setShowTechnicalDetails,
    ],
  )

  return <ThemeContext.Provider value={contextValue}>{children}</ThemeContext.Provider>
}

export function useTheme(): ThemeContextType {
  const context = useContext(ThemeContext)
  if (context === undefined) {
    throw new Error('useTheme must be used within a ThemeProvider')
  }
  return context
}

/** Safe optional reader for primitives that may render in isolated tests without a provider. */
export function useOptionalTheme(): ThemeContextType | undefined {
  return useContext(ThemeContext)
}
