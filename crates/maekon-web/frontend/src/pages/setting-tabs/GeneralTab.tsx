import { useCallback, useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'
import type { AppSettings, UpdateChannel } from '../../api/client'
import { type AuthStatus, requestLogoutAllSessions } from '../../components/auth/authIpc'
import { LoginForm } from '../../components/auth/LoginForm'
import { useAuthStatus } from '../../components/auth/useAuthStatus'
import LanguageSelector from '../../components/LanguageSelector'
import { SupportDetails } from '../../components/SupportDetails'
import SupportToolsCard from '../../components/SupportToolsCard'
import {
  Alert,
  Button,
  Card,
  CardTitle,
  Dialog,
  DialogBody,
  DialogContent,
  DialogFooter,
  DialogTitle,
  Input,
  Switch,
} from '../../components/ui'
import { DEFAULT_WEB_PORT } from '../../constants'
import { type LuminaThemePreference, useTheme } from '../../contexts/ThemeContext'
import { addToast } from '../../hooks/useToast'
import { type ErrorDisplay, useErrorDisplay } from '../../i18n/errorDisplay'
import { form, interaction, radius, typography } from '../../styles/tokens'
import { IS_TAURI } from '../../utils/platform'
import { isSelectableUpdateChannel } from '../../utils/updateChannels'
import { useLoadedFormData, useSettingsFormContext } from '../settings/SettingsFormContext'
import NotificationSettings from './NotificationSettings'
import ScheduleSettings from './ScheduleSettings'
import ToggleRow from './ToggleRow'

async function invokeDesktop<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  const { invoke } = await import('@tauri-apps/api/core')
  return invoke<T>(cmd, args)
}

interface AutostartCapabilities {
  supported: boolean
  unsupported_reason?: { kind: string }
  environment: string
}

// Exported for unit testing (Vitest).
export function StartupSection() {
  const { t } = useTranslation()
  const describeError = useErrorDisplay()
  const [enabled, setEnabled] = useState<boolean | null>(null)
  const [caps, setCaps] = useState<AutostartCapabilities | null>(null)
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<ErrorDisplay | null>(null)

  useEffect(() => {
    let cancelled = false
    Promise.all([
      invokeDesktop<boolean>('is_autostart_enabled'),
      invokeDesktop<AutostartCapabilities>('autostart_capabilities'),
    ])
      .then(([e, c]) => {
        if (cancelled) return
        setEnabled(e)
        setCaps(c)
        setError(null)
      })
      .catch((e) => {
        if (!cancelled) setError(describeError(e))
      })
    return () => {
      cancelled = true
    }
  }, [describeError])

  const handleToggle = async (next: boolean) => {
    if (loading) return
    setLoading(true)
    setError(null)
    try {
      await invokeDesktop(next ? 'enable_autostart' : 'disable_autostart')
      setEnabled(next)
    } catch (e) {
      setError(describeError(e))
      const actual = await invokeDesktop<boolean>('is_autostart_enabled').catch(() => null)
      if (actual !== null) setEnabled(actual)
    } finally {
      setLoading(false)
    }
  }

  const isDisabled = loading || enabled === null || (caps !== null && !caps.supported)

  return (
    <Card variant="default" padding="lg">
      <CardTitle sticky>{t('settings.autostart.title')}</CardTitle>
      <div className="space-y-3">
        <p className="text-content-secondary text-sm">{t('settings.autostart.description')}</p>
        <label className="flex cursor-pointer items-center gap-3">
          <Switch
            checked={enabled ?? false}
            onCheckedChange={(next) => void handleToggle(next)}
            disabled={isDisabled}
          />
          <span className="text-content-strong text-sm">{t('settings.autostart.toggle')}</span>
        </label>
        {caps && !caps.supported && (
          <p className="text-content-secondary text-xs">
            {t('settings.autostart.unsupported', {
              context: caps.unsupported_reason?.kind ?? 'unknown',
            })}
          </p>
        )}
        {error && (
          <Alert variant="error" title={t('settings.autostart.error', { error: error.text })}>
            <SupportDetails detail={error.detail} />
          </Alert>
        )}
      </div>
    </Card>
  )
}

interface ThemeSwatchOption {
  id: LuminaThemePreference
  nameKey: string
  defaultName: string
  descKey: string
  defaultDesc: string
  canvasHex: string
  cardHex: string
  accentHex: string
  splitDarkHex?: string
}

