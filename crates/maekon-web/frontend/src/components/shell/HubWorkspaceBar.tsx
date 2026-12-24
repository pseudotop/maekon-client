import { ArrowLeft } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { useLocation, useNavigate } from 'react-router-dom'
import {
  isNonHubUtilityPath,
  LUMINA_HUBS,
  matchesPathPrefix,
  resolveActiveHub,
  resolveActiveHubTab,
} from '../../routes'
import { iconSize, interaction, machined, motion, radius, typography } from '../../styles/tokens'
import { cn } from '../../utils/cn'
import { ShortcutHint } from '../ui'
import { SNAP_VIEWPORT_MAX_WIDTH } from './HubSnapBottomBar'

function readIsCompactSnap(): boolean {
  if (typeof window === 'undefined') return false
  if (typeof window.innerWidth === 'number' && window.innerWidth > 0) {
    return window.innerWidth <= SNAP_VIEWPORT_MAX_WIDTH
  }
  if (typeof window.matchMedia === 'function') {
    return window.matchMedia(`(max-width: ${SNAP_VIEWPORT_MAX_WIDTH}px)`).matches
  }
  return false
}

/**
 * Everyday 4-Hub spatial workspace bar (`Today` · `Memory` · `Automate` · `Shield`)
 * with 1-click segmented sub-destination tabs.
 *
 * Layered cleanly above `PersistentRouteRenderer` inside `<main>` so all 65
 * legacy routes, `ActivityBar`, and `SidePanel` remain 100% preserved while
 * non-IT / office users can navigate the entire app via 4 calm hubs.
 */
export default function HubWorkspaceBar() {
  const { t } = useTranslation()
  const location = useLocation()
  const navigate = useNavigate()
  const lastWorkspacePathRef = useRef<string>('/overview')
  const [isCompactSnap, setIsCompactSnap] = useState<boolean>(readIsCompactSnap)

  useEffect(() => {
    const sync = () => setIsCompactSnap(readIsCompactSnap())
    sync()
    window.addEventListener('resize', sync)
    return () => window.removeEventListener('resize', sync)
  }, [])

  useEffect(() => {
    if (!isNonHubUtilityPath(location.pathname)) {
      lastWorkspacePathRef.current = location.pathname
    }
  }, [location.pathname])

  // Keep the optional connected-mode sign-in screen completely focused.
  if (matchesPathPrefix(location.pathname, '/login')) {
    return null
  }

  const onSettingsRoute = matchesPathPrefix(location.pathname, '/settings')
  const activeHub = resolveActiveHub(location.pathname)
  const activeTab = activeHub ? resolveActiveHubTab(activeHub, location.pathname) : null

  return (
    <nav
      aria-label={t('luminaShell.hubNavLabel', 'Workspace hubs')}
      data-testid="hub-workspace-bar"
      className="sticky top-0 z-dropdown border-muted border-b bg-surface-base/95 px-4 py-2 backdrop-blur-sm"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        {/* Left cluster: 4-Hub spatial switcher (or return-to-workspace button when on /settings/*) */}
        <div className="flex flex-wrap items-center gap-2">
          {onSettingsRoute && (
            <button
              type="button"
              data-testid="hub-return-workspace"
              onClick={() => navigate(lastWorkspacePathRef.current)}
              className={cn(
                'inline-flex items-center gap-1.5 px-3 py-1.5',
                radius.md,
                typography.caption,
                typography.weight.medium,
                machined.card,
                machined.tactile,
                interaction.focusRing,
                motion.colors,
                'text-content hover:bg-hover',
              )}
            >
              <ArrowLeft className={iconSize.sm} aria-hidden="true" />
              <span>{t('luminaShell.backToWorkspace', 'Back to workspace')}</span>
            </button>
          )}

          {(!isCompactSnap || onSettingsRoute) && (
            <div
              data-testid="hub-top-switcher"
              data-hub-top-switcher={!onSettingsRoute ? 'true' : undefined}
              className={cn('lumina-well inline-flex flex-wrap items-center gap-1 p-1', radius.lg)}
            >
              {LUMINA_HUBS.map((hub) => {
                const Icon = hub.icon
                const isActive = activeHub?.id === hub.id

                return (
                  <button
                    key={hub.id}
                    type="button"
                    data-testid={`hub-pill-${hub.id}`}
                    aria-current={isActive ? 'page' : undefined}
                    title={t(hub.subtitleKey)}
                    onClick={() => navigate(hub.defaultPath)}
                    className={cn(
                      'inline-flex items-center gap-1.5 px-3 py-1.5',
                      radius.md,
                      typography.body,
                      typography.weight.medium,
                      machined.tactile,
                      interaction.focusRing,
                      motion.colors,
                      isActive
                        ? 'lumina-card bg-surface-elevated text-content'
                        : 'text-content-secondary hover:bg-surface-elevated/70 hover:text-content',
                    )}
                  >
                    <Icon
                      className={cn(iconSize.base, isActive ? 'text-brand-text' : 'text-content-muted')}
                      aria-hidden="true"
                    />
                    <span>{t(hub.labelKey)}</span>
                    <ShortcutHint keys={hub.shortcutKeys} />
                  </button>
                )
              })}
            </div>
          )}
        </div>

        {/* Right cluster: Active hub's segmented sub-destinations */}
        {activeHub && activeTab && (
          <div data-testid="hub-segmented-tabs" className="inline-flex flex-wrap items-center gap-1">
            {activeHub.tabs.map((tab) => {
              const isTabActive = activeTab.id === tab.id
              return (
                <button
                  key={tab.id}
                  type="button"
                  data-testid={`hub-subtab-${tab.id}`}
                  aria-current={isTabActive ? 'page' : undefined}
                  onClick={() => navigate(tab.defaultPath)}
                  className={cn(
                    'inline-flex items-center px-2.5 py-1',
                    radius.md,
                    typography.caption,
                    typography.weight.medium,
                    machined.tactile,
                    interaction.focusRing,
                    motion.colors,
                    isTabActive
                      ? 'lumina-card bg-surface-elevated text-brand-text'
                      : 'text-content-secondary hover:bg-hover hover:text-content',
                  )}
                >
                  {t(tab.labelKey)}
                </button>
              )
            })}
          </div>
        )}
      </div>
    </nav>
  )
}

HubWorkspaceBar.displayName = 'HubWorkspaceBar'
