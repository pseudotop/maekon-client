import { act, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { I18nextProvider } from 'react-i18next'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import i18n from '../../i18n'
import { AppearanceSection } from '../../pages/setting-tabs/GeneralTab'
import {
  LEGACY_THEME_STORAGE_KEY,
  TAURI_UI_PREFERENCES_EVENT,
  THEME_PREFERENCE_STORAGE_KEY,
  ThemeProvider,
  UI_PREFERENCES_STORAGE_KEY,
  type UiPreferencesBroadcastPayload,
  useTheme,
} from '../ThemeContext'

const tauriListeners = new Map<string, (event: { payload: UiPreferencesBroadcastPayload }) => void>()
const mockEmit = vi.fn().mockResolvedValue(undefined)

vi.mock('@tauri-apps/api/event', () => ({
  emit: (...args: unknown[]) => mockEmit(...args),
  listen: vi.fn((eventName: string, cb: (event: { payload: UiPreferencesBroadcastPayload }) => void) => {
    tauriListeners.set(eventName, cb)
    return Promise.resolve(() => {
      tauriListeners.delete(eventName)
    })
  }),
}))

function installMatchMediaStub(initialLight: boolean) {
  let matches = initialLight
  const changeListeners = new Set<(event: MediaQueryListEvent) => void>()

  Object.defineProperty(window, 'matchMedia', {
    writable: true,
    value: vi.fn().mockImplementation((query: string) => ({
      get matches() {
        return query === '(prefers-color-scheme: light)' ? matches : !matches
      },
      media: query,
      onchange: null,
      addListener: vi.fn(),
      removeListener: vi.fn(),
      addEventListener: vi.fn((type: string, listener: (event: MediaQueryListEvent) => void) => {
        if (type === 'change') changeListeners.add(listener)
      }),
      removeEventListener: vi.fn((type: string, listener: (event: MediaQueryListEvent) => void) => {
        if (type === 'change') changeListeners.delete(listener)
      }),
      dispatchEvent: vi.fn(),
    })),
  })

  return {
    setOsLight(next: boolean) {
      matches = next
      for (const listener of changeListeners) {
        listener({ matches: next, media: '(prefers-color-scheme: light)' } as MediaQueryListEvent)
      }
    },
  }
}

function ThemeProbe() {
  const {
    theme,
    themeId,
    themePreference,
    showShortcutHints,
    showTechnicalDetails,
    setThemePreference,
    toggleTheme,
    setShowShortcutHints,
    setShowTechnicalDetails,
  } = useTheme()

  return (
    <div>
      <span data-testid="probe-polarity">{theme}</span>
      <span data-testid="probe-theme-id">{themeId}</span>
      <span data-testid="probe-pref">{themePreference}</span>
      <span data-testid="probe-shortcuts">{String(showShortcutHints)}</span>
      <span data-testid="probe-technical">{String(showTechnicalDetails)}</span>
      <button type="button" data-testid="btn-mist" onClick={() => setThemePreference('mist')}>
        mist
      </button>
      <button type="button" data-testid="btn-daylight" onClick={() => setThemePreference('daylight')}>
        daylight
      </button>
      <button type="button" data-testid="btn-obsidian" onClick={() => setThemePreference('obsidian')}>
        obsidian
      </button>
      <button type="button" data-testid="btn-toggle" onClick={toggleTheme}>
        toggle
      </button>
      <button type="button" data-testid="btn-shortcuts-on" onClick={() => setShowShortcutHints(true)}>
        shortcuts
      </button>
      <button type="button" data-testid="btn-technical-on" onClick={() => setShowTechnicalDetails(true)}>
        technical
      </button>
    </div>
  )
}

describe('ThemeContext — 4 Curated Studio Themes & 3-WebView Live Sync', () => {
  beforeEach(() => {
    localStorage.clear()
    tauriListeners.clear()
    mockEmit.mockClear()
    delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__
    document.documentElement.className = ''
    delete document.documentElement.dataset.theme
    delete document.documentElement.dataset.themePreference
  })

  afterEach(() => {
    delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__
    installMatchMediaStub(false)
  })

  it('resolves system preference to Warm Paper on light OS and tracks live OS dark/light shifts', () => {
    const media = installMatchMediaStub(true)

    render(
      <ThemeProvider>
        <ThemeProbe />
      </ThemeProvider>,
    )

    expect(screen.getByTestId('probe-pref')).toHaveTextContent('system')
    expect(screen.getByTestId('probe-theme-id')).toHaveTextContent('warm')
    expect(screen.getByTestId('probe-polarity')).toHaveTextContent('light')
    expect(document.documentElement.dataset.theme).toBe('warm')
    expect(document.documentElement).toHaveClass('light')
    expect(document.documentElement).not.toHaveClass('dark')

    act(() => {
      media.setOsLight(false)
    })

    expect(screen.getByTestId('probe-theme-id')).toHaveTextContent('obsidian')
    expect(screen.getByTestId('probe-polarity')).toHaveTextContent('dark')
    expect(document.documentElement.dataset.theme).toBe('obsidian')
    expect(document.documentElement).toHaveClass('dark')
  })

  it('migrates legacy localStorage light/dark values without breaking existing callers', () => {
    installMatchMediaStub(false)
    localStorage.setItem(LEGACY_THEME_STORAGE_KEY, 'light')

    render(
      <ThemeProvider>
        <ThemeProbe />
      </ThemeProvider>,
    )

    expect(screen.getByTestId('probe-theme-id')).toHaveTextContent('warm')
    expect(screen.getByTestId('probe-polarity')).toHaveTextContent('light')
  })

  it('remembers the chosen light studio theme across dark toggles (mist -> obsidian -> mist)', async () => {
    installMatchMediaStub(true)
    const user = userEvent.setup()

    render(
      <ThemeProvider>
        <ThemeProbe />
      </ThemeProvider>,
    )

    await user.click(screen.getByTestId('btn-mist'))
    expect(document.documentElement.dataset.theme).toBe('mist')
    expect(screen.getByTestId('probe-polarity')).toHaveTextContent('light')

    await user.click(screen.getByTestId('btn-toggle'))
    expect(document.documentElement.dataset.theme).toBe('obsidian')
    expect(screen.getByTestId('probe-polarity')).toHaveTextContent('dark')

    await user.click(screen.getByTestId('btn-toggle'))
    expect(document.documentElement.dataset.theme).toBe('mist')
    expect(screen.getByTestId('probe-polarity')).toHaveTextContent('light')
  })

  it('synchronizes across WebViews via StorageEvent and Tauri IPC broadcast while ignoring self-echo', async () => {
    installMatchMediaStub(true)
    const user = userEvent.setup()

    render(
      <ThemeProvider enableTauriEventSync>
        <ThemeProbe />
      </ThemeProvider>,
    )

    await waitFor(() => {
      expect(tauriListeners.has(TAURI_UI_PREFERENCES_EVENT)).toBe(true)
    })

    // Outbound broadcast when changing theme in main window
    await user.click(screen.getByTestId('btn-daylight'))
    await waitFor(() => {
      expect(mockEmit).toHaveBeenCalledWith(
        TAURI_UI_PREFERENCES_EVENT,
        expect.objectContaining({
          themePreference: 'daylight',
          showShortcutHints: false,
          showTechnicalDetails: false,
        }),
      )
    })

    const ownSourceId = (mockEmit.mock.calls[0]?.[1] as UiPreferencesBroadcastPayload).sourceId

    // Negative control: self-echo from same sourceId must NOT overwrite newer local state
    act(() => {
      tauriListeners.get(TAURI_UI_PREFERENCES_EVENT)?.({
        payload: {
          sourceId: ownSourceId,
          themePreference: 'obsidian',
          showShortcutHints: true,
          showTechnicalDetails: true,
        },
      })
    })
    expect(screen.getByTestId('probe-theme-id')).toHaveTextContent('daylight')
    expect(screen.getByTestId('probe-shortcuts')).toHaveTextContent('false')

    // Inbound Tauri broadcast from another WebView (e.g., overlay or settings window)
    act(() => {
      tauriListeners.get(TAURI_UI_PREFERENCES_EVENT)?.({
        payload: {
          sourceId: 'foreign-webview',
          themePreference: 'obsidian',
          showShortcutHints: true,
          showTechnicalDetails: true,
        },
      })
    })
    expect(screen.getByTestId('probe-theme-id')).toHaveTextContent('obsidian')
    expect(screen.getByTestId('probe-shortcuts')).toHaveTextContent('true')
    expect(screen.getByTestId('probe-technical')).toHaveTextContent('true')

    // Inbound StorageEvent from a sibling browser/WebView tab
    act(() => {
      window.dispatchEvent(
        new StorageEvent('storage', {
          key: THEME_PREFERENCE_STORAGE_KEY,
          newValue: 'mist',
        }),
      )
      window.dispatchEvent(
        new StorageEvent('storage', {
          key: UI_PREFERENCES_STORAGE_KEY,
          newValue: JSON.stringify({ showShortcutHints: false, showTechnicalDetails: true }),
        }),
      )
    })
    expect(screen.getByTestId('probe-theme-id')).toHaveTextContent('mist')
    expect(screen.getByTestId('probe-shortcuts')).toHaveTextContent('false')
    expect(screen.getByTestId('probe-technical')).toHaveTextContent('true')
  })

  it('switches themes and progressive disclosure toggles via AppearanceSection radiogroup', async () => {
    installMatchMediaStub(true)
    const user = userEvent.setup()

    render(
      <I18nextProvider i18n={i18n}>
        <ThemeProvider>
          <AppearanceSection />
        </ThemeProvider>
      </I18nextProvider>,
    )

    expect(screen.getByTestId('theme-option-system')).toHaveAttribute('aria-pressed', 'true')
    expect(document.documentElement.dataset.theme).toBe('warm')

    await user.click(screen.getByTestId('theme-option-mist'))
    expect(screen.getByTestId('theme-option-mist')).toHaveAttribute('aria-pressed', 'true')
    expect(document.documentElement.dataset.theme).toBe('mist')

    await user.click(screen.getByTestId('theme-option-obsidian'))
    expect(screen.getByTestId('theme-option-obsidian')).toHaveAttribute('aria-pressed', 'true')
    expect(document.documentElement.dataset.theme).toBe('obsidian')
    expect(document.documentElement).toHaveClass('dark')
  })
})
