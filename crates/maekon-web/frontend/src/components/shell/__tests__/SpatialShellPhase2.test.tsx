import { act, fireEvent, renderHook, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import type { ReactNode } from 'react'
import { MemoryRouter, useLocation } from 'react-router-dom'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { renderWithProviders } from '../../../__tests__/helpers/render-helpers'
import {
  BackgroundTasksProvider,
  dispatchBackgroundTask,
  useBackgroundTasks,
} from '../../../contexts/BackgroundTasksContext'
import { ThemeProvider } from '../../../contexts/ThemeContext'
import { useKeyboardShortcuts } from '../../../hooks/useKeyboardShortcuts'
import { SettingsFormProvider, useSettingsFormContext } from '../../../pages/settings/SettingsFormContext'
import BackgroundTaskDrawer from '../BackgroundTaskDrawer'
import HubWorkspaceBar from '../HubWorkspaceBar'
import QuickSettingsModal from '../QuickSettingsModal'
import ShortcutsHelp from '../ShortcutsHelp'
import StatusBar from '../StatusBar'
import TitleBar from '../TitleBar'

vi.mock('../../../hooks/useSSE', () => ({
  useSSE: vi.fn(() => ({
    status: 'connected',
    latestMetrics: null,
    latestFrame: null,
    idleState: null,
    metricsHistory: [],
    connect: vi.fn(),
    disconnect: vi.fn(),
  })),
}))

function LocationProbe() {
  const location = useLocation()
  return <output data-testid="location-probe">{location.pathname}</output>
}

describe('Phase 2 Spatial Shell — HubWorkspaceBar, BackgroundTaskDrawer, QuickSettingsModal, Shortcuts', () => {
  afterEach(() => {
    vi.clearAllMocks()
    localStorage.clear()
  })

  it('navigates between the 4 hubs and segmented sub-destinations in 1 click', async () => {
    const user = userEvent.setup()
    renderWithProviders(
      <>
        <HubWorkspaceBar />
        <LocationProbe />
      </>,
      { routerProps: { initialEntries: ['/overview'] } },
    )

    expect(screen.getByTestId('hub-pill-now')).toHaveAttribute('aria-current', 'page')
    expect(screen.getByTestId('hub-subtab-overview')).toHaveAttribute('aria-current', 'page')

    // Jump to Memory hub -> /timeline/all
    await user.click(screen.getByTestId('hub-pill-memory'))
    expect(screen.getByTestId('location-probe')).toHaveTextContent('/timeline/all')
    expect(screen.getByTestId('hub-pill-memory')).toHaveAttribute('aria-current', 'page')

    // Switch sub-destination inside Memory hub -> /search
    await user.click(screen.getByTestId('hub-subtab-search'))
    expect(screen.getByTestId('location-probe')).toHaveTextContent('/search')
    expect(screen.getByTestId('hub-subtab-search')).toHaveAttribute('aria-current', 'page')
  })

  it('hides HubWorkspaceBar on /login and restores exact previous workspace route from /settings/*', async () => {
    const user = userEvent.setup()
    const { unmount } = renderWithProviders(<HubWorkspaceBar />, {
      routerProps: { initialEntries: ['/login'] },
    })
    expect(screen.queryByTestId('hub-workspace-bar')).not.toBeInTheDocument()
    unmount()

    function SettingsReturnHarness() {
      const location = useLocation()
      return (
        <>
          <HubWorkspaceBar />
          <LocationProbe />
          {location.pathname === '/search' && (
            <button
              type="button"
              data-testid="goto-full-settings"
              onClick={() => {
                window.history.pushState({}, '', '/settings/general')
              }}
            >
              go
            </button>
          )}
        </>
      )
    }

    renderWithProviders(<SettingsReturnHarness />, {
      routerProps: { initialEntries: ['/settings/general'] },
    })
    expect(screen.getByTestId('hub-return-workspace')).toBeInTheDocument()
    await user.click(screen.getByTestId('hub-return-workspace'))
    expect(screen.getByTestId('location-probe')).toHaveTextContent('/overview')
  })

  it('toggles non-modal BackgroundTaskDrawer from StatusBar without blocking workspace clicks', async () => {
    const user = userEvent.setup()
    const onWorkspaceClick = vi.fn()

    renderWithProviders(
      <BackgroundTasksProvider>
        <button type="button" data-testid="workspace-action" onClick={onWorkspaceClick}>
          Edit cell
        </button>
        <StatusBar />
        <BackgroundTaskDrawer />
      </BackgroundTasksProvider>,
    )

    expect(screen.queryByTestId('background-task-drawer')).not.toBeInTheDocument()

    // Open drawer from StatusBar trigger
    await user.click(screen.getByTestId('statusbar-tasks-trigger'))
    expect(screen.getByTestId('background-task-drawer')).toBeInTheDocument()

    // Non-modal proof: underlying workspace button remains directly clickable while drawer is open
    await user.click(screen.getByTestId('workspace-action'))
    expect(onWorkspaceClick).toHaveBeenCalledOnce()

    // Dispatch running + completed tasks via custom event bridge
    act(() => {
      dispatchBackgroundTask({
        id: 'export-xlsx',
        title: 'Exporting monthly activity XLSX',
        status: 'running',
        progress: 65,
      })
      dispatchBackgroundTask({
        id: 'diag-bundle',
        title: 'Diagnostic archive ready',
        status: 'completed',
        progress: 100,
      })
    })

    expect(screen.getByTestId('background-task-item-export-xlsx')).toBeInTheDocument()
    expect(screen.getByTestId('background-task-item-diag-bundle')).toBeInTheDocument()
    expect(screen.getByTestId('statusbar-tasks-trigger')).toHaveTextContent('1')

    // Clear completed keeps running task alive
    await user.click(screen.getByTestId('task-drawer-clear-completed'))
    expect(screen.queryByTestId('background-task-item-diag-bundle')).not.toBeInTheDocument()
    expect(screen.getByTestId('background-task-item-export-xlsx')).toBeInTheDocument()
  })

  it('makes nested SettingsFormProvider idempotent and opens QuickSettingsModal without changing URL', async () => {
    const user = userEvent.setup()
    const capturedContexts: unknown[] = []

    function ContextIdentityProbe({ slot }: { slot: string }) {
      const ctx = useSettingsFormContext()
      capturedContexts.push({ slot, ctx })
      return null
    }

    renderWithProviders(
      <SettingsFormProvider>
        <ContextIdentityProbe slot="outer" />
        <SettingsFormProvider>
          <ContextIdentityProbe slot="inner" />
        </SettingsFormProvider>
      </SettingsFormProvider>,
    )

    const outerEntry = capturedContexts.find((entry) => (entry as { slot: string }).slot === 'outer') as {
      ctx: unknown
    }
    const innerEntry = capturedContexts.find((entry) => (entry as { slot: string }).slot === 'inner') as {
      ctx: unknown
    }
    expect(outerEntry.ctx).toBe(innerEntry.ctx)

    const onOpenQuickSettings = vi.fn()
    const { unmount } = renderWithProviders(
      <>
        <TitleBar onSearchOpen={vi.fn()} onQuickSettingsOpen={onOpenQuickSettings} />
        <LocationProbe />
      </>,
      { routerProps: { initialEntries: ['/timeline/all'] } },
    )
    await user.click(screen.getByTestId('titlebar-quick-settings'))
    expect(onOpenQuickSettings).toHaveBeenCalledOnce()
    expect(screen.getByTestId('location-probe')).toHaveTextContent('/timeline/all')
    unmount()

    const onClose = vi.fn()
    renderWithProviders(
      <>
        <QuickSettingsModal isOpen onClose={onClose} initialTab="general" />
        <LocationProbe />
      </>,
      { routerProps: { initialEntries: ['/timeline/all'] } },
    )

    expect(screen.getByTestId('quick-settings-modal')).toBeInTheDocument()
    expect(screen.getByTestId('location-probe')).toHaveTextContent('/timeline/all')

    // Filter settings categories in left rail
    await user.type(screen.getByTestId('quick-settings-search'), 'Audio')
    expect(screen.getByTestId('quick-settings-tab-audio')).toBeInTheDocument()
    expect(screen.queryByTestId('quick-settings-tab-sync')).not.toBeInTheDocument()

    // Switch tab & jump to full settings page when requested
    await user.click(screen.getByTestId('quick-settings-tab-audio'))
    await user.click(screen.getByTestId('quick-settings-open-full'))
    expect(onClose).toHaveBeenCalledOnce()
    expect(screen.getByTestId('location-probe')).toHaveTextContent('/settings/audio')
  })

  it('routes Ctrl+,, Ctrl+J, and Alt+1..4 while suppressing Alt+1..4 inside inputs and IME composition', () => {
    const onToggleQuickSettings = vi.fn()
    const onToggleTaskDrawer = vi.fn()
    const onJumpHub = vi.fn()

    const wrapper = ({ children }: { children: ReactNode }) => <MemoryRouter>{children}</MemoryRouter>
    renderHook(
      () =>
        useKeyboardShortcuts({
          onToggleQuickSettings,
          onToggleTaskDrawer,
          onJumpHub,
        }),
      { wrapper },
    )

    const input = document.createElement('input')

    // Modifier shortcuts work even when focused in an input
    const commaEvent = new KeyboardEvent('keydown', { key: ',', ctrlKey: true, bubbles: true, cancelable: true })
    Object.defineProperty(commaEvent, 'target', { value: input })
    window.dispatchEvent(commaEvent)
    expect(onToggleQuickSettings).toHaveBeenCalledOnce()

    const drawerEvent = new KeyboardEvent('keydown', { key: 'j', ctrlKey: true, bubbles: true, cancelable: true })
    Object.defineProperty(drawerEvent, 'target', { value: input })
    window.dispatchEvent(drawerEvent)
    expect(onToggleTaskDrawer).toHaveBeenCalledOnce()

    // Negative control 1: Alt+2 inside <input> is suppressed
    const altInInput = new KeyboardEvent('keydown', { key: '2', altKey: true, bubbles: true, cancelable: true })
    Object.defineProperty(altInInput, 'target', { value: input })
    window.dispatchEvent(altInInput)
    expect(onJumpHub).not.toHaveBeenCalled()

    // Negative control 2: Alt+2 during IME composition is suppressed
    const altComposing = new KeyboardEvent('keydown', {
      key: '2',
      altKey: true,
      isComposing: true,
      bubbles: true,
      cancelable: true,
    })
    window.dispatchEvent(altComposing)
    expect(onJumpHub).not.toHaveBeenCalled()

    // Positive control: Alt+1..4 on workspace body jumps to hubs 0..3
    fireEvent.keyDown(document.body, { key: '1', altKey: true })
    fireEvent.keyDown(document.body, { key: '4', altKey: true })
    expect(onJumpHub).toHaveBeenNthCalledWith(1, 0)
    expect(onJumpHub).toHaveBeenNthCalledWith(2, 3)
  })

  it('toggles global showShortcutHints directly from ShortcutsHelp switch', async () => {
    const user = userEvent.setup()
    renderWithProviders(
      <ThemeProvider>
        <ShortcutsHelp onClose={vi.fn()} />
        <HubWorkspaceBar />
      </ThemeProvider>,
      { routerProps: { initialEntries: ['/overview'] } },
    )

    // Hidden on Hub pills by default for everyday clarity
    expect(screen.getByTestId('hub-pill-now').querySelector('kbd')).toBeNull()

    // Enable shortcut hints from ShortcutsHelp switch
    const toggle = screen.getByTestId('shortcuts-hint-toggle')
    expect(toggle).toHaveAttribute('aria-checked', 'false')
    await user.click(toggle)
    expect(toggle).toHaveAttribute('aria-checked', 'true')

    // Hub pills now display machined <kbd> hints
    expect(screen.getByTestId('hub-pill-now').querySelectorAll('kbd')).toHaveLength(2)
  })

  it('useBackgroundTasks returns safe no-op state when used without BackgroundTasksProvider', () => {
    const { result } = renderHook(() => useBackgroundTasks())
    expect(result.current.tasks).toEqual([])
    expect(result.current.activeCount).toBe(0)
    expect(result.current.isOpen).toBe(false)
  })
})
