/**
 * Component variant tokens — backed by CSS custom properties via tokens.ts and lumina-tokens.css.
 */
import { colors } from './tokens'

export const buttonVariants = {
  variant: {
    primary: `lumina-btn-primary ${colors.primary.DEFAULT} ${colors.primary.hover} text-cta-ink font-medium`,
    secondary: 'lumina-btn-secondary bg-surface-elevated hover:bg-hover text-content font-medium',
    ghost: `hover:bg-hover ${colors.text.secondary} hover:text-content`,
    danger: 'bg-semantic-error hover:bg-semantic-error-hover text-content-inverse font-medium',
    warning: 'bg-semantic-warning hover:bg-semantic-warning-hover text-content-inverse font-medium',
  },
  size: {
    sm: 'px-3 py-1.5 text-sm',
    md: 'px-4 py-2 text-sm',
    lg: 'px-6 py-3 text-base',
    icon: 'p-2.5',
  },
} as const

export const cardVariants = {
  variant: {
    default: `lumina-card ${colors.surface.elevated}`,
    elevated: `lumina-card ${colors.surface.muted}`,
    hero: `lumina-card-hero ${colors.surface.elevated}`,
    well: 'lumina-well',
    highlight: 'lumina-card bg-brand-signal/10 border border-brand-signal/30',
    interactive: 'lumina-card bg-surface-elevated hover:bg-hover cursor-pointer transition-colors',
    danger: 'lumina-card bg-surface-elevated border border-semantic-error/30',
    accent: 'lumina-card bg-surface-elevated border-brand-signal border-l-4',
  },
  padding: {
    none: '',
    sm: 'p-3',
    md: 'p-4',
    lg: 'p-6',
  },
} as const

export const inputVariants = {
  variant: {
    default: 'lumina-well border-DEFAULT focus:bg-surface-elevated',
    error: 'lumina-well border-semantic-error',
  },
  size: {
    sm: 'px-3 py-1.5 text-sm',
    md: 'px-4 py-2 text-sm',
    lg: 'px-4 py-3 text-base',
  },
} as const

export const badgeVariants = {
  color: {
    default: 'bg-status-disconnected/20 text-content-secondary',
    success: colors.semantic.success,
    warning: colors.semantic.warning,
    error: colors.semantic.error,
    info: colors.semantic.info,
    primary: 'bg-brand-signal/20 text-brand-text',
    purple: 'bg-brand-signal/20 text-brand-text',
  },
  size: {
    xs: 'px-1.5 py-0.5 text-[10px]',
    sm: 'px-1.5 py-0.5 text-xs',
    md: 'px-2 py-1 text-sm',
  },
} as const

export const selectVariants = {
  variant: {
    default: `lumina-btn-secondary ${colors.surface.elevated} border-DEFAULT`,
  },
  size: {
    sm: 'px-3 py-1.5 text-sm',
    md: 'px-4 py-2 text-sm',
  },
} as const

export const alertVariants = {
  variant: {
    default: 'lumina-well border border-DEFAULT text-content',
    info: 'bg-semantic-info/10 border border-semantic-info/25 text-content',
    success: 'bg-semantic-success/10 border border-semantic-success/25 text-content',
    warning: 'bg-semantic-warning/10 border border-semantic-warning/25 text-content',
    error: 'bg-semantic-error/10 border border-semantic-error/25 text-content',
  },
  iconColor: {
    default: 'text-content-secondary',
    info: 'text-semantic-info',
    success: 'text-semantic-success',
    warning: 'text-semantic-warning',
    error: 'text-semantic-error',
  },
} as const

export const dialogVariants = {
  size: {
    sm: 'max-w-sm',
    md: 'max-w-lg',
    lg: 'max-w-xl',
  },
} as const

export const spinnerVariants = {
  size: {
    sm: 'w-4 h-4',
    md: 'w-6 h-6',
    lg: 'w-10 h-10',
  },
} as const

export const tagBadgeVariants = {
  size: {
    sm: 'px-1.5 py-0.5 text-xs',
    md: 'px-2 py-1 text-sm',
  },
} as const

/** Reusable type aliases derived from variant objects */
export type BadgeColor = keyof typeof badgeVariants.color
export type BadgeSize = keyof typeof badgeVariants.size
