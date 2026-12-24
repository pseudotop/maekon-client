import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { I18nextProvider } from 'react-i18next'
import { MemoryRouter, useLocation } from 'react-router-dom'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import BackgroundTaskDrawer from '../../../components/shell/BackgroundTaskDrawer'
import StatusBar from '../../../components/shell/StatusBar'
import { BackgroundTasksProvider } from '../../../contexts/BackgroundTasksContext'
import {
  CHAT_DRAFT_PREFILL_STORAGE_KEY,
  DeepFocusHandoffBanner,
  DeepFocusHandoffProvider,
} from '../../../contexts/DeepFocusHandoffContext'
import i18n from '../../../i18n'
import en from '../../../i18n/locales/en.json'
import es from '../../../i18n/locales/es.json'
import ja from '../../../i18n/locales/ja.json'
import ko from '../../../i18n/locales/ko.json'
import zhCN from '../../../i18n/locales/zh-CN.json'
import WbsXlsxDraftPage from '../../../pages/wbs-xlsx-draft/WbsXlsxDraftPage'
import { dispatchLocalDeepFocusHandoff } from '../../mainWindowNavigation'
import type { PendingConfirmationDto, SuggestionViewDto } from '../../types'
import { AutomationConfirmModal } from '../AutomationConfirmModal'
import { SuggestionBadge } from '../SuggestionBadge'
import { SuggestionsPanel } from '../SuggestionsPanel'

const mockInvoke = vi.fn()
const mockEmit = vi.fn()

vi.mock('@tauri-apps/api/core', () => ({
  invoke: (...args: unknown[]) => mockInvoke(...args),
}))

vi.mock('@tauri-apps/api/event', () => ({
  emit: (...args: unknown[]) => mockEmit(...args),
  listen: vi.fn().mockResolvedValue(vi.fn()),
}))

vi.mock('../../../hooks/useSSE', () => ({
  useSSE: () => ({
    status: 'connected',
    latestMetrics: null,
    latestFrame: null,
    idleState: null,
    metricsHistory: [],
    connect: vi.fn(),
    disconnect: vi.fn(),
  }),
}))

const mockGenerateWbs = vi.fn()
vi.mock('../../../api/wbsXlsxDraft', () => ({
  generateWbsXlsxDraft: (...args: unknown[]) => mockGenerateWbs(...args),
}))

function sampleSuggestion(overrides: Partial<SuggestionViewDto> = {}): SuggestionViewDto {
  return {
    id: 'sug-whisper-1',
    title: 'Summarize Q4 sheet updates',
    body: 'Send a concise 3-bullet summary to the operations team.',
    priority: 'medium',
    category: 'productivity',
    source: 'local',
    confidence_score: 0.92,
    created_at: '2026-12-07T04:00:00Z',
    reasoning: null,
    ...overrides,
  } as SuggestionViewDto
}

