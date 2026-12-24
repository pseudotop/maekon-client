import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter } from 'react-router-dom'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiClientError } from '../api/client'
import type { ReauthStatus } from '../api/reauth'
import {
  CaptureReauthControls,
  CaptureReauthDialog,
  CaptureReauthGate,
  useCaptureReauthRecovery,
} from './CaptureReauthGate'

const { authenticateCaptureHistory, getCaptureReauthStatus, lockCaptureReauth } = vi.hoisted(() => ({
  authenticateCaptureHistory: vi.fn(),
  getCaptureReauthStatus: vi.fn(),
  lockCaptureReauth: vi.fn(),
}))

vi.mock('../api/reauth', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../api/reauth')>()
  return { ...actual, authenticateCaptureHistory, getCaptureReauthStatus, lockCaptureReauth }
})

// Renders `key:value` so tests can see which interpolation values were used.
vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string, options?: Record<string, unknown>) =>
      options ? `${key}:${Object.values(options).join(',')}` : key,
  }),
}))

const pinOnlyStatus: ReauthStatus = {
  enabled: true,
  idle_timeout_secs: 300,
  authenticated: false,
  biometric_available: false,
  biometric_kind: null,
  pin_enrolled: true,
}

const authenticatedStatus: ReauthStatus = {
  ...pinOnlyStatus,
  authenticated: true,
}

function RecoveryProbe({ retry }: { retry: () => Promise<void> }) {
  const { requestCaptureReauth } = useCaptureReauthRecovery()

  return (
    <button
      type="button"
      onClick={() => {
        void requestCaptureReauth(new ApiClientError('auth.reauth_required', 'Re-authentication required', 403), retry)
      }}
    >
      protected action
    </button>
  )
}

