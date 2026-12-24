import { ArrowRight, FileSpreadsheet, FileText, Mail, X } from 'lucide-react'
import { useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { useNavigate } from 'react-router-dom'
import { iconSize, machined, typography } from '../styles/tokens'
import { cn } from '../utils/cn'
import {
  listStashedDrafts,
  removeStashedDraft,
  type StashedDraftEntry,
  subscribeDraftAutoStash,
} from '../utils/draftAutoStash'
import { Badge, Button, Card, CardContent, DuotoneIconTile } from './ui'

export interface DraftAutoStashBannerProps {
  className?: string
}

/**
 * Surfaces unsaved in-progress drafts at the top of the Now hub (`/overview` and `/home`).
 * Renders `null` when no draft is stashed so empty/clean day invariants stay untouched.
 */
export function DraftAutoStashBanner({ className }: DraftAutoStashBannerProps) {
  const { t } = useTranslation()
  const navigate = useNavigate()
  const [entries, setEntries] = useState<StashedDraftEntry[]>(() => listStashedDrafts())

  useEffect(() => {
    setEntries(listStashedDrafts())
    return subscribeDraftAutoStash(() => {
      setEntries(listStashedDrafts())
    })
  }, [])

  if (entries.length === 0) return null

  const visible = entries.slice(0, 3)

  return (
    <Card className={cn('mb-4', className)} data-testid="draft-auto-stash-banner">
      <CardContent className="space-y-3 p-4">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="flex items-center gap-3">
            <DuotoneIconTile size="sm" icon={<FileText className={iconSize.sm} aria-hidden="true" />} />
            <div>
              <p className={cn(typography.label, 'text-content')}>
                {t('luminaHubs.autoStash.bannerTitle', 'Continue your saved draft')}
              </p>
              <p className={cn(typography.caption, 'text-content-secondary')}>
                {t(
                  'luminaHubs.autoStash.bannerDescription',
                  'Your in-progress edits were automatically stashed on this PC so nothing gets lost.',
                )}
              </p>
            </div>
          </div>
          <Badge color="info" size="sm">
            {t('luminaHubs.autoStash.countBadge', {
              count: entries.length,
              defaultValue: '{{count}} stashed',
            })}
          </Badge>
        </div>

        <ul className="space-y-2">
          {visible.map((entry) => {
            const isEmail = entry.kind === 'assignment-email'
            const KindIcon = isEmail ? Mail : FileSpreadsheet
            const kindLabel = isEmail
              ? t('luminaHubs.autoStash.kindEmail', 'Email draft')
              : t('luminaHubs.autoStash.kindWbs', 'Excel draft')

            return (
              <li
                key={entry.id}
                data-testid="draft-auto-stash-item"
                data-stash-kind={entry.kind}
                className={cn(machined.well, 'flex flex-wrap items-center justify-between gap-3 px-3 py-2')}
              >
                <div className="flex min-w-0 flex-1 items-center gap-2">
                  <KindIcon className={cn(iconSize.sm, 'shrink-0 text-content-secondary')} aria-hidden="true" />
                  <Badge color="default" size="sm">
                    {kindLabel}
                  </Badge>
                  <span className={cn(typography.label, 'truncate text-content')}>{entry.title}</span>
                  {entry.preview && entry.preview !== entry.title && (
                    <span className={cn(typography.caption, 'hidden truncate text-content-tertiary sm:inline')}>
                      — {entry.preview}
                    </span>
                  )}
                </div>

                <div className="flex items-center gap-2">
                  <Button
                    type="button"
                    variant="primary"
                    size="sm"
                    onClick={() => navigate(entry.targetPath)}
                    data-testid="draft-auto-stash-resume"
                  >
                    {t('luminaHubs.autoStash.resumeAction', 'Resume draft')}
                    <ArrowRight className={cn(iconSize.xs, 'ml-1')} aria-hidden="true" />
                  </Button>
                  <Button
                    type="button"
                    variant="ghost"
                    size="sm"
                    aria-label={t('luminaHubs.autoStash.dismissAria', 'Dismiss stashed draft')}
                    onClick={() => removeStashedDraft(entry.id)}
                    data-testid="draft-auto-stash-dismiss"
                  >
                    <X className={iconSize.xs} aria-hidden="true" />
                  </Button>
                </div>
              </li>
            )
          })}
        </ul>
      </CardContent>
    </Card>
  )
}

export default DraftAutoStashBanner
