import { describe, expect, it } from 'vitest'
import en from '../../i18n/locales/en.json'
import es from '../../i18n/locales/es.json'
import ja from '../../i18n/locales/ja.json'
import ko from '../../i18n/locales/ko.json'
import zhCN from '../../i18n/locales/zh-CN.json'
import {
  LUMINA_HUBS,
  type LuminaHubDefinition,
  type RouteNode,
  resolveActiveHub,
  resolveActiveHubTab,
  routeTree,
  validateHubCoverage,
} from '../index'

function collectLeafPaths(obj: Record<string, unknown>, prefix = ''): string[] {
  const paths: string[] = []
  for (const [key, value] of Object.entries(obj)) {
    const next = prefix ? `${prefix}.${key}` : key
    if (value && typeof value === 'object' && !Array.isArray(value)) {
      paths.push(...collectLeafPaths(value as Record<string, unknown>, next))
    } else {
      paths.push(next)
    }
  }
  return paths.sort()
}

function readByPath(obj: Record<string, unknown>, dottedPath: string): unknown {
  return dottedPath.split('.').reduce<unknown>((acc, part) => {
    if (acc && typeof acc === 'object' && part in (acc as Record<string, unknown>)) {
      return (acc as Record<string, unknown>)[part]
    }
    return undefined
  }, obj)
}

describe('4-Hub spatial model & 65-route coverage', () => {
  it('defines exactly 4 everyday hubs in Alt+1..4 order', () => {
    expect(LUMINA_HUBS.map((h) => h.id)).toEqual(['now', 'memory', 'automate', 'shield'])
    expect(LUMINA_HUBS.map((h) => h.shortcutKeys.join('+'))).toEqual(['Alt+1', 'Alt+2', 'Alt+3', 'Alt+4'])
  })

  it('maps every non-utility routeTree destination and child leaf to a hub', () => {
    const report = validateHubCoverage(routeTree)
    expect(report.unmapped).toEqual([])
    expect(report.covered.length).toBeGreaterThanOrEqual(45)
  })

  it('falsification control: detects an unmapped route or removed hub prefix immediately', () => {
    const orphanRoute: RouteNode = {
      path: '/unmapped-orphan-feature',
      labelKey: 'nav.dashboard',
      component: () => null,
    }
    const withOrphan = validateHubCoverage([...routeTree, orphanRoute])
    expect(withOrphan.unmapped).toEqual(['/unmapped-orphan-feature'])

    const mutatedHubs: LuminaHubDefinition[] = LUMINA_HUBS.map((hub) =>
      hub.id === 'shield'
        ? { ...hub, ownedPrefixes: hub.ownedPrefixes.filter((prefix) => prefix !== '/privacy') }
        : hub,
    )
    const missingPrivacy = validateHubCoverage(routeTree, mutatedHubs)
    expect(missingPrivacy.unmapped).toContain('/privacy')
    expect(missingPrivacy.unmapped).toContain('/privacy/data')
  })

  it('resolves longest matching prefix for nested sub-destinations (/privacy/egress vs /privacy/data)', () => {
    const egressHub = resolveActiveHub('/privacy/egress')
    expect(egressHub?.id).toBe('shield')
    if (!egressHub) throw new Error('Expected shield hub')
    expect(resolveActiveHubTab(egressHub, '/privacy/egress').id).toBe('egress')
    expect(resolveActiveHubTab(egressHub, '/privacy/data').id).toBe('privacy')
  })

  it('keeps /settings/* and /login outside the 4 everyday hubs as utility routes', () => {
    expect(resolveActiveHub('/settings')).toBeNull()
    expect(resolveActiveHub('/settings/general')).toBeNull()
    expect(resolveActiveHub('/login')).toBeNull()
  })

  it('maintains 5-locale parity and genuine translations for all luminaShell and new shortcut keys', () => {
    const enShell = (en as Record<string, unknown>).luminaShell as Record<string, unknown>
    const enPaths = collectLeafPaths(enShell)
    expect(enPaths.length).toBeGreaterThanOrEqual(35)

    const locales: Record<string, Record<string, unknown>> = {
      ko: ko as Record<string, unknown>,
      ja: ja as Record<string, unknown>,
      'zh-CN': zhCN as Record<string, unknown>,
      es: es as Record<string, unknown>,
    }

    for (const [localeName, bundle] of Object.entries(locales)) {
      const targetShell = bundle.luminaShell as Record<string, unknown>
      expect(collectLeafPaths(targetShell), `${localeName} luminaShell keys`).toEqual(enPaths)

      for (const leaf of enPaths) {
        const enVal = readByPath(enShell, leaf)
        const targetVal = readByPath(targetShell, leaf)
        expect(typeof targetVal, `${localeName}.luminaShell.${leaf}`).toBe('string')
        expect((targetVal as string).trim().length).toBeGreaterThan(0)
        if (localeName === 'ko' || localeName === 'ja') {
          expect(targetVal, `${localeName}.luminaShell.${leaf} must be translated`).not.toBe(enVal)
        }
      }

      for (const shortcutKey of ['closeToTray', 'quickSettings', 'taskDrawer', 'jumpHubs']) {
        const val = readByPath(bundle, `shortcuts.${shortcutKey}`)
        expect(typeof val, `${localeName}.shortcuts.${shortcutKey}`).toBe('string')
        expect((val as string).trim().length).toBeGreaterThan(0)
      }
    }
  })
})
