import { act, fireEvent, screen, waitFor } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { renderWithProviders } from '../../__tests__/helpers/render-helpers'
import ProviderWizard, { applyProviderWizardSelection, type ProviderDef } from './ProviderWizard'

const discover = vi.hoisted(() => vi.fn())
vi.mock('../../api/client', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../api/client')>()),
  discoverProviderModels: discover,
}))

function openOpenAi() {
  const select = vi.fn()
  renderWithProviders(<ProviderWizard onSelect={select} />)
  fireEvent.click(screen.getByTestId('provider-wizard-option-openai'))
  const key = screen.getByTestId('provider-wizard-api-key')
  fireEvent.change(key, { target: { value: '  synthetic-a  ' } })
  return {
    select,
    key,
    save: screen.getByTestId('provider-wizard-save'),
    test: screen.getByTestId('provider-wizard-test'),
  }
}

beforeEach(() => discover.mockReset())

describe('ProviderWizard', () => {
  it('uses bundled provider icon URLs that are compatible with the desktop CSP', () => {
    const { container } = renderWithProviders(<ProviderWizard onSelect={vi.fn()} />)

    const icons = Array.from(container.querySelectorAll('img'))

    expect(icons).toHaveLength(6)
    for (const icon of icons) {
      expect(icon.getAttribute('src')).not.toMatch(/^data:/)
    }
  })

  it('hands over the chosen provider and the trimmed key only once a key is entered (#13734)', () => {
    const onSelect = vi.fn()
    renderWithProviders(<ProviderWizard onSelect={onSelect} />)

    fireEvent.click(screen.getByTestId('provider-wizard-option-anthropic'))
    expect(screen.getByTestId('provider-wizard-save')).toBeDisabled()
    fireEvent.change(screen.getByTestId('provider-wizard-api-key'), { target: { value: '  sk-ant-test  ' } })
    fireEvent.click(screen.getByTestId('provider-wizard-save'))

    expect(onSelect).toHaveBeenCalledTimes(1)
    expect(onSelect).toHaveBeenCalledWith(
      expect.objectContaining({ id: 'anthropic', surfaceId: 'provider_surface.anthropic.direct_api' }),
      'sk-ant-test',
    )
  })
  it('discovers the current account models on save and selects the newest general Sol by version', async () => {
    discover.mockResolvedValue({
      models: [
        'gpt-6-sol',
        'gpt-6.9-sol',
        'gpt-6.10-sol',
        'gpt-7-sol',
        'gpt-8-sol-2026-11-28',
        'gpt-9-sol-healthcare',
        'gpt-10-astra',
        'text-embedding-3-large',
      ],
      model_details: [{ id: 'gpt-7-sol', llm_support: 'unsupported' }],
    })
    const { select, save } = openOpenAi()
    expect(discover).not.toHaveBeenCalled()
    fireEvent.click(save)
    await waitFor(() => expect(select).toHaveBeenCalledTimes(1))
    expect(discover).toHaveBeenCalledExactlyOnceWith({
      provider_type: 'OpenAi',
      surface_id: 'provider_surface.openai.direct_api',
      endpoint: null,
      api_key: 'synthetic-a',
    })
    expect(select).toHaveBeenCalledWith(expect.objectContaining({ defaultModel: 'gpt-6.10-sol' }), 'synthetic-a')
  })

  it('re-reads the list on test and saves the model shown by the most recent successful lookup', async () => {
    discover.mockResolvedValueOnce({ models: ['gpt-5.4'] }).mockResolvedValueOnce({ models: ['gpt-6.3-sol'] })
    const { select, save, test } = openOpenAi()
    fireEvent.click(test)
    expect(await screen.findByDisplayValue('gpt-5.4')).toBeInTheDocument()
    fireEvent.click(test)
    expect(await screen.findByDisplayValue('gpt-6.3-sol')).toBeInTheDocument()
    fireEvent.click(save)
    expect(discover).toHaveBeenCalledTimes(2)
    expect(select).toHaveBeenCalledWith(expect.objectContaining({ defaultModel: 'gpt-6.3-sol' }), 'synthetic-a')
  })

  it('discards a late save from the old key and lets the new key discover its own model', async () => {
    let resolveOld!: (result: { models: string[] }) => void
    discover
      .mockReturnValueOnce(
        new Promise((resolve) => {
          resolveOld = resolve
        }),
      )
      .mockResolvedValueOnce({ models: ['gpt-6.1-sol'] })
    const { select, key, save } = openOpenAi()
    fireEvent.click(save)
    expect(save).toBeDisabled()
    fireEvent.change(key, { target: { value: 'synthetic-b' } })
    await act(async () => {
      resolveOld({ models: ['gpt-8-sol'] })
    })
    expect(select).not.toHaveBeenCalled()
    fireEvent.click(save)
    await waitFor(() =>
      expect(select).toHaveBeenCalledWith(expect.objectContaining({ defaultModel: 'gpt-6.1-sol' }), 'synthetic-b'),
    )
  })

  it('blocks an account with no eligible model and allows a new test after the account changes', async () => {
    discover.mockResolvedValueOnce({ models: ['gpt-7-sol-beta', 'text-embedding-3-large'] })
    const { select, save, test } = openOpenAi()
    fireEvent.click(save)
    await waitFor(() => expect(test).toBeEnabled())
    expect(save).toBeDisabled()
    expect(select).not.toHaveBeenCalled()
    discover.mockResolvedValueOnce({ models: ['gpt-6-sol'] })
    fireEvent.click(test)
    expect(await screen.findByDisplayValue('gpt-6-sol')).toBeInTheDocument()
    expect(save).toBeEnabled()
  })

  it('shows connection failure before allowing an explicit offline save with the bundled default', async () => {
    discover.mockRejectedValueOnce(new Error('offline'))
    const { select, save } = openOpenAi()
    fireEvent.click(save)
    await waitFor(() => expect(save).toBeEnabled())
    expect(select).not.toHaveBeenCalled()
    fireEvent.click(save)
    expect(discover).toHaveBeenCalledTimes(1)
    expect(select).toHaveBeenCalledWith(expect.objectContaining({ defaultModel: 'gpt-6.2-sol' }), 'synthetic-a')
  })
})

