/**
 * #14321 — backup transfers (create and restore).
 *
 * Restore used to read the chosen file into a string, parse it and serialize
 * it again before sending, holding a large archive in renderer memory several
 * times over. Both transfers also went through the shared request path, which
 * aborts after 10 s and sends the request again up to twice. These checks pin
 * the dedicated path: the file object itself is the body, one long timeout,
 * no retry, and demo mode routed explicitly.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

const apiBase = vi.hoisted(() => ({
  resolveApiUrl: vi.fn(async (url: string) => url),
  resolveLocalAuthToken: vi.fn(async () => 'refreshed-token'),
  withResolvedLocalAuthHeaders: vi.fn(async (init?: RequestInit, _options?: { forceRefresh?: boolean }) => init ?? {}),
}))

const standalone = vi.hoisted(() => ({
  handleStandaloneRequest: vi.fn(async (): Promise<Response | null> => null),
  isStandaloneModeEnabled: vi.fn(() => false),
}))

vi.mock('../../utils/api-base', () => ({
  resolveApiUrl: apiBase.resolveApiUrl,
  resolveLocalAuthToken: apiBase.resolveLocalAuthToken,
  withResolvedLocalAuthHeaders: apiBase.withResolvedLocalAuthHeaders,
}))

vi.mock('../standalone', () => ({
  handleStandaloneRequest: standalone.handleStandaloneRequest,
  isStandaloneModeEnabled: standalone.isStandaloneModeEnabled,
}))

import { ApiClientError, BACKUP_TRANSFER_TIMEOUT_MS, downloadBackup, restoreBackup } from '../client'

const SHARED_TIMEOUT_MS = 10_000

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } })
}

const restored = {
  success: true,
  restored: { settings: false, tags: 1, frame_tags: 0, events: 0, frames: 3 },
  errors: [],
}

describe('backup transfers', () => {
  const fetchMock = vi.fn<typeof fetch>()

  beforeEach(() => {
    fetchMock.mockReset()
    apiBase.withResolvedLocalAuthHeaders.mockClear()
    standalone.handleStandaloneRequest.mockReset()
    standalone.handleStandaloneRequest.mockResolvedValue(null)
    standalone.isStandaloneModeEnabled.mockReturnValue(false)
    vi.stubGlobal('fetch', fetchMock)
  })

  afterEach(() => {
    vi.useRealTimers()
    vi.unstubAllGlobals()
  })

  it('restore sends the chosen file itself as the body, unread', async () => {
    const file = new File(['{"metadata":{"version":"1.0"}}'], 'backup.json', { type: 'application/json' })
    // jsdom's File has no `text()`; give this one a spy so a read would show.
    const read = vi.fn(async () => '')
    Object.defineProperty(file, 'text', { value: read })
    fetchMock.mockResolvedValueOnce(json(restored))

    const result = await restoreBackup(file)

    expect(result.restored.frames).toBe(3)
    expect(fetchMock).toHaveBeenCalledOnce()
    const [url, init] = fetchMock.mock.calls[0]
    expect(url).toBe('/api/backup/restore')
    expect(init?.method).toBe('POST')
    expect(init?.body).toBe(file)
    expect(read).not.toHaveBeenCalled()
  })

  it.each([
    ['restore', () => restoreBackup(new Blob(['{}']))],
    ['download', () => downloadBackup({ include_frames: true })],
  ])('%s keeps waiting past the shared timeout and is not sent again', async (_name, start) => {
    vi.useFakeTimers()
    let signal: AbortSignal | undefined
    fetchMock.mockImplementationOnce(
      (_url, init) =>
        new Promise<Response>((_resolve, reject) => {
          signal = init?.signal ?? undefined
          signal?.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError')))
        }),
    )
    const outcome = start().then(
      () => 'resolved',
      (error: unknown) => error,
    )

    await vi.advanceTimersByTimeAsync(SHARED_TIMEOUT_MS * 6)
    expect(signal?.aborted).toBe(false)

    await vi.advanceTimersByTimeAsync(BACKUP_TRANSFER_TIMEOUT_MS)
    expect(signal?.aborted).toBe(true)
    expect(await outcome).toBeInstanceOf(DOMException)
    expect(fetchMock).toHaveBeenCalledOnce()
  })

  it('a failed restore is reported, not sent again', async () => {
    fetchMock.mockRejectedValueOnce(new TypeError('network down'))

    await expect(restoreBackup(new Blob(['{}']))).rejects.toThrow('network down')

    expect(fetchMock).toHaveBeenCalledOnce()
    expect(standalone.handleStandaloneRequest).not.toHaveBeenCalled()
  })

  it('a refused archive surfaces the server reason as an ApiClientError', async () => {
    fetchMock.mockResolvedValueOnce(
      json(
        {
          code: 'validation.invalid_arguments',
          error: 'Not a valid Maekon backup: missing field `metadata`',
          status: 422,
        },
        422,
      ),
    )

    const error = await restoreBackup(new Blob(['{}'])).catch((caught: unknown) => caught)

    expect(error).toBeInstanceOf(ApiClientError)
    expect((error as ApiClientError).status).toBe(422)
    expect((error as ApiClientError).message).toContain('Not a valid Maekon backup')
    expect(fetchMock).toHaveBeenCalledOnce()
  })

  it('a server failure on download is reported, not retried or replaced with demo data', async () => {
    fetchMock.mockResolvedValueOnce(
      json({ code: 'internal.generic', error: 'Internal server error', status: 500 }, 500),
    )

    await expect(downloadBackup()).rejects.toBeInstanceOf(ApiClientError)

    expect(fetchMock).toHaveBeenCalledOnce()
    expect(standalone.handleStandaloneRequest).not.toHaveBeenCalled()
  })

  it('sends the same file once more with a refreshed local token after a 401', async () => {
    const file = new Blob(['{}'])
    fetchMock.mockResolvedValueOnce(new Response(null, { status: 401 })).mockResolvedValueOnce(json(restored))

    await restoreBackup(file)

    expect(fetchMock).toHaveBeenCalledTimes(2)
    expect(fetchMock.mock.calls[1][1]?.body).toBe(file)
    expect(apiBase.withResolvedLocalAuthHeaders).toHaveBeenNthCalledWith(1, expect.anything(), {
      forceRefresh: false,
    })
    expect(apiBase.withResolvedLocalAuthHeaders).toHaveBeenNthCalledWith(2, expect.anything(), {
      forceRefresh: true,
    })
  })

  it('demo mode answers from the standalone handler without a live request', async () => {
    standalone.isStandaloneModeEnabled.mockReturnValue(true)
    standalone.handleStandaloneRequest.mockResolvedValueOnce(json(restored))

    const result = await restoreBackup(new Blob(['{}']))

    expect(result.success).toBe(true)
    expect(fetchMock).not.toHaveBeenCalled()
  })
})
