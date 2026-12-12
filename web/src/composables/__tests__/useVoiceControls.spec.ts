import { describe, it, expect, vi, beforeEach } from 'vitest'

// BUG-20261212-056 回归锁：语音控制面失败诚实性——起动/保存/实时切换失败
// 不得再空 catch 静默（按钮点了没反应 / 持久化漂移无提示 / 实时开关无回
// 滚提示）。此前 updateSpeakerThreshold（VoiceTab，SFC 内函数，本 spec 不
// 覆盖）乐观置值无回滚；本 spec 钉 useVoiceControls 四臂的 toast 面与
// toggleRealtime 的回滚语义（同文件既有模范的对称完成）。

const requestMock = vi.fn()
vi.mock('../useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
}))

const toastError = vi.fn()
vi.mock('../useToast', () => ({
  useToast: () => ({
    info: vi.fn(),
    success: vi.fn(),
    warn: vi.fn(),
    error: (...args: any[]) => toastError(...args),
    remove: vi.fn(),
  }),
}))

import {
  useVoiceControls,
  _resetVoiceControlsForTest,
  voiceDictation,
  voicePlayback,
  voiceRealtime,
  sttReady,
  ttsReady,
} from '../useVoiceControls'

beforeEach(() => {
  requestMock.mockReset()
  toastError.mockClear()
  _resetVoiceControlsForTest()
})

describe('useVoiceControls 失败诚实面（BUG-20261212-056）', () => {
  it('听写起动失败：开关保持 false + toast.error 留痕', async () => {
    sttReady.value = true
    requestMock.mockRejectedValue('timeout: voice.stt_to_input_start')

    await useVoiceControls().toggleDictation()

    expect(voiceDictation.value).toBe(false)
    expect(toastError).toHaveBeenCalledWith(
      expect.stringContaining('听写启动失败'),
    )
  })

  it('配置保存失败（chat_config_set 拒绝）：toast.error 留痕', async () => {
    ttsReady.value = true
    requestMock.mockImplementation((_module: string, cmd: string) => {
      if (cmd === 'chat_config_get') return Promise.resolve({ realtime: { enabled: false } })
      if (cmd === 'chat_config_set') return Promise.reject('timeout: voice.chat_config_set')
      return Promise.resolve({})
    })

    await useVoiceControls().togglePlayback()
    // saveVoiceConfig 是 fire-and-forget（void 前缀），让微队列排干
    await new Promise((r) => setTimeout(r, 0))

    expect(voicePlayback.value).toBe(true)
    expect(toastError).toHaveBeenCalledWith(
      expect.stringContaining('语音配置保存失败'),
    )
  })

  it('实时切换失败（写盘拒绝）：双臂回滚 + toast.error 留痕', async () => {
    sttReady.value = true
    ttsReady.value = true
    requestMock.mockImplementation((_module: string, cmd: string) => {
      if (cmd === 'chat_config_get') return Promise.resolve({ realtime: { enabled: false } })
      return Promise.reject('timeout: voice.chat_config_set')
    })

    const vc = useVoiceControls()
    await vc.toggleRealtime()

    expect(voiceRealtime.value).toBe(false)
    expect(toastError).toHaveBeenCalledWith(
      expect.stringContaining('实时语音切换失败，已回滚'),
    )
  })

  it('实时切换成功：开关保持且零 error toast（happy path 不受扰）', async () => {
    sttReady.value = true
    ttsReady.value = true
    requestMock.mockImplementation((_module: string, cmd: string) => {
      if (cmd === 'chat_config_get') return Promise.resolve({ realtime: { enabled: false } })
      return Promise.resolve({})
    })

    await useVoiceControls().toggleRealtime()

    expect(voiceRealtime.value).toBe(true)
    expect(toastError).not.toHaveBeenCalled()
  })
})
