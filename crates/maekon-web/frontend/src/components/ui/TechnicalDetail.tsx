import { type ReactNode, useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { useOptionalTheme } from '../../contexts/ThemeContext'
import { interaction, machined, radius, typography } from '../../styles/tokens'
import { cn } from '../../utils/cn'

export interface TechnicalDetailProps {
  /** Custom summary trigger text; defaults to localized "Technical details". */
  summary?: string
  children: ReactNode
  className?: string
  defaultOpen?: boolean
}

/**
 * Progressive disclosure wrapper for developer/diagnostic fields (hashes, IPC codes, process paths).
 * Collapsed by default for everyday office users, automatically opened when `showTechnicalDetails` is enabled.
 */
export function TechnicalDetail({ summary, children, className, defaultOpen }: TechnicalDetailProps) {
  const { t } = useTranslation()
  const themeCtx = useOptionalTheme()
  const preferredOpen = defaultOpen ?? themeCtx?.showTechnicalDetails === true
  const [open, setOpen] = useState<boolean>(preferredOpen)

  useEffect(() => {
    if (defaultOpen === undefined) {
      setOpen(themeCtx?.showTechnicalDetails === true)
    }
  }, [defaultOpen, themeCtx?.showTechnicalDetails])

  return (
    <details
      open={open}
      onToggle={(event) => setOpen((event.currentTarget as HTMLDetailsElement).open)}
      className={cn(machined.well, 'p-3', className)}
    >
      <summary
        className={cn(
          'cursor-pointer select-none text-content-secondary hover:text-content',
          typography.caption,
          typography.weight.medium,
          radius.sm,
          interaction.interactive,
          interaction.focusRing,
        )}
      >
        {summary ?? t('settings.technicalDetailsLabel', 'Technical details')}
      </summary>
      <div className={cn('mt-2 text-content-secondary', typography.caption, typography.family.mono)}>{children}</div>
    </details>
  )
}
