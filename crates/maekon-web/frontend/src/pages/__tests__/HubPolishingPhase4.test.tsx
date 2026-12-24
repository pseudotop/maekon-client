import { fireEvent, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { Route, Routes } from 'react-router-dom'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { renderWithProviders } from '../../__tests__/helpers/render-helpers'
import type { AssignmentEmailDraft } from '../../api/assignmentEmailDraft'
import type { AppSegment, EgressLedgerResponse } from '../../api/contracts'
import type { ReauthStatus } from '../../api/reauth'
import { CaptureReauthGate } from '../../components/CaptureReauthGate'
import { DraftAutoStashBanner } from '../../components/DraftAutoStashBanner'
import { SegmentNavigator } from '../../components/SegmentNavigator'
import i18n from '../../i18n'
import en from '../../i18n/locales/en.json'
import es from '../../i18n/locales/es.json'
import ja from '../../i18n/locales/ja.json'
import ko from '../../i18n/locales/ko.json'
import zhCN from '../../i18n/locales/zh-CN.json'
import {
  clearAllStashedDrafts,
  listStashedDrafts,
  loadStashedEmailDraft,
  stashEmailDraftEdit,
} from '../../utils/draftAutoStash'
import AssignmentEmailDraftPage from '../assignment-email-draft/AssignmentEmailDraftPage'
import EgressLedgerSection from '../privacy-page/EgressLedgerSection'
import WbsXlsxDraftPage from '../wbs-xlsx-draft/WbsXlsxDraftPage'

const { mockInvoke, mockGetReauthStatus, mockAuthenticateReauth, mockLockReauth, mockFetchEgressLedger } = vi.hoisted(
  () => ({
    mockInvoke: vi.fn(),
    mockGetReauthStatus: vi.fn(),
    mockAuthenticateReauth: vi.fn(),
    mockLockReauth: vi.fn(),
    mockFetchEgressLedger: vi.fn(),
  }),
)

vi.mock('@tauri-apps/api/core', () => ({
  invoke: (...args: unknown[]) => mockInvoke(...args),
}))

vi.mock('../../api/reauth', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../api/reauth')>()
  return {
    ...actual,
    getCaptureReauthStatus: (...args: unknown[]) => mockGetReauthStatus(...args),
    authenticateCaptureHistory: (...args: unknown[]) => mockAuthenticateReauth(...args),
    lockCaptureReauth: (...args: unknown[]) => mockLockReauth(...args),
  }
})

vi.mock('../../api/client', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../api/client')>()
  return {
    ...actual,
    fetchEgressLedger: (...args: unknown[]) => mockFetchEgressLedger(...args),
  }
})

function emailDraftFixture(overrides: Partial<AssignmentEmailDraft> = {}): AssignmentEmailDraft {
  return {
    draft_id: 'emd-p4-1',
    draft_hash: 'd'.repeat(64),
    organization_id: 'org-wd-brokerage',
    recipient: {
      contact_id: 'wd-cpc-1',
      address: 'pm@yesi-soft.example',
      contact_label: 'Synthetic PM',
      counterparty_id: 'wd-cp-yesisoft',
      organization_label: 'Yesi Software',
    },
    subject: '[Synthetic] Assignment review',
    body: 'Hello,\n\nPlease review the synthetic assignment.',
    assignment_receipt_id: 'ercv-1',
    assignment_id: 'wfa-1',
    assignment_hash: 'a'.repeat(64),
    wbs_item_id: 'wbs-1',
    revision: 1,
    created_at: '2026-08-14T00:00:00Z',
    stale: false,
    stale_reason: null,
    template_id: 'assignment-counterparty-notice',
    template_version: '1.0.0',
    template_hash: 'b'.repeat(64),
    synthetic_provenance: {
      synthetic: true,
      source_kind: 'wd_brokerage_seed',
      project_id: 'wd-prj-1',
      counterparty_id: 'wd-cp-yesisoft',
      notice: 'Synthetic demo only',
    },
    ...overrides,
  }
}

function flatKeys(obj: Record<string, unknown>, prefix = ''): string[] {
  const out: string[] = []
  for (const [k, v] of Object.entries(obj)) {
    const path = prefix ? `${prefix}.${k}` : k
    if (v !== null && typeof v === 'object' && !Array.isArray(v)) {
      out.push(...flatKeys(v as Record<string, unknown>, path))
    } else {
      out.push(path)
    }
  }
  return out.sort()
}

