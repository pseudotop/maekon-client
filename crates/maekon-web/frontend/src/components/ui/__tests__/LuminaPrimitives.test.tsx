import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { I18nextProvider } from 'react-i18next'
import { beforeEach, describe, expect, it } from 'vitest'
import { ThemeProvider, useTheme } from '../../../contexts/ThemeContext'
import i18n from '../../../i18n'
import enLocale from '../../../i18n/locales/en.json'
import esLocale from '../../../i18n/locales/es.json'
import jaLocale from '../../../i18n/locales/ja.json'
import koLocale from '../../../i18n/locales/ko.json'
import zhLocale from '../../../i18n/locales/zh-CN.json'
import { Button } from '../Button'
import { Card } from '../Card'
import { DuotoneIconTile } from '../DuotoneIconTile'
import { ShortcutHint } from '../ShortcutHint'
import { StatusIndicator } from '../StatusIndicator'
import { TechnicalDetail } from '../TechnicalDetail'

const __dirname = path.dirname(fileURLToPath(import.meta.url))
const SRC_ROOT = path.resolve(__dirname, '../../..')

type RgbTriplet = readonly [number, number, number]

function srgbToLinear(channel: number): number {
  const normalized = channel / 255
  return normalized <= 0.04045 ? normalized / 12.92 : ((normalized + 0.055) / 1.055) ** 2.4
}

function relativeLuminance([r, g, b]: RgbTriplet): number {
  return 0.2126 * srgbToLinear(r) + 0.7152 * srgbToLinear(g) + 0.0722 * srgbToLinear(b)
}

function contrastRatio(fg: RgbTriplet, bg: RgbTriplet): number {
  const l1 = relativeLuminance(fg)
  const l2 = relativeLuminance(bg)
  const lighter = Math.max(l1, l2)
  const darker = Math.min(l1, l2)
  return (lighter + 0.05) / (darker + 0.05)
}

function parseThemeBlocks(cssText: string): Record<string, Record<string, RgbTriplet>> {
  const themeNames = ['warm', 'daylight', 'mist', 'obsidian'] as const
  const result: Record<string, Record<string, RgbTriplet>> = {}

  for (const name of themeNames) {
    const blockRegex = new RegExp(`:root\\[data-theme="${name}"\\]\\s*\\{([^}]+)\\}`, 'm')
    const match = cssText.match(blockRegex)
    if (!match) {
      result[name] = {}
      continue
    }
    const vars: Record<string, RgbTriplet> = {}
    const varRegex = /(--[a-z0-9-]+)\s*:\s*(\d+)\s+(\d+)\s+(\d+)\s*;/g
    for (const varMatch of match[1].matchAll(varRegex)) {
      vars[varMatch[1]] = [Number(varMatch[2]), Number(varMatch[3]), Number(varMatch[4])]
    }
    result[name] = vars
  }
  return result
}

