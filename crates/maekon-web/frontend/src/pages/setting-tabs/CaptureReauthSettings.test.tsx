/**
 * #14318: re-auth settings changes that weaken the gate.
 *
 * The backend refuses PIN changes, disabling and a longer idle timeout with
 * `auth.reauth_required` unless the user re-authenticated moments ago. These
 * tests pin the UI half: the refusal opens the re-auth dialog, a successful
 * re-authentication retries the same change exactly once, and cancelling
 * leaves the setting alone. Assertions use i18n keys (the mocked `t` returns
 * them), not locale copy.
 */

import { render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import type { ReauthStatus } from '../../api/reauth'
import CaptureReauthSettings from './CaptureReauthSettings'

const api = vi.hoisted(() => ({
  authenticateCaptureHistory: vi.fn(),
  clearCaptureReauthPin: vi.fn(),
  getCaptureReauthStatus: vi.fn(),
  registerCaptureReauthPin: vi.fn(),
  setCaptureReauthConfig: vi.fn(),
}))
const { addToast } = vi.hoisted(() => ({ addToast: vi.fn() }))

vi.mock('../../api/reauth', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../api/reauth')>()
  return { ...actual, ...api }
})

vi.mock('../../hooks/useToast', () => ({ addToast }))

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string, options?: { kind?: string }) => (options?.kind ? `${key}:${options.kind}` : key),
  }),
}))

const pinStatus: ReauthStatus = {
  enabled: true,
  idle_timeout_secs: 300,
  authenticated: false,
  biometric_available: false,
  biometric_kind: null,
  pin_enrolled: true,
}

const reauthRequired = { code: 'auth.reauth_required', message: 're-authenticate first' }

async function confirmWithPin(user: ReturnType<typeof userEvent.setup>) {
  const dialog = await screen.findByRole('dialog', { name: 'reauth.settings.confirmTitle' })
  expect(dialog).toHaveTextContent('reauth.settings.confirmDescription')
  await user.type(screen.getByLabelText('reauth.pinLabel'), '2468')
  await user.click(screen.getByRole('button', { name: 'reauth.unlock' }))
}

describe('CaptureReauthSettings step-up', () => {
  beforeEach(() => {
    for (const fn of Object.values(api)) fn.mockReset()
    addToast.mockReset()
    api.getCaptureReauthStatus.mockResolvedValue(pinStatus)
    api.authenticateCaptureHistory.mockResolvedValue({ outcome: 'authenticated' })
  })

  it('re-authenticates and retries a refused PIN removal once', async () => {
    const user = userEvent.setup()
    api.clearCaptureReauthPin.mockRejectedValueOnce(reauthRequired).mockResolvedValueOnce(undefined)
    render(<CaptureReauthSettings />)

    await user.click(await screen.findByRole('button', { name: 'reauth.settings.removePin' }))
    await confirmWithPin(user)

    await waitFor(() => expect(api.clearCaptureReauthPin).toHaveBeenCalledTimes(2))
    expect(api.authenticateCaptureHistory).toHaveBeenCalledWith({ method: 'pin', pin: '2468' })
    expect(addToast).toHaveBeenCalledWith('success', 'reauth.settings.pinRemoved')
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
  })

  it('cancelling the confirmation keeps the setting and does not retry', async () => {
    const user = userEvent.setup()
    api.setCaptureReauthConfig.mockRejectedValue(reauthRequired)
    render(<CaptureReauthSettings />)

    await user.click(await screen.findByRole('switch', { name: /reauth\.settings\.enableLabel/ }))
    await screen.findByRole('dialog', { name: 'reauth.settings.confirmTitle' })
    await user.click(screen.getByRole('button', { name: 'reauth.cancel' }))

    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
    expect(api.setCaptureReauthConfig).toHaveBeenCalledOnce()
    expect(api.setCaptureReauthConfig).toHaveBeenCalledWith(false, 300)
    expect(addToast).not.toHaveBeenCalled()
    expect(screen.getByRole('switch', { name: /reauth\.settings\.enableLabel/ })).toHaveAttribute(
      'aria-checked',
      'true',
    )
  })

  it('reports a second refusal instead of asking again', async () => {
    const user = userEvent.setup()
    api.registerCaptureReauthPin.mockRejectedValue(reauthRequired)
    render(<CaptureReauthSettings />)

    await user.click(await screen.findByRole('button', { name: 'reauth.settings.changePin' }))
    await user.type(screen.getByLabelText('reauth.settings.pinNewLabel'), '1357')
    await user.type(screen.getByLabelText('reauth.settings.pinConfirmLabel'), '1357')
    await user.click(screen.getByRole('button', { name: 'reauth.settings.save' }))
    await confirmWithPin(user)

    expect(await screen.findByText('reauth.errors.failed')).toBeInTheDocument()
    expect(api.registerCaptureReauthPin).toHaveBeenCalledTimes(2)
    expect(api.registerCaptureReauthPin).toHaveBeenLastCalledWith('1357')
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
  })

  it('shows other failures without opening the dialog', async () => {
    const user = userEvent.setup()
    api.setCaptureReauthConfig.mockRejectedValue({ code: 'config.invalid', message: 'disk full' })
    render(<CaptureReauthSettings />)

    await user.click(await screen.findByRole('switch', { name: /reauth\.settings\.enableLabel/ }))

    await waitFor(() => expect(addToast).toHaveBeenCalledWith('error', 'reauth.settings.saveFailed'))
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
  })

  it('asks the OS biometric prompt with the settings reason', async () => {
    const user = userEvent.setup()
    api.getCaptureReauthStatus.mockResolvedValue({
      ...pinStatus,
      biometric_available: true,
      biometric_kind: 'Touch ID',
    })
    api.setCaptureReauthConfig.mockRejectedValueOnce(reauthRequired).mockResolvedValueOnce(undefined)
    render(<CaptureReauthSettings />)

    await user.click(await screen.findByRole('switch', { name: /reauth\.settings\.enableLabel/ }))
    await screen.findByRole('dialog', { name: 'reauth.settings.confirmTitle' })
    await user.click(screen.getByRole('button', { name: 'reauth.useBiometric:Touch ID' }))

    await waitFor(() => expect(api.setCaptureReauthConfig).toHaveBeenCalledTimes(2))
    expect(api.authenticateCaptureHistory).toHaveBeenCalledWith({
      method: 'biometric',
      reason: 'reauth.settings.confirmReason',
    })
  })

  it('saves the idle timeout when editing ends, not on every keystroke', async () => {
    const user = userEvent.setup()
    api.setCaptureReauthConfig.mockResolvedValue(undefined)
    render(<CaptureReauthSettings />)

    const idle = await screen.findByLabelText('reauth.settings.idleLabel')
    await user.clear(idle)
    await user.type(idle, '15')
    expect(api.setCaptureReauthConfig).not.toHaveBeenCalled()

    await user.tab()
    await waitFor(() => expect(api.setCaptureReauthConfig).toHaveBeenCalledOnce())
    expect(api.setCaptureReauthConfig).toHaveBeenCalledWith(true, 900)
  })
})