const THEME_SWATCH_OPTIONS: readonly ThemeSwatchOption[] = [
  {
    id: 'system',
    nameKey: 'settings.themeSystemName',
    defaultName: 'Match System',
    descKey: 'settings.themeSystemDesc',
    defaultDesc: 'Warm Paper by day, Machined Obsidian at night.',
    canvasHex: '#FAF8F4',
    cardHex: '#FFFFFF',
    accentHex: '#1C1917',
    splitDarkHex: '#0E0E12',
  },
  {
    id: 'warm',
    nameKey: 'settings.themeWarmName',
    defaultName: 'Warm Paper',
    descKey: 'settings.themeWarmDesc',
    defaultDesc: 'Low-glare cream paper for long spreadsheet and document sessions.',
    canvasHex: '#FAF8F4',
    cardHex: '#FFFFFF',
    accentHex: '#1C1917',
  },
  {
    id: 'daylight',
    nameKey: 'settings.themeDaylightName',
    defaultName: 'Daylight Silver',
    descKey: 'settings.themeDaylightDesc',
    defaultDesc: 'Crisp studio pearl gray with sharp charcoal contrast.',
    canvasHex: '#F6F7F9',
    cardHex: '#FFFFFF',
    accentHex: '#09090B',
  },
  {
    id: 'mist',
    nameKey: 'settings.themeMistName',
    defaultName: 'Soft Mist',
    descKey: 'settings.themeMistDesc',
    defaultDesc: 'Calm cool slate tuned for Windows 11 desktop backgrounds.',
    canvasHex: '#EEF3F8',
    cardHex: '#FFFFFF',
    accentHex: '#1E293B',
  },
  {
    id: 'obsidian',
    nameKey: 'settings.themeObsidianName',
    defaultName: 'Machined Obsidian',
    descKey: 'settings.themeObsidianDesc',
    defaultDesc: 'Deep LCH warm graphite studio dark mode.',
    canvasHex: '#08080A',
    cardHex: '#15151A',
    accentHex: '#FAFAFA',
  },
] as const

// Exported for unit testing (Vitest).
export function AppearanceSection() {
  const { t } = useTranslation()
  const {
    theme,
    themePreference,
    setTheme,
    setThemePreference,
    showShortcutHints,
    setShowShortcutHints,
    showTechnicalDetails,
    setShowTechnicalDetails,
  } = useTheme()

  return (
    <Card variant="default" padding="lg">
      <CardTitle sticky>{t('settings.appearanceTitle', 'Appearance')}</CardTitle>
      <div className="space-y-6">
        <div>
          <p className="mb-3 text-content-secondary text-sm">
            {t(
              'settings.appearancePaletteLabel',
              'Choose a studio color theme. Changes apply immediately across all windows.',
            )}
          </p>
          <fieldset className="grid grid-cols-1 gap-3 border-0 p-0 sm:grid-cols-2 lg:grid-cols-3">
            <legend className="sr-only">{t('settings.appearanceTitle', 'Appearance')}</legend>
            {THEME_SWATCH_OPTIONS.map((option) => {
              const selected = themePreference === option.id
              return (
                <button
                  key={option.id}
                  type="button"
                  aria-pressed={selected}
                  data-testid={`theme-option-${option.id}`}
                  onClick={() => setThemePreference(option.id)}
                  className={[
                    'flex flex-col items-start gap-2 border p-3 text-left',
                    radius.lg,
                    interaction.interactive,
                    interaction.focusRing,
                    selected
                      ? 'lumina-card border-strong bg-surface-elevated'
                      : 'border-muted bg-surface-inset hover:bg-hover',
                  ].join(' ')}
                >
                  <div className="flex w-full items-center justify-between gap-2">
                    <span className={`${typography.label} text-content`}>{t(option.nameKey, option.defaultName)}</span>
                    <span
                      aria-hidden="true"
                      className="inline-flex h-5 w-12 shrink-0 items-center justify-between overflow-hidden rounded border border-muted px-1"
                      style={{
                        background: option.splitDarkHex
                          ? `linear-gradient(115deg, ${option.canvasHex} 50%, ${option.splitDarkHex} 50%)`
                          : option.canvasHex,
                      }}
                    >
                      <span className="h-2.5 w-4 rounded-sm" style={{ backgroundColor: option.cardHex }} />
                      <span className="h-2 w-2 rounded-full" style={{ backgroundColor: option.accentHex }} />
                    </span>
                  </div>
                  <span className={`${typography.caption} text-content-secondary`}>
                    {t(option.descKey, option.defaultDesc)}
                  </span>
                </button>
              )
            })}
          </fieldset>
        </div>

        <div className="space-y-4 border-muted border-t pt-4">
          <ToggleRow
            label={t('common.darkMode', 'Dark mode')}
            description={t('settings.appearanceDarkModeDesc', 'Use a dark color theme across the dashboard.')}
            checked={theme === 'dark'}
            onChange={(checked) => setTheme(checked ? 'dark' : 'light')}
          />

          <ToggleRow
            label={t('settings.shortcutHintsLabel', 'Show keyboard shortcut hints')}
            description={t(
              'settings.shortcutHintsDesc',
              'Display keycap hints next to actions. Kept off by default for a cleaner view.',
            )}
            checked={showShortcutHints}
            onChange={setShowShortcutHints}
          />

          <ToggleRow
            label={t('settings.technicalDetailsToggleLabel', 'Expand technical details by default')}
            description={t(
              'settings.technicalDetailsToggleDesc',
              'Automatically expand diagnostic codes, file hashes, and process details.',
            )}
            checked={showTechnicalDetails}
            onChange={setShowTechnicalDetails}
          />
        </div>
      </div>
    </Card>
  )
}