describe('CaptureReauthControls', () => {
  beforeEach(() => {
    authenticateCaptureHistory.mockReset()
    getCaptureReauthStatus.mockReset()
  })

  it('authenticates a PIN-only platform and resumes the protected action', async () => {
    const user = userEvent.setup()
    const onAuthenticated = vi.fn()
    authenticateCaptureHistory.mockResolvedValue({ outcome: 'authenticated' })

    render(
      <CaptureReauthControls
        status={pinOnlyStatus}
        onAuthenticated={onAuthenticated}
        onCancel={vi.fn()}
        onGoToSettings={vi.fn()}
      />,
    )

    await user.type(screen.getByLabelText('reauth.pinLabel'), '2468')
    await user.click(screen.getByRole('button', { name: 'reauth.unlock' }))

    await waitFor(() => {
      expect(authenticateCaptureHistory).toHaveBeenCalledWith({ method: 'pin', pin: '2468' })
      expect(onAuthenticated).toHaveBeenCalledOnce()
    })
  })

  it('falls back to the enrolled app PIN when biometrics are unsupported', async () => {
    const user = userEvent.setup()
    authenticateCaptureHistory.mockResolvedValue({ outcome: 'unsupported' })

    render(
      <CaptureReauthControls
        status={{
          ...pinOnlyStatus,
          biometric_available: true,
          biometric_kind: 'Windows Hello',
        }}
        onAuthenticated={vi.fn()}
        onCancel={vi.fn()}
        onGoToSettings={vi.fn()}
      />,
    )

    await user.click(screen.getByRole('button', { name: 'reauth.useBiometric:Windows Hello' }))

    expect(await screen.findByLabelText('reauth.pinLabel')).toBeInTheDocument()
    expect(screen.getByRole('alert')).toHaveTextContent('reauth.errors.biometricUnavailable')
  })

  it('renders action-scoped re-authentication in an accessible dialog', async () => {
    const user = userEvent.setup()
    const onClose = vi.fn()

    render(
      <CaptureReauthDialog
        status={pinOnlyStatus}
        onAuthenticated={vi.fn()}
        onClose={onClose}
        onGoToSettings={vi.fn()}
      />,
    )

    expect(screen.getByRole('dialog', { name: 'reauth.title' })).toBeInTheDocument()
    expect(screen.getByLabelText('reauth.pinLabel')).toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: 'reauth.cancel' }))
    expect(onClose).toHaveBeenCalledOnce()
  })

  it('uses the caller copy and biometric reason for a non-viewing purpose (#14318)', async () => {
    const user = userEvent.setup()
    authenticateCaptureHistory.mockResolvedValue({ outcome: 'authenticated' })

    render(
      <CaptureReauthDialog
        status={{ ...pinOnlyStatus, biometric_available: true, biometric_kind: 'Touch ID' }}
        onAuthenticated={vi.fn()}
        onClose={vi.fn()}
        onGoToSettings={vi.fn()}
        title="custom.title"
        description="custom.description"
        reason="custom.reason"
      />,
    )

    expect(screen.getByRole('dialog', { name: 'custom.title' })).toHaveTextContent('custom.description')
    await user.click(screen.getByRole('button', { name: 'reauth.useBiometric:Touch ID' }))
    await waitFor(() =>
      expect(authenticateCaptureHistory).toHaveBeenCalledWith({ method: 'biometric', reason: 'custom.reason' }),
    )
  })

  it('prompts and retries when an already-mounted mutation reports idle re-auth expiry', async () => {
    const user = userEvent.setup()
    const retry = vi.fn(async () => {})
    getCaptureReauthStatus.mockResolvedValueOnce(authenticatedStatus).mockResolvedValueOnce(pinOnlyStatus)
    authenticateCaptureHistory.mockResolvedValue({ outcome: 'authenticated' })

    render(
      <MemoryRouter>
        <CaptureReauthGate>
          <RecoveryProbe retry={retry} />
        </CaptureReauthGate>
      </MemoryRouter>,
    )

    await user.click(await screen.findByRole('button', { name: 'protected action' }))
    expect(await screen.findByRole('dialog', { name: 'reauth.title' })).toBeInTheDocument()

    await user.type(screen.getByLabelText('reauth.pinLabel'), '2468')
    await user.click(screen.getByRole('button', { name: 'reauth.unlock' }))

    await waitFor(() => expect(retry).toHaveBeenCalledOnce())
    expect(screen.queryByRole('dialog', { name: 'reauth.title' })).not.toBeInTheDocument()
  })

  it('says the PIN is wrong instead of showing the backend detail', async () => {
    const user = userEvent.setup()
    authenticateCaptureHistory.mockResolvedValue({ outcome: 'failed', detail: 'incorrect PIN' })

    render(
      <CaptureReauthControls
        status={pinOnlyStatus}
        onAuthenticated={vi.fn()}
        onCancel={vi.fn()}
        onGoToSettings={vi.fn()}
      />,
    )

    await user.type(screen.getByLabelText('reauth.pinLabel'), '0000')
    await user.click(screen.getByRole('button', { name: 'reauth.unlock' }))

    expect(await screen.findByRole('alert')).toHaveTextContent('reauth.errors.wrongPin')
  })

  it('keeps the OS reason for a failed biometric check', async () => {
    const user = userEvent.setup()
    authenticateCaptureHistory.mockResolvedValue({ outcome: 'failed', detail: 'Touch ID is locked' })

    render(
      <CaptureReauthControls
        status={{ ...pinOnlyStatus, biometric_available: true, biometric_kind: 'Touch ID' }}
        onAuthenticated={vi.fn()}
        onCancel={vi.fn()}
        onGoToSettings={vi.fn()}
      />,
    )

    await user.click(screen.getByRole('button', { name: 'reauth.useBiometric:Touch ID' }))

    expect(await screen.findByRole('alert')).toHaveTextContent('Touch ID is locked')
  })

  it.each([
    [30, 'reauth.errors.pinLockedSeconds:30'],
    [90, 'reauth.errors.pinLockedMinutes:2'],
    [3600, 'reauth.errors.pinLockedMinutes:60'],
  ])('reports a %i second PIN wait as %s', async (seconds, message) => {
    const user = userEvent.setup()
    authenticateCaptureHistory.mockResolvedValue({ outcome: 'locked_out', detail: seconds })

    render(
      <CaptureReauthControls
        status={pinOnlyStatus}
        onAuthenticated={vi.fn()}
        onCancel={vi.fn()}
        onGoToSettings={vi.fn()}
      />,
    )

    await user.type(screen.getByLabelText('reauth.pinLabel'), '0000')
    await user.click(screen.getByRole('button', { name: 'reauth.unlock' }))

    expect(await screen.findByRole('alert')).toHaveTextContent(message)
  })
})

