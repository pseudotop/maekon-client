import type { ReactNode } from 'react'
import { machined } from '../../styles/tokens'
import { cn } from '../../utils/cn'

export interface DuotoneIconTileProps extends React.HTMLAttributes<HTMLDivElement> {
  icon: ReactNode
  size?: keyof typeof machined.iconTile
}

/**
 * Etched monochrome icon tile with recessed well lighting.
 * Replaces decorative multicolored icon boxes across cards and empty states.
 */
export function DuotoneIconTile({ icon, size = 'md', className, ...props }: DuotoneIconTileProps) {
  return (
    <div aria-hidden="true" className={cn(machined.iconTile[size], className)} {...props}>
      {icon}
    </div>
  )
}
