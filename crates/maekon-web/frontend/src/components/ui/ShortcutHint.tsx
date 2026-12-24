import { useOptionalTheme } from '../../contexts/ThemeContext'
import { machined } from '../../styles/tokens'
import { cn } from '../../utils/cn'

export interface ShortcutHintProps extends React.HTMLAttributes<HTMLSpanElement> {
  /** Single key label ("Esc") or key chord (["Ctrl", "K"]). */
  keys: string | readonly string[]
  /** Always render even when the user's global showShortcutHints preference is off (e.g., cheat sheet). */
  forceVisible?: boolean
}

/**
 * Machined <kbd> shortcut hint controlled by user preference (`showShortcutHints`).
 * Hidden by default so non-IT / Excel office users enjoy a clean, jargon-free canvas.
 */
export function ShortcutHint({ keys, forceVisible = false, className, ...props }: ShortcutHintProps) {
  const themeCtx = useOptionalTheme()
  const visible = forceVisible || themeCtx?.showShortcutHints === true

  if (!visible) {
    return null
  }

  const parts = typeof keys === 'string' ? [keys] : keys
  if (parts.length === 0) {
    return null
  }

  return (
    <span aria-hidden="true" className={cn('inline-flex items-center gap-1', className)} {...props}>
      {parts.map((part) => (
        <kbd key={part} className={machined.kbd}>
          {part}
        </kbd>
      ))}
    </span>
  )
}
