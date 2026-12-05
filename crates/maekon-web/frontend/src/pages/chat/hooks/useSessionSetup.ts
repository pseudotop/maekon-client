import { useEffect, useMemo, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { fetchProviderSurfaces, fetchSettings } from '../../../api/client'
import type { ExternalApiSettings, ProviderSurfaceCatalog, ProviderSurfaceSpec } from '../../../api/contracts'
import { DEFAULT_PROVIDER_SURFACE_CATALOG } from '../../../api/defaultProviderSurfaceCatalog'
import { defaultSurfaceModel, providerSurfaceByIdFromList } from '../../../features/providerSurfaces'
import { addErrorToast } from '../../../hooks/useToast'
import { type ErrorDisplay, useErrorDisplay } from '../../../i18n/errorDisplay'
import type { SessionInfo, Transport } from '../types'
import { filterHttpApiSurfaces, ipc } from '../utils'

export function resolveSessionModel(
  override: string,
  transport: Transport | null,
  surface: ProviderSurfaceSpec | null,
  saved?: string | null,
) {
  if (override.trim()) return override.trim()
  if (transport === 'http_api' && surface) return saved?.trim() || defaultSurfaceModel(surface, 'llm_api') || undefined
  return undefined
}

export function useSessionSetup() {
  const { t } = useTranslation()
  const describeError = useErrorDisplay()
  const [providerCatalog, setProviderCatalog] = useState<ProviderSurfaceCatalog>(DEFAULT_PROVIDER_SURFACE_CATALOG)
  const [catalogLoaded, setCatalogLoaded] = useState(false)
  // #12559: the HTTP surface saved in Settings (`llm_api.surface_id`). #12541 sends the saved key
  // only to that surface, so starting on another one reads as "not configured".
  // undefined while Settings load, null when nothing is saved.
  const [configuredEndpoint, setConfiguredEndpoint] = useState<Pick<
    ExternalApiSettings,
    'surface_id' | 'model'
  > | null>()
  const configuredSurfaceId = configuredEndpoint === undefined ? undefined : (configuredEndpoint?.surface_id ?? null)
  const [httpSurfaceId, setHttpSurfaceId] = useState<string>('')
  const [sessions, setSessions] = useState<SessionInfo[]>([])
  const [tokenUsage, setTokenUsage] = useState<{ total: number; budget: number | null }>({ total: 0, budget: null })
  const [sessionLoadError, setSessionLoadError] = useState<ErrorDisplay | null>(null)

  // Fetch provider catalog dynamically, fall back to static import
  useEffect(() => {
    fetchProviderSurfaces()
      .then(setProviderCatalog)
      .catch(() => {}) // keep static fallback
      .finally(() => setCatalogLoaded(true))
  }, [])

  useEffect(() => {
    fetchSettings()
      .then((settings) => {
        const endpoint = settings.ai_provider.llm_api
        setConfiguredEndpoint(endpoint ? { surface_id: endpoint.surface_id, model: endpoint.model } : null)
      })
      .catch(() => setConfiguredEndpoint(null)) // fall back to the first surface
  }, [])

  const httpApiSurfaces: ProviderSurfaceSpec[] = useMemo(
    () => filterHttpApiSurfaces(providerCatalog),
    [providerCatalog],
  )

  // Pick the configured surface, or the first one when it is missing from the list. This sets the
  // initial surface and replaces a selection that left the list; a surface the user picked stays.
  // Waits for both the catalog and Settings: a surface only the fetched catalog has would
  // otherwise lose to the first entry of the static fallback.
  useEffect(() => {
    if (!catalogLoaded || configuredSurfaceId === undefined || httpApiSurfaces.length === 0) return
    if (!httpApiSurfaces.some((surface) => surface.surface_id === httpSurfaceId)) {
      const configured = providerSurfaceByIdFromList(httpApiSurfaces, configuredSurfaceId)
      setHttpSurfaceId((configured ?? httpApiSurfaces[0]).surface_id)
    }
  }, [catalogLoaded, configuredSurfaceId, httpApiSurfaces, httpSurfaceId])

  // Refresh token usage on mount
  useEffect(() => {
    ipc<{ totalInputTokens: number; totalOutputTokens: number; dailyBudget: number; budgetRemaining: number | null }>(
      'get_token_usage',
    )
      .then((r) => setTokenUsage({ total: r.totalInputTokens + r.totalOutputTokens, budget: r.dailyBudget || null }))
      .catch(() => {})
  }, [])

  // Fetch sessions list on mount
  useEffect(() => {
    ipc<SessionInfo[]>('list_ai_sessions')
      .then((items) => {
        setSessions(items)
        setSessionLoadError(null)
      })
      .catch((e) => {
        const display = describeError(e, t('chat.load_failed', 'Failed to load AI sessions.'))
        console.warn('list_ai_sessions failed:', e)
        setSessionLoadError(display)
        addErrorToast(display)
      })
  }, [t, describeError])

  return {
    providerCatalog,
    httpApiSurfaces,
    httpSurfaceId,
    configuredHttpModel:
      httpSurfaceId && configuredSurfaceId === httpSurfaceId ? configuredEndpoint?.model?.trim() : undefined,
    setHttpSurfaceId,
    sessions,
    setSessions,
    tokenUsage,
    sessionLoadError,
    setSessionLoadError,
  }
}
