import { Compass, History, ShieldCheck, Sparkles } from 'lucide-react'
import type { ComponentType } from 'react'
import { joinChildPath, type RouteNode } from './route-tree'

export type LuminaHubId = 'now' | 'memory' | 'automate' | 'shield'

export interface HubDestinationTab {
  id: string
  labelKey: string
  defaultPath: string
  matchPrefixes: readonly string[]
}

export interface LuminaHubDefinition {
  id: LuminaHubId
  index: 0 | 1 | 2 | 3
  labelKey: string
  subtitleKey: string
  defaultPath: string
  shortcutKeys: readonly [string, string]
  icon: ComponentType<{ className?: string }>
  tabs: readonly HubDestinationTab[]
  ownedPrefixes: readonly string[]
}

/**
 * Utility routes that intentionally live outside the 4 everyday hubs:
 * - `/settings` opens primarily via Quick Settings (`Ctrl+,`) or bottom rail
 * - `/login` is the optional connected-mode authentication screen
 */
export const NON_HUB_UTILITY_PREFIXES: readonly string[] = ['/settings', '/login'] as const

/**
 * 4-Hub everyday spatial model layered cleanly above `routeTree`.
 *
 * Keeps 100% backward compatibility with all 65 legacy URLs, `navGroups`,
 * `navSections`, `ActivityBar`, and `SidePanel` while giving non-IT / office
 * users a clear 4-space mental model (`Today`, `Memory`, `Automate`, `Shield`).
 */
export const LUMINA_HUBS: readonly LuminaHubDefinition[] = [
  {
    id: 'now',
    index: 0,
    labelKey: 'luminaShell.hubs.now.label',
    subtitleKey: 'luminaShell.hubs.now.subtitle',
    defaultPath: '/overview',
    shortcutKeys: ['Alt', '1'],
    icon: Compass,
    tabs: [
      {
        id: 'overview',
        labelKey: 'luminaShell.hubs.now.tabs.overview',
        defaultPath: '/overview',
        matchPrefixes: ['/', '/overview', '/insights', '/day', '/week', '/home'],
      },
      {
        id: 'focus',
        labelKey: 'luminaShell.hubs.now.tabs.focus',
        defaultPath: '/focus/score',
        matchPrefixes: ['/focus'],
      },
      {
        id: 'tasks',
        labelKey: 'luminaShell.hubs.now.tabs.tasks',
        defaultPath: '/tasks',
        matchPrefixes: ['/tasks'],
      },
      {
        id: 'coaching',
        labelKey: 'luminaShell.hubs.now.tabs.coaching',
        defaultPath: '/coaching/goals',
        matchPrefixes: ['/coaching'],
      },
      {
        id: 'reports',
        labelKey: 'luminaShell.hubs.now.tabs.reports',
        defaultPath: '/reports/activity',
        matchPrefixes: ['/reports'],
      },
    ],
    ownedPrefixes: [
      '/overview',
      '/insights',
      '/focus',
      '/tasks',
      '/coaching',
      '/reports',
      '/day',
      '/week',
      '/home',
      '/',
    ],
  },
  {
    id: 'memory',
    index: 1,
    labelKey: 'luminaShell.hubs.memory.label',
    subtitleKey: 'luminaShell.hubs.memory.subtitle',
    defaultPath: '/timeline/all',
    shortcutKeys: ['Alt', '2'],
    icon: History,
    tabs: [
      {
        id: 'timeline',
        labelKey: 'luminaShell.hubs.memory.tabs.timeline',
        defaultPath: '/timeline/all',
        matchPrefixes: ['/timeline'],
      },
      {
        id: 'search',
        labelKey: 'luminaShell.hubs.memory.tabs.search',
        defaultPath: '/search',
        matchPrefixes: ['/search'],
      },
      {
        id: 'replay',
        labelKey: 'luminaShell.hubs.memory.tabs.replay',
        defaultPath: '/replay/timeline',
        matchPrefixes: ['/replay'],
      },
      {
        id: 'chat',
        labelKey: 'luminaShell.hubs.memory.tabs.chat',
        defaultPath: '/chat',
        matchPrefixes: ['/chat'],
      },
    ],
    ownedPrefixes: ['/timeline', '/search', '/replay', '/chat'],
  },
  {
    id: 'automate',
    index: 2,
    labelKey: 'luminaShell.hubs.automate.label',
    subtitleKey: 'luminaShell.hubs.automate.subtitle',
    defaultPath: '/automation/policies',
    shortcutKeys: ['Alt', '3'],
    icon: Sparkles,
    tabs: [
      {
        id: 'automation',
        labelKey: 'luminaShell.hubs.automate.tabs.automation',
        defaultPath: '/automation/policies',
        matchPrefixes: ['/automation'],
      },
      {
        id: 'playbooks',
        labelKey: 'luminaShell.hubs.automate.tabs.playbooks',
        defaultPath: '/playbooks',
        matchPrefixes: ['/playbooks'],
      },
      {
        id: 'recalibration',
        labelKey: 'luminaShell.hubs.automate.tabs.recalibration',
        defaultPath: '/recalibration/segments',
        matchPrefixes: ['/recalibration'],
      },
      {
        id: 'drafts',
        labelKey: 'luminaShell.hubs.automate.tabs.drafts',
        defaultPath: '/wbs-xlsx-draft',
        matchPrefixes: ['/wbs-xlsx-draft', '/assignment-email-draft', '/purchase-quote-review'],
      },
    ],
    ownedPrefixes: [
      '/automation',
      '/playbooks',
      '/recalibration',
      '/wbs-xlsx-draft',
      '/assignment-email-draft',
      '/purchase-quote-review',
    ],
  },
  {
    id: 'shield',
    index: 3,
    labelKey: 'luminaShell.hubs.shield.label',
    subtitleKey: 'luminaShell.hubs.shield.subtitle',
    defaultPath: '/privacy/data',
    shortcutKeys: ['Alt', '4'],
    icon: ShieldCheck,
    tabs: [
      {
        id: 'privacy',
        labelKey: 'luminaShell.hubs.shield.tabs.privacy',
        defaultPath: '/privacy/data',
        matchPrefixes: ['/privacy/data', '/privacy/consent', '/privacy/claims', '/privacy/export', '/privacy'],
      },
      {
        id: 'egress',
        labelKey: 'luminaShell.hubs.shield.tabs.egress',
        defaultPath: '/privacy/egress',
        matchPrefixes: ['/privacy/egress'],
      },
      {
        id: 'audit',
        labelKey: 'luminaShell.hubs.shield.tabs.audit',
        defaultPath: '/audit/summary',
        matchPrefixes: ['/audit', '/policies'],
      },
      {
        id: 'system',
        labelKey: 'luminaShell.hubs.shield.tabs.system',
        defaultPath: '/updates/status',
        matchPrefixes: ['/updates', '/support', '/monitoring'],
      },
    ],
    ownedPrefixes: ['/privacy', '/audit', '/policies', '/updates', '/support', '/monitoring'],
  },
] as const

