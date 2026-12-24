import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import type {
  AiCapabilityId,
  AiReadinessReasonCode,
  ChatHttpVerificationStatus,
  FeatureCapabilitySnapshot,
} from '../../../api/contracts'
import ChatHttpVerification from './ChatHttpVerification'

const { verifyChatHttpProvider, invalidateAiReadinessSnapshotCache, requestAppRestart } = vi.hoisted(() => ({
  verifyChatHttpProvider: vi.fn(),
  invalidateAiReadinessSnapshotCache: vi.fn(),
  requestAppRestart: vi.fn(),
}))

vi.mock('../../../api/client', () => ({ verifyChatHttpProvider }))
vi.mock('../../../api/appLifecycle', () => ({ requestAppRestart }))
vi.mock('../../../hooks/useAiReadinessSnapshot', () => ({ invalidateAiReadinessSnapshotCache }))
vi.mock('react-i18next', () => ({
  useTranslation: () => ({ t: (key: string) => key }),
}))

const VERIFIABLE: readonly AiReadinessReasonCode[] = ['provider_invocation_unverified', 'model_availability_unverified']

function snapshot(capabilityId: AiCapabilityId, reason: AiReadinessReasonCode): FeatureCapabilitySnapshot {
  return {
    features: [],
    ai_readiness: {
      contract_version: 1,
      capabilities: [
        {
          capability_id: capabilityId,
          status: reason === 'ready' ? 'ready' : 'blocked',
          reason_code: reason,
          action: reason === 'ready' ? 'none' : 'verify_provider_invocation',
          action_copy_key: 'aiReadiness.action.verifyProviderInvocation',
          dimensions: {
            compiled_capability: true,
            selected_access_mode: 'provider_api_key',
            access_mode_compatible: true,
            endpoint_or_profile_configured: true,
            provider_detection: 'not_required',
            provider_auth: 'ready',
            provider_invocation: reason === 'ready' ? 'ready' : 'unverified',
            model_availability: reason === 'ready' ? 'available' : 'unverified',
            runtime_flag_enabled: true,
            consent: [{ field: 'full_text_extraction', granted: true }],
            apply_requirement: 'restart',
            apply_pending: false,
            privacy_gate: 'enforced_at_invocation',
            egress_gate: 'enforced_at_invocation',
            budget_gate: 'enforced_at_invocation',
            audit_gate: 'enforced_at_invocation',
          },
        },
      ],
    },
  }
}

function renderPanel(readiness: FeatureCapabilitySnapshot | undefined, hasUnsavedChanges = false) {
  const queryClient = new QueryClient()
  const invalidateQueries = vi.spyOn(queryClient, 'invalidateQueries')
  const panel = (next: FeatureCapabilitySnapshot | undefined) => (
    <QueryClientProvider client={queryClient}>
      <ChatHttpVerification snapshot={next} hasUnsavedChanges={hasUnsavedChanges} />
    </QueryClientProvider>
  )
  const view = render(panel(readiness))
  return {
    invalidateQueries,
    rerender: (next: FeatureCapabilitySnapshot) => view.rerender(panel(next)),
    unmount: view.unmount,
  }
}

