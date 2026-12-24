import { createContext, type ReactNode, useCallback, useContext, useEffect, useMemo, useState } from 'react'

export type BackgroundTaskStatus = 'running' | 'completed' | 'failed'

export interface BackgroundTaskItem {
  id: string
  title: string
  detail?: string
  status: BackgroundTaskStatus
  /** Optional 0..100 completion percentage. */
  progress?: number
  actionLabel?: string
  actionPath?: string
  updatedAt: string
}

export interface UpsertBackgroundTaskInput {
  id: string
  title: string
  detail?: string
  status?: BackgroundTaskStatus
  progress?: number
  actionLabel?: string
  actionPath?: string
  /** Automatically open the non-modal drawer when this task starts. */
  openOnEnqueue?: boolean
}

export interface BackgroundTasksContextValue {
  tasks: readonly BackgroundTaskItem[]
  activeCount: number
  completedCount: number
  isOpen: boolean
  openDrawer: () => void
  closeDrawer: () => void
  toggleDrawer: () => void
  upsertTask: (input: UpsertBackgroundTaskInput) => void
  dismissTask: (id: string) => void
  clearCompleted: () => void
}

export const BACKGROUND_TASK_CUSTOM_EVENT = 'maekon:background-task'

const noop = () => {}

const FALLBACK_CONTEXT_VALUE: BackgroundTasksContextValue = {
  tasks: [],
  activeCount: 0,
  completedCount: 0,
  isOpen: false,
  openDrawer: noop,
  closeDrawer: noop,
  toggleDrawer: noop,
  upsertTask: noop,
  dismissTask: noop,
  clearCompleted: noop,
}

const BackgroundTasksContext = createContext<BackgroundTasksContextValue | null>(null)

function clampProgress(progress: number | undefined): number | undefined {
  if (progress === undefined || !Number.isFinite(progress)) {
    return undefined
  }
  return Math.max(0, Math.min(100, progress))
}

function BackgroundTasksProviderInner({
  children,
  initialTasks = [],
  defaultOpen = false,
}: {
  children: ReactNode
  initialTasks?: BackgroundTaskItem[]
  defaultOpen?: boolean
}) {
  const [tasks, setTasks] = useState<BackgroundTaskItem[]>(initialTasks)
  const [isOpen, setIsOpen] = useState<boolean>(defaultOpen)

  const openDrawer = useCallback(() => setIsOpen(true), [])
  const closeDrawer = useCallback(() => setIsOpen(false), [])
  const toggleDrawer = useCallback(() => setIsOpen((prev) => !prev), [])

  const upsertTask = useCallback((input: UpsertBackgroundTaskInput) => {
    const nowIso = new Date().toISOString()
    setTasks((prev) => {
      const existingIndex = prev.findIndex((item) => item.id === input.id)
      const nextItem: BackgroundTaskItem = {
        id: input.id,
        title: input.title,
        detail: input.detail ?? (existingIndex >= 0 ? prev[existingIndex].detail : undefined),
        status: input.status ?? (existingIndex >= 0 ? prev[existingIndex].status : 'running'),
        progress: clampProgress(input.progress ?? (existingIndex >= 0 ? prev[existingIndex].progress : undefined)),
        actionLabel: input.actionLabel ?? (existingIndex >= 0 ? prev[existingIndex].actionLabel : undefined),
        actionPath: input.actionPath ?? (existingIndex >= 0 ? prev[existingIndex].actionPath : undefined),
        updatedAt: nowIso,
      }
      if (existingIndex === -1) {
        return [nextItem, ...prev]
      }
      const copy = [...prev]
      copy[existingIndex] = nextItem
      return copy
    })
    if (input.openOnEnqueue) {
      setIsOpen(true)
    }
  }, [])

  const dismissTask = useCallback((id: string) => {
    setTasks((prev) => prev.filter((task) => task.id !== id))
  }, [])

  const clearCompleted = useCallback(() => {
    setTasks((prev) => prev.filter((task) => task.status === 'running'))
  }, [])

  useEffect(() => {
    if (typeof window === 'undefined') {
      return
    }
    const handleTaskEvent = (event: Event) => {
      const custom = event as CustomEvent<UpsertBackgroundTaskInput | undefined>
      const detail = custom.detail
      if (!detail || typeof detail.id !== 'string' || typeof detail.title !== 'string') {
        return
      }
      upsertTask(detail)
    }
    window.addEventListener(BACKGROUND_TASK_CUSTOM_EVENT, handleTaskEvent)
    return () => window.removeEventListener(BACKGROUND_TASK_CUSTOM_EVENT, handleTaskEvent)
  }, [upsertTask])

  const activeCount = useMemo(() => tasks.filter((task) => task.status === 'running').length, [tasks])
  const completedCount = useMemo(() => tasks.filter((task) => task.status !== 'running').length, [tasks])

  const value = useMemo<BackgroundTasksContextValue>(
    () => ({
      tasks,
      activeCount,
      completedCount,
      isOpen,
      openDrawer,
      closeDrawer,
      toggleDrawer,
      upsertTask,
      dismissTask,
      clearCompleted,
    }),
    [
      tasks,
      activeCount,
      completedCount,
      isOpen,
      openDrawer,
      closeDrawer,
      toggleDrawer,
      upsertTask,
      dismissTask,
      clearCompleted,
    ],
  )

  return <BackgroundTasksContext.Provider value={value}>{children}</BackgroundTasksContext.Provider>
}

export interface BackgroundTasksProviderProps {
  children: ReactNode
  initialTasks?: BackgroundTaskItem[]
  defaultOpen?: boolean
}

export function BackgroundTasksProvider({ children, initialTasks, defaultOpen }: BackgroundTasksProviderProps) {
  const existing = useContext(BackgroundTasksContext)
  if (existing && initialTasks === undefined && defaultOpen === undefined) {
    return <>{children}</>
  }
  return (
    <BackgroundTasksProviderInner initialTasks={initialTasks} defaultOpen={defaultOpen}>
      {children}
    </BackgroundTasksProviderInner>
  )
}

/**
 * Safe hook for shell components (e.g., StatusBar) that may also render in
 * isolated unit tests without an outer BackgroundTasksProvider.
 */
export function useBackgroundTasks(): BackgroundTasksContextValue {
  return useContext(BackgroundTasksContext) ?? FALLBACK_CONTEXT_VALUE
}

export function dispatchBackgroundTask(input: UpsertBackgroundTaskInput): void {
  if (typeof window === 'undefined') {
    return
  }
  window.dispatchEvent(new CustomEvent<UpsertBackgroundTaskInput>(BACKGROUND_TASK_CUSTOM_EVENT, { detail: input }))
}
