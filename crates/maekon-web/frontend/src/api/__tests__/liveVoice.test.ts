import { beforeEach, describe, expect, it, vi } from 'vitest'
import { createLiveVoiceTransport } from '../liveVoice'

const invoke = vi.hoisted(() => vi.fn())
vi.mock('@tauri-apps/api/core', () => ({ invoke }))

const sessionId = '12000000-ffff-4343-8111-e5d1507001da'

describe('createLiveVoiceTransport', () => {
  beforeEach(() => {
    invoke.mockReset()
  })

  it('stays silent on teardown when no voice turn was ever opened', async () => {
    const transport = createLiveVoiceTransport(sessionId)
    await transport.teardown?.()
    expect(invoke).not.toHaveBeenCalled()
  })

  it('binds native turn numbers across open and release and prevents duplicate release replay', async () => {
    invoke
      .mockResolvedValueOnce({
        outcome: 'voice',
        voice: { state: 'opened', session_generation: 1, turn_number: 7 },
      })
      .mockResolvedValueOnce({
        outcome: 'voice',
        voice: {
          state: 'completed',
          session_generation: 1,
          turn_number: 7,
          outcome: { kind: 'transcript', text: '이번 달 단가 보여 줘' },
        },
      })

    const transport = createLiveVoiceTransport(sessionId)
    expect(await transport.open(1, 1)).toEqual({ ok: true })
    expect(await transport.release(1, 1)).toEqual({
      kind: 'transcript',
      text: '이번 달 단가 보여 줘',
    })
    expect(invoke).toHaveBeenNthCalledWith(1, 'review_purchase_quote', {
      request: {
        action: 'voice',
        command: { action: 'open', session_id: sessionId, voice_consented: true },
      },
    })
    expect(invoke).toHaveBeenNthCalledWith(2, 'review_purchase_quote', {
      request: {
        action: 'voice',
        command: { action: 'release', session_id: sessionId, turn_number: 7, voice_consented: true },
      },
    })

    // Replaying release on the same turn fails closed without another native call.
    expect(await transport.release(1, 1)).toEqual({ kind: 'cancelled', reason: 'session_ended' })
    expect(invoke).toHaveBeenCalledTimes(2)
  })

  it('maps native rejection reasons and fails closed on malformed or throwing IPC replies', async () => {
    const transport = createLiveVoiceTransport(sessionId)

    for (const [nativeReason, expected] of [
      ['model_not_installed', 'model_not_installed'],
      ['cloud_fallback_forbidden', 'cloud_fallback_forbidden'],
      ['capture_paused', 'capture_paused'],
      ['system_sleeping', 'capture_paused'],
      ['session_inactive', 'window_unfocused'],
      ['device_unavailable', 'device_unavailable'],
    ] as const) {
      invoke.mockResolvedValueOnce({
        outcome: 'voice',
        voice: { state: 'rejected', reason: nativeReason },
      })
      expect(await transport.open(1, 1)).toEqual({ ok: false, reason: expected })
    }

    invoke.mockRejectedValueOnce(new Error('bridge error'))
    expect(await transport.open(1, 2)).toEqual({ ok: false, reason: 'device_unavailable' })

    await transport.abort(1, 2, 'escape')
    await transport.teardown?.()
    expect(invoke).toHaveBeenLastCalledWith('review_purchase_quote', {
      request: { action: 'voice', command: { action: 'teardown' } },
    })
  })
})
