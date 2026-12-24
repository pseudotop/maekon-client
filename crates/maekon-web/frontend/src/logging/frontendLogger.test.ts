import { afterEach, describe, expect, it, vi } from 'vitest'

const invoke = vi.hoisted(() => vi.fn())

vi.mock('@tauri-apps/api/core', () => ({ invoke }))
vi.mock('../utils/platform', () => ({ IS_TAURI: true }))

describe('frontend log bridge', () => {
  afterEach(() => {
    vi.restoreAllMocks()
  })

  it('does not send the report of a refused log back through the bridge', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
    // A window without the permission refuses every call. Accepting after a few keeps a
    // regression from hanging the test run.
    for (let i = 0; i < 5; i += 1) invoke.mockRejectedValueOnce(new Error('not allowed'))
    invoke.mockResolvedValue(undefined)

    const { installFrontendLogBridge } = await import('./frontendLogger')
    installFrontendLogBridge('overlay')
    console.warn('first warning')

    await vi.waitFor(() => expect(warn).toHaveBeenCalledWith('record_frontend_log failed:', expect.any(Error)))
    await new Promise((resolve) => setTimeout(resolve, 20))

    expect(invoke).toHaveBeenCalledTimes(1)
  })
})