export function normalizePathname(pathname: string): string {
  const withoutQuery = pathname.split(/[?#]/)[0] || '/'
  if (withoutQuery.length > 1 && withoutQuery.endsWith('/')) {
    return withoutQuery.slice(0, -1)
  }
  return withoutQuery
}

export function matchesPathPrefix(pathname: string, prefix: string): boolean {
  const normalized = normalizePathname(pathname)
  if (prefix === '/') {
    return normalized === '/'
  }
  return normalized === prefix || normalized.startsWith(`${prefix}/`)
}

export function isNonHubUtilityPath(pathname: string): boolean {
  return NON_HUB_UTILITY_PREFIXES.some((prefix) => matchesPathPrefix(pathname, prefix))
}

export function resolveActiveHub(
  pathname: string,
  hubs: readonly LuminaHubDefinition[] = LUMINA_HUBS,
): LuminaHubDefinition | null {
  if (isNonHubUtilityPath(pathname)) {
    return null
  }

  let bestHub: LuminaHubDefinition | null = null
  let bestLength = -1

  for (const hub of hubs) {
    for (const prefix of hub.ownedPrefixes) {
      if (matchesPathPrefix(pathname, prefix) && prefix.length > bestLength) {
        bestHub = hub
        bestLength = prefix.length
      }
    }
  }

  return bestHub
}

export function resolveActiveHubTab(hub: LuminaHubDefinition, pathname: string): HubDestinationTab {
  let bestTab: HubDestinationTab = hub.tabs[0]
  let bestLength = -1

  for (const tab of hub.tabs) {
    for (const prefix of tab.matchPrefixes) {
      if (matchesPathPrefix(pathname, prefix) && prefix.length > bestLength) {
        bestTab = tab
        bestLength = prefix.length
      }
    }
  }

  return bestTab
}

export interface HubCoverageReport {
  covered: string[]
  unmapped: string[]
}

/**
 * Verify that every workspace route in `nodes` (excluding utility routes like
 * `/settings` and `/login`) belongs to one of the 4 Lumina hubs.
 */
export function validateHubCoverage(
  nodes: readonly RouteNode[],
  hubs: readonly LuminaHubDefinition[] = LUMINA_HUBS,
): HubCoverageReport {
  const covered: string[] = []
  const unmapped: string[] = []

  const checkPath = (path: string) => {
    if (isNonHubUtilityPath(path)) {
      return
    }
    if (resolveActiveHub(path, hubs)) {
      covered.push(path)
    } else {
      unmapped.push(path)
    }
  }

  for (const node of nodes) {
    checkPath(node.path)
    if (node.children) {
      for (const child of node.children) {
        checkPath(joinChildPath(node, child))
      }
    }
  }

  return { covered, unmapped }
}