describe('CaptureReauthControls during a PIN wait', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    authenticateCaptureHistory.mockReset()
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  it('refuses PIN entry until the wait ends', async () => {
    authenticateCaptureHistory.mockResolvedValue({ outcome: 'locked_out', detail: 30 })

    render(
      <CaptureReauthControls
        status={pinOnlyStatus}
        onAuthenticated={vi.fn()}
        onCancel={vi.fn()}
        onGoToSettings={vi.fn()}
      />,
    )

    const pin = screen.getByLabelText('reauth.pinLabel')
    const unlock = () => screen.getByRole('button', { name: 'reauth.unlock' })
    fireEvent.change(pin, { target: { value: '0000' } })
    fireEvent.click(unlock())
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0)
    })
    expect(screen.getByRole('alert')).toHaveTextContent('reauth.errors.pinLockedSeconds:30')

    fireEvent.change(pin, { target: { value: '2468' } })
    expect(unlock()).toBeDisabled()
    await act(async () => {
      await vi.advanceTimersByTimeAsync(29_000)
    })
    expect(unlock()).toBeDisabled()

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1_000)
    })
    expect(unlock()).toBeEnabled()
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
    expect(authenticateCaptureHistory).toHaveBeenCalledOnce()
  })
})

describe('CaptureReauthGate session', () => {
  let hidden = false

  beforeEach(() => {
    hidden = false
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => hidden })
    getCaptureReauthStatus.mockReset()
    lockCaptureReauth.mockReset()
  })

  afterEach(() => {
    vi.useRealTimers()
    Reflect.deleteProperty(document, 'hidden')
  })

  function renderGate() {
    return render(
      <MemoryRouter>
        <CaptureReauthGate>
          <div data-testid="history-child">history</div>
        </CaptureReauthGate>
      </MemoryRouter>,
    )
  }

  function setHidden(next: boolean) {
    hidden = next
    document.dispatchEvent(new Event('visibilitychange'))
  }

  it('keeps the session while the app is hidden and re-checks it on return', async () => {
    getCaptureReauthStatus.mockResolvedValue({ ...authenticatedStatus, expires_in_secs: 240 })
    renderGate()
    expect(await screen.findByTestId('history-child')).toBeInTheDocument()

    act(() => setHidden(true))
    expect(lockCaptureReauth).not.toHaveBeenCalled()
    expect(getCaptureReauthStatus).toHaveBeenCalledOnce()

    getCaptureReauthStatus.mockResolvedValue({ ...pinOnlyStatus, expires_in_secs: null })
    act(() => setHidden(false))

    expect(await screen.findByTestId('reauth-vault-card')).toBeInTheDocument()
    expect(screen.queryByTestId('history-child')).not.toBeInTheDocument()
    expect(getCaptureReauthStatus).toHaveBeenCalledTimes(2)
    expect(lockCaptureReauth).not.toHaveBeenCalled()
  })

  it('locks the page when the session runs out while it is shown', async () => {
    vi.useFakeTimers()
    getCaptureReauthStatus
      .mockResolvedValueOnce({ ...authenticatedStatus, expires_in_secs: 5 })
      .mockResolvedValue({ ...pinOnlyStatus, expires_in_secs: null })
    renderGate()
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0)
    })
    expect(screen.getByTestId('history-child')).toBeInTheDocument()

    await act(async () => {
      await vi.advanceTimersByTimeAsync(5_900)
    })
    expect(getCaptureReauthStatus).toHaveBeenCalledOnce()
    expect(screen.getByTestId('history-child')).toBeInTheDocument()

    await act(async () => {
      await vi.advanceTimersByTimeAsync(100)
    })
    expect(getCaptureReauthStatus).toHaveBeenCalledTimes(2)
    expect(screen.getByTestId('reauth-vault-card')).toBeInTheDocument()
    expect(screen.queryByTestId('history-child')).not.toBeInTheDocument()
  })

  it.each([
    [300, 'reauth.unlockedStatus:5'],
    [90, 'reauth.unlockedStatus:2'],
    [15, 'reauth.unlockedStatus:1'],
  ])('tells how soon a page unlocked for %i seconds locks itself', async (idleTimeoutSecs, label) => {
    getCaptureReauthStatus.mockResolvedValue({
      ...authenticatedStatus,
      idle_timeout_secs: idleTimeoutSecs,
      expires_in_secs: idleTimeoutSecs,
    })
    renderGate()

    expect(await screen.findByTestId('reauth-unlocked-strip')).toHaveTextContent(label)
  })
})
