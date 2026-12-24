/**
 * Focus layout — fetches focus metrics, manages date range state.
 * Child routes receive data via Outlet context.
 */

import { useQuery } from '@tanstack/react-query'
import { Focus as FocusIcon } from 'lucide-react'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { Outlet } from 'react-router-dom'
import { type FocusMetricsResponse, fetchFocusMetrics } from '../../api/client'
import DateRangePicker from '../../components/DateRangePicker'
import { ResponsiveSubTabs } from '../../components/shell/ResponsiveSubTabs'
import { Spinner } from '../../components/ui/Spinner'
import { useErrorDisplay } from '../../i18n/errorDisplay'
import { colors, iconSize, typography } from '../../styles/tokens'
import { cn } from '../../utils/cn'
import { formatLocalCalendarDate, localDayBoundaryIso, shiftLocalCalendarDate } from '../../utils/localDate'

function createInitialWeekRange() {
  const toDate = formatLocalCalendarDate(new Date())
  const fromDate = shiftLocalCalendarDate(toDate, -7)

  return {
    from: new Date(localDayBoundaryIso(fromDate, 'start') ?? 0),
    to: new Date(localDayBoundaryIso(toDate, 'end') ?? 0),
  }
}

export interface FocusContext {
  /**
   * Nullable so ScoreSection (defaultChild) can own both the empty-state
   * (`focus_score === 0`) and error-state UX while this layout always
   * renders <Outlet>. Needed so RouteRenderer's `/focus` → `/focus/score`
   * index redirect fires even when metrics are missing/empty.
   */
  metrics: FocusMetricsResponse | null
  metricsError: string | null
  dateRange: { from: Date; to: Date }
  setDateRange: React.Dispatch<React.SetStateAction<{ from: Date; to: Date }>>
}

export default function FocusLayout() {
  const { t } = useTranslation()
  const describeError = useErrorDisplay()
  const [dateRange, setDateRange] = useState<{ from: Date; to: Date }>(() => createInitialWeekRange())

  const {
    data: metrics,
    isLoading: metricsLoading,
    error: metricsError,
  } = useQuery({
    queryKey: ['focusMetrics'],
    queryFn: fetchFocusMetrics,
    staleTime: 10_000, // focus data — 10s stale time
  })

  if (metricsLoading) {
    return (
      <div className="flex h-64 items-center justify-center">
        <Spinner size="lg" />
      </div>
    )
  }

  const errorText = metricsError ? describeError(metricsError, t('focus.metricsLoadFailed')).text : null

  // Empty-state and error-state UX live in ScoreSection so the layout can
  // always render <Outlet> and the `/focus` → `/focus/score` index redirect
  // keeps firing. Same pattern AuditLayout adopted for the same bug class.
  const ctx: FocusContext = {
    metrics: metrics ?? null,
    metricsError: errorText,
    dateRange,
    setDateRange,
  }

  return (
    <div className="min-h-full space-y-6 p-6">
      <div className="flex items-center justify-between">
        <h1 className={cn(typography.h1, colors.text.pageTitle, 'flex items-center gap-2')}>
          <FocusIcon className={iconSize.lg} />
          {t('focus.pageTitle')}
        </h1>
        <DateRangePicker
          initialPreset="7days"
          onRangeChange={(from, to) => {
            if (from && to) {
              setDateRange({ from: new Date(from), to: new Date(to) })
            }
          }}
        />
      </div>

      <ResponsiveSubTabs routePath="/focus" />

      <Outlet context={ctx} />
    </div>
  )
}