export default function GeneralTab() {
  const { form: settingsForm, data } = useSettingsFormContext()
  const { t } = useTranslation()
  const formData = useLoadedFormData()
  // Nothing checks for updates in this run, so every update action would fail.
  const updatesTurnedOff = data.updateStatus?.enabled === false

  return (
    <div className="space-y-6">
      <Card variant="default" padding="lg">
        <CardTitle sticky>{t('settings.language')}</CardTitle>
        <LanguageSelector />
      </Card>

      <AppearanceSection />

      <StartupSection />

      <Card variant="default" padding="lg">
        <CardTitle sticky>{t('settings.webTitle')}</CardTitle>
        <div className="grid grid-cols-1 gap-6 md:grid-cols-2">
          <div>
            <label htmlFor="settings-web-port" className={form.label}>
              {t('settings.portLabel')}
            </label>
            <Input
              id="settings-web-port"
              type="number"
              min={1024}
              max={65535}
              value={formData.web_port}
              onChange={(e) =>
                settingsForm.handleRootChange(
                  'web_port' as keyof AppSettings,
                  parseInt(e.target.value, 10) || DEFAULT_WEB_PORT,
                )
              }
            />
            <p className={form.helper}>{t('settings.portRestart')}</p>
          </div>
          <div className="flex items-center">
            <div>
              <label className="flex cursor-pointer items-center">
                <Switch
                  checked={formData.allow_external}
                  onCheckedChange={(next) => settingsForm.handleRootChange('allow_external' as keyof AppSettings, next)}
                  className="mr-3"
                />
                <div>
                  <span className="text-content-strong">{t('settings.allowExternal')}</span>
                  <p className="text-content-secondary text-xs">{t('settings.allowExternalDesc')}</p>
                </div>
              </label>
              <p className={`${form.helper} mt-2`}>{t('settings.allowExternalIntegrationOnly')}</p>
            </div>
          </div>
        </div>
      </Card>

      <div id="section-notification">
        <NotificationSettings
          notification={formData.notification}
          onChange={settingsForm.handleNotificationChange}
          onTestNotification={settingsForm.testNotificationMutation.mutate}
          isTestNotificationPending={settingsForm.testNotificationMutation.isPending}
        />
      </div>

      <div id="section-schedule">
        <ScheduleSettings
          schedule={formData.schedule}
          onChange={settingsForm.handleScheduleChange}
          // #7678: fail-closed while the capability snapshot query is still loading
          // (`undefined`) or unavailable outside Tauri, mirroring the `audioCompiled` gate.
          powerStatusAvailable={data.featureCapabilities?.power_status_available === true}
        />
      </div>

      <Card variant="default" padding="lg">
        <CardTitle sticky>{t('settings.updateTitle')}</CardTitle>
        <div className="space-y-4">
          <ToggleRow
            label={t('settings.updateEnabled')}
            description={t('settings.updateEnabledDesc')}
            checked={formData.update.enabled}
            onChange={(value) => settingsForm.handleUpdateChange('enabled', value)}
          />

          <ToggleRow
            label={t('settings.updateAutoInstall')}
            description={t('settings.updateAutoInstallDesc')}
            checked={formData.update.auto_install}
            onChange={(value) => settingsForm.handleUpdateChange('auto_install', value)}
          />

          <div className="grid grid-cols-1 gap-4 md:grid-cols-2">
            <div>
              <label htmlFor="settings-update-interval" className={form.label}>
                {t('settings.updateIntervalHours')}
              </label>
              <Input
                id="settings-update-interval"
                type="number"
                min={1}
                max={168}
                value={formData.update.check_interval_hours}
                onChange={(e) =>
                  settingsForm.handleUpdateChange('check_interval_hours', parseInt(e.target.value, 10) || 24)
                }
              />
            </div>
            <div className="flex items-end">
              <div>
                <label className="mb-1 block text-content-strong text-sm" htmlFor="update-channel">
                  {t('settings.updateChannel', 'Update channel')}
                </label>
                <select
                  id="update-channel"
                  value={formData.update.channel ?? 'stable'}
                  onChange={(e) => {
                    const channel = e.target.value as UpdateChannel
                    if (isSelectableUpdateChannel(channel)) settingsForm.handleUpdateChange('channel', channel)
                  }}
                  className="rounded-md border border-border bg-surface px-3 py-1.5 text-content text-sm"
                >
                  <option value="stable">{t('settings.channelStable', 'Stable')}</option>
                  <option value="pre_release">{t('settings.channelPreRelease', 'Pre-release (RC)')}</option>
                  <option value="nightly" disabled>
                    {t('settings.channelNightlyUnavailable')}
                  </option>
                </select>
                <p className="mt-1 text-content-secondary text-xs">
                  {isSelectableUpdateChannel(formData.update.channel ?? 'stable')
                    ? t('settings.updateChannelDesc', 'Choose which releases to receive')
                    : t('settings.updateChannelUnavailable')}
                </p>
              </div>
            </div>
          </div>

          <Alert variant="info" title={t('settings.updateRuntimeStatus')} className="mt-2">
            <div className="mt-1 text-content-strong text-sm">
              {data.updateStatus?.message ??
                t(updatesTurnedOff ? 'updates.turnedOff' : 'settings.updateStatusUnavailable')}
            </div>
            {data.updateStatus?.pending && (
              <div className="mt-2 space-y-1 text-content-secondary text-xs">
                <div>
                  {t('settings.updateCurrentVersion')}: {data.updateStatus.pending.current_version}
                </div>
                <div>
                  {t('settings.updateLatestVersion')}: {data.updateStatus.pending.latest_version}
                </div>
                <a
                  href={data.updateStatus.pending.release_url}
                  target="_blank"
                  rel="noreferrer"
                  className="text-brand-text underline"
                >
                  {t('settings.updateReleaseNote')}
                </a>
              </div>
            )}
            <div className="mt-4 flex flex-wrap gap-2">
              <Button
                type="button"
                variant="secondary"
                size="sm"
                isLoading={settingsForm.updateActionMutation.isPending}
                disabled={updatesTurnedOff}
                onClick={() => settingsForm.updateActionMutation.mutate('CheckNow')}
              >
                {t('settings.updateCheckNow')}
              </Button>
              <Button
                type="button"
                variant="primary"
                size="sm"
                isLoading={settingsForm.updateActionMutation.isPending}
                disabled={updatesTurnedOff}
                onClick={() => settingsForm.updateActionMutation.mutate('Approve')}
              >
                {t('settings.updateApproveNow')}
              </Button>
              <Button
                type="button"
                variant="ghost"
                size="sm"
                isLoading={settingsForm.updateActionMutation.isPending}
                disabled={updatesTurnedOff}
                onClick={() => settingsForm.updateActionMutation.mutate('Defer')}
              >
                {t('settings.updateDefer')}
              </Button>
            </div>
          </Alert>
        </div>
      </Card>

      <AccountSection />

      <ViewSetupGuideButton />
      <SupportToolsCard />
    </div>
  )
}