function validateLuminaStylesheetContract(params: {
  luminaCss: string
  mainCss: string
  overlayCss: string
  overlayMainTsx: string
  panelMainTsx: string
}): string[] {
  const errors: string[] = []
  const { luminaCss, mainCss, overlayCss, overlayMainTsx, panelMainTsx } = params

  if (!mainCss.includes('@import "./styles/lumina-tokens.css";')) {
    errors.push('src/index.css missing lumina-tokens.css import')
  }
  if (!mainCss.includes(':root {') || !mainCss.includes('.dark {')) {
    errors.push('src/index.css missing inline :root or .dark baseline block for static contrast auditor')
  }
  if (!overlayCss.includes('@import "../styles/lumina-tokens.css";')) {
    errors.push('src/overlay/index.css missing lumina-tokens.css import')
  }
  if (!overlayMainTsx.includes('<ThemeProvider>')) {
    errors.push('src/overlay/main.tsx missing <ThemeProvider>')
  }
  if (!panelMainTsx.includes('<ThemeProvider>')) {
    errors.push('src/tracking-panel/main.tsx missing <ThemeProvider>')
  }

  const requiredVars = [
    '--cta-bg',
    '--cta-ink',
    '--brand',
    '--surface-base',
    '--surface-elevated',
    '--surface-sunken',
    '--content',
    '--content-secondary',
    '--content-tertiary',
    '--content-inverse',
  ]

  const blocks = parseThemeBlocks(luminaCss)
  for (const theme of ['warm', 'daylight', 'mist', 'obsidian'] as const) {
    const vars = blocks[theme] ?? {}
    for (const key of requiredVars) {
      if (!vars[key]) {
        errors.push(`${theme}: missing ${key}`)
      }
    }
    if (vars['--content'] && vars['--surface-sunken']) {
      const bodyContrast = contrastRatio(vars['--content'], vars['--surface-sunken'])
      if (bodyContrast < 12.0) {
        errors.push(`${theme}: primary content contrast ${bodyContrast.toFixed(2)} < 12.0`)
      }
    }
    if (vars['--content-secondary'] && vars['--surface-elevated']) {
      const secondaryContrast = contrastRatio(vars['--content-secondary'], vars['--surface-elevated'])
      if (secondaryContrast < 4.5) {
        errors.push(`${theme}: secondary content contrast ${secondaryContrast.toFixed(2)} < 4.5 WCAG AA`)
      }
    }
    if (vars['--cta-ink'] && vars['--cta-bg']) {
      const ctaContrast = contrastRatio(vars['--cta-ink'], vars['--cta-bg'])
      if (ctaContrast < 14.0) {
        errors.push(`${theme}: primary CTA contrast ${ctaContrast.toFixed(2)} < 14.0`)
      }
    }
    if (vars['--brand'] && vars['--surface-elevated'] && vars['--surface-base']) {
      const trackContrast = contrastRatio(vars['--brand'], vars['--surface-elevated'])
      const thumbContrast = contrastRatio(vars['--brand'], vars['--surface-base'])
      if (trackContrast < 3.0 || thumbContrast < 3.0) {
        errors.push(
          `${theme}: Switch ON non-text contrast (${trackContrast.toFixed(2)} / ${thumbContrast.toFixed(2)}) < 3.0`,
        )
      }
    }
    if (vars['--content-tertiary'] && vars['--surface-elevated'] && vars['--surface-base']) {
      const offTrackContrast = contrastRatio(vars['--content-tertiary'], vars['--surface-elevated'])
      const offThumbContrast = contrastRatio(vars['--content-tertiary'], vars['--surface-base'])
      if (offTrackContrast < 3.0 || offThumbContrast < 3.0) {
        errors.push(
          `${theme}: Switch OFF non-text contrast (${offTrackContrast.toFixed(2)} / ${offThumbContrast.toFixed(2)}) < 3.0`,
        )
      }
    }
  }

  return errors
}

function ProgressiveDisclosureHarness() {
  const { showShortcutHints, setShowShortcutHints, showTechnicalDetails, setShowTechnicalDetails } = useTheme()
  return (
    <div>
      <Button shortcut={['Ctrl', 'K']} data-testid="cmd-btn">
        Search
      </Button>
      <ShortcutHint keys="Esc" forceVisible data-testid="forced-kbd" />
      <TechnicalDetail summary="Diagnostics">
        <span data-testid="raw-hash">sha256:fbb98b38</span>
      </TechnicalDetail>
      <button type="button" data-testid="toggle-shortcuts" onClick={() => setShowShortcutHints(!showShortcutHints)}>
        toggle shortcuts
      </button>
      <button
        type="button"
        data-testid="toggle-technical"
        onClick={() => setShowTechnicalDetails(!showTechnicalDetails)}
      >
        toggle technical
      </button>
    </div>
  )
}

describe('Lumina Machined Primitives & Progressive Disclosure', () => {
  beforeEach(() => {
    localStorage.clear()
  })

  it('hides ShortcutHint and collapses TechnicalDetail by default, revealing them when preferences enable', async () => {
    const user = userEvent.setup()

    render(
      <I18nextProvider i18n={i18n}>
        <ThemeProvider>
          <ProgressiveDisclosureHarness />
        </ThemeProvider>
      </I18nextProvider>,
    )

    // Hidden by default for clean everyday office UX
    expect(screen.getByTestId('cmd-btn').querySelector('kbd')).toBeNull()
    // Forced hint (e.g., cheat sheet) still renders
    expect(screen.getByTestId('forced-kbd').querySelector('kbd')).toHaveTextContent('Esc')
    // Technical detail is collapsed by default
    expect(screen.getByTestId('raw-hash').closest('details')).not.toHaveAttribute('open')

    await user.click(screen.getByTestId('toggle-shortcuts'))
    const kbds = screen.getByTestId('cmd-btn').querySelectorAll('kbd')
    expect(kbds).toHaveLength(2)
    expect(kbds[0]).toHaveTextContent('Ctrl')
    expect(kbds[1]).toHaveTextContent('K')

    await user.click(screen.getByTestId('toggle-technical'))
    expect(screen.getByTestId('raw-hash').closest('details')).toHaveAttribute('open')
  })

  it('renders borderless StatusIndicator, DuotoneIconTile, and Card hero/well variants cleanly', () => {
    render(
      <div>
        <StatusIndicator data-testid="status-ok" tone="connected" label="Protected" value={42} pulse />
        <Card data-testid="hero-card" variant="hero">
          Hero
        </Card>
        <Card data-testid="well-card" variant="well">
          Well
        </Card>
        <DuotoneIconTile data-testid="icon-tile" icon={<span>*</span>} size="md" />
      </div>,
    )

    expect(screen.getByTestId('status-ok')).toHaveTextContent('Protected')
    expect(screen.getByTestId('status-ok')).toHaveTextContent('42')
    expect(screen.getByTestId('hero-card')).toHaveClass('lumina-card-hero')
    expect(screen.getByTestId('well-card')).toHaveClass('lumina-well')
    expect(screen.getByTestId('icon-tile')).toHaveClass('lumina-well')
  })
})

