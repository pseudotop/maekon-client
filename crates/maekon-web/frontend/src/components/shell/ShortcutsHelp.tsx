import { useTranslation } from 'react-i18next'
import { useOptionalTheme } from '../../contexts/ThemeContext'
import { getLuminaShortcutsList } from '../../hooks/useKeyboardShortcuts'
import { iconSize, interaction, typography } from '../../styles/tokens'
import { cn } from '../../utils/cn'
import { Dialog, DialogContent, DialogTitle, ShortcutHint, Switch } from '../ui'

interface ShortcutsHelpProps {
  onClose: () => void
}

export default function ShortcutsHelp({ onClose }: ShortcutsHelpProps) {
  const { t } = useTranslation()
  const themeCtx = useOptionalTheme()
  const shortcuts = getLuminaShortcutsList()

  return (
    <Dialog open onClose={onClose}>
      <DialogContent size="sm" className="mx-4">
        <div className="flex items-center justify-between border-muted border-b p-4">
          <DialogTitle className="p-0">{t('shortcuts.title')}</DialogTitle>
          <button
            type="button"
            onClick={onClose}
            className={cn('rounded p-1 text-content-muted hover:text-content', interaction.focusRing)}
            aria-label={t('common.close', 'Close')}
          >
            <svg className={iconSize.md} fill="none" stroke="currentColor" viewBox="0 0 24 24" aria-hidden="true">
              <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M6 18L18 6M6 6l12 12" />
            </svg>
          </button>
        </div>

        <div className="max-h-80 space-y-2 overflow-y-auto p-4">
          {shortcuts.map(({ key, descriptionKey }) => (
            <div key={key} className="flex items-center justify-between gap-3 py-1">
              <span className={cn('text-content-secondary', typography.body)}>{t(descriptionKey)}</span>
              <ShortcutHint forceVisible keys={key} />
            </div>
          ))}
        </div>

        {themeCtx && (
          <div className="flex items-center justify-between gap-3 border-muted border-t bg-surface-inset px-4 py-3">
            <span className={cn('text-content-secondary', typography.caption)}>
              {t('luminaShell.showShortcutHintsToggle', 'Show shortcut hints on buttons')}
            </span>
            <Switch
              data-testid="shortcuts-hint-toggle"
              checked={themeCtx.showShortcutHints}
              onCheckedChange={themeCtx.setShowShortcutHints}
              aria-label={t('luminaShell.showShortcutHintsToggle', 'Show shortcut hints on buttons')}
            />
          </div>
        )}

        <div className="rounded-b-xl bg-surface-muted px-4 py-3 text-center">
          <span className="text-content-secondary text-sm">{t('shortcuts.closeHint')}</span>
        </div>
      </DialogContent>
    </Dialog>
  )
}

ShortcutsHelp.displayName = 'ShortcutsHelp'
