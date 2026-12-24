import { useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { useLocation, useNavigate } from 'react-router-dom'
import { LUMINA_HUBS, matchesPathPrefix, resolveActiveHub } from '../../routes'
import { iconSize, interaction, machined, motion, radius, typography } from '../../styles/tokens'
import { cn } from '../../utils/cn'

export const SNAP_VIEWPORT_MAX_WIDTH = 719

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
 * Responsive bottom 4-Hub navigation bar for `<720px` half-screen snap mode
 * (e.g., Maekon snapped alongside Excel on 125–150% DPI office laptops).
 *
 * Returns `null` at `>=720px` so standard desktop layouts and desktop DOM queries
 * remain 100% untouched.
 */
export function HubSnapBottomBar() {
  const { t } = useTranslation()
  const location = useLocation()
  const navigate = useNavigate()
  const [isCompactSnap, setIsCompactSnap] = useState<boolean>(readIsCompactSnap)

  useEffect(() => {
    const sync = () => setIsCompactSnap(readIsCompactSnap())
    sync()
    window.addEventListener('resize', sync)

    const mql =
      typeof window.matchMedia === 'function' ? window.matchMedia(`(max-width: ${SNAP_VIEWPORT_MAX_WIDTH}px)`) : null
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

  if (!isCompactSnap || matchesPathPrefix(location.pathname, '/login')) {
    return null
  }

  const activeHub = resolveActiveHub(location.pathname)

  return (
    <nav
      aria-label={t('luminaOnboarding.snapBottomNavAria')}
      data-testid="hub-snap-bottom-bar"
      className="app-shell-bottom-snap grid grid-cols-4 gap-1 border-muted border-t bg-surface-elevated px-2 py-1"
    >
      {LUMINA_HUBS.map((hub) => {
        const Icon = hub.icon
        const isActive = activeHub?.id === hub.id
        return (
          <button
            key={hub.id}
            type="button"
            data-testid={`hub-snap-tab-${hub.id}`}
            aria-current={isActive ? 'page' : undefined}
            onClick={() => navigate(hub.defaultPath)}
            className={cn(
              'flex flex-col items-center justify-center gap-0.5 py-1.5',
              radius.md,
              typography.micro,
              typography.weight.medium,
              machined.tactile,
              interaction.focusRing,
              motion.colors,
              isActive
                ? 'lumina-card bg-surface-base text-brand-text'
                : 'text-content-secondary hover:bg-hover hover:text-content',
            )}
          >
            <Icon className={cn(iconSize.sm, isActive ? 'text-brand-text' : 'text-content-muted')} aria-hidden="true" />
            <span className="truncate">{t(hub.labelKey)}</span>
          </button>
        )
      })}
    </nav>
  )
}

HubSnapBottomBar.displayName = 'HubSnapBottomBar'

export default HubSnapBottomBar
