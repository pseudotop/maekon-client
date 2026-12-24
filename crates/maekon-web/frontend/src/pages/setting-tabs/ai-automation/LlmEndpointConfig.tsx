import { useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { type AcpSurfaceDiscoveryResponse, ApiClientError, discoverAcpSurface } from '../../../api/client'
import { Badge, Button, FieldHint, Input, Select } from '../../../components/ui'
import { typography } from '../../../styles/tokens'
import {
  apiKeyPlaceholder,
  credentialBackendLabel,
  placementKindDescription,
  shouldShowBackendManagedHint,
  supportsProjectionToggle,
} from '../ai-automation-utils'
import ToggleRow from '../ToggleRow'
import type { EndpointConfigProps } from './types'

export default function LlmEndpointConfig({
  formData,
  surface,
  usesNoAuth,
  supportsModelSelection,
  modelSupport,
  modelCatalogNotice,
  modelCompatibilityNotice,
  modelCatalogLoading,
  onExternalApiChange,
  onDiscoverModels,
  getModelOptions,
  canDiscoverModels,
  showDirectApiFields,
  showManagedHttpFields,
  showSubprocessFields,
  onAcpSessionOptionChange,
}: EndpointConfigProps) {
  const { t } = useTranslation()
  const isAcpSubprocess = Boolean(
    showSubprocessFields && surface?.subprocess_transport?.invocation_mode === 'acp_stdio',
  )
  const [acpStatus, setAcpStatus] = useState<'idle' | 'discovering' | 'success' | 'error' | 'auth_required'>('idle')
  const [acpData, setAcpData] = useState<AcpSurfaceDiscoveryResponse | null>(null)
  const acpGenRef = useRef(0)
  // #14325: the mode and thinking level are saved settings, not screen state.
  const acpMode = formData.ai_session.acp_mode ?? ''
  const acpThoughtLevel = formData.ai_session.acp_thought_level ?? ''

  const currentSurfaceId = surface?.surface_id ?? ''
  useEffect(() => {
    void currentSurfaceId
    acpGenRef.current += 1
    setAcpStatus('idle')
    setAcpData(null)
  }, [currentSurfaceId])

  const handleDiscoverAcp = async () => {
    if (!surface?.surface_id) return
    const gen = ++acpGenRef.current
    setAcpStatus('discovering')
    try {
      const data = await discoverAcpSurface({ surface_id: surface.surface_id })
      if (acpGenRef.current !== gen) return
      setAcpData(data)
      setAcpStatus('success')
      const thoughtOption = data.config_options.find(
        (opt) => opt.id === 'thought_level' || opt.category === 'thought_level',
      )
      // Keep a saved choice the CLI still offers; otherwise start from what the CLI uses now.
      if (!data.available_modes.some((mode) => mode.id === acpMode)) {
        onAcpSessionOptionChange?.('acp_mode', data.current_mode_id ?? data.available_modes[0]?.id ?? null)
      }
      if (!thoughtOption?.options.some((opt) => opt.value === acpThoughtLevel)) {
        onAcpSessionOptionChange?.(
          'acp_thought_level',
          thoughtOption?.current_value ?? thoughtOption?.options[0]?.value ?? null,
        )
      }
      if (!formData.ai_provider.llm_api?.model?.trim()) {
        const defaultModel = data.current_model_id ?? data.available_models[0]?.model_id ?? null
        if (defaultModel) {
          onExternalApiChange('llm_api', 'model', defaultModel)
        }
      }
    } catch (error) {
      if (acpGenRef.current !== gen) return
      const isAuth = error instanceof ApiClientError && error.status === 401
      setAcpStatus(isAuth ? 'auth_required' : 'error')
    }
  }

  const acpModels = acpData?.available_models ?? []
  const acpModes = acpData?.available_modes ?? []
  const acpThoughtOption = acpData?.config_options.find(
    (opt) => opt.id === 'thought_level' || opt.category === 'thought_level',
  )
  const combinedModelOptions = Array.from(
    new Set([...acpModels.map((entry) => entry.model_id), ...getModelOptions('llm_api')]),
  )

  return (
    <div className="space-y-3 rounded-lg border border-muted p-4">
      <h4 className={`${typography.weight.medium} text-content-strong text-sm`}>
        LLM {t('settingsAutomation.externalApi')}
      </h4>
      <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
        {showDirectApiFields && (
          <>
            <div className="flex items-end">
              <Button
                type="button"
                variant="secondary"
                size="sm"
                disabled={!canDiscoverModels('llm_api')}
                isLoading={modelCatalogLoading === 'llm_api'}
                onClick={() => onDiscoverModels('llm_api')}
              >
                {t('settingsAutomation.loadModels')}
              </Button>
            </div>
            <div>
              <label htmlFor="settings-llm-endpoint" className="mb-1 block text-content-secondary text-xs">
                {t('settingsAutomation.endpoint')}
              </label>
              <Input
                id="settings-llm-endpoint"
                type="text"
                value={formData.ai_provider.llm_api?.endpoint ?? ''}
                onChange={(e) => onExternalApiChange('llm_api', 'endpoint', e.target.value)}
                placeholder={t('settingsAutomation.endpointPlaceholderLlm')}
              />
              <FieldHint>{t('settingsAutomation.llmEndpointHint')}</FieldHint>
            </div>
            {!usesNoAuth ? (
              <div>
                <label htmlFor="settings-llm-api-key" className="mb-1 block text-content-secondary text-xs">
                  {t('settingsAutomation.apiKey')}
                </label>
                <Input
                  id="settings-llm-api-key"
                  type="password"
                  value={formData.ai_provider.llm_api?.api_key_masked ?? ''}
                  onChange={(e) => onExternalApiChange('llm_api', 'api_key_masked', e.target.value)}
                  placeholder={apiKeyPlaceholder(t, formData.ai_provider.llm_api)}
                />
                <FieldHint>{t('settingsAutomation.apiKeyHint')}</FieldHint>
                {shouldShowBackendManagedHint(formData.ai_provider.llm_api) && (
                  <p className="mt-1 text-content-secondary text-xs">
                    {t('settingsAutomation.apiKeyStoredHint', {
                      backend: credentialBackendLabel(t, formData.ai_provider.llm_api?.backend_kind),
                    })}
                  </p>
                )}
              </div>
            ) : (
              <div className="rounded-md bg-surface-muted/80 p-3 text-content-secondary text-xs md:col-span-2">
                {placementKindDescription(t, surface?.placement_kind)}
              </div>
            )}
            {usesNoAuth && (
              <div className="rounded-md bg-surface-elevated/70 p-3 text-content-secondary text-xs md:col-span-2">
                {t('settingsAutomation.noAuthSurfaceDescription')}
              </div>
            )}
            {!usesNoAuth && supportsProjectionToggle(formData.ai_provider.llm_api) && (
              <div className="md:col-span-2">
                <ToggleRow
                  label={t('settingsAutomation.secretProjectionEnabled')}
                  description={t('settingsAutomation.secretProjectionEnabledDescription')}
                  checked={formData.ai_provider.llm_api?.projection_enabled ?? false}
                  onChange={(value) => onExternalApiChange('llm_api', 'projection_enabled', value)}
                />
              </div>
            )}
          </>
        )}
        {showManagedHttpFields && (
          <div className="rounded-lg border border-muted bg-surface-muted/80 p-3 md:col-span-2">
            <p className="text-content-secondary text-sm">{t('settingsAutomation.managedOAuthSurfaceDescription')}</p>
          </div>
        )}
        {showSubprocessFields && (
          <div className="space-y-3 rounded-lg border border-muted bg-surface-muted/80 p-3 md:col-span-2">
            <p className="text-content-secondary text-sm">{t('settingsAutomation.subprocessSurfaceDescription')}</p>
            {surface?.subprocess_transport?.executable_candidates?.length ? (
              <p className="text-content-muted text-xs">
                {t('settingsAutomation.subprocessExecutableHint', {
                  executables: surface.subprocess_transport.executable_candidates.join(', '),
                })}
              </p>
            ) : null}
            {isAcpSubprocess && (
              <div className="space-y-3 border-muted border-t pt-3">
                <div className="flex flex-wrap items-center gap-2">
                  <Button
                    type="button"
                    variant="secondary"
                    size="sm"
                    data-testid="settings-acp-discover"
                    isLoading={acpStatus === 'discovering'}
                    onClick={() => void handleDiscoverAcp()}
                  >
                    {acpStatus === 'discovering'
                      ? t('settings.ai.discoveringCliModels', 'Discovering CLI models...')
                      : t('settings.ai.discoverCliModels', 'Discover CLI Models')}
                  </Button>
                  {acpStatus === 'success' && (acpData?.agent_name || acpData?.agent_version) && (
                    <Badge size="xs" color="info" data-testid="settings-acp-agent-meta">
                      {t('settings.ai.acpAgentMeta', '{{name}} {{version}}', {
                        name: acpData.agent_name ?? 'ACP',
                        version: acpData.agent_version ? `v${acpData.agent_version}` : '',
                      }).trim()}
                    </Badge>
                  )}
                </div>
                {acpStatus === 'auth_required' && (
                  <p className="text-semantic-error text-xs" data-testid="settings-acp-error">
                    {t(
                      'settings.ai.acpAuthRequired',
                      'CLI sign-in required. Run `agy acp --login` in your terminal, then try discovery again.',
                    )}
                  </p>
                )}
                {acpStatus === 'error' && (
                  <p className="text-semantic-error text-xs" data-testid="settings-acp-error">
                    {t(
                      'settings.ai.acpDiscoveryFailed',
                      'Could not discover ACP CLI options. Verify `agy` is installed and accessible.',
                    )}
                  </p>
                )}
                {acpStatus === 'success' && (
                  <div className="grid grid-cols-1 gap-3 md:grid-cols-3">
                    {acpModels.length > 0 && (
                      <div>
                        <label htmlFor="settings-acp-model" className="mb-1 block text-content-secondary text-xs">
                          {t('settingsAutomation.model')}
                        </label>
                        <Select
                          id="settings-acp-model"
                          data-testid="settings-acp-model"
                          value={formData.ai_provider.llm_api?.model ?? ''}
                          onChange={(e) => onExternalApiChange('llm_api', 'model', e.target.value || null)}
                        >
                          {acpModels.map((entry) => (
                            <option key={entry.model_id} value={entry.model_id}>
                              {entry.name} ({entry.model_id})
                            </option>
                          ))}
                        </Select>
                      </div>
                    )}
                    {acpModes.length > 0 && (
                      <div>
                        <label htmlFor="settings-acp-mode" className="mb-1 block text-content-secondary text-xs">
                          {t('settings.ai.acpMode', 'Execution Mode')}
                        </label>
                        <Select
                          id="settings-acp-mode"
                          data-testid="settings-acp-mode"
                          value={acpMode}
                          onChange={(e) => onAcpSessionOptionChange?.('acp_mode', e.target.value || null)}
                        >
                          {acpModes.map((mode) => (
                            <option key={mode.id} value={mode.id}>
                              {mode.name}
                            </option>
                          ))}
                        </Select>
                        <FieldHint>{t('settings.ai.acpModeKeepsAsking')}</FieldHint>
                      </div>
                    )}
                    {acpThoughtOption && acpThoughtOption.options.length > 0 && (
                      <div>
                        <label
                          htmlFor="settings-acp-thought-level"
                          className="mb-1 block text-content-secondary text-xs"
                        >
                          {t('settings.ai.acpThoughtLevel', 'Thinking Level')}
                        </label>
                        <Select
                          id="settings-acp-thought-level"
                          data-testid="settings-acp-thought-level"
                          value={acpThoughtLevel}
                          onChange={(e) => onAcpSessionOptionChange?.('acp_thought_level', e.target.value || null)}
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
          </div>
        )}
        {supportsModelSelection ? (
          <div>
            <label htmlFor="settings-llm-model" className="mb-1 block text-content-secondary text-xs">
              {t('settingsAutomation.model')}
            </label>
            <Input
              id="settings-llm-model"
              type="text"
              list="llm-model-catalog"
              value={formData.ai_provider.llm_api?.model ?? ''}
              onChange={(e) => onExternalApiChange('llm_api', 'model', e.target.value || null)}
            />
            <FieldHint>{t('settingsAutomation.llmModelHint')}</FieldHint>
            {combinedModelOptions.length > 0 && (
              <datalist id="llm-model-catalog">
                {combinedModelOptions.map((modelName) => (
                  <option key={modelName} value={modelName} />
                ))}
              </datalist>
            )}
            {(modelCompatibilityNotice || modelSupport === false) && (
              <p className="mt-1 text-semantic-warning text-xs">
                {modelCompatibilityNotice ?? t('settingsAutomation.llmModelUnsupported')}
              </p>
            )}
          </div>
        ) : (
          <div className="rounded-md bg-surface-muted/80 p-3 text-content-secondary text-xs">
            {t('settingsAutomation.modelSelectionUnsupportedSurface')}
          </div>
        )}
        <div>
          <label htmlFor="settings-llm-timeout" className="mb-1 block text-content-secondary text-xs">
            {t('settingsAutomation.timeoutSecs')}
          </label>
          <Input
            id="settings-llm-timeout"
            type="number"
            min={5}
            max={300}
            value={formData.ai_provider.llm_api?.timeout_secs ?? 30}
            onChange={(e) => onExternalApiChange('llm_api', 'timeout_secs', parseInt(e.target.value, 10) || 30)}
          />
          <FieldHint>{t('settingsAutomation.timeoutHint')}</FieldHint>
        </div>
      </div>
      {showDirectApiFields && modelCatalogNotice && (
        <p className="text-content-secondary text-xs">{modelCatalogNotice}</p>
      )}
      {showDirectApiFields && !canDiscoverModels('llm_api') && !modelCatalogNotice && (
        <p className="text-content-secondary text-xs">{t('settingsAutomation.modelDiscoveryUnsupportedSurface')}</p>
      )}
    </div>
  )
}