describe('ChatHttpVerification (#12530)', () => {
  beforeEach(() => {
    verifyChatHttpProvider.mockReset()
    invalidateAiReadinessSnapshotCache.mockReset()
    requestAppRestart.mockReset()
  })

  it('offers the check only while HTTP Chat is blocked on unverified invocation or model', () => {
    const reasons: AiReadinessReasonCode[] = [
      'ready',
      'consent_required',
      'access_mode_mismatch',
      'endpoint_or_profile_required',
      'provider_auth_required',
      'provider_invocation_unavailable',
      'provider_invocation_unverified',
      'model_unavailable',
      'model_availability_unverified',
      'restart_required',
    ]
    for (const reason of reasons) {
      const { unmount } = renderPanel(snapshot('chat.http_api', reason))
      expect(screen.queryByTestId('settings-chat-http-verify') !== null, reason).toBe(VERIFIABLE.includes(reason))
      unmount()
    }

    // The same blocker on another Chat path, or no snapshot at all, offers nothing.
    for (const other of [snapshot('chat.subprocess', 'provider_invocation_unverified'), undefined]) {
      const { unmount } = renderPanel(other)
      expect(screen.queryByTestId('settings-chat-http-verification')).toBeNull()
      unmount()
    }
  })

  it('runs the command and refreshes readiness when the provider is verified', async () => {
    verifyChatHttpProvider.mockResolvedValue({ status: 'verified' })
    const { invalidateQueries, rerender } = renderPanel(snapshot('chat.http_api', 'provider_invocation_unverified'))

    fireEvent.click(screen.getByTestId('settings-chat-http-verify'))

    const result = await screen.findByTestId('settings-chat-http-verification-result')
    expect(result).toHaveAttribute('data-status', 'verified')
    expect(result).toHaveTextContent('settingsAutomation.chatVerification.result.verified')
    expect(verifyChatHttpProvider).toHaveBeenCalledTimes(1)
    expect(verifyChatHttpProvider).toHaveBeenCalledWith()
    expect(invalidateAiReadinessSnapshotCache).toHaveBeenCalledTimes(1)
    expect(invalidateQueries).toHaveBeenCalledWith({ queryKey: ['feature-capabilities'] })

    // Refreshed readiness is ready: the check disappears, the result stays.
    rerender(snapshot('chat.http_api', 'ready'))
    expect(screen.queryByTestId('settings-chat-http-verify')).toBeNull()
    expect(screen.getByTestId('settings-chat-http-verification-result')).toHaveAttribute('data-status', 'verified')
  })

  it('reports every failure status and leaves readiness alone', async () => {
    const failures: Array<[ChatHttpVerificationStatus, string]> = [
      ['not_configured', 'notConfigured'],
      ['consent_required', 'consentRequired'],
      ['restart_required', 'restartRequired'],
      ['budget_exhausted', 'budgetExhausted'],
      ['provider_error', 'providerError'],
      ['timeout', 'timeout'],
    ]
    for (const [status, copy] of failures) {
      verifyChatHttpProvider.mockResolvedValueOnce({ status })
      const { invalidateQueries, unmount } = renderPanel(snapshot('chat.http_api', 'model_availability_unverified'))

      fireEvent.click(screen.getByTestId('settings-chat-http-verify'))

      await waitFor(() =>
        expect(screen.getByTestId('settings-chat-http-verification-result')).toHaveAttribute('data-status', status),
      )
      expect(screen.getByTestId('settings-chat-http-verification-result')).toHaveTextContent(
        `settingsAutomation.chatVerification.result.${copy}`,
      )
      expect(screen.getByTestId('settings-chat-http-verify')).toBeEnabled()
      // Only a check that needs a restart offers one (#14325).
      expect(screen.queryByTestId('settings-chat-http-restart') !== null, status).toBe(status === 'restart_required')
      expect(invalidateQueries).not.toHaveBeenCalled()
      unmount()
    }
    expect(invalidateAiReadinessSnapshotCache).not.toHaveBeenCalled()
    expect(requestAppRestart).not.toHaveBeenCalled()
  })

  it('reports a rejected command without refreshing readiness', async () => {
    verifyChatHttpProvider.mockRejectedValue({ code: 'service.unavailable', message: 'session manager not available' })
    const { invalidateQueries } = renderPanel(snapshot('chat.http_api', 'provider_invocation_unverified'))

    fireEvent.click(screen.getByTestId('settings-chat-http-verify'))

    expect(await screen.findByTestId('settings-chat-http-verification-result')).toHaveAttribute('data-status', 'failed')
    expect(invalidateAiReadinessSnapshotCache).not.toHaveBeenCalled()
    expect(invalidateQueries).not.toHaveBeenCalled()
  })

  it('hands every finished check to its owner, a rejected command included (#13734)', async () => {
    const onOutcome = vi.fn()
    verifyChatHttpProvider
      .mockResolvedValueOnce({ status: 'provider_error' })
      .mockRejectedValueOnce({ code: 'service.unavailable', message: 'session manager not available' })
      .mockResolvedValueOnce({ status: 'verified' })
    render(
      <QueryClientProvider client={new QueryClient()}>
        <ChatHttpVerification
          snapshot={snapshot('chat.http_api', 'provider_invocation_unverified')}
          hasUnsavedChanges={false}
          onOutcome={onOutcome}
        />
      </QueryClientProvider>,
    )

    for (const expected of ['provider_error', 'failed', 'verified']) {
      fireEvent.click(screen.getByTestId('settings-chat-http-verify'))
      await waitFor(() => expect(onOutcome).toHaveBeenLastCalledWith(expected))
      expect(screen.getByTestId('settings-chat-http-verification-result')).toHaveAttribute('data-status', expected)
    }
    expect(onOutcome).toHaveBeenCalledTimes(3)
  })

  it('waits for unsaved settings, because the check uses the saved configuration', () => {
    renderPanel(snapshot('chat.http_api', 'provider_invocation_unverified'), true)

    const button = screen.getByTestId('settings-chat-http-verify')
    expect(button).toBeDisabled()
    expect(screen.getByTestId('settings-chat-http-verification-save-first')).toBeInTheDocument()
    fireEvent.click(button)
    expect(verifyChatHttpProvider).not.toHaveBeenCalled()
  })

  describe('restart after a saved provider change (#14325)', () => {
    function renderWithUnsaved(hasUnsavedChanges: boolean) {
      const queryClient = new QueryClient()
      const panel = (unsaved: boolean) => (
        <QueryClientProvider client={queryClient}>
          <ChatHttpVerification
            snapshot={snapshot('chat.http_api', 'provider_invocation_unverified')}
            hasUnsavedChanges={unsaved}
          />
        </QueryClientProvider>
      )
      const view = render(panel(hasUnsavedChanges))
      return (unsaved: boolean) => view.rerender(panel(unsaved))
    }

    async function checkNeedsRestart() {
      verifyChatHttpProvider.mockResolvedValueOnce({ status: 'restart_required' })
      fireEvent.click(screen.getByTestId('settings-chat-http-verify'))
      return screen.findByTestId('settings-chat-http-restart')
    }

    it('restarts Maekon from the result that asks for it', async () => {
      requestAppRestart.mockReturnValue(new Promise(() => {}))
      renderWithUnsaved(false)

      const restart = await checkNeedsRestart()
      expect(restart).toBeEnabled()
      expect(screen.queryByTestId('settings-chat-http-restart-save-first')).toBeNull()
      fireEvent.click(restart)

      expect(requestAppRestart).toHaveBeenCalledTimes(1)
      expect(requestAppRestart).toHaveBeenCalledWith()
      expect(screen.queryByTestId('settings-chat-http-restart-failed')).toBeNull()
    })

    it('says so and lets the user try again when Maekon cannot restart itself', async () => {
      requestAppRestart.mockRejectedValueOnce(new Error('event loop is gone')).mockReturnValue(new Promise(() => {}))
      renderWithUnsaved(false)

      fireEvent.click(await checkNeedsRestart())

      expect(await screen.findByTestId('settings-chat-http-restart-failed')).toHaveTextContent(
        'settingsAutomation.chatVerification.restartFailed',
      )
      const restart = screen.getByTestId('settings-chat-http-restart')
      expect(restart).toBeEnabled()
      fireEvent.click(restart)
      expect(requestAppRestart).toHaveBeenCalledTimes(2)
      await waitFor(() => expect(screen.queryByTestId('settings-chat-http-restart-failed')).toBeNull())
    })

    it('waits for unsaved settings, because a restart would discard them', async () => {
      const setUnsaved = renderWithUnsaved(false)
      await checkNeedsRestart()

      setUnsaved(true)

      const restart = screen.getByTestId('settings-chat-http-restart')
      expect(restart).toBeDisabled()
      expect(screen.getByTestId('settings-chat-http-restart-save-first')).toHaveTextContent(
        'settingsAutomation.chatVerification.restartSaveFirst',
      )
      fireEvent.click(restart)
      expect(requestAppRestart).not.toHaveBeenCalled()
    })
  })
})
