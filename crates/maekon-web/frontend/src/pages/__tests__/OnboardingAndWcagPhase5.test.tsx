import fs from 'node:fs'
import path from 'node:path'
import { act, fireEvent, screen, waitFor } from '@testing-library/react'
import { Route, Routes, useLocation } from 'react-router-dom'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { renderWithProviders } from '../../__tests__/helpers/render-helpers'
import { HubSnapBottomBar, SNAP_VIEWPORT_MAX_WIDTH } from '../../components/shell/HubSnapBottomBar'
import TitleBar, { FIRST_CLOSE_GUIDE_STORAGE_KEY, MAIN_HIDDEN_TO_TRAY_EVENT } from '../../components/shell/TitleBar'
import { LUMINA_THEMES, type LuminaThemeId, ThemeProvider } from '../../contexts/ThemeContext'
import * as toastModule from '../../hooks/useToast'
import i18n from '../../i18n'
import en from '../../i18n/locales/en.json'
import es from '../../i18n/locales/es.json'
import ja from '../../i18n/locales/ja.json'
import ko from '../../i18n/locales/ko.json'
import zhCN from '../../i18n/locales/zh-CN.json'
import Onboarding from '../Onboarding'

const { mockInvoke, mockHideWindow, mockEmitEvent } = vi.hoisted(() => ({
  mockInvoke: vi.fn(),
  mockHideWindow: vi.fn(() => Promise.resolve()),
  mockEmitEvent: vi.fn(() => Promise.resolve()),
}))

vi.mock('@tauri-apps/api/core', () => ({
  invoke: (...args: unknown[]) => mockInvoke(...args),
}))

vi.mock('@tauri-apps/api/event', () => ({
  emit: (...args: unknown[]) => mockEmitEvent(...args),
}))

vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({
    hide: mockHideWindow,
    minimize: vi.fn(() => Promise.resolve()),
    maximize: vi.fn(() => Promise.resolve()),
    unmaximize: vi.fn(() => Promise.resolve()),
    isMaximized: vi.fn(() => Promise.resolve(false)),
  }),
}))

type RgbTriplet = readonly [number, number, number]

function srgbChannelToLinear(channel255: number): number {
  const c = channel255 / 255
  return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4
}

function relativeLuminance([r, g, b]: RgbTriplet): number {
  return 0.2126 * srgbChannelToLinear(r) + 0.7152 * srgbChannelToLinear(g) + 0.0722 * srgbChannelToLinear(b)
}

function wcagContrastRatio(fg: RgbTriplet, bg: RgbTriplet): number {
  const l1 = relativeLuminance(fg)
  const l2 = relativeLuminance(bg)
  const lighter = Math.max(l1, l2)
  const darker = Math.min(l1, l2)
  return (lighter + 0.05) / (darker + 0.05)
}

function parseThemeTokensFromCss(): Record<LuminaThemeId, Record<string, RgbTriplet>> {
  const cssPath = path.resolve(__dirname, '../../styles/lumina-tokens.css')
  const css = fs.readFileSync(cssPath, 'utf-8')

  const extractBlock = (theme: LuminaThemeId): Record<string, RgbTriplet> => {
    const escaped = theme.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
    const pattern = new RegExp(`:root\\[data-theme="${escaped}"\\]\\s*\\{([\\s\\S]*?)\\n\\}`, 'm')
    const match = css.match(pattern)
    if (!match) {
      throw new Error(`Missing :root[data-theme="${theme}"] block in lumina-tokens.css`)
    }
    const vars: Record<string, RgbTriplet> = {}
    const varRegex = /--([a-z0-9-]+):\s*(\d+)\s+(\d+)\s+(\d+)\s*;/g
    for (const row of match[1].matchAll(varRegex)) {
      vars[row[1]] = [Number(row[2]), Number(row[3]), Number(row[4])]
    }
    return vars
  }

  const warmVars = extractBlock('warm')
  return {
    warm: warmVars,
    daylight: { ...warmVars, ...extractBlock('daylight') },
    mist: { ...warmVars, ...extractBlock('mist') },
    obsidian: { ...warmVars, ...extractBlock('obsidian') },
  }
}

function flatKeys(obj: Record<string, unknown>, prefix = ''): string[] {
  const out: string[] = []
  for (const [k, v] of Object.entries(obj)) {
    const next = prefix ? `${prefix}.${k}` : k
    if (v !== null && typeof v === 'object' && !Array.isArray(v)) {
      out.push(...flatKeys(v as Record<string, unknown>, next))
    } else {
      out.push(next)
    }
  }
  return out.sort()
}

function LocationProbe() {
  const location = useLocation()
  return <output data-testid="current-pathname">{location.pathname}</output>
}