/* ── Account: Sign in (#9459) + sign out of all devices (OOS-TBD-N15-UI-EXPOSURE) ── */

/**
 * Settings' view of this device's session.
 *
 * #9603 WD-02.1 moved the wire DTO, the `auth_status` read (stale-read guard +
 * foreground re-read) and the three-field form out to `components/auth/`, so the
 * demo sign-in screen at `/login` renders literally the same form rather than a
 * copy of it. What stays here is what is genuinely Settings-only: the
 * sign-out-of-all-devices confirmation and the signed-in summary line.
 */
// Exported for unit testing (Vitest).
export function AccountSection() {
  const { t } = useTranslation()
  const [confirmOpen, setConfirmOpen] = useState(false)
  const [loading, setLoading] = useState(false)
  const { status, refresh: refreshStatus, setStatus } = useAuthStatus()

  const describeAuthError = useErrorDisplay()

  const handleConfirm = useCallback(async () => {
    setLoading(true)
    try {
      await requestLogoutAllSessions()
      // This device's session is revoked too, so the signed-in summary would
      // otherwise stay on screen until the page remounts. Clear it immediately
      // rather than waiting on the round trip below.
      setStatus((prev) => (prev ? { ...prev, authenticated: false, identifier: null, organization_id: null } : prev))
      addToast('success', t('settings.account.success'))
      setConfirmOpen(false)
      // #9492 item 2: the local clear above is this device's assumption; confirm
      // it against `auth_status` so the section shows what the client actually
      // holds rather than what the command implied.
      await refreshStatus()
    } catch (e) {
      const display = describeAuthError(e)
      const message = t('settings.account.error', { error: display.text })
      if (display.detail) addToast('error', message, 4000, display.detail)
      else addToast('error', message)
    } finally {
      setLoading(false)
    }
  }, [describeAuthError, refreshStatus, setStatus, t])

  const handleAuthenticated = useCallback(
    async (next: AuthStatus) => {
      setStatus(next)
      // #9492 item 2: `login` returns this device's view of the session it just
      // created; re-read `auth_status` so the summary tracks the same source of
      // truth every other trigger uses.
      await refreshStatus()
    },
    [refreshStatus, setStatus],
  )

  return (
    <>
      <Card variant="default" padding="lg">
        <CardTitle sticky>{t('settings.account.title')}</CardTitle>
        <div className="space-y-3">
          <p className="text-content-secondary text-sm">{t('settings.account.description')}</p>

          {status && !status.server_feature && (
            <p className="text-content-secondary text-sm">{t('settings.account.login.notAvailable')}</p>
          )}

          {status?.server_feature && status.authenticated && (
            <p className="text-content-strong text-sm">
              {t('settings.account.login.signedInAs', {
                identifier: status.identifier ?? '',
                organizationId: status.organization_id ?? '',
              })}
            </p>
          )}

          {status?.server_feature && !status.authenticated && <LoginForm onAuthenticated={handleAuthenticated} />}

          <p className="text-content-secondary text-xs">{t('settings.account.signOutAllDevicesDescription')}</p>
          <Button type="button" variant="danger" size="sm" onClick={() => setConfirmOpen(true)}>
            {t('settings.account.signOutAllDevicesButton')}
          </Button>
        </div>
      </Card>

      <Dialog open={confirmOpen} onClose={() => (loading ? undefined : setConfirmOpen(false))}>
        <DialogContent size="md">
          <DialogTitle>{t('settings.account.confirmTitle')}</DialogTitle>
          <DialogBody>
            <p className="text-content-secondary text-sm">{t('settings.account.confirmMessage')}</p>
          </DialogBody>
          <DialogFooter>
            <Button type="button" variant="ghost" size="sm" onClick={() => setConfirmOpen(false)} disabled={loading}>
              {t('settings.account.cancel')}
            </Button>
            <Button type="button" variant="danger" size="sm" isLoading={loading} onClick={() => void handleConfirm()}>
              {t('settings.account.confirmAction')}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </>
  )
}

/* ── View Setup Guide (reset onboarding) ── */

function ViewSetupGuideButton() {
  const { t } = useTranslation()
  const [loading, setLoading] = useState(false)

  const handleClick = useCallback(async () => {
    setLoading(true)
    try {
      if (IS_TAURI) {
        const { invoke } = await import('@tauri-apps/api/core')
        await invoke('reset_onboarding')
      }
      // Both Tauri and standalone: reload triggers onboarding check in App.tsx
      window.location.reload()
    } catch {
      // Standalone / dev mode — no Tauri runtime
      setLoading(false)
    }
  }, [])

  return (
    <Card variant="default" padding="lg">
      <div className="flex items-center justify-between">
        <div>
          <CardTitle className="mb-1">{t('settings.viewSetupGuide')}</CardTitle>
          <p className="text-content-secondary text-sm">{t('settings.viewSetupGuideDesc')}</p>
        </div>
        <Button type="button" variant="secondary" size="sm" isLoading={loading} onClick={handleClick}>
          {t('settings.viewSetupGuide')}
        </Button>
      </div>
    </Card>
  )
}