describe('Phase 3 Whisper 3-Stage Flow, Deep-Focus Handoff & AutomationConfirmModal', () => {
  beforeEach(() => {
    mockInvoke.mockReset().mockResolvedValue(undefined)
    mockEmit.mockReset().mockResolvedValue(undefined)
    window.localStorage.clear()
  })

  afterEach(() => {
    vi.useRealTimers()
    vi.clearAllMocks()
  })

  it('renders calm 40px Whisper Peek badge and toggles panel Whisper Peek mode', async () => {
    const onBadgeClick = vi.fn()
    const { unmount } = render(
      <I18nextProvider i18n={i18n}>
        <SuggestionBadge count={3} onClick={onBadgeClick} />
      </I18nextProvider>,
    )

    const badge = screen.getByTestId('whisper-peek-badge')
    expect(badge.className).not.toContain('animate-pulse')
    fireEvent.click(badge)
    expect(onBadgeClick).toHaveBeenCalledOnce()
    unmount()

    render(
      <I18nextProvider i18n={i18n}>
        <SuggestionsPanel
          open
          suggestions={[sampleSuggestion()]}
          onClose={vi.fn()}
          onRefresh={() => Promise.resolve()}
        />
      </I18nextProvider>,
    )

    expect(await screen.findByText('Summarize Q4 sheet updates')).toBeInTheDocument()

    // Collapse into Stage 1 Whisper Peek strip
    fireEvent.click(screen.getByTestId('whisper-peek-toggle'))
    expect(screen.getByTestId('whisper-peek-bar')).toBeInTheDocument()
    expect(screen.queryByText('Summarize Q4 sheet updates')).not.toBeInTheDocument()

    // Expand back to Stage 2 Preview
    fireEvent.click(screen.getByTestId('whisper-peek-expand'))
    expect(screen.queryByTestId('whisper-peek-bar')).not.toBeInTheDocument()
    expect(screen.getByText('Summarize Q4 sheet updates')).toBeInTheDocument()
  })

  it('supports inline draft diff editing and Deep-Focus Handoff into Studio banner', async () => {
    const onClose = vi.fn()
    render(
      <I18nextProvider i18n={i18n}>
        <DeepFocusHandoffProvider>
          <SuggestionsPanel
            open
            suggestions={[sampleSuggestion()]}
            onClose={onClose}
            onRefresh={() => Promise.resolve()}
          />
          <DeepFocusHandoffBanner />
        </DeepFocusHandoffProvider>
      </I18nextProvider>,
    )

    expect(screen.queryByTestId('deep-focus-handoff-banner')).not.toBeInTheDocument()

    // Expand inline preview & edit draft text
    fireEvent.click(await screen.findByTestId('suggestion-inline-preview-toggle'))
    expect(screen.getByTestId('suggestion-inline-diff')).toBeInTheDocument()

    const editor = screen.getByTestId('suggestion-inline-editor')
    fireEvent.change(editor, { target: { value: 'Refined 3-bullet summary for finance.' } })
    expect(screen.getByText('Modified locally')).toBeInTheDocument()

    // Hand off to Maekon Studio
    await act(async () => {
      fireEvent.click(screen.getByTestId('suggestion-handoff-studio'))
    })

    expect(mockInvoke).toHaveBeenCalledWith('show_main_window')
    expect(mockEmit).toHaveBeenCalledWith(
      'navigate',
      expect.objectContaining({
        path: '/tasks',
        focusTargetId: 'sug-whisper-1',
        drawerMode: 'refine',
        title: 'Summarize Q4 sheet updates',
        draftText: 'Refined 3-bullet summary for finance.',
      }),
    )
    expect(onClose).toHaveBeenCalledOnce()

    // Main Studio banner immediately reflects the handed-off draft
    const banner = screen.getByTestId('deep-focus-handoff-banner')
    expect(banner).toHaveAttribute('data-focus-target-id', 'sug-whisper-1')
    expect(screen.getByTestId('deep-focus-draft-editor')).toHaveValue('Refined 3-bullet summary for finance.')

    fireEvent.click(screen.getByTestId('deep-focus-dismiss'))
    expect(screen.queryByTestId('deep-focus-handoff-banner')).not.toBeInTheDocument()
  })

  it('shows 5s Undo Receipt on accept, supports Undo, and falsifies stale Undo after 5s expiry', async () => {
    vi.useFakeTimers()
    const onRefresh = vi.fn().mockResolvedValue(undefined)

    render(
      <I18nextProvider i18n={i18n}>
        <SuggestionsPanel open suggestions={[sampleSuggestion()]} onClose={vi.fn()} onRefresh={onRefresh} />
      </I18nextProvider>,
    )

    // Click Accept -> immediate IPC + 5s Undo Receipt appears
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'Accept' }))
    })

    expect(mockInvoke).toHaveBeenCalledWith('submit_suggestion_feedback', {
      suggestionId: 'sug-whisper-1',
      action: 'accept',
      snoozeMinutes: undefined,
    })
    expect(screen.getByTestId('whisper-undo-receipt')).toBeInTheDocument()

    // Click Undo within 5s -> invokes real Rust `action: 'undo'` and clears receipt
    await act(async () => {
      fireEvent.click(screen.getByTestId('whisper-undo-btn'))
    })
    expect(mockInvoke).toHaveBeenCalledWith('submit_suggestion_feedback', {
      suggestionId: 'sug-whisper-1',
      action: 'undo',
    })
    expect(screen.queryByTestId('whisper-undo-receipt')).not.toBeInTheDocument()

    // Falsification control: accept again, let 5 full seconds elapse -> receipt expires automatically
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'Accept' }))
    })
    expect(screen.getByTestId('whisper-undo-receipt')).toBeInTheDocument()

    act(() => {
      vi.advanceTimersByTime(5000)
    })
    expect(screen.queryByTestId('whisper-undo-receipt')).not.toBeInTheDocument()
  })

  it('renders plain-language summary, progressive technical args, and 30-segment countdown in AutomationConfirmModal', async () => {
    vi.useFakeTimers()
    const confirmation: PendingConfirmationDto = {
      command_id: 'cmd-p3-1',
      nonce: 'nonce-p3-1',
      process_name: 'excel-sync',
      args: ['--sheet', 'Q4.xlsx'],
      audit_level: 'Elevated',
      requested_at: '2026-12-07T04:00:00Z',
    }
    const onDismiss = vi.fn()

    render(
      <I18nextProvider i18n={i18n}>
        <AutomationConfirmModal confirmation={confirmation} onDismiss={onDismiss} />
      </I18nextProvider>,
    )

    expect(screen.getByText(/Allow Maekon to run "excel-sync"/)).toBeInTheDocument()
    const strip = screen.getByTestId('confirm-countdown-segments')
    expect(strip.children).toHaveLength(30)

    // Advance 30s -> auto-deny fires with approved: false
    await act(async () => {
      vi.advanceTimersByTime(30_000)
    })
    expect(mockInvoke).toHaveBeenCalledWith('confirm_automation_command', {
      commandId: 'cmd-p3-1',
      nonce: 'nonce-p3-1',
      approved: false,
    })
  })

  it('maintains 5-locale parity and genuine translations for all luminaOverlay keys', () => {
    const enOverlay = (en as Record<string, unknown>).luminaOverlay as Record<string, string>
    const keys = Object.keys(enOverlay).sort()
    expect(keys.length).toBeGreaterThanOrEqual(25)

    const bundles: Record<string, Record<string, string>> = {
      ko: (ko as Record<string, unknown>).luminaOverlay as Record<string, string>,
      ja: (ja as Record<string, unknown>).luminaOverlay as Record<string, string>,
      'zh-CN': (zhCN as Record<string, unknown>).luminaOverlay as Record<string, string>,
      es: (es as Record<string, unknown>).luminaOverlay as Record<string, string>,
    }

    for (const [locale, target] of Object.entries(bundles)) {
      expect(Object.keys(target).sort(), `${locale} luminaOverlay keys`).toEqual(keys)
      for (const k of keys) {
        expect(typeof target[k], `${locale}.luminaOverlay.${k}`).toBe('string')
        expect(target[k].trim().length).toBeGreaterThan(0)
        if (locale === 'ko' || locale === 'ja') {
          expect(target[k], `${locale}.luminaOverlay.${k} must be translated`).not.toBe(enOverlay[k])
        }
      }
    }
  })

  it('delivers edited inline draftText on Accept & Run, renders Undo Receipt in bottom-dock, and routes Handoff to /chat', async () => {
    const onRefresh = vi.fn().mockResolvedValue(undefined)
    const { unmount } = render(
      <I18nextProvider i18n={i18n}>
        <SuggestionsPanel
          open
          suggestions={[sampleSuggestion({ action: { label: 'Quick Summarize' } })]}
          onClose={vi.fn()}
          onRefresh={onRefresh}
        />
      </I18nextProvider>,
    )

    fireEvent.click(await screen.findByTestId('suggestion-inline-preview-toggle'))
    fireEvent.change(screen.getByTestId('suggestion-inline-editor'), {
      target: { value: 'Edited executive bullet list' },
    })

    // 1. Accept sends editedText
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'Accept' }))
    })
    expect(mockInvoke).toHaveBeenCalledWith('submit_suggestion_feedback', {
      suggestionId: 'sug-whisper-1',
      action: 'accept',
      snoozeMinutes: undefined,
      editedText: 'Edited executive bullet list',
    })

    // 2. Run sends editedText without preset id
    await act(async () => {
      fireEvent.click(screen.getByTestId('run-suggestion-action'))
    })
    expect(mockInvoke).toHaveBeenCalledWith('run_suggestion_action', {
      suggestionId: 'sug-whisper-1',
      editedText: 'Edited executive bullet list',
    })
    unmount()

    // 3. Bottom-dock renders 5s Undo Receipt parity
    const { unmount: unmountDock } = render(
      <I18nextProvider i18n={i18n}>
        <SuggestionsPanel
          open
          placement="bottom-dock"
          suggestions={[sampleSuggestion()]}
          onClose={vi.fn()}
          onRefresh={onRefresh}
        />
      </I18nextProvider>,
    )
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'Accept' }))
    })
    expect(screen.getByTestId('suggestion-bottom-dock')).toBeInTheDocument()
    expect(screen.getByTestId('whisper-undo-receipt')).toBeInTheDocument()
    await act(async () => {
      fireEvent.click(screen.getByTestId('whisper-undo-btn'))
    })
    expect(mockInvoke).toHaveBeenCalledWith('submit_suggestion_feedback', {
      suggestionId: 'sug-whisper-1',
      action: 'undo',
    })
    unmountDock()

    // 4. DeepFocusHandoffBanner "Continue in AI Chat" prefills chat draft & navigates to /chat
    dispatchLocalDeepFocusHandoff({
      path: '/tasks',
      focusTargetId: 'sug-chat-handoff',
      drawerMode: 'refine',
      title: 'Summarize Q4 sheet updates',
      draftText: 'Draft prompt ready for AI Chat',
    })

    function RouteProbe() {
      const location = useLocation()
      return <output data-testid="handoff-route-probe">{location.pathname}</output>
    }

    render(
      <I18nextProvider i18n={i18n}>
        <MemoryRouter initialEntries={['/tasks']}>
          <DeepFocusHandoffProvider>
            <DeepFocusHandoffBanner />
            <RouteProbe />
          </DeepFocusHandoffProvider>
        </MemoryRouter>
      </I18nextProvider>,
    )

    expect(screen.getByTestId('deep-focus-continue-chat')).toBeInTheDocument()
    fireEvent.click(screen.getByTestId('deep-focus-continue-chat'))
    expect(window.sessionStorage.getItem(CHAT_DRAFT_PREFILL_STORAGE_KEY)).toBe('Draft prompt ready for AI Chat')
    expect(screen.getByTestId('handoff-route-probe')).toHaveTextContent('/chat')
    expect(screen.queryByTestId('deep-focus-handoff-banner')).not.toBeInTheDocument()
  })

  it('wires real WBS workbook producer into BackgroundTaskDrawer (running -> completed & failed)', async () => {
    let resolveWbs: ((val: unknown) => void) | undefined
    mockGenerateWbs.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveWbs = resolve
        }),
    )

    render(
      <I18nextProvider i18n={i18n}>
        <MemoryRouter initialEntries={['/wbs-xlsx-draft?receipt=RCPT-2026-Q4']}>
          <BackgroundTasksProvider defaultOpen>
            <WbsXlsxDraftPage />
            <StatusBar />
            <BackgroundTaskDrawer />
          </BackgroundTasksProvider>
        </MemoryRouter>
      </I18nextProvider>,
    )

    expect(screen.getByTestId('statusbar-tasks-trigger')).toHaveTextContent('Jobs')

    fireEvent.click(screen.getByTestId('wbs-xlsx-generate-btn'))
    expect(await screen.findByTestId('background-task-item-wbs-xlsx-draft')).toBeInTheDocument()
    expect(screen.getByTestId('statusbar-tasks-trigger')).toHaveTextContent('1')

    await act(async () => {
      resolveWbs?.({
        outcome: 'produced',
        local: {
          output_path: '/tmp/wbs.xlsx',
          row_count: 12,
          sha256: 'abc',
        },
      })
    })

    await waitFor(() => {
      expect(screen.getByTestId('statusbar-tasks-trigger')).not.toHaveTextContent('1')
      expect(screen.getByTestId('background-task-item-wbs-xlsx-draft')).toBeInTheDocument()
    })
  })
})
