import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { useToast } from '../../composables/useToast'

// BUG-20261218-006 回归锁：语音页三个配置面（config.toml 整文件编辑器 /
// voice_config 13 字段 / config.chat.json realtime 段）读取失败 = 显式错误态 +
// 保存面停用。config_set 是整文件替换——旧形态读失败后编辑器带空白/陈旧内容
// 照样可保存；voice_config/realtime 读失败回落默认视图，任一改动触发防抖保存
// 把未知现状的其余字段整批覆写成默认值。

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
  initWSAPI: () => {},
}))
vi.mock('../../composables/useSSE', () => ({
  on: vi.fn(),
  off: vi.fn(),
}))
vi.mock('../../composables/useWebSocket', () => ({
  addMessageHandler: vi.fn(),
  removeMessageHandler: vi.fn(),
}))

import VoiceTab from '../VoiceTab.vue'

const FAIL = 'connection lost: websocket disconnected'

const REAL_TOML = '[stt]\nmodel = "paraformer"\n'
const REAL_TOML_EDITED = '[stt]\nmodel = "zipformer"\n'

const REAL_VCFG = {
  speaker_id: 3,
  volume: 0.7,
  speed: 1.1,
  capture_device: 'mic-a',
  playback_device: 'spk-b',
  stt_enabled: true,
  tts_enabled: false,
  punct_enabled: true,
  aec_enabled: true,
  aec_filter_length: 10,
  aec_preprocess: true,
  speaker_enabled: true,
  silence_timeout: 900,
}

const REAL_CHAT = {
  theme: 'dark',
  realtime: { enabled: false, stream_stt: true, two_pass: true, tts_relay: false, barge_in: true, spoken_form: false, voice_prompt: false },
  other_key: 'keep',
}

function sent(cmd: string) {
  return requestMock.mock.calls.filter(c => c[1] === cmd)
}

async function settle() {
  await new Promise(r => setTimeout(r, 650))
  await flushPromises()
}

function makeImpl(over: Record<string, (m: string, cmd: string, d?: any) => any> = {}) {
  requestMock.mockImplementation((m: string, cmd: string, d?: any) => {
    if (over[cmd]) return over[cmd](m, cmd, d)
    if (cmd === 'config_get') return Promise.resolve({ exists: true, content: REAL_TOML })
    if (cmd === 'config_set') return Promise.resolve({ success: true })
    if (cmd === 'voice_config_get') return Promise.resolve(REAL_VCFG)
    if (cmd === 'chat_config_get') return Promise.resolve(REAL_CHAT)
    if (cmd === 'status') return Promise.resolve({ runtime_ready: true })
    return Promise.resolve({})
  })
}

beforeEach(() => {
  requestMock.mockReset()
  useToast().toasts.splice(0)
  vi.useFakeTimers({ shouldAdvanceTime: true })
})

afterEach(() => {
  vi.useRealTimers()
  vi.restoreAllMocks()
})

describe('VoiceTab 读失败错误态（BUG-20261218-006）', () => {
  it('config_get 失败 → 编辑器错误行替身 + saveConfig 函数级拦截 + 重试恢复整文件保存', async () => {
    makeImpl({ config_get: () => Promise.reject(FAIL) })
    const w = mount(VoiceTab)
    await flushPromises()
    await w.findAll('button').find(b => b.text() === '查看配置')!.trigger('click')
    await flushPromises()
    const notice = w.find('[data-test="voice-config-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)
    // config.toml 编辑器（300px 高的 form-textarea）被错误行替身；页面上其他 textarea（TTS 输入等）不算
    const editorTa = w.findAll('textarea').filter(t => (t.element as HTMLTextAreaElement).style.minHeight === '300px')
    expect(editorTa.length).toBe(0)

    // 函数级闸：绕过停用编辑器直接 saveConfig（塞陈旧内容）也不得整文件覆盖
    const vm = w.vm as any
    vm.configExists = true
    vm.configContent = '[stale]'
    await vm.saveConfig()
    await flushPromises()
    expect(sent('config_set')).toHaveLength(0)

    // 重试成功 → 错误行消失、编辑器反映盘上现状
    makeImpl()
    await notice.find('button').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="voice-config-load-error"]').exists()).toBe(false)
    const ta = w.find('textarea')
    expect((ta.element as HTMLTextAreaElement).value).toBe(REAL_TOML)
    await ta.setValue(REAL_TOML_EDITED)
    await w.findAll('button').find(b => b.text() === '保存')!.trigger('click')
    await flushPromises()
    expect(sent('config_set')).toHaveLength(1)
    expect(sent('config_set')[0][2]).toEqual({ content: REAL_TOML_EDITED })
    w.unmount()
  })

  it('voice_config_get 失败 → 参数卡错误行 + 防抖保存函数级拦截 + 重试恢复', async () => {
    makeImpl({ voice_config_get: () => Promise.reject(FAIL) })
    const w = mount(VoiceTab)
    await flushPromises()
    const notice = w.find('[data-test="voice-vcfg-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)

    // 函数级闸：拨动任一参数触发防抖保存，读失败态下不得写默认视图
    requestMock.mockClear()
    ;(w.vm as any).volume = 0.5
    await settle()
    expect(sent('voice_config_set')).toHaveLength(0)

    // 重试成功 → 错误行消失、参数反映盘上现状（先消化回读触发的幂等回写）
    makeImpl()
    await notice.find('button').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="voice-vcfg-load-error"]').exists()).toBe(false)
    expect((w.vm as any).volume).toBe(0.7)
    await settle()
    requestMock.mockClear()

    // 阳性对照：读取恢复后同一防抖保存路径放行，载荷 = 现状 + 本地修改
    ;(w.vm as any).volume = 0.3
    await settle()
    expect(sent('voice_config_set')).toHaveLength(1)
    expect(sent('voice_config_set')[0][2]).toEqual({ ...REAL_VCFG, volume: 0.3 })
    w.unmount()
  })

  it('chat_config_get 失败 → 实时语音卡错误行 + 段保存函数级拦截 + 重试恢复 read-merge-write', async () => {
    makeImpl({ chat_config_get: () => Promise.reject(FAIL) })
    const w = mount(VoiceTab)
    await flushPromises()
    const notice = w.find('[data-test="voice-rt-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)

    // 函数级闸：拨总开关触发段保存，读失败态下不得以默认视图覆写
    requestMock.mockClear()
    ;(w.vm as any).rtEnabled = true
    await settle()
    expect(sent('chat_config_set')).toHaveLength(0)

    // 重试成功 → 错误行消失、开关反映盘上现状（消化回读触发的幂等回写）
    makeImpl()
    await notice.find('button').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="voice-rt-load-error"]').exists()).toBe(false)
    expect((w.vm as any).rtEnabled).toBe(false)
    await settle()
    requestMock.mockClear()

    // 阳性对照：拨总开关 → read-merge-write 保留段外键（other_key）
    ;(w.vm as any).rtEnabled = true
    await settle()
    expect(sent('chat_config_set')).toHaveLength(1)
    expect(sent('chat_config_set')[0][2]).toEqual({
      ...REAL_CHAT,
      realtime: { ...REAL_CHAT.realtime, enabled: true },
    })
    w.unmount()
  })

  it('读取成功 → 无错误行（回归护栏）', async () => {
    makeImpl()
    const w = mount(VoiceTab)
    await flushPromises()
    expect(w.findAll('.load-notice')).toHaveLength(0)
    w.unmount()
  })
})
