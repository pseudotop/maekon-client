import anthropicIcon from '@lobehub/icons-static-svg/icons/anthropic.svg?url'
import copilotIcon from '@lobehub/icons-static-svg/icons/copilot-color.svg?url'
import deepseekIcon from '@lobehub/icons-static-svg/icons/deepseek-color.svg?url'
import googleIcon from '@lobehub/icons-static-svg/icons/google-brand-color.svg?url'
import groqIcon from '@lobehub/icons-static-svg/icons/groq.svg?url'
import mistralIcon from '@lobehub/icons-static-svg/icons/mistral-color.svg?url'
import nvidiaIcon from '@lobehub/icons-static-svg/icons/nvidia-color.svg?url'
import ollamaIcon from '@lobehub/icons-static-svg/icons/ollama.svg?url'
import openaiIcon from '@lobehub/icons-static-svg/icons/openai.svg?url'
import openrouterIcon from '@lobehub/icons-static-svg/icons/openrouter.svg?url'
import xaiIcon from '@lobehub/icons-static-svg/icons/xai.svg?url'
import { useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { ApiClientError, discoverAcpSurface, discoverProviderModels } from '../../api/client'
import type { AcpSurfaceDiscoveryResponse, ProviderModelsResponse } from '../../api/contracts'
import { DEFAULT_PROVIDER_SURFACE_CATALOG } from '../../api/defaultProviderSurfaceCatalog'
import { Badge, Button, Card, Input, Select } from '../../components/ui'
import { providerSurfaceById, resolveProviderTypeForSurface } from '../../features/providerSurfaces'
import { colors, motion, radius, typography } from '../../styles/tokens'
import type { BadgeColor } from '../../styles/variants'
import { cn } from '../../utils/cn'
import type { SettingsFormResult } from '../hooks/useSettingsForm'

interface ProviderDef {
  id: string
  name: string
  icon: string
  tier: 'recommended' | 'free' | 'local' | 'cloud' | 'oauth' | 'cli'
  comingSoon?: boolean
  tierLabel: string
  apiKeyEnv: string
  docsUrl: string
  placeholder: string
  surfaceId: string
  defaultModel: string
}

const OPENAI_DIRECT = 'provider_surface.openai.direct_api'
const ANTIGRAVITY_ACP = 'provider_surface.google.antigravity_acp'
const openAiDefaults =
  providerSurfaceById(DEFAULT_PROVIDER_SURFACE_CATALOG, OPENAI_DIRECT)?.default_models.llm_models ?? []

/** Discovered models that can chat, without the ones a provider marks unsupported (embeddings and the like). */
function chatModels({ models, model_details }: ProviderModelsResponse): string[] {
  const unsupported = new Set(
    model_details?.filter((model) => model.llm_support === 'unsupported').map((model) => model.id),
  )
  return models.filter((model) => !unsupported.has(model))
}

function preferredOpenAiModel(response: ProviderModelsResponse): string | undefined {
  const available = chatModels(response)
  const generalSol = available.filter((model) => /^gpt-\d+(?:\.\d+){0,2}-sol$/.test(model))
  return (
    generalSol.sort((a, b) => b.localeCompare(a, 'en', { numeric: true }))[0] ??
    openAiDefaults.find((model) => available.includes(model))
  )
}

type ModelProbe = { status: 'idle' | 'testing' | 'error' | 'unavailable' } | { status: 'success'; model: string }

/** #14325: the models installed in the local Ollama, looked up when Ollama is chosen. */
type LocalModels = { status: 'idle' | 'loading' | 'error' } | { status: 'success'; models: string[] }

type AcpDiscoveryState =
  | { status: 'idle' | 'discovering' | 'error' | 'auth_required' }
  | { status: 'success'; data: AcpSurfaceDiscoveryResponse }

function extractAcpThoughtOption(data: AcpSurfaceDiscoveryResponse) {
  return data.config_options.find((opt) => opt.id === 'thought_level' || opt.category === 'thought_level')
}

function extractAcpModelOptions(data: AcpSurfaceDiscoveryResponse) {
  if (data.available_models.length > 0) {
    return data.available_models
  }
  const modelConfig = data.config_options.find((opt) => opt.id === 'model' || opt.category === 'model')
  return modelConfig ? modelConfig.options.map((opt) => ({ model_id: opt.value, name: opt.name })) : []
}

function extractAcpModeOptions(data: AcpSurfaceDiscoveryResponse) {
  if (data.available_modes.length > 0) {
    return data.available_modes
  }
  const modeConfig = data.config_options.find((opt) => opt.id === 'mode' || opt.category === 'mode')
  return modeConfig
    ? modeConfig.options.map((opt) => ({ id: opt.value, name: opt.name, description: opt.description }))
    : []
}

const PROVIDERS: ProviderDef[] = [
  {
    id: 'anthropic',
    name: 'Claude (Anthropic)',
    icon: anthropicIcon,
    tier: 'recommended',
    tierLabel: 'settings.ai.tierRecommended',
    apiKeyEnv: 'ANTHROPIC_API_KEY',
    docsUrl: 'https://console.anthropic.com/settings/keys',
    placeholder: 'sk-ant-...',
    surfaceId: 'provider_surface.anthropic.direct_api',
    defaultModel: 'claude-sonnet-5',
  },
  {
    id: 'openai',
    name: 'GPT (OpenAI)',
    icon: openaiIcon,
    tier: 'recommended',
    tierLabel: 'settings.ai.tierRecommended',
    apiKeyEnv: 'OPENAI_API_KEY',
    docsUrl: 'https://platform.openai.com/api-keys',
    placeholder: 'sk-...',
    surfaceId: OPENAI_DIRECT,
    defaultModel: openAiDefaults[0] ?? '',
  },
  {
    id: 'groq',
    name: 'Groq',
    icon: groqIcon,
    tier: 'free',
    tierLabel: 'settings.ai.tierFree',
    apiKeyEnv: 'GROQ_API_KEY',
    docsUrl: 'https://console.groq.com/keys',
    placeholder: 'gsk_...',
    surfaceId: 'provider_surface.groq.direct_api',
    defaultModel: 'llama-3.3-70b-versatile',
  },
  {
    id: 'ollama',
    name: 'Ollama',
    icon: ollamaIcon,
    tier: 'local',
    tierLabel: 'settings.ai.tierLocal',
    apiKeyEnv: '',
    docsUrl: 'https://ollama.com/download',
    placeholder: '',
    surfaceId: 'provider_surface.ollama.local_http',
    defaultModel: 'qwen3:8b',
  },
  {
    id: 'google',
    name: 'Gemini (Google)',
    icon: googleIcon,
    tier: 'cloud',
    tierLabel: 'settings.ai.tierCloud',
    apiKeyEnv: 'GOOGLE_API_KEY',
    docsUrl: 'https://aistudio.google.com/apikey',
    placeholder: 'AIza...',
    surfaceId: 'provider_surface.google.direct_api',
    defaultModel: 'gemini-2.5-flash',
  },
  {
    id: 'antigravity',
    name: 'Antigravity CLI (Google)',
    icon: googleIcon,
    tier: 'cli',
    tierLabel: 'settings.ai.tierCli',
    apiKeyEnv: '',
    docsUrl: 'https://antigravity.google/',
    placeholder: '',
    surfaceId: ANTIGRAVITY_ACP,
    defaultModel: '',
  },
  {
    id: 'deepseek',
    name: 'DeepSeek',
    icon: deepseekIcon,
    tier: 'cloud',
    tierLabel: 'settings.ai.tierCloud',
    apiKeyEnv: 'DEEPSEEK_API_KEY',
    docsUrl: 'https://platform.deepseek.com/api_keys',
    placeholder: 'sk-...',
    surfaceId: 'provider_surface.deepseek.direct_api',
    defaultModel: 'deepseek-chat',
  },
  {
    id: 'mistral',
    name: 'Mistral AI',
    icon: mistralIcon,
    tier: 'cloud',
    tierLabel: 'settings.ai.tierCloud',
    apiKeyEnv: 'MISTRAL_API_KEY',
    docsUrl: 'https://console.mistral.ai/api-keys',
    placeholder: '',
    surfaceId: 'provider_surface.mistral.direct_api',
    defaultModel: 'mistral-large-latest',
  },
  {
    id: 'xai',
    name: 'xAI (Grok)',
    icon: xaiIcon,
    tier: 'cloud',
    tierLabel: 'settings.ai.tierCloud',
    apiKeyEnv: 'XAI_API_KEY',
    docsUrl: 'https://console.x.ai/',
    placeholder: 'xai-...',
    surfaceId: 'provider_surface.xai.direct_api',
    defaultModel: 'grok-3',
  },
  {
    id: 'copilot',
    name: 'GitHub Copilot',
    icon: copilotIcon,
    tier: 'oauth',
    tierLabel: 'settings.ai.tierOauth',
    apiKeyEnv: '',
    docsUrl: 'https://github.com/settings/copilot',
    placeholder: '',
    surfaceId: 'provider_surface.copilot.managed_oauth',
    defaultModel: 'gpt-5.4',
    comingSoon: true,
  },
  // Amazon Bedrock removed per ADR-019 — AWS SigV4 unimplemented; re-introduction
  // requires the 8-step checklist in docs/architecture/ADR-019-error-code-infrastructure.md §5.
  {
    id: 'openrouter',
    name: 'OpenRouter',
    icon: openrouterIcon,
    tier: 'cloud',
    tierLabel: 'settings.ai.tierAggregator',
    apiKeyEnv: 'OPENROUTER_API_KEY',
    docsUrl: 'https://openrouter.ai/settings/keys',
    placeholder: 'sk-or-...',
    surfaceId: 'provider_surface.openrouter.direct_api',
    defaultModel: 'anthropic/claude-sonnet-4',
  },
  {
    id: 'nvidia',
    name: 'NVIDIA NIM',
    icon: nvidiaIcon,
    tier: 'cloud',
    tierLabel: 'settings.ai.tierCloud',
    apiKeyEnv: 'NVIDIA_API_KEY',
    docsUrl: 'https://build.nvidia.com/',
    placeholder: 'nvapi-...',
    surfaceId: 'provider_surface.nvidia.direct_api',
    defaultModel: 'nvidia/nemotron-3-super-120b',
  },
]

const TIER_BADGE_COLOR: Record<string, BadgeColor> = {
  recommended: 'success',
  free: 'info',
  local: 'primary',
  cloud: 'info',
  oauth: 'warning',
  cli: 'primary',
}

function ProviderIcon({ icon, size = 28 }: { icon: string; size?: number }) {
  return <img src={icon} alt="" width={size} height={size} className="shrink-0" loading="lazy" />
}

type ProviderSelectionForm = Pick<
  SettingsFormResult,
  'handleAiProviderChange' | 'handleProviderSurfaceChange' | 'handleExternalApiChange' | 'handleAcpSessionOptionChange'
>

/** #14325: the CLI options chosen next to a CLI provider; null leaves the CLI's own default. */
export interface ProviderWizardCliOptions {
  mode: string | null
  thoughtLevel: string | null
}

/**
 * Maps a wizard choice onto the settings form. Settings and onboarding (#13734)
 * share this so a provider picked in either place is saved the same way.
 */
export function applyProviderWizardSelection(
  form: ProviderSelectionForm,
  provider: ProviderDef,
  apiKey: string,
  cliOptions?: ProviderWizardCliOptions,
) {
  if (provider.tier === 'cli') {
    form.handleAiProviderChange('access_mode', 'ProviderSubscriptionCli')
    form.handleAiProviderChange('llm_provider', 'Remote')
    form.handleProviderSurfaceChange('llm_api', provider.surfaceId)
    if (provider.defaultModel) {
      form.handleExternalApiChange('llm_api', 'model', provider.defaultModel)
    }
    if (cliOptions) {
      form.handleAcpSessionOptionChange('acp_mode', cliOptions.mode)
      form.handleAcpSessionOptionChange('acp_thought_level', cliOptions.thoughtLevel)
    }
    return
  }
  form.handleAiProviderChange('access_mode', 'ProviderApiKey')
  form.handleAiProviderChange('llm_provider', provider.tier === 'local' ? 'Local' : 'Remote')
  form.handleProviderSurfaceChange('llm_api', provider.surfaceId)
  if (apiKey) {
    form.handleExternalApiChange('llm_api', 'api_key_masked', apiKey)
  }
  form.handleExternalApiChange('llm_api', 'model', provider.defaultModel)
}

interface ProviderWizardProps {
  onSelect: (provider: ProviderDef, apiKey: string, cliOptions?: ProviderWizardCliOptions) => void
  className?: string
}

export default function ProviderWizard({ onSelect, className }: ProviderWizardProps) {
  const { t } = useTranslation()
  const [selected, setSelected] = useState<ProviderDef | null>(null)
  const [apiKey, setApiKey] = useState('')
  const [probe, setProbe] = useState<ModelProbe>({ status: 'idle' })
  const [acpState, setAcpState] = useState<AcpDiscoveryState>({ status: 'idle' })
  const [acpModel, setAcpModel] = useState('')
  const [acpMode, setAcpMode] = useState('')
  const [acpThoughtLevel, setAcpThoughtLevel] = useState('')
  const [localModels, setLocalModels] = useState<LocalModels>({ status: 'idle' })
  const [localModel, setLocalModel] = useState('')
  const generation = useRef(0)
  const [showAll, setShowAll] = useState(false)

  useEffect(
    () => () => {
      generation.current += 1
    },
    [],
  )

  const visibleProviders = showAll ? PROVIDERS : PROVIDERS.slice(0, 6)

  function resetProbe() {
    generation.current += 1
    setProbe({ status: 'idle' })
    setAcpState({ status: 'idle' })
    setAcpModel('')
    setAcpMode('')
    setAcpThoughtLevel('')
    setLocalModels({ status: 'idle' })
  }

  function choose(provider: ProviderDef) {
    setSelected(provider)
    if (provider.tier === 'local') {
      setLocalModel(provider.defaultModel)
      void findLocalModels(provider)
    }
  }

  // #14325: list what Ollama has installed so the model is picked, not typed blind.
  async function findLocalModels(provider: ProviderDef) {
    const current = ++generation.current
    setLocalModels({ status: 'loading' })
    try {
      const response = await discoverProviderModels({
        provider_type: resolveProviderTypeForSurface(DEFAULT_PROVIDER_SURFACE_CATALOG, provider.surfaceId),
        surface_id: provider.surfaceId,
        endpoint: null,
        api_key: '',
      })
      if (generation.current !== current) return
      const models = chatModels(response)
      setLocalModels({ status: 'success', models })
      setLocalModel((chosen) => (models.includes(chosen) ? chosen : (models[0] ?? chosen)))
    } catch {
      if (generation.current !== current) return
      setLocalModels({ status: 'error' })
    }
  }

  async function discoverAcpOptions(provider: ProviderDef) {
    const current = ++generation.current
    setAcpState({ status: 'discovering' })
    try {
      const data = await discoverAcpSurface({ surface_id: provider.surfaceId })
      if (generation.current !== current) return
      const models = extractAcpModelOptions(data)
      const modes = extractAcpModeOptions(data)
      const thoughtOption = extractAcpThoughtOption(data)
      setAcpState({ status: 'success', data })
      setAcpModel(data.current_model_id ?? models[0]?.model_id ?? '')
      setAcpMode(data.current_mode_id ?? modes[0]?.id ?? '')
      setAcpThoughtLevel(thoughtOption?.current_value ?? thoughtOption?.options[0]?.value ?? '')
    } catch (error) {
      if (generation.current !== current) return
      const isAuth = error instanceof ApiClientError && error.status === 401
      setAcpState({ status: isAuth ? 'auth_required' : 'error' })
    }
  }

  async function testProvider(provider: ProviderDef) {
    const current = ++generation.current
    setProbe({ status: 'testing' })
    let result: ModelProbe
    try {
      const response = await discoverProviderModels({
        provider_type: resolveProviderTypeForSurface(DEFAULT_PROVIDER_SURFACE_CATALOG, provider.surfaceId),
        surface_id: provider.surfaceId,
        endpoint: null,
        api_key: apiKey.trim(),
      })
      const model = provider.surfaceId === OPENAI_DIRECT ? preferredOpenAiModel(response) : provider.defaultModel
      result = model ? { status: 'success', model } : { status: 'unavailable' }
    } catch {
      result = { status: 'error' }
    }
    if (generation.current !== current) return
    setProbe(result)
    return result
  }

  async function handleSave() {
    if (
      !selected ||
      probe.status === 'testing' ||
      probe.status === 'unavailable' ||
      acpState.status === 'discovering' ||
      localModels.status === 'loading'
    ) {
      return
    }
    if (selected.tier === 'cli') {
      // #14325: save the mode and thinking level only when the CLI offered them.
      const cliOptions =
        acpState.status === 'success' ? { mode: acpMode || null, thoughtLevel: acpThoughtLevel || null } : undefined
      onSelect({ ...selected, defaultModel: acpModel || selected.defaultModel }, '', cliOptions)
      setSelected(null)
      setApiKey('')
      resetProbe()
      return
    }
    if (selected.tier === 'local') {
      onSelect({ ...selected, defaultModel: localModel.trim() || selected.defaultModel }, '')
      setSelected(null)
      resetProbe()
      return
    }
    let model = probe.status === 'success' ? probe.model : selected.defaultModel
    if (selected.surfaceId === OPENAI_DIRECT && probe.status === 'idle') {
      const result = await testProvider(selected)
      if (result?.status !== 'success') return
      model = result.model
    }
    onSelect({ ...selected, defaultModel: model }, apiKey.trim())
    setSelected(null)
    setApiKey('')
    resetProbe()
  }

  // Step 2: Setup form for selected provider
  if (selected) {
    const needsApiKey = selected.tier !== 'local' && selected.tier !== 'oauth' && selected.tier !== 'cli'
    const acpModels = acpState.status === 'success' ? extractAcpModelOptions(acpState.data) : []
    const acpModes = acpState.status === 'success' ? extractAcpModeOptions(acpState.data) : []
    const acpThoughtOption = acpState.status === 'success' ? extractAcpThoughtOption(acpState.data) : undefined

    return (
      <Card className={cn('relative', className)}>
        <button
          type="button"
          onClick={() => {
            setSelected(null)
            setApiKey('')
            resetProbe()
          }}
          className={cn(
            'absolute top-4 right-4 px-2 py-1 text-xs',
            radius.sm,
            colors.text.secondary,
            'hover:bg-surface-hover',
          )}
        >
          {t('common.back', 'Back')}
        </button>

        <div className="mb-6 flex items-center gap-3">
          <ProviderIcon icon={selected.icon} size={36} />
          <div>
            <h3 className={typography.h3}>{selected.name}</h3>
            <Badge size="xs" color={TIER_BADGE_COLOR[selected.tier]} className="mt-1">
              {t(selected.tierLabel)}
            </Badge>
          </div>
        </div>

        {needsApiKey && (
          <div className="mb-4">
            <label htmlFor="wizard-api-key" className={cn('mb-1.5 block text-sm', colors.text.secondary)}>
              {t('settings.ai.apiKey', 'API Key')}
            </label>
            <Input
              id="wizard-api-key"
              data-testid="provider-wizard-api-key"
              type="password"
              value={apiKey}
              onChange={(e) => {
                resetProbe()
                setApiKey(e.target.value)
              }}
              placeholder={selected.placeholder}
              className={cn('w-full', typography.family.mono)}
            />
            <a
              href={selected.docsUrl}
              target="_blank"
              rel="noopener noreferrer"
              className={cn('mt-1.5 inline-block text-xs', colors.primary.text)}
            >
              {t('settings.ai.getApiKey', 'Get API key')} &rarr;
            </a>
          </div>
        )}

        {selected.tier === 'local' && (
          <div className={cn('mb-4 p-3 text-sm', radius.md, 'bg-surface-hover')}>
            <p className={colors.text.secondary}>
              {t('settings.ai.ollamaRunning', 'Make sure Ollama is running on')}{' '}
              <code className={typography.family.mono}>localhost:11434</code>
            </p>
            <a
              href={selected.docsUrl}
              target="_blank"
              rel="noopener noreferrer"
              className={cn('mt-1 inline-block text-xs', colors.primary.text)}
            >
              {t('settings.ai.downloadOllama', 'Download Ollama')} &rarr;
            </a>
          </div>
        )}

        {selected.tier === 'oauth' && (
          <div className={cn('mb-4 p-3 text-sm', radius.md, 'bg-surface-hover')}>
            <p className={colors.text.secondary}>
              {t(
                'settings.ai.copilotOauth',
                'GitHub Copilot requires OAuth authentication. Connect via the advanced settings below.',
              )}
            </p>
          </div>
        )}

        {selected.tier === 'cli' && (
          <div className="mb-4 space-y-3">
            <div className={cn('p-3 text-sm', radius.md, 'bg-surface-hover')}>
              <p className={colors.text.secondary}>
                {t(
                  'settings.ai.antigravityCliNotice',
                  'Uses your locally installed Antigravity CLI (agy acp --login). Maekon never reads or stores Google OAuth tokens.',
                )}
              </p>
            </div>

            <div className="flex flex-wrap items-center gap-2">
              <Button
                type="button"
                variant="secondary"
                size="sm"
                data-testid="provider-wizard-acp-discover"
                disabled={acpState.status === 'discovering'}
                onClick={() => void discoverAcpOptions(selected)}
              >
                {acpState.status === 'discovering'
                  ? t('settings.ai.discoveringCliModels', 'Discovering CLI models...')
                  : t('settings.ai.discoverCliModels', 'Discover CLI Models')}
              </Button>
              {acpState.status === 'success' && (acpState.data.agent_name || acpState.data.agent_version) && (
                <Badge size="xs" color="info" data-testid="provider-wizard-acp-agent-meta">
                  {t('settings.ai.acpAgentMeta', '{{name}} {{version}}', {
                    name: acpState.data.agent_name ?? 'ACP',
                    version: acpState.data.agent_version ? `v${acpState.data.agent_version}` : '',
                  }).trim()}
                </Badge>
              )}
            </div>

            {acpState.status === 'auth_required' && (
              <p className={cn('text-xs', colors.semantic.error)} data-testid="provider-wizard-acp-error">
                {t(
                  'settings.ai.acpAuthRequired',
                  'CLI sign-in required. Run `agy acp --login` in your terminal, then try discovery again.',
                )}
              </p>
            )}
            {acpState.status === 'error' && (
              <p className={cn('text-xs', colors.semantic.error)} data-testid="provider-wizard-acp-error">
                {t(
                  'settings.ai.acpDiscoveryFailed',
                  'Could not discover ACP CLI options. Verify `agy` is installed and accessible.',
                )}
              </p>
            )}

            {acpState.status === 'success' && (
              <div className="space-y-3">
                <div>
                  <label htmlFor="wizard-acp-model" className={cn('mb-1.5 block text-sm', colors.text.secondary)}>
                    {t('settings.ai.defaultModel', 'Default Model')}
                  </label>
                  {acpModels.length > 0 ? (
                    <Select
                      id="wizard-acp-model"
                      data-testid="provider-wizard-acp-model"
                      value={acpModel}
                      onChange={(e) => setAcpModel(e.target.value)}
                    >
                      {acpModels.map((entry) => (
                        <option key={entry.model_id} value={entry.model_id}>
                          {entry.name} ({entry.model_id})
                        </option>
                      ))}
                    </Select>
                  ) : (
                    <p className={cn('text-xs', colors.text.secondary)}>
                      {t('settings.ai.acpNoModels', 'No models were advertised by the CLI.')}
                    </p>
                  )}
                </div>

                {acpModes.length > 0 && (
                  <div>
                    <label htmlFor="wizard-acp-mode" className={cn('mb-1.5 block text-sm', colors.text.secondary)}>
                      {t('settings.ai.acpMode', 'Execution Mode')}
                    </label>
                    <Select
                      id="wizard-acp-mode"
                      data-testid="provider-wizard-acp-mode"
                      value={acpMode}
                      onChange={(e) => setAcpMode(e.target.value)}
                    >
                      {acpModes.map((mode) => (
                        <option key={mode.id} value={mode.id}>
                          {mode.name}
                        </option>
                      ))}
                    </Select>
                    <p className={cn('mt-1 text-xs', colors.text.secondary)}>{t('settings.ai.acpModeKeepsAsking')}</p>
                  </div>
                )}

                {acpThoughtOption && acpThoughtOption.options.length > 0 && (
                  <div>
                    <label
                      htmlFor="wizard-acp-thought-level"
                      className={cn('mb-1.5 block text-sm', colors.text.secondary)}
                    >
                      {t('settings.ai.acpThoughtLevel', 'Thinking Level')}
                    </label>
                    <Select
                      id="wizard-acp-thought-level"
                      data-testid="provider-wizard-acp-thought-level"
                      value={acpThoughtLevel}
                      onChange={(e) => setAcpThoughtLevel(e.target.value)}
                    >
                      {acpThoughtOption.options.map((opt) => (
                        <option key={opt.value} value={opt.value}>
                          {opt.name}
                        </option>
                      ))}
                    </Select>
                  </div>
                )}
              </div>
            )}
          </div>
        )}

        {selected.tier === 'local' && (
          <div className="mb-4">
            <label htmlFor="wizard-model" className={cn('mb-1.5 block text-sm', colors.text.secondary)}>
              {t('settings.ai.defaultModel', 'Default Model')}
            </label>
            {localModels.status === 'success' && localModels.models.length > 0 ? (
              <Select
                id="wizard-model"
                data-testid="provider-wizard-local-model"
                value={localModel}
                onChange={(e) => setLocalModel(e.target.value)}
              >
                {localModels.models.map((model) => (
                  <option key={model} value={model}>
                    {model}
                  </option>
                ))}
              </Select>
            ) : (
              <Input
                id="wizard-model"
                data-testid="provider-wizard-local-model"
                type="text"
                value={localModel}
                placeholder={selected.defaultModel}
                onChange={(e) => setLocalModel(e.target.value)}
                className={cn('w-full', typography.family.mono)}
              />
            )}
            <div className="mt-1.5 flex flex-wrap items-center gap-2">
              {localModels.status === 'loading' && (
                <p className={cn('text-xs', colors.text.secondary)} data-testid="provider-wizard-local-status">
                  {t('settings.ai.ollamaFindingModels')}
                </p>
              )}
              {localModels.status === 'success' && localModels.models.length === 0 && (
                <p className={cn('text-xs', colors.text.secondary)} data-testid="provider-wizard-local-status">
                  {t('settings.ai.ollamaNoModels', { model: localModel.trim() || selected.defaultModel })}
                </p>
              )}
              {localModels.status === 'error' && (
                <p className={cn('text-xs', colors.semantic.error)} data-testid="provider-wizard-local-status">
                  {t('settings.ai.ollamaUnreachable')}
                </p>
              )}
              {(localModels.status === 'error' ||
                (localModels.status === 'success' && localModels.models.length === 0)) && (
                <Button
                  type="button"
                  variant="secondary"
                  size="sm"
                  data-testid="provider-wizard-local-retry"
                  onClick={() => void findLocalModels(selected)}
                >
                  {t('settings.ai.ollamaFindAgain')}
                </Button>
              )}
            </div>
          </div>
        )}

        {selected.tier !== 'cli' && selected.tier !== 'local' && (
          <div className="mb-4">
            <label htmlFor="wizard-model" className={cn('mb-1.5 block text-sm', colors.text.secondary)}>
              {t('settings.ai.defaultModel', 'Default Model')}
            </label>
            <Input
              id="wizard-model"
              type="text"
              value={probe.status === 'success' ? probe.model : selected.defaultModel}
              readOnly
              className={cn('w-full bg-surface-hover', typography.family.mono)}
            />
          </div>
        )}

        <div className="flex items-center gap-2">
          {needsApiKey && (
            <Button
              data-testid="provider-wizard-test"
              variant="secondary"
              onClick={() => testProvider(selected)}
              disabled={!apiKey.trim() || probe.status === 'testing'}
              className="text-sm"
            >
              {probe.status === 'testing'
                ? t('settings.ai.testing', 'Testing...')
                : t('settings.ai.testConnection', 'Test Connection')}
            </Button>
          )}

          {probe.status === 'success' && (
            <span className={cn('text-xs', colors.semantic.success)}>{t('settings.ai.connected', 'Connected')}</span>
          )}
          {probe.status === 'error' && (
            <span className={cn('text-xs', colors.semantic.error)}>
              {t('settings.ai.connectionFailed', 'Connection failed — check your API key')}
            </span>
          )}

          {probe.status === 'unavailable' && (
            <span className={cn('text-xs', colors.semantic.error)}>{t('aiReadiness.reason.model_unavailable')}</span>
          )}

          <div className="flex-1" />

          <Button
            variant="primary"
            onClick={handleSave}
            disabled={
              (needsApiKey && !apiKey.trim()) ||
              probe.status === 'testing' ||
              probe.status === 'unavailable' ||
              acpState.status === 'discovering' ||
              localModels.status === 'loading'
            }
            className="text-sm"
            data-testid="provider-wizard-save"
          >
            {t('settings.ai.saveActivate', 'Save & Activate')}
          </Button>
        </div>
      </Card>
    )
  }

  // Step 1: Provider picker grid
  return (
    <Card className={className}>
      <h3 className={cn(typography.h3, 'mb-1')}>{t('settings.ai.quickSetup', 'Quick Setup')}</h3>
      <p className={cn('mb-4 text-sm', colors.text.secondary)}>
        {t('settings.ai.quickSetupDesc', 'Choose a provider to get started. You can change this anytime.')}
      </p>

      <div className="grid grid-cols-2 gap-2 sm:grid-cols-3">
        {visibleProviders.map((provider) => (
          <button
            key={provider.id}
            type="button"
            onClick={() => !provider.comingSoon && choose(provider)}
            disabled={provider.comingSoon}
            data-testid={`provider-wizard-option-${provider.id}`}
            className={cn(
              'flex items-center gap-2.5 p-3 text-left',
              radius.md,
              'border border-border-default',
              provider.comingSoon ? 'cursor-not-allowed opacity-50' : 'hover:border-brand hover:bg-surface-hover',
              motion.colors,
            )}
          >
            <ProviderIcon icon={provider.icon} />
            <div className="min-w-0">
              <div className={cn('truncate', typography.label, colors.text.primary)}>{provider.name}</div>
              {provider.comingSoon ? (
                <Badge size="xs" className="mt-0.5">
                  {t('settings.ai.comingSoon', 'Coming soon')}
                </Badge>
              ) : (
                <Badge size="xs" color={TIER_BADGE_COLOR[provider.tier]} className="mt-0.5">
                  {t(provider.tierLabel)}
                </Badge>
              )}
            </div>
          </button>
        ))}
      </div>

      {!showAll && PROVIDERS.length > 6 && (
        <button
          type="button"
          onClick={() => setShowAll(true)}
          className={cn('mt-3 text-xs', colors.primary.text, 'hover:underline')}
        >
          {t('settings.ai.showAllProviders', 'Show all {{count}} providers', { count: PROVIDERS.length })} &rarr;
        </button>
      )}
    </Card>
  )
}

export type { ProviderDef }