describe('Lumina 3-WebView CSS SSOT, WCAG AA Contrast & Mutation Falsification', () => {
  const luminaCss = fs.readFileSync(path.join(SRC_ROOT, 'styles/lumina-tokens.css'), 'utf8')
  const mainCss = fs.readFileSync(path.join(SRC_ROOT, 'index.css'), 'utf8')
  const overlayCss = fs.readFileSync(path.join(SRC_ROOT, 'overlay/index.css'), 'utf8')
  const overlayMainTsx = fs.readFileSync(path.join(SRC_ROOT, 'overlay/main.tsx'), 'utf8')
  const panelMainTsx = fs.readFileSync(path.join(SRC_ROOT, 'tracking-panel/main.tsx'), 'utf8')

  it('passes 3-WebView SSOT wiring and WCAG 2.2 AA / 1.4.11 contrast across all 4 studio themes', () => {
    const errors = validateLuminaStylesheetContract({
      luminaCss,
      mainCss,
      overlayCss,
      overlayMainTsx,
      panelMainTsx,
    })
    expect(errors).toEqual([])
  })

  it('falsification / mutation control: immediately fails red if overlay drops import, loses ThemeProvider, or degrades contrast', () => {
    // Mutation 1: Regression back to overlay missing lumina-tokens.css import
    const missingOverlayImport = validateLuminaStylesheetContract({
      luminaCss,
      mainCss,
      overlayCss: overlayCss.replace('@import "../styles/lumina-tokens.css";', ''),
      overlayMainTsx,
      panelMainTsx,
    })
    expect(missingOverlayImport).toContain('src/overlay/index.css missing lumina-tokens.css import')

    // Mutation 2: Regression dropping ThemeProvider from tracking-panel
    const missingPanelProvider = validateLuminaStylesheetContract({
      luminaCss,
      mainCss,
      overlayCss,
      overlayMainTsx,
      panelMainTsx: panelMainTsx.replace('<ThemeProvider>', '<>').replace('</ThemeProvider>', '</>'),
    })
    expect(missingPanelProvider).toContain('src/tracking-panel/main.tsx missing <ThemeProvider>')

    // Mutation 3: Low-contrast CTA regression in obsidian
    const degradedContrastCss = luminaCss.replace('--cta-ink: 9 9 11;', '--cta-ink: 200 200 200;')
    const contrastErrors = validateLuminaStylesheetContract({
      luminaCss: degradedContrastCss,
      mainCss,
      overlayCss,
      overlayMainTsx,
      panelMainTsx,
    })
    expect(contrastErrors.some((msg) => msg.startsWith('obsidian: primary CTA contrast'))).toBe(true)
  })

  it('maintains 5-locale parity across en, ko, ja, zh-CN, and es for all Lumina appearance keys', () => {
    const requiredKeys = [
      'appearancePaletteLabel',
      'themeSystemName',
      'themeSystemDesc',
      'themeWarmName',
      'themeWarmDesc',
      'themeDaylightName',
      'themeDaylightDesc',
      'themeMistName',
      'themeMistDesc',
      'themeObsidianName',
      'themeObsidianDesc',
      'shortcutHintsLabel',
      'shortcutHintsDesc',
      'technicalDetailsLabel',
      'technicalDetailsToggleLabel',
      'technicalDetailsToggleDesc',
    ] as const

    const locales = {
      en: enLocale.settings as Record<string, string>,
      ko: koLocale.settings as Record<string, string>,
      ja: jaLocale.settings as Record<string, string>,
      'zh-CN': zhLocale.settings as Record<string, string>,
      es: esLocale.settings as Record<string, string>,
    }

    for (const [localeName, settingsMap] of Object.entries(locales)) {
      for (const key of requiredKeys) {
        expect(typeof settingsMap[key], `${localeName}.settings.${key}`).toBe('string')
        expect(settingsMap[key].trim().length, `${localeName}.settings.${key} non-empty`).toBeGreaterThan(0)
      }
    }
  })
})
