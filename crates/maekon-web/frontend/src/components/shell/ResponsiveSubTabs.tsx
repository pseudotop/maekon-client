import { useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { useLocation, useNavigate } from 'react-router-dom'
import { useShellLayoutContext } from '../../contexts/ShellLayoutContext'
import { normalizePathname } from '../../routes/hub-model'
import { joinChildPath, routeTree } from '../../routes/route-tree'
import { Tabs } from '../ui'

const COMPACT_SNAP_MAX_WIDTH = 719

export interface SubTabItem {
  path: string
  labelKey: string
}

export const OVERVIEW_SIBLING_TABS: readonly SubTabItem[] = [
  { path: '/day', labelKey: 'nav.dashboardDay' },
  { path: '/week', labelKey: 'nav.dashboardWeek' },
]

export const AUDIT_SIBLING_TABS: readonly SubTabItem[] = [{ path: '/policies', labelKey: 'nav.policies' }]

export const SYSTEM_SIBLING_TABS: readonly SubTabItem[] = [
  { path: '/support', labelKey: 'nav.support' },
  { path: '/monitoring', labelKey: 'sidebar.systemMetrics' },
]

export const DRAFT_SIBLING_TABS: readonly SubTabItem[] = [
  { path: '/wbs-xlsx-draft', labelKey: 'nav.wbsXlsxDraft' },
  { path: '/assignment-email-draft', labelKey: 'nav.assignmentEmailDraft' },
  { path: '/purchase-quote-review', labelKey: 'nav.purchaseQuoteReview' },
]

export interface ResolvedSubTabGroup {
  ariaLabelKey: string
  idBase: string
  items: SubTabItem[]
}

/**
 * Derive inline sub-tab definitions from `routeTree` (single source of truth)
 * plus any sibling leaf destinations grouped under the same 4-Hub tab.
 */
export function resolveRouteSubTabs(routePath: string, extraItems?: readonly SubTabItem[]): ResolvedSubTabGroup | null {
  const node = routeTree.find((r) => r.path === routePath)
  if (!node) return null

  const seen = new Set<string>()
  const items: SubTabItem[] = []

  for (const child of node.children ?? []) {
    const fullPath = joinChildPath(node, child)
    if (!seen.has(fullPath)) {
      seen.add(fullPath)
      items.push({ path: fullPath, labelKey: child.labelKey })
    }
  }

  for (const extra of extraItems ?? []) {
    if (!seen.has(extra.path)) {
      seen.add(extra.path)
      items.push(extra)
    }
  }

  if (items.length <= 1) return null

  const idBase = routePath === '/' ? 'dashboard' : routePath.replace(/^\/+/, '').replace(/\//g, '-')
  return {
    ariaLabelKey: node.labelKey,
    idBase,
    items,
  }
}

function readIsCompactSnap(): boolean {
  if (typeof window === 'undefined') return false
  if (typeof window.innerWidth === 'number' && window.innerWidth > 0) {
    return window.innerWidth <= COMPACT_SNAP_MAX_WIDTH
  }
  if (typeof window.matchMedia === 'function') {
    return window.matchMedia(`(max-width: ${COMPACT_SNAP_MAX_WIDTH}px)`).matches
  }
  return false
}

export interface ResponsiveSubTabsProps {
  /** Top-level `routeTree` path whose children become inline tabs (e.g., `/privacy`, `/timeline`, `/`). */
  routePath?: string
  /** Optional sibling leaf destinations appended after `routePath`'s children. */
  extraItems?: readonly SubTabItem[]
  /** Explicit sibling list for leaf-only groups that have no parent layout (e.g., Drafts). */
  items?: readonly SubTabItem[]
  /** Required when `items` is used without `routePath`. */
  ariaLabelKey?: string
  /** Required when `items` is used without `routePath`. */
  idBase?: string
  className?: string
}

/**
 * Responsive inline sub-navigation for multi-child layouts and sibling hub leaves.
 *
 * Mirrors `SettingsLayout`: renders `<Tabs>` inline whenever the left sidebar
 * is collapsed (automatically on `<=900px` narrow windows or user-collapsed on
 * wide viewports) or when the shell enters `<720px` half-screen snap mode where
 * the left rail is hidden by CSS. Returns `null` when the sidebar is open so
 * wide desktop layouts never duplicate navigation chrome.
 */
export function ResponsiveSubTabs({
  routePath,
  extraItems,
  items,
  ariaLabelKey,
  idBase,
  className,
}: ResponsiveSubTabsProps) {
  const { t } = useTranslation()
  const { sidebarCollapsed } = useShellLayoutContext()
  const location = useLocation()
  const navigate = useNavigate()
  const [isCompactSnap, setIsCompactSnap] = useState<boolean>(readIsCompactSnap)

  useEffect(() => {
    const sync = () => setIsCompactSnap(readIsCompactSnap())
    sync()
    window.addEventListener('resize', sync)

    const mql =
      typeof window.matchMedia === 'function' ? window.matchMedia(`(max-width: ${COMPACT_SNAP_MAX_WIDTH}px)`) : null
    if (mql && typeof mql.addEventListener === 'function') {
      mql.addEventListener('change', sync)
    }
    return () => {
      window.removeEventListener('resize', sync)
      if (mql && typeof mql.removeEventListener === 'function') {
        mql.removeEventListener('change', sync)
      }
    }
  }, [])

  if (!sidebarCollapsed && !isCompactSnap) {
    return null
  }

  const resolved = routePath ? resolveRouteSubTabs(routePath, extraItems) : null
  const tabItems = resolved ? resolved.items : (items ?? [])
  if (tabItems.length <= 1) {
    return null
  }

  const resolvedIdBase = idBase ?? resolved?.idBase ?? 'subtabs'
  const resolvedAriaLabelKey = ariaLabelKey ?? resolved?.ariaLabelKey ?? 'nav.groupMain'
  const pathname = normalizePathname(location.pathname)

  let activePath = tabItems[0].path
  let bestLength = -1
  for (const item of tabItems) {
    if ((pathname === item.path || pathname.startsWith(`${item.path}/`)) && item.path.length > bestLength) {
      activePath = item.path
      bestLength = item.path.length
    }
  }

  const translatedTabs = tabItems.map((item) => ({
    id: item.path,
    label: t(item.labelKey),
  }))

  return (
    <div data-testid={`responsive-subtabs-${resolvedIdBase}`} className={className}>
      <Tabs
        tabs={translatedTabs}
        activeTab={activePath}
        onTabChange={(path) => navigate(path)}
        ariaLabel={t(resolvedAriaLabelKey)}
        idBase={resolvedIdBase}
      />
    </div>
  )
}

export default ResponsiveSubTabs
