import { lazy, Suspense, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { useNavigate } from 'react-router-dom'
import { CapturePermissionNotice } from './components/CapturePermissionNotice'
import { DevToolbar } from './components/DevToolbar'
import { MicrophoneUpgradeNotice } from './components/MicrophoneUpgradeNotice'
import {
  ActivityBar,
  BackgroundTaskDrawer,
  CommandPalette,
  HubSnapBottomBar,
  HubWorkspaceBar,
  QuickSettingsModal,
  ShortcutsHelp,
  SidePanel,
  StatusBar,
  SyntheticDataBadge,
  TitleBar,
} from './components/shell'
import { ToastContainer } from './components/ui'
import { BackgroundTasksProvider, useBackgroundTasks } from './contexts/BackgroundTasksContext'
import { DeepFocusHandoffBanner, DeepFocusHandoffProvider } from './contexts/DeepFocusHandoffContext'
import { ShellLayoutProvider } from './contexts/ShellLayoutContext'
import { useCommandPalette } from './hooks/useCommandPalette'
import { useKeyboardShortcuts } from './hooks/useKeyboardShortcuts'
import { useResetScrollOnPath } from './hooks/useResetScrollOnPath'
import { useShellLayout } from './hooks/useShellLayout'
import { useTauriEventBridge } from './hooks/useTauriEventBridge'
import { SettingsFormProvider } from './pages/settings/SettingsFormContext'
import { LUMINA_HUBS, PersistentRouteRenderer, useCurrentGroup, useCurrentRoute } from './routes'
import { layout } from './styles/tokens'
import { cn } from './utils/cn'

const Onboarding = lazy(() => import('./pages/Onboarding'))

function AppShellContent() {
  const { t } = useTranslation()
  const navigate = useNavigate()
  const { sidebarWidth, sidebarCollapsed, toggleSidebar, onResizeStart, onResizeByKeyboard } = useShellLayout()
  const { node: currentRoute } = useCurrentRoute()
  const activeGroup = useCurrentGroup()
  const { isOpen: isPaletteOpen, open: openPalette, close: closePalette, toggle: togglePalette } = useCommandPalette()
  const {
    isOpen: isTaskDrawerOpen,
    closeDrawer: closeTaskDrawer,
    toggleDrawer: toggleTaskDrawer,
  } = useBackgroundTasks()
  const [isHelpOpen, setIsHelpOpen] = useState(false)
  const [isQuickSettingsOpen, setIsQuickSettingsOpen] = useState(false)
  const mainContentRef = useRef<HTMLElement>(null)
  const openHelp = useCallback(() => setIsHelpOpen(true), [])
  const closeHelp = useCallback(() => setIsHelpOpen(false), [])
  const openQuickSettings = useCallback(() => setIsQuickSettingsOpen(true), [])
  const closeQuickSettings = useCallback(() => setIsQuickSettingsOpen(false), [])
  const toggleQuickSettings = useCallback(() => setIsQuickSettingsOpen((prev) => !prev), [])
  const jumpHub = useCallback(
    (hubIndex: 0 | 1 | 2 | 3) => {
      const targetHub = LUMINA_HUBS[hubIndex]
      if (targetHub) {
        navigate(targetHub.defaultPath)
      }
    },
    [navigate],
  )

  // Drive --sidebar-width from both the user toggle AND the presence of any
  // sidebar content.  SidePanel has two modes:
  //   (1) inside a nav group → shows the full group tree (always has content)
  //   (2) on a bottom route with children → shows the route's children
  //       (Settings/Privacy)
  // Anything else (e.g. a hypothetical childless bottom route) collapses the
  // grid column to 0 so <main> fills the viewport without a phantom 260px
  // cell.  useLayoutEffect so the first paint already has the correct width.
  const routeHasChildren = (currentRoute.children?.length ?? 0) > 0
  const sidebarHasContent = activeGroup !== null || routeHasChildren
  const sidebarHidden = sidebarCollapsed || !sidebarHasContent
  useLayoutEffect(() => {
    const width = sidebarHidden ? 0 : sidebarWidth
    if (!Number.isFinite(width)) return
    document.documentElement.style.setProperty('--sidebar-width', `${width}px`)
  }, [sidebarHidden, sidebarWidth])

  const shortcutHandlers = useMemo(
    () => ({
      onEscape: () => {
        if (isPaletteOpen) closePalette()
        else if (isQuickSettingsOpen) closeQuickSettings()
        else if (isHelpOpen) closeHelp()
        else if (isTaskDrawerOpen) closeTaskDrawer()
      },
      onToggleSidebar: toggleSidebar,
      onTogglePalette: togglePalette,
      onToggleQuickSettings: toggleQuickSettings,
      onToggleTaskDrawer: toggleTaskDrawer,
      onJumpHub: jumpHub,
      onHelp: openHelp,
    }),
    [
      isPaletteOpen,
      closePalette,
      isQuickSettingsOpen,
      closeQuickSettings,
      isHelpOpen,
      closeHelp,
      isTaskDrawerOpen,
      closeTaskDrawer,
      toggleSidebar,
      togglePalette,
      toggleQuickSettings,
      toggleTaskDrawer,
      jumpHub,
      openHelp,
    ],
  )

  useKeyboardShortcuts(shortcutHandlers)
  useTauriEventBridge()
  useResetScrollOnPath(mainContentRef)

  // Background watchdog for 30m timed capture pause so capture still auto-resumes
  // at t=0 even if the floating tracking-panel WebView was hidden/destroyed.
  useEffect(() => {
    const key = 'maekon.lumina.timedPauseUntilMs'
    const timer = window.setInterval(() => {
      try {
        const raw = window.localStorage.getItem(key)
        if (!raw) return
        const untilMs = Number(raw)
        if (!Number.isFinite(untilMs)) {
          window.localStorage.removeItem(key)
          return
        }
        if (Date.now() < untilMs) return
        window.localStorage.removeItem(key)
        void (async () => {
          try {
            const { invoke } = await import('@tauri-apps/api/core')
            const status = await invoke<{ paused?: boolean }>('get_capture_status')
            if (status?.paused) {
              await invoke('toggle_capture_pause')
            }
          } catch {
            /* non-Tauri browser fallback */
          }
        })()
      } catch {
        /* storage restricted fallback */
      }
    }, 1000)
    return () => window.clearInterval(timer)
  }, [])

  return (
    <ShellLayoutProvider sidebarCollapsed={sidebarCollapsed}>
      <div className={cn('app-shell bg-surface-sunken text-content', sidebarHidden && 'sidebar-hidden')}>
        {/* Skip navigation link for keyboard users (WCAG 2.4.1) */}
        <a
          href="#main-content"
          className="sr-only focus-visible:not-sr-only focus-visible:absolute focus-visible:top-2 focus-visible:left-2 focus-visible:z-tooltip focus-visible:rounded focus-visible:bg-brand-signal focus-visible:px-4 focus-visible:py-2 focus-visible:text-sm focus-visible:text-white"
        >
          {t('shell.skipToContent', 'Skip to main content')}
        </a>

        <TitleBar onSearchOpen={openPalette} onQuickSettingsOpen={openQuickSettings} />

        {/*
          #9611 WD-02.3: the synthetic-data label lives HERE, above the router
          and outside <main>, so no route change, modal, or route-level error
          boundary can unmount it. A viewer looking at a screenshot of any
          screen in a demo session must be able to tell the data is not real —
          not only on the one page that fetched it.
        */}
        <SyntheticDataBadge />

        <ActivityBar onToggleSidebar={toggleSidebar} sidebarCollapsed={sidebarCollapsed} />

        <SidePanel
          collapsed={sidebarCollapsed}
          width={sidebarWidth}
          onResizeStart={onResizeStart}
          onResizeByKeyboard={onResizeByKeyboard}
          onCollapse={toggleSidebar}
          onSearchOpen={openPalette}
        />

        <main
          ref={mainContentRef}
          id="main-content"
          className={cn('min-w-0 overflow-y-auto', layout.mainContent.bg)}
          aria-label={t('appShell.mainContent', 'Main content')}
        >
          <HubWorkspaceBar />
          <DeepFocusHandoffBanner />
          <CapturePermissionNotice />
          <MicrophoneUpgradeNotice />
          <PersistentRouteRenderer />
        </main>

        <HubSnapBottomBar />
        <StatusBar />

        <CommandPalette
          isOpen={isPaletteOpen}
          onClose={closePalette}
          onToggleSidebar={toggleSidebar}
          onOpenQuickSettings={openQuickSettings}
          onToggleTaskDrawer={toggleTaskDrawer}
        />
        <QuickSettingsModal isOpen={isQuickSettingsOpen} onClose={closeQuickSettings} />
        <BackgroundTaskDrawer />
        {isHelpOpen && <ShortcutsHelp onClose={closeHelp} />}
        <ToastContainer />
        <DevToolbar />
      </div>
    </ShellLayoutProvider>
  )
}

function AppShell() {
  return (
    <SettingsFormProvider>
      <BackgroundTasksProvider>
        <DeepFocusHandoffProvider>
          <AppShellContent />
        </DeepFocusHandoffProvider>
      </BackgroundTasksProvider>
    </SettingsFormProvider>
  )
}

function App() {
  const [onboardingDone, setOnboardingDone] = useState<boolean | null>(null)

  useEffect(() => {
    import('@tauri-apps/api/core')
      .then(({ invoke }) => invoke<{ completed: boolean }>('get_onboarding_status'))
      .then((r) => setOnboardingDone(r.completed))
      .catch((e) => {
        console.debug('get_onboarding_status failed (standalone/dev mode):', e)
        setOnboardingDone(true)
      })
  }, [])

  if (onboardingDone === null) return null
  if (!onboardingDone) {
    return (
      <Suspense fallback={null}>
        <Onboarding onComplete={() => setOnboardingDone(true)} />
      </Suspense>
    )
  }

  return <AppShell />
}

export default App