describe('applyProviderWizardSelection (#13734)', () => {
  function form() {
    return {
      handleAiProviderChange: vi.fn(),
      handleProviderSurfaceChange: vi.fn(),
      handleExternalApiChange: vi.fn(),
    }
  }

  function provider(overrides: Partial<ProviderDef> = {}): ProviderDef {
    return {
      id: 'example',
      name: 'Example',
      icon: '',
      tier: 'recommended',
      tierLabel: 'settings.ai.tierRecommended',
      apiKeyEnv: 'EXAMPLE_API_KEY',
      docsUrl: 'https://example.invalid/keys',
      placeholder: 'ex-...',
      surfaceId: 'provider_surface.example.direct_api',
      defaultModel: 'example-model',
      ...overrides,
    }
  }

  it('saves a hosted provider over the API-key path with its surface, key and default model', () => {
    const target = form()

    applyProviderWizardSelection(target, provider(), 'ex-key')

    expect(target.handleAiProviderChange.mock.calls).toEqual([
      ['access_mode', 'ProviderApiKey'],
      ['llm_provider', 'Remote'],
    ])
    expect(target.handleProviderSurfaceChange.mock.calls).toEqual([['llm_api', 'provider_surface.example.direct_api']])
    // The surface comes first: choosing it rewrites the endpoint and model, so the wizard's model lands after it.
    expect(target.handleExternalApiChange.mock.calls).toEqual([
      ['llm_api', 'api_key_masked', 'ex-key'],
      ['llm_api', 'model', 'example-model'],
    ])
  })

  it('keeps a local provider local and never writes an empty key', () => {
    const target = form()

    applyProviderWizardSelection(target, provider({ tier: 'local' }), '')

    expect(target.handleAiProviderChange).toHaveBeenCalledWith('llm_provider', 'Local')
    expect(target.handleExternalApiChange.mock.calls).toEqual([['llm_api', 'model', 'example-model']])
  })
})
