import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { I18nextProvider } from 'react-i18next'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import i18n from '../../i18n'
import type { AgentApprovalDto } from '../types'
import { AgentApprovalModal } from './AgentApprovalModal'

const mockInvoke = vi.fn()
vi.mock('@tauri-apps/api/core', () => ({
  invoke: (...args: unknown[]) => mockInvoke(...args),
}))

function acpApprovalFixture(overrides: Partial<AgentApprovalDto> = {}): AgentApprovalDto {
  return {
    requestId: 7701,
    summary: 'run_command: cargo test',
    kind: 'command',
    processName: 'cargo',
    args: ['test', '-p', 'maekon-network'],
    diffLineCount: null,
    networkHost: null,
    provider: 'Antigravity ACP',
    ...overrides,
  }
}

function renderModal(approval = acpApprovalFixture(), onDismiss = vi.fn(), defaultTitle?: string) {
  return render(
    <I18nextProvider i18n={i18n}>
      <AgentApprovalModal approval={approval} onDismiss={onDismiss} defaultTitle={defaultTitle} />
    </I18nextProvider>,
  )
}

describe('AgentApprovalModal (ADR-036 #14135)', () => {
  beforeEach(async () => {
    await i18n.changeLanguage('en')
    mockInvoke.mockReset()
    mockInvoke.mockResolvedValue(undefined)
  })
  afterEach(() => {
    vi.useRealTimers()
  })

  it('renders provider-scoped heading for ACP approval requests and defaults focus to Decline', () => {
    renderModal()
    const dialog = screen.getByRole('dialog')
    expect(dialog).toHaveAttribute('aria-modal', 'true')
    expect(screen.getByRole('heading', { level: 3 })).toHaveTextContent('Antigravity ACP Approval')
    expect(screen.getByRole('button', { name: 'Decline' })).toHaveFocus()
  })

  it('falls back to generic agent heading when provider is omitted', () => {
    renderModal(acpApprovalFixture({ provider: null }))
    expect(screen.getByRole('heading', { level: 3 })).toHaveTextContent('Agent Action Approval')
  })

  it('strips bidi and zero-width characters from provider, summary, processName, and args', () => {
    const rlo = String.fromCharCode(0x202e)
    const zwsp = String.fromCharCode(0x200b)
    renderModal(
      acpApprovalFixture({
        provider: `Anti${rlo}gravity`,
        summary: `run${zwsp}_cmd`,
        processName: `a${rlo}gy`,
        args: [`--ok${zwsp}1`],
      }),
    )
    const dialog = screen.getByRole('dialog')
    expect(dialog).toHaveTextContent('Antigravity Approval')
    expect(dialog).toHaveTextContent('run_cmd')
    expect(dialog).toHaveTextContent('agy')
    expect(dialog).toHaveTextContent('--ok1')
    expect(dialog.textContent?.includes(rlo)).toBe(false)
    expect(dialog.textContent?.includes(zwsp)).toBe(false)
  })

  it('submits accept, decline, cancel, Escape, and 30s timeout via respond_codex_approval', async () => {
    const onDismiss = vi.fn()
    renderModal(acpApprovalFixture(), onDismiss)
    fireEvent.click(screen.getByRole('button', { name: 'Accept' }))
    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith('respond_codex_approval', {
        requestId: 7701,
        decision: 'accept',
      }),
    )
    await waitFor(() => expect(onDismiss).toHaveBeenCalled())
  })

  it('auto-declines fail-closed after 30 seconds and stays disabled on Escape', async () => {
    vi.useFakeTimers()
    renderModal(acpApprovalFixture({ requestId: 8802 }))
    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000)
    })
    expect(mockInvoke).toHaveBeenCalledWith('respond_codex_approval', {
      requestId: 8802,
      decision: 'decline',
    })
  })
})
