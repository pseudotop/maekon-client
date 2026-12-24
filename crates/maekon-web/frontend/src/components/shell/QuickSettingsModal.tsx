import { ExternalLink, Search, X } from 'lucide-react'
import { Suspense, useEffect, useMemo, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { useNavigate } from 'react-router-dom'
import { SettingsFormProvider, useSettingsFormContext } from '../../pages/settings/SettingsFormContext'
import { RouteErrorBoundary, type RouteLeaf, routeTree } from '../../routes'
import { colors, iconSize, interaction, machined, motion, radius, typography } from '../../styles/tokens'
import { cn } from '../../utils/cn'
import { Button, Dialog, DialogContent, DialogTitle, Spinner, StatusIndicator } from '../ui'

export interface QuickSettingsModalProps {
  isOpen: boolean
  onClose: () => void
  initialTab?: string
}

const settingsNode = routeTree.find((node) => node.path === '/settings')
const settingsChildren: readonly RouteLeaf[] = settingsNode?.children ?? []
const settingsChildGroups = settingsNode?.childGroups ?? []

function QuickSettingsInner({
  selectedTab,
  onSelectTab,
  onClose,
}: {
  selectedTab: string
  onSelectTab: (tabId: string) => void
  onClose: () => void
}) {
  const { t } = useTranslation()
  const navigate = useNavigate()
  const { form, data } = useSettingsFormContext()
  const [filterQuery, setFilterQuery] = useState('')

  const activeLeaf = useMemo(
    () => settingsChildren.find((leaf) => leaf.path === selectedTab) ?? settingsChildren[0],
    [selectedTab],
  )

  const groupedTabs = useMemo(() => {
    const normalizedFilter = filterQuery.trim().toLowerCase()
    const matchesFilter = (leaf: RouteLeaf) => {
      if (!normalizedFilter) return true
      return (
        t(leaf.labelKey).toLowerCase().includes(normalizedFilter) || leaf.path.toLowerCase().includes(normalizedFilter)
      )
    }

    if (settingsChildGroups.length === 0) {
      return [
        {
          labelKey: 'settings.groupCore',
          leaves: settingsChildren.filter(matchesFilter),
        },
      ]
    }

    return settingsChildGroups
      .map((group) => ({
        labelKey: group.labelKey,
        leaves: group.tabs
          .map((tabId) => settingsChildren.find((child) => child.path === tabId))
          .filter((leaf): leaf is RouteLeaf => Boolean(leaf) && matchesFilter(leaf as RouteLeaf)),
      }))
      .filter((group) => group.leaves.length > 0)
  }, [filterQuery, t])

  const ActiveTabComponent = activeLeaf?.component

  const handleOpenFullPage = () => {
    const targetTab = activeLeaf?.path ?? 'general'
    onClose()
    navigate(`/settings/${targetTab}`)
  }

  return (
    <>
      {/* Header */}
      <div className="flex items-center justify-between gap-4 border-muted border-b bg-surface-elevated px-4 py-3">
        <div className="min-w-0">
          <DialogTitle className="p-0">{t('luminaShell.quickSettingsTitle', 'Quick Settings')}</DialogTitle>
          <p className={cn(typography.caption, colors.text.secondary)}>
            {t('luminaShell.quickSettingsSubtitle', 'Adjust preferences without leaving your current screen.')}
          </p>
        </div>

        <div className="flex shrink-0 items-center gap-2">
          <button
            type="button"
            data-testid="quick-settings-open-full"
            onClick={handleOpenFullPage}
            className={cn(
              'inline-flex items-center gap-1.5 px-2.5 py-1.5',
              radius.md,
              typography.caption,
              typography.weight.medium,
              machined.card,
              machined.tactile,
              interaction.focusRing,
              motion.colors,
              'text-content-secondary hover:bg-hover hover:text-content',
            )}
          >
            <span>{t('luminaShell.openFullSettings', 'Open full settings')}</span>
            <ExternalLink className={iconSize.xs} aria-hidden="true" />
          </button>

          <button
            type="button"
            data-testid="quick-settings-close"
            onClick={onClose}
            aria-label={t('common.close', 'Close')}
            className={cn(
              'rounded p-1.5 text-content-muted hover:bg-hover hover:text-content',
              interaction.focusRing,
              motion.colors,
            )}
          >
            <X className={iconSize.md} aria-hidden="true" />
          </button>
        </div>
      </div>

      {/* 2-Pane Body */}
      <div className="flex min-h-0 flex-1 overflow-hidden">
        {/* Left category rail */}
        <aside
          aria-label={t('settings.title', 'Settings')}
          className="w-56 shrink-0 overflow-y-auto border-muted border-r bg-surface-inset p-3"
        >
          <div className="lumina-well mb-3 flex items-center gap-2 rounded-lg px-2.5 py-1.5">
            <Search className={cn(iconSize.sm, 'shrink-0 text-content-muted')} aria-hidden="true" />
            <input
              type="text"
              data-testid="quick-settings-search"
              value={filterQuery}
              onChange={(event) => setFilterQuery(event.target.value)}
              placeholder={t('luminaShell.quickSettingsSearch', 'Filter categories...')}
              aria-label={t('luminaShell.quickSettingsSearch', 'Filter categories...')}
              className="w-full bg-transparent text-content text-xs placeholder-content-muted outline-none"
            />
          </div>

          {groupedTabs.length === 0 ? (
            <p className={cn('px-2 py-4 text-center', typography.caption, colors.text.tertiary)}>
              {t('commandPalette.noResults', 'No results found')}
            </p>
          ) : (
            <div className="space-y-4">
              {groupedTabs.map((group) => (
                <div key={group.labelKey} className="space-y-1">
                  <p className={cn('px-2', typography.overline, colors.text.tertiary)}>{t(group.labelKey)}</p>
                  {group.leaves.map((leaf) => {
                    const isSelected = leaf.path === activeLeaf?.path
                    return (
                      <button
                        key={leaf.path}
                        type="button"
                        data-testid={`quick-settings-tab-${leaf.path}`}
                        aria-current={isSelected ? 'true' : undefined}
                        onClick={() => onSelectTab(leaf.path)}
                        className={cn(
                          'flex w-full items-center justify-between px-2.5 py-1.5 text-left',
                          radius.md,
                          typography.body,
                          isSelected ? typography.weight.semibold : typography.weight.medium,
                          machined.tactile,
                          interaction.focusRing,
                          motion.colors,
                          isSelected
                            ? 'lumina-card bg-surface-elevated text-content'
                            : 'text-content-secondary hover:bg-hover hover:text-content',
                        )}
                      >
                        <span className="truncate">{t(leaf.labelKey)}</span>
                      </button>
                    )
                  })}
                </div>
              ))}
            </div>
          )}
        </aside>

        {/* Right content pane */}
        <div className="min-w-0 flex-1 overflow-y-auto bg-surface-base p-6">
          {data.settingsLoading || !form.formData ? (
            <div className="flex h-64 items-center justify-center">
              <Spinner size="lg" className={colors.primary.text} />
              <span className={cn('ml-3', colors.text.secondary)}>{t('common.loading')}</span>
            </div>
          ) : (
            <RouteErrorBoundary route={`/settings/${activeLeaf?.path ?? 'general'}`}>
              <form id="quick-settings-form" className="space-y-6" onSubmit={form.handleSubmit}>
                <Suspense
                  fallback={
                    <div className="flex items-center justify-center py-12">
                      <Spinner />
                    </div>
                  }
                >
                  {ActiveTabComponent ? <ActiveTabComponent /> : null}
                </Suspense>
              </form>
            </RouteErrorBoundary>
          )}
        </div>
      </div>

      {/* Footer — shares live unsaved draft state with /settings/* */}
      <div className="flex flex-wrap items-center justify-between gap-3 border-muted border-t bg-surface-elevated px-4 py-3">
        <StatusIndicator
          tone={form.hasUnsavedChanges ? 'connecting' : 'connected'}
          label={
            form.hasUnsavedChanges
              ? t('settings.unsavedChanges', 'Unsaved changes')
              : t('luminaShell.quickSettingsSavedState', 'All changes saved')
          }
        />

        <div className="flex items-center gap-2">
          <Button
            data-testid="quick-settings-revert"
            type="button"
            variant="secondary"
            size="sm"
            onClick={form.handleRevertChanges}
            disabled={!form.hasUnsavedChanges || form.saveMutation.isPending}
          >
            {t('settings.revertChanges', 'Revert')}
          </Button>
          <Button
            data-testid="quick-settings-save"
            type="submit"
            form="quick-settings-form"
            variant="primary"
            size="sm"
            isLoading={form.saveMutation.isPending}
            disabled={form.saveDisabled}
          >
            {form.saveMutation.isPending
              ? t('settings.saving', 'Saving...')
              : t('settings.saveSettings', 'Save settings')}
          </Button>
        </div>
      </div>
    </>
  )
}

/**
 * 2-Pane Quick Settings Modal (`Ctrl+,` or TitleBar gear button).
 * Preserves the user's current route and scroll position while sharing the
 * live `SettingsFormContext` draft state with `/settings/*`.
 */
export default function QuickSettingsModal({ isOpen, onClose, initialTab = 'general' }: QuickSettingsModalProps) {
  const [selectedTab, setSelectedTab] = useState<string>(initialTab)

  useEffect(() => {
    if (isOpen) {
      setSelectedTab(initialTab)
    }
  }, [initialTab, isOpen])

  if (!isOpen) {
    return null
  }

  return (
    <Dialog open={isOpen} onClose={onClose}>
      <DialogContent
        data-testid="quick-settings-modal"
        className="mx-4 flex h-[78vh] max-h-[680px] max-w-4xl flex-col overflow-hidden p-0"
      >
        <SettingsFormProvider>
          <QuickSettingsInner selectedTab={selectedTab} onSelectTab={setSelectedTab} onClose={onClose} />
        </SettingsFormProvider>
      </DialogContent>
    </Dialog>
  )
}

QuickSettingsModal.displayName = 'QuickSettingsModal'
