import { screen } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { renderWithProviders } from '../../__tests__/helpers/render-helpers'
import type { UpdateStatus } from '../../api/client'
import i18n from '../../i18n'
import GeneralTab from './GeneralTab'
import { makeDefaultFormData } from './stories-utils'

const mocks = vi.hoisted(() => ({ updateStatus: undefined as UpdateStatus | undefined }))

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn().mockResolvedValue(undefined) }))

vi.mock('../settings/SettingsFormContext', () => ({
  useSettingsFormContext: () => ({
    form: {
      testNotificationMutation: { isPending: false, mutate: vi.fn() },
      updateActionMutation: { isPending: false, mutate: vi.fn() },
    },
    data: { updateStatus: mocks.updateStatus },
  }),
  useLoadedFormData: () => makeDefaultFormData(),
}))

function status(enabled: boolean): UpdateStatus {
  return {
    enabled,
    auto_install: false,
    phase: 'Idle',
    pending: null,
    revision: 0,
    updated_at: new Date().toISOString(),
  } as UpdateStatus
}

const actions = () =>
  ['settings.updateCheckNow', 'settings.updateApproveNow', 'settings.updateDefer'].map((key) =>
    screen.getByRole('button', { name: i18n.t(key) }),
  )

describe('GeneralTab update status', () => {
  beforeEach(async () => {
    await i18n.changeLanguage('en')
  })

  it('says that updates are off and offers no action that can only fail', () => {
    mocks.updateStatus = status(false)

    renderWithProviders(<GeneralTab />)

    expect(screen.getByText(i18n.t('updates.turnedOff'))).toBeInTheDocument()
    expect(screen.queryByText(i18n.t('settings.updateStatusUnavailable'))).not.toBeInTheDocument()
    for (const button of actions()) expect(button).toBeDisabled()
  })

  it('reports a status that could not be read as a failure', () => {
    mocks.updateStatus = undefined

    renderWithProviders(<GeneralTab />)

    expect(screen.getByText(i18n.t('settings.updateStatusUnavailable'))).toBeInTheDocument()
    expect(screen.queryByText(i18n.t('updates.turnedOff'))).not.toBeInTheDocument()
    for (const button of actions()) expect(button).toBeEnabled()
  })
})