describe('MK-LUMINA-01.4 Phase 4 — Hub Polishing, Auto-Stash, Friendly Vault & Plain Shield', () => {
  beforeEach(async () => {
    sessionStorage.clear()
    clearAllStashedDrafts()
    mockInvoke.mockReset()
    mockGetReauthStatus.mockReset()
    mockAuthenticateReauth.mockReset()
    mockLockReauth.mockReset()
    mockFetchEgressLedger.mockReset()
    await i18n.changeLanguage('en')
  })

  it('falsification: renders nothing for DraftAutoStashBanner when no draft is stashed', () => {
    renderWithProviders(<DraftAutoStashBanner />)
    expect(screen.queryByTestId('draft-auto-stash-banner')).not.toBeInTheDocument()
  })

  it('auto-stashes unsaved email edits, resumes via banner, and keeps external mailto handoff fail-closed until explicit Save', async () => {
    mockInvoke.mockImplementation((command: string) => {
      if (command === 'load_assignment_email_draft') return Promise.resolve(emailDraftFixture())
      if (command === 'open_external_target') return Promise.resolve(undefined)
      return Promise.resolve(undefined)
    })

    const firstMount = renderWithProviders(<AssignmentEmailDraftPage />, {
      routerProps: { initialEntries: ['/assignment-email-draft?draft=emd-p4-1'] },
    })

    await screen.findByTestId('assignment-email-editor')
    fireEvent.change(screen.getByTestId('assignment-email-subject'), {
      target: { value: '[Synthetic] Updated Q4 schedule' },
    })
    fireEvent.change(screen.getByTestId('assignment-email-body'), {
      target: { value: 'Unsaved body before accidental navigation' },
    })

    expect(screen.getByTestId('draft-auto-stash-status')).toBeInTheDocument()
    expect(listStashedDrafts()).toHaveLength(1)

    // Simulate closing/leaving the draft screen WITHOUT clicking Save.
    firstMount.unmount()

    const user = userEvent.setup()
    renderWithProviders(
      <Routes>
        <Route path="/overview" element={<DraftAutoStashBanner />} />
        <Route path="/assignment-email-draft" element={<AssignmentEmailDraftPage />} />
      </Routes>,
      { routerProps: { initialEntries: ['/overview'] } },
    )

    expect(screen.getByTestId('draft-auto-stash-banner')).toBeInTheDocument()
    expect(screen.getByText('[Synthetic] Updated Q4 schedule')).toBeInTheDocument()

    await user.click(screen.getByTestId('draft-auto-stash-resume'))

    await screen.findByTestId('draft-auto-stash-restored')
    expect(screen.getByTestId('assignment-email-subject')).toHaveValue('[Synthetic] Updated Q4 schedule')
    expect(screen.getByTestId('assignment-email-body')).toHaveValue('Unsaved body before accidental navigation')

    // Fail-closed security invariant: restored unsaved auto-stash MUST NOT bypass explicit Save + Confirm.
    expect(screen.getByTestId('assignment-email-confirm')).toBeDisabled()
    expect(screen.getByTestId('assignment-email-handoff')).toBeDisabled()

    await user.click(screen.getByTestId('assignment-email-save'))
    expect(listStashedDrafts()).toHaveLength(0)
    expect(screen.getByTestId('assignment-email-confirm')).toBeEnabled()
  })

  it('falsification: rejects header-injection newlines and purges stale draft_hash mismatches from Auto-Stash', () => {
    const base = emailDraftFixture()
    stashEmailDraftEdit(base, 'Injected\r\nBcc: attacker@example.com', 'Body')
    expect(listStashedDrafts()).toHaveLength(0)

    stashEmailDraftEdit(base, 'Valid subject edit', 'Valid body edit')
    expect(listStashedDrafts()).toHaveLength(1)

    // Server moved to a new draft_hash: stale auto-stash must be rejected and purged.
    const movedDraft = emailDraftFixture({ draft_hash: 'f'.repeat(64) })
    expect(loadStashedEmailDraft(movedDraft)).toBeNull()
    expect(listStashedDrafts()).toHaveLength(0)
  })

  it('auto-stashes WBS receipt input across remounts and supports banner dismissal', async () => {
    const first = renderWithProviders(<WbsXlsxDraftPage />, {
      routerProps: { initialEntries: ['/wbs-xlsx-draft'] },
    })

    const input = screen.getByRole('textbox')
    fireEvent.change(input, { target: { value: 'ercv-stashed-42' } })
    expect(listStashedDrafts()).toHaveLength(1)
    first.unmount()

    const remount = renderWithProviders(
      <>
        <DraftAutoStashBanner />
        <WbsXlsxDraftPage />
      </>,
      { routerProps: { initialEntries: ['/wbs-xlsx-draft'] } },
    )

    expect(screen.getByRole('textbox')).toHaveValue('ercv-stashed-42')
    expect(screen.getByTestId('draft-auto-stash-banner')).toBeInTheDocument()

    fireEvent.click(screen.getByTestId('draft-auto-stash-dismiss'))
    expect(screen.queryByTestId('draft-auto-stash-banner')).not.toBeInTheDocument()
    expect(listStashedDrafts()).toHaveLength(0)
    remount.unmount()
  })

  it('renders friendly personal vault when locked and unmounts protected children immediately on Lock Now', async () => {
    const lockedStatus: ReauthStatus = {
      enabled: true,
      idle_timeout_secs: 300,
      authenticated: false,
      biometric_available: true,
      biometric_kind: 'Windows Hello',
      pin_enrolled: true,
    }
    const unlockedStatus: ReauthStatus = {
      ...lockedStatus,
      authenticated: true,
    }

    mockGetReauthStatus.mockResolvedValueOnce(lockedStatus).mockResolvedValueOnce(unlockedStatus)
    mockAuthenticateReauth.mockResolvedValueOnce({ outcome: 'authenticated' })
    // Even if IPC lock acknowledgement rejects, local state must fail-closed immediately.
    mockLockReauth.mockRejectedValueOnce(new Error('ipc transient'))

    const user = userEvent.setup()
    renderWithProviders(
      <CaptureReauthGate>
        <div data-testid="protected-history-child">Sensitive timeline frames</div>
      </CaptureReauthGate>,
    )

    expect(await screen.findByTestId('reauth-vault-card')).toBeInTheDocument()
    expect(screen.getByTestId('reauth-vault-reassurance')).toBeInTheDocument()
    expect(screen.queryByTestId('protected-history-child')).not.toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: /Windows Hello/u }))

    expect(await screen.findByTestId('protected-history-child')).toBeInTheDocument()
    expect(screen.getByTestId('reauth-unlocked-strip')).toBeInTheDocument()

    await user.click(screen.getByTestId('reauth-lock-now-btn'))

    await waitFor(() => {
      expect(mockLockReauth).toHaveBeenCalledOnce()
      expect(screen.queryByTestId('protected-history-child')).not.toBeInTheDocument()
      expect(screen.getByTestId('reauth-vault-card')).toBeInTheDocument()
    })
  })

  it('renders hatched privacy gap bands only for >= 2 minute uncaptured intervals without adding extra tab buttons', () => {
    const contiguous: AppSegment[] = [
      { app_name: 'Excel', start: '2026-08-01T09:00:00Z', end: '2026-08-01T09:20:00Z', color: '#10b981' },
      // 90s gap (< 2m threshold): must NOT render a hatched privacy gap band.
      { app_name: 'Browser', start: '2026-08-01T09:21:30Z', end: '2026-08-01T09:40:00Z', color: '#3b82f6' },
    ]

    const { rerender } = renderWithProviders(
      <SegmentNavigator segments={contiguous} selectedStart={null} onSelect={vi.fn()} />,
    )
    expect(screen.queryByTestId('segment-privacy-gap')).not.toBeInTheDocument()
    expect(screen.queryByTestId('segment-privacy-legend')).not.toBeInTheDocument()

    const withPrivacyExclusionGap: AppSegment[] = [
      ...contiguous,
      // 20-minute banking / paused exclusion gap (09:40 -> 10:00).
      { app_name: 'Mail', start: '2026-08-01T10:00:00Z', end: '2026-08-01T10:15:00Z', color: '#f59e0b' },
    ]

    rerender(<SegmentNavigator segments={withPrivacyExclusionGap} selectedStart={null} onSelect={vi.fn()} />)
    const gaps = screen.getAllByTestId('segment-privacy-gap')
    expect(gaps).toHaveLength(1)
    expect(gaps[0]).toHaveAttribute('data-gap-minutes', '20')
    expect(screen.getByTestId('segment-privacy-legend')).toBeInTheDocument()
    // Keyboard accessibility invariant: decorative gap bands must not add focusable buttons.
    expect(screen.getAllByRole('button')).toHaveLength(3)
  })

  it('surfaces plain-language zero-upload and active transfer summaries in EgressLedgerSection', async () => {
    const zeroUploadSample: EgressLedgerResponse = {
      entries: [
        {
          record_id: 'cap-only',
          event_type: 'Context',
          event_id: null,
          byte_count: 0,
          recipient_count: 0,
          destination: 'local.capture',
          disposition: 'capture_blocked',
          consent_state: 'telemetry=false',
          occurred_at: '2026-07-07T09:00:00Z',
        },
      ],
    }
    mockFetchEgressLedger.mockResolvedValueOnce(zeroUploadSample)

    renderWithProviders(<EgressLedgerSection />)
    const summary = await screen.findByTestId('shield-plain-summary')
    expect(summary).toHaveTextContent(en.luminaHubs.shield.zeroUploadHeadline)
    expect(screen.getByText('local.capture')).toBeInTheDocument()
  })

  it('maintains 5-locale key parity across luminaHubs, reauth, and timeline privacy legend', () => {
    const locales = { en, ko, ja, 'zh-CN': zhCN, es } as const
    const expectedLuminaHubs = flatKeys(en.luminaHubs as unknown as Record<string, unknown>)
    const expectedReauth = flatKeys(en.reauth as unknown as Record<string, unknown>)

    for (const [code, bundle] of Object.entries(locales)) {
      expect(
        flatKeys(bundle.luminaHubs as unknown as Record<string, unknown>),
        `luminaHubs mismatch in ${code}`,
      ).toEqual(expectedLuminaHubs)
      expect(flatKeys(bundle.reauth as unknown as Record<string, unknown>), `reauth mismatch in ${code}`).toEqual(
        expectedReauth,
      )
      expect(bundle.timeline.segments.privacyGapLegend, `missing privacyGapLegend in ${code}`).toBeTruthy()
    }
  })
})
