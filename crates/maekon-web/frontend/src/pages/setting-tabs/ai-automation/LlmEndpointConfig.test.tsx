import { fireEvent, screen } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { renderWithProviders } from '../../../__tests__/helpers/render-helpers'
import type { AppSettings, ProviderSurfaceSpec } from '../../../api/client'
import LlmEndpointConfig from './LlmEndpointConfig'
import type { EndpointConfigProps } from './types'

const discoverAcp = vi.hoisted(() => vi.fn())
vi.mock('../../../api/client', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../api/client')>()),
  discoverAcpSurface: discoverAcp,
}))

function makeAcpSurface(invocationMode = 'acp_stdio'): ProviderSurfaceSpec {
  return {
    surface_id: 'provider_surface.google.antigravity_acp',
    vendor_id: 'google',
    provider_type: 'Google',
    display_name: 'Antigravity CLI (ACP)',
    execution_kind: 'subprocess_cli',
    placement_kind: 'local_process',
    credential_kind: 'provider_cli_subscription',
    stability: 'experimental',
    supports: { llm: true, ocr: false, model_catalog: false, context_bridge: false },
    default_models: { llm_models: [], ocr_models: [] },
    known_models: [],
    subprocess_transport: {
      tool_id: 'antigravity_acp',
      executable_candidates: ['agy'],
      auth_probe_command: ['acp', '--stdio'],
      auth_probe_mode: 'acp_initialize',
      invocation_mode: invocationMode,
      model_flag: null,
      json_output_supported: true,
    },
    references: [],
  } as unknown as ProviderSurfaceSpec
}

function makeProps(
  overrides: Partial<EndpointConfigProps> = {},
  aiSession: { acp_mode?: string | null; acp_thought_level?: string | null } = {},
): EndpointConfigProps {
  const formData = {
    ai_provider: {
      llm_api: {
        model: '',
        timeout_secs: 30,
      },
    },
    ai_session: aiSession,
  } as unknown as AppSettings

  return {
    formData,
    endpointKind: 'llm_api',
    surface: makeAcpSurface(),
    usesNoAuth: true,
    supportsModelSelection: true,
    modelSupport: null,
    modelCatalogNotice: null,
    modelCompatibilityNotice: null,
    modelCatalogLoading: null,
    endpointProbeResult: null,
    endpointProbeLoading: false,
    onExternalApiChange: vi.fn(),
    onDiscoverModels: vi.fn(),
    getModelOptions: () => [],
    canDiscoverModels: () => false,
    showDirectApiFields: false,
    showManagedHttpFields: false,
    showSubprocessFields: true,
    ...overrides,
  }
}

describe('LlmEndpointConfig ACP discovery (ADR-036 #14135)', () => {
  beforeEach(() => discoverAcp.mockReset())

  it('shows ACP discovery controls for acp_stdio surfaces and populates model, mode, and thought_level', async () => {
    discoverAcp.mockResolvedValueOnce({
      surface_id: 'provider_surface.google.antigravity_acp',
      protocol_version: 1,
      agent_name: 'Antigravity ACP Server',
      agent_version: '1.5.23',
      supports_image_prompts: true,
      current_model_id: 'gemini-3-flash',
      available_models: [
        { model_id: 'gemini-3-flash', name: 'Gemini 3 Flash' },
        { model_id: 'claude-sonnet-4-6', name: 'Claude Sonnet 4.6' },
      ],
      current_mode_id: 'default',
      available_modes: [
        { id: 'default', name: 'Default' },
        { id: 'plan', name: 'Plan' },
      ],
      config_options: [
        {
          id: 'thought_level',
          name: 'Thinking Level',
          category: 'thought_level',
          current_value: 'high',
          options: [
            { value: 'low', name: 'Low' },
            { value: 'high', name: 'High' },
          ],
        },
      ],
    })

    const onExternalApiChange = vi.fn()
    const onAcpSessionOptionChange = vi.fn()
    renderWithProviders(<LlmEndpointConfig {...makeProps({ onExternalApiChange, onAcpSessionOptionChange })} />)

    fireEvent.click(screen.getByTestId('settings-acp-discover'))
    expect(await screen.findByTestId('settings-acp-agent-meta')).toHaveTextContent('Antigravity ACP Server')
    expect(discoverAcp).toHaveBeenCalledExactlyOnceWith({ surface_id: 'provider_surface.google.antigravity_acp' })
    expect(onExternalApiChange).toHaveBeenCalledWith('llm_api', 'model', 'gemini-3-flash')
    // #14325: with nothing saved yet, the form starts from what the CLI uses now.
    expect(onAcpSessionOptionChange.mock.calls).toEqual([
      ['acp_mode', 'default'],
      ['acp_thought_level', 'high'],
    ])

    fireEvent.change(screen.getByTestId('settings-acp-model'), { target: { value: 'claude-sonnet-4-6' } })
    expect(onExternalApiChange).toHaveBeenCalledWith('llm_api', 'model', 'claude-sonnet-4-6')
    fireEvent.change(screen.getByTestId('settings-acp-mode'), { target: { value: 'plan' } })
    fireEvent.change(screen.getByTestId('settings-acp-thought-level'), { target: { value: 'low' } })
    expect(onAcpSessionOptionChange).toHaveBeenCalledWith('acp_mode', 'plan')
    expect(onAcpSessionOptionChange).toHaveBeenCalledWith('acp_thought_level', 'low')
  })

  it('shows the saved mode and thinking level the CLI still offers and replaces one it dropped (#14325)', async () => {
    discoverAcp.mockResolvedValueOnce({
      surface_id: 'provider_surface.google.antigravity_acp',
      supports_image_prompts: false,
      available_models: [],
      current_mode_id: 'default',
      available_modes: [
        { id: 'default', name: 'Default' },
        { id: 'plan', name: 'Plan' },
      ],
      config_options: [
        {
          id: 'thought_level',
          name: 'Thinking Level',
          category: 'thought_level',
          current_value: 'high',
          options: [
            { value: 'low', name: 'Low' },
            { value: 'high', name: 'High' },
          ],
        },
      ],
    })
    const onAcpSessionOptionChange = vi.fn()
    renderWithProviders(
      <LlmEndpointConfig
        {...makeProps({ onAcpSessionOptionChange }, { acp_mode: 'plan', acp_thought_level: 'max' })}
      />,
    )

    fireEvent.click(screen.getByTestId('settings-acp-discover'))
    expect(await screen.findByTestId('settings-acp-mode')).toHaveValue('plan')
    expect(onAcpSessionOptionChange.mock.calls).toEqual([['acp_thought_level', 'high']])
  })

  it('hides ACP discovery controls for non-ACP subprocess surfaces', () => {
    renderWithProviders(<LlmEndpointConfig {...makeProps({ surface: makeAcpSurface('codex_app_server') })} />)
    expect(screen.queryByTestId('settings-acp-discover')).toBeNull()
  })

  it('surfaces an explicit error when ACP discovery fails', async () => {
    discoverAcp.mockRejectedValueOnce(new Error('agy not found'))
    renderWithProviders(<LlmEndpointConfig {...makeProps()} />)
    fireEvent.click(screen.getByTestId('settings-acp-discover'))
    expect(await screen.findByTestId('settings-acp-error')).toBeInTheDocument()
  })
})
