import { forwardRef } from 'react'
import { interaction, machined, radius } from '../../styles/tokens'
import { buttonVariants } from '../../styles/variants'
import { cn } from '../../utils/cn'
import { ShortcutHint } from './ShortcutHint'
import { Spinner } from './Spinner'

export interface ButtonProps extends React.ButtonHTMLAttributes<HTMLButtonElement> {
  variant?: keyof typeof buttonVariants.variant
  size?: keyof typeof buttonVariants.size
  isLoading?: boolean
  /** Optional keyboard shortcut chord rendered when showShortcutHints is enabled. */
  shortcut?: string | readonly string[]
}

export const Button = forwardRef<HTMLButtonElement, ButtonProps>(
  ({ className, variant = 'primary', size = 'md', isLoading, shortcut, disabled, children, ...props }, ref) => {
    return (
      <button
        ref={ref}
        className={cn(
          'inline-flex items-center justify-center',
          radius.md,
          machined.tactile,
          interaction.focusRing,
          interaction.disabled,
          buttonVariants.variant[variant],
          buttonVariants.size[size],
          className,
        )}
        disabled={disabled || isLoading}
        {...props}
      >
        {isLoading && <Spinner className="mr-2" size="sm" />}
        {children}
        {shortcut && <ShortcutHint keys={shortcut} className="ml-2" />}
      </button>
    )
  },
)

Button.displayName = 'Button'
