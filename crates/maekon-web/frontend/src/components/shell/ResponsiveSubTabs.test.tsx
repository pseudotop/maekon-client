import { fireEvent, screen } from '@testing-library/react'
import { Route, Routes, useLocation } from 'react-router-dom'
import { afterEach, describe, expect, it } from 'vitest'
import { renderWithProviders } from '../../__tests__/helpers/render-helpers'
import { ShellLayoutProvider } from '../../contexts/ShellLayoutContext'
import { joinChildPath, routeTree } from '../../routes'
import {
  AUDIT_SIBLING_TABS,
  DRAFT_SIBLING_TABS,
  OVERVIEW_SIBLING_TABS,
  ResponsiveSubTabs,
  resolveRouteSubTabs,
  SYSTEM_SIBLING_TABS,
} from './ResponsiveSubTabs'

function PathProbe() {
  const location = useLocation()
  return <output data-testid="subtab-path-probe">{location.pathname}</output>
}

const originalInnerWidth = window.innerWidth

afterEach(() => {
  Object.defineProperty(window, 'innerWidth', {
    configurable: true,
    writable: true,
    value: originalInnerWidth,
  })
})

describe('ResponsiveSubTabs (MK-LIFECYCLE-02.3)', () => {
  it('hides inline sub-tabs when sidebar is open on wide viewports', () => {
    Object.defineProperty(window, 'innerWidth', { configurable: true, writable: true, value: 1280 })

    renderWithProviders(
      <ShellLayoutProvider sidebarCollapsed={false}>
        <ResponsiveSubTabs routePath="/privacy" />
      </ShellLayoutProvider>,
      { routerProps: { initialEntries: ['/privacy/data'] } },
    )

    expect(screen.queryByTestId('responsive-subtabs-privacy')).not.toBeInTheDocument()
  })

  it('renders inline sub-tabs when sidebar is collapsed (<=900px or manual collapse) and navigates on click', () => {
    Object.defineProperty(window, 'innerWidth', { configurable: true, writable: true, value: 880 })

    renderWithProviders(
      <ShellLayoutProvider sidebarCollapsed={true}>
        <ResponsiveSubTabs routePath="/privacy" />
        <Routes>
          <Route path="/privacy/*" element={<PathProbe />} />
        </Routes>
      </ShellLayoutProvider>,
      { routerProps: { initialEntries: ['/privacy/data'] } },
    )

    const container = screen.getByTestId('responsive-subtabs-privacy')
    const tabs = screen.getAllByRole('tab')
    expect(container).toBeInTheDocument()
    expect(tabs).toHaveLength(5)
    expect(tabs[0]).toHaveAttribute('aria-selected', 'true')

    // Click Data Export (backup/restore) tab -> index 4
    fireEvent.click(tabs[4])
    expect(screen.getByTestId('subtab-path-probe')).toHaveTextContent('/privacy/export')

    // Click Danger Zone (delete all) tab -> index 3
    fireEvent.click(tabs[3])
    expect(screen.getByTestId('subtab-path-probe')).toHaveTextContent('/privacy/consent')
  })

  it('renders inline sub-tabs in <720px half-screen snap mode even if sidebarCollapsed is false', () => {
    Object.defineProperty(window, 'innerWidth', { configurable: true, writable: true, value: 640 })

    renderWithProviders(
      <ShellLayoutProvider sidebarCollapsed={false}>
        <ResponsiveSubTabs
          items={DRAFT_SIBLING_TABS}
          ariaLabelKey="luminaShell.hubs.automate.tabs.drafts"
          idBase="drafts"
        />
        <Routes>
          <Route path="*" element={<PathProbe />} />
        </Routes>
      </ShellLayoutProvider>,
      { routerProps: { initialEntries: ['/wbs-xlsx-draft'] } },
    )

    const tabs = screen.getAllByRole('tab')
    expect(tabs).toHaveLength(3)
    fireEvent.click(tabs[1])
    expect(screen.getByTestId('subtab-path-probe')).toHaveTextContent('/assignment-email-draft')
    fireEvent.click(tabs[2])
    expect(screen.getByTestId('subtab-path-probe')).toHaveTextContent('/purchase-quote-review')
  })

  it('covers all 11 non-Settings multi-child layouts and sibling hub leaves with zero orphaned routes', () => {
    const multiChildNonSettings = routeTree.filter(
      (node) => node.path !== '/settings' && (node.children?.length ?? 0) > 1,
    )
    expect(multiChildNonSettings).toHaveLength(11)

    const extrasByRoute: Record<string, typeof OVERVIEW_SIBLING_TABS> = {
      '/': OVERVIEW_SIBLING_TABS,
      '/audit': AUDIT_SIBLING_TABS,
      '/updates': SYSTEM_SIBLING_TABS,
    }

    const reachablePaths = new Set<string>()
    for (const node of multiChildNonSettings) {
      const resolved = resolveRouteSubTabs(node.path, extrasByRoute[node.path])
      expect(resolved, `subtabs for ${node.path}`).not.toBeNull()
      for (const item of resolved?.items ?? []) {
        reachablePaths.add(item.path)
      }
      for (const child of node.children ?? []) {
        expect(reachablePaths.has(joinChildPath(node, child)), `${node.path}/${child.path}`).toBe(true)
      }
    }

    for (const draft of DRAFT_SIBLING_TABS) {
      reachablePaths.add(draft.path)
    }

    // Previously orphaned high-value destinations are all reachable via inline tabs
    const criticalOrphans = [
      '/privacy/export',
      '/privacy/consent',
      '/privacy/egress',
      '/privacy/claims',
      '/support',
      '/monitoring',
      '/policies',
      '/assignment-email-draft',
      '/purchase-quote-review',
      '/timeline/filters',
      '/automation/commands',
      '/automation/history',
      '/coaching/history',
      '/audit/entries',
      '/updates/channel',
      '/insights',
      '/day',
      '/week',
      '/focus/sessions',
      '/focus/interruptions',
      '/reports/focus',
      '/reports/export',
      '/replay/events',
      '/recalibration/overrides',
    ]
    expect(criticalOrphans.length).toBeGreaterThanOrEqual(24)
    for (const path of criticalOrphans) {
      expect(reachablePaths.has(path), `${path} must be reachable via ResponsiveSubTabs`).toBe(true)
    }
  })
})
