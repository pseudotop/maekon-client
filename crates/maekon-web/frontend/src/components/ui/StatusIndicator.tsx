import { colors, machined, typography } from '../../styles/tokens'
import { cn } from '../../utils/cn'

export type StatusTone = 'connected' | 'connecting' | 'disconnected' | 'error' | 'neutral'

export interface StatusIndicatorProps extends React.HTMLAttributes<HTMLSpanElement> {
  tone?: StatusTone
  label: string
  /** Optional numeric/metric value rendered with tabular-nums alignment. */
  value?: string | number
  pulse?: boolean
}

const TONE_DOT_CLASS: Record<StatusTone, string> = {
  connected: colors.status.connected,
  connecting: colors.status.connecting,
  disconnected: colors.status.disconnected,
  error: colors.status.error,
  neutral: 'bg-content-tertiary',
}

/**
 * Borderless read-only status indicator (6px Micro-LED + plain text label).
 * Strictly separated from clickable button/pill affordances so everyday users
 * never confuse status readouts with interactive buttons.
 */
export function StatusIndicator({
  tone = 'neutral',
  label,
  value,
  pulse = false,
  className,
  ...props
}: StatusIndicatorProps) {
  return (
    <span className={cn('inline-flex items-center gap-2', typography.caption, className)} {...props}>
      <span
        aria-hidden="true"
        className={cn(
          machined.statusDot,
          TONE_DOT_CLASS[tone],
          pulse && 'animate-tracking-pulse motion-reduce:animate-none',
        )}
      />
      <span className="text-content-secondary">{label}</span>
      {value !== undefined && (
        <span className={cn(machined.tabular, typography.weight.medium, 'text-content')}>{value}</span>
      )}
    </span>
  )
}