describe('MK-LUMINA-01.5 Phase 5 — Friendly Onboarding, First-Close Toast, <720px Snap & 4-Theme WCAG', () => {
  const originalInnerWidth = window.innerWidth

  beforeEach(async () => {
    window.localStorage.clear()
    window.sessionStorage.clear()
    mockInvoke.mockReset()
    mockHideWindow.mockClear()
    mockEmitEvent.mockClear()
    mockInvoke.mockImplementation((cmd: string) => {
      if (cmd === 'complete_onboarding') return Promise.resolve(undefined)
      return Promise.reject(new Error(`unmocked ${cmd}`))
    })
    Object.defineProperty(window, 'innerWidth', { configurable: true, writable: true, value: 1280 })
    await i18n.changeLanguage('en')
  })

  afterEach(() => {
    Object.defineProperty(window, 'innerWidth', { configurable: true, writable: true, value: originalInnerWidth })
    vi.restoreAllMocks()
  })

  it('switches studio themes live on Onboarding Step 0 without mutating backend settings or StepDots structure', () => {
    renderWithProviders(
      <ThemeProvider>
        <Onboarding onComplete={vi.fn()} />
      </ThemeProvider>,
    )

    const card = screen.getByTestId('onboarding-card')
    // Preserve #13734 structural invariant: StepDots owns the exact 5 fieldset > div dots.
    expect(card.querySelectorAll('fieldset > div')).toHaveLength(5)
    expect(screen.getByTestId('onboarding-stage-caption')).toHaveTextContent(en.luminaOnboarding.stageAtmosphere)

    const mistBtn = screen.getByTestId('onboarding-theme-option-mist')
    fireEvent.click(mistBtn)
    expect(mistBtn).toHaveAttribute('aria-pressed', 'true')
    expect(document.documentElement.dataset.theme).toBe('mist')

    const obsidianBtn = screen.getByTestId('onboarding-theme-option-obsidian')
    fireEvent.click(obsidianBtn)
    expect(obsidianBtn).toHaveAttribute('aria-pressed', 'true')
    expect(document.documentElement.dataset.theme).toBe('obsidian')

    const warmBtn = screen.getByTestId('onboarding-theme-option-warm')
    fireEvent.click(warmBtn)
    expect(warmBtn).toHaveAttribute('aria-pressed', 'true')
    expect(document.documentElement.dataset.theme).toBe('warm')

    // Zero backend consent or settings writes during theme selection.
    expect(mockInvoke).not.toHaveBeenCalled()
  })

  it('renders the Halo Pill & Tray shrink morph guide on StepReady and toggles preview state', async () => {
    window.localStorage.setItem('maekon.onboarding.step', '4')
    renderWithProviders(
      <ThemeProvider>
        <Onboarding onComplete={vi.fn()} />
      </ThemeProvider>,
    )

    const guide = await screen.findByTestId('onboarding-halo-morph-guide')
    expect(guide).toHaveAttribute('data-morph-state', 'halo')
    expect(screen.getByTestId('onboarding-halo-pill-preview')).toHaveAttribute('data-halo-anchor', 'bottom-center')
    expect(screen.getByTestId('onboarding-stage-caption')).toHaveTextContent(en.luminaOnboarding.stageHaloGuide)

    const replayBtn = screen.getByTestId('onboarding-halo-morph-replay')
    fireEvent.click(replayBtn)
    expect(guide).toHaveAttribute('data-morph-state', 'window')

    fireEvent.click(replayBtn)
    expect(guide).toHaveAttribute('data-morph-state', 'halo')
  })

  it('delegates Tauri first-close guide to surviving Halo event without wasting an invisible main-window toast, and falls back to 1-time browser toast when window cannot hide', async () => {
    const addToastSpy = vi.spyOn(toastModule, 'addToast')
    renderWithProviders(<TitleBar onSearchOpen={vi.fn()} onQuickSettingsOpen={vi.fn()} />)

    const closeBtn = screen.getByTestId('titlebar-close')
    fireEvent.click(closeBtn)

    await waitFor(() => {
      expect(mockHideWindow).toHaveBeenCalledTimes(1)
    })
    // Falsification (#14204): hiding main window must NOT fire a 0ms dead toast or burn the one-time key before Halo shows it.
    expect(mockEmitEvent).toHaveBeenCalledWith(MAIN_HIDDEN_TO_TRAY_EVENT)
    expect(addToastSpy).not.toHaveBeenCalled()
    expect(window.localStorage.getItem(FIRST_CLOSE_GUIDE_STORAGE_KEY)).toBeNull()

    // Browser dashboard fallback: when native hide() throws (window stays visible), emit the one-time in-page guide toast once.
    mockHideWindow.mockRejectedValueOnce(new Error('not in tauri')).mockRejectedValueOnce(new Error('not in tauri'))
    fireEvent.click(closeBtn)
    await waitFor(() => {
      expect(addToastSpy).toHaveBeenCalledTimes(1)
    })
    expect(addToastSpy).toHaveBeenCalledWith('info', en.luminaOnboarding.firstCloseToast)
    expect(window.localStorage.getItem(FIRST_CLOSE_GUIDE_STORAGE_KEY)).toBe('1')

    fireEvent.click(closeBtn)
    await waitFor(() => {
      expect(mockHideWindow).toHaveBeenCalledTimes(3)
    })
    expect(addToastSpy).toHaveBeenCalledTimes(1)
  })

  it('falsification & responsive morph: hides HubSnapBottomBar at >=720px and mounts 4-Hub bottom bar at <720px Excel snap width', () => {
    Object.defineProperty(window, 'innerWidth', {
      configurable: true,
      writable: true,
      value: SNAP_VIEWPORT_MAX_WIDTH + 1, // 720px boundary
    })

    renderWithProviders(
      <>
        <LocationProbe />
        <Routes>
          <Route path="*" element={<HubSnapBottomBar />} />
        </Routes>
      </>,
      { routerProps: { initialEntries: ['/overview'] } },
    )

    // Falsification at 720px: desktop layout keeps bottom snap bar completely unmounted.
    expect(screen.queryByTestId('hub-snap-bottom-bar')).not.toBeInTheDocument()

    // Snap alongside Excel at 640px (< 720px): bottom 4-Hub bar morphs into view.
    act(() => {
      Object.defineProperty(window, 'innerWidth', { configurable: true, writable: true, value: 640 })
      window.dispatchEvent(new Event('resize'))
    })

    const bar = screen.getByTestId('hub-snap-bottom-bar')
    expect(bar).toBeInTheDocument()
    expect(screen.getByTestId('hub-snap-tab-now')).toHaveAttribute('aria-current', 'page')

    fireEvent.click(screen.getByTestId('hub-snap-tab-shield'))
    expect(screen.getByTestId('current-pathname')).toHaveTextContent('/privacy/data')
    expect(screen.getByTestId('hub-snap-tab-shield')).toHaveAttribute('aria-current', 'page')
  })

  it('verifies WCAG 2.1 AA/AAA luminance contrast across all 4 studio themes and fails on a low-contrast mutation', () => {
    // Mutation falsification: prove a low-contrast warm-gray-on-cream pair is caught (< 4.5:1).
    const mutatedLowContrast = wcagContrastRatio([160, 155, 150], [250, 248, 244])
    expect(mutatedLowContrast).toBeLessThan(4.5)

    const themes = parseThemeTokensFromCss()
    for (const themeId of LUMINA_THEMES) {
      const palette = themes[themeId]
      expect(
        wcagContrastRatio(palette.content, palette['surface-base']),
        `${themeId}: content vs surface-base`,
      ).toBeGreaterThanOrEqual(12.0)
      expect(
        wcagContrastRatio(palette.content, palette['surface-elevated']),
        `${themeId}: content vs surface-elevated`,
      ).toBeGreaterThanOrEqual(12.0)
      expect(
        wcagContrastRatio(palette.content, palette['surface-sunken']),
        `${themeId}: content vs surface-sunken`,
      ).toBeGreaterThanOrEqual(12.0)
      expect(
        wcagContrastRatio(palette['content-secondary'], palette['surface-base']),
        `${themeId}: content-secondary vs surface-base`,
      ).toBeGreaterThanOrEqual(4.5)
      expect(
        wcagContrastRatio(palette['content-secondary'], palette['surface-elevated']),
        `${themeId}: content-secondary vs surface-elevated`,
      ).toBeGreaterThanOrEqual(4.5)
      expect(
        wcagContrastRatio(palette['content-tertiary'], palette['surface-elevated']),
        `${themeId}: content-tertiary vs surface-elevated`,
      ).toBeGreaterThanOrEqual(4.5)
      expect(
        wcagContrastRatio(palette['cta-ink'], palette['cta-bg']),
        `${themeId}: cta-ink vs cta-bg`,
      ).toBeGreaterThanOrEqual(12.0)
      expect(
        wcagContrastRatio(palette['brand-text'], palette['surface-elevated']),
        `${themeId}: brand-text vs surface-elevated`,
      ).toBeGreaterThanOrEqual(7.0)
    }
  })

  it('maintains 5-locale key parity across all Lumina v5 namespaces', () => {
    const locales = { en, ko, ja, 'zh-CN': zhCN, es } as const
    const namespaces = ['luminaShell', 'luminaOverlay', 'luminaHubs', 'luminaOnboarding'] as const

    for (const ns of namespaces) {
      const expected = flatKeys((en as unknown as Record<string, Record<string, unknown>>)[ns])
      expect(expected.length).toBeGreaterThan(0)
      for (const [code, bundle] of Object.entries(locales)) {
        const actual = flatKeys((bundle as unknown as Record<string, Record<string, unknown>>)[ns])
        expect(actual, `${ns} key mismatch in ${code}`).toEqual(expected)
      }
    }
  })
})
