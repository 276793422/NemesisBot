import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach } from 'vitest'

// WebChatCard（M1.5 webchat 进程内通道批）：
// - status 成功 → 卡片渲染 + 站点按钮/徽标投影；
// - status 失败（引擎未装配/feature 裁剪）→ 卡片整体隐藏；
// - 启用 → webchat.enable（set_default 缺省 true）→ 成功后刷新；
// - 停用 → confirm 拒绝则不发；确认后 webchat.disable；
// - 设为默认 → models.set_default（目标 = model_ids[0] 裸形态条目）。

const wsapiRequest = vi.fn()
const toastFns = { info: vi.fn(), success: vi.fn(), warn: vi.fn(), error: vi.fn() }

vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: wsapiRequest }),
}))

vi.mock('../../composables/useToast', () => ({
  useToast: () => toastFns,
}))

import WebChatCard from '../WebChatCard.vue'

const SITE = {
  id: 'deepseek',
  name: 'DeepSeek',
  enabled: false,
  url: 'https://chat.deepseek.com',
  default_variant: 'chat',
  routable_variants: ['chat'],
  model_ids: ['webchat/deepseek-chat'],
  login: 'disabled',
  login_hint: null,
  is_default_model: false,
  in_model_list: false,
}

const SITE_ON = {
  ...SITE,
  enabled: true,
  login: 'ready',
  is_default_model: true,
  in_model_list: true,
}

function mountCard() {
  return mount(WebChatCard)
}

beforeEach(() => {
  wsapiRequest.mockReset()
  toastFns.info.mockClear()
  toastFns.success.mockClear()
  toastFns.warn.mockClear()
  toastFns.error.mockClear()
  // confirm 默认拒绝——单测按需覆写。
  vi.stubGlobal('confirm', vi.fn(() => false))
})

describe('WebChatCard', () => {
  it('status 成功时渲染站点行与启用按钮', async () => {
    wsapiRequest.mockResolvedValue({ gateway_mode: true, sites: [SITE] })
    const w = mountCard()
    await flushPromises()
    expect(w.find('.wc-card').exists()).toBe(true)
    expect(w.text()).toContain('启动web通道')
    expect(w.text()).toContain('DeepSeek')
    const enableBtn = w.findAll('button').find((b) => b.text().includes('启用 DeepSeek'))
    expect(enableBtn).toBeTruthy()
  })

  it('status 失败（引擎未装配）时卡片整体隐藏', async () => {
    wsapiRequest.mockRejectedValue(new Error('webchat 引擎未装配'))
    const w = mountCard()
    await flushPromises()
    expect(w.find('.wc-card').exists()).toBe(false)
  })

  it('启用站点调 webchat.enable 且缺省 set_default 语义（不传 set_default 字段）', async () => {
    wsapiRequest.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'status') return Promise.resolve({ gateway_mode: true, sites: [SITE] })
      if (cmd === 'enable')
        return Promise.resolve({ enabled: true, site: 'deepseek', login: 'need_login', login_hint: '请在页面登录' })
      return Promise.reject(new Error(`unexpected cmd ${cmd}`))
    })
    const w = mountCard()
    await flushPromises()
    const enableBtn = w.findAll('button').find((b) => b.text().includes('启用 DeepSeek'))!
    await enableBtn.trigger('click')
    await flushPromises()
    const enableCall = wsapiRequest.mock.calls.find((c) => c[1] === 'enable')
    expect(enableCall).toBeTruthy()
    expect(enableCall![2]).toEqual({ site: 'deepseek' })
    // need_login 分支 → info 提示（开窗登录引导）。
    expect(toastFns.info).toHaveBeenCalled()
    // 成功后刷新 status（第二次调用）。
    const statusCalls = wsapiRequest.mock.calls.filter((c) => c[1] === 'status')
    expect(statusCalls.length).toBeGreaterThanOrEqual(2)
  })

  it('已启用站点显示默认通道徽标与登录态', async () => {
    wsapiRequest.mockResolvedValue({ gateway_mode: true, sites: [SITE_ON] })
    const w = mountCard()
    await flushPromises()
    expect(w.text()).toContain('默认通道')
    expect(w.text()).toContain('已登录')
    // 不再出现「启用」按钮。
    expect(w.findAll('button').find((b) => b.text().includes('启用 DeepSeek'))).toBeUndefined()
    // 出现停用/设为默认面（已是默认 → 无「设为默认」）。
    expect(w.findAll('button').find((b) => b.text() === '停用')).toBeTruthy()
    expect(w.findAll('button').find((b) => b.text() === '设为默认')).toBeUndefined()
  })

  it('停用：confirm 拒绝则不发 disable', async () => {
    wsapiRequest.mockResolvedValue({ gateway_mode: true, sites: [SITE_ON] })
    const w = mountCard()
    await flushPromises()
    const disableBtn = w.findAll('button').find((b) => b.text() === '停用')!
    await disableBtn.trigger('click')
    await flushPromises()
    expect(wsapiRequest.mock.calls.some((c) => c[1] === 'disable')).toBe(false)
  })

  it('停用：确认后发 webchat.disable 并刷新', async () => {
    vi.stubGlobal('confirm', vi.fn(() => true))
    wsapiRequest.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'status') return Promise.resolve({ gateway_mode: true, sites: [SITE_ON] })
      if (cmd === 'disable') return Promise.resolve({ enabled: false, removed_models: 1 })
      return Promise.reject(new Error(`unexpected cmd ${cmd}`))
    })
    const w = mountCard()
    await flushPromises()
    const disableBtn = w.findAll('button').find((b) => b.text() === '停用')!
    await disableBtn.trigger('click')
    await flushPromises()
    expect(wsapiRequest.mock.calls.some((c) => c[1] === 'disable')).toBe(true)
    expect(toastFns.success).toHaveBeenCalled()
  })

  it('设为默认走 models.set_default（目标 = model_ids[0]）', async () => {
    const siteNotDefault = { ...SITE_ON, is_default_model: false }
    wsapiRequest.mockResolvedValue({ gateway_mode: true, sites: [siteNotDefault] })
    const w = mountCard()
    await flushPromises()
    const setBtn = w.findAll('button').find((b) => b.text() === '设为默认')!
    await setBtn.trigger('click')
    await flushPromises()
    expect(wsapiRequest.mock.calls.some((c) => c[0] === 'models' && c[1] === 'set_default' && c[2]?.name === 'webchat/deepseek-chat')).toBe(true)
  })

  it('「检查登录」按钮以 probe=true 刷新', async () => {
    wsapiRequest.mockResolvedValue({ gateway_mode: true, sites: [SITE_ON] })
    const w = mountCard()
    await flushPromises()
    const probeBtn = w.findAll('button').find((b) => b.text() === '检查登录')!
    await probeBtn.trigger('click')
    await flushPromises()
    const lastStatus = wsapiRequest.mock.calls.filter((c) => c[1] === 'status').pop()
    expect(lastStatus?.[2]).toEqual({ probe: true })
  })

  it('M1 全新安装形态：enabled=true 但未接入 → 仍显示「启用」按钮且无登录徽标', async () => {
    const siteFreshEnabled = { ...SITE_ON, in_model_list: false, is_default_model: false, login: 'unknown' }
    wsapiRequest.mockResolvedValue({ gateway_mode: true, sites: [siteFreshEnabled] })
    const w = mountCard()
    await flushPromises()
    // 动作面回到「启用」（点下去是幂等 enable：补条目 + 设默认）。
    expect(w.findAll('button').find((b) => b.text().includes('启用 DeepSeek'))).toBeTruthy()
    // 无「停用/设为默认/检查登录」，无登录徽标。
    expect(w.findAll('button').find((b) => b.text() === '停用')).toBeUndefined()
    expect(w.findAll('button').find((b) => b.text() === '设为默认')).toBeUndefined()
    expect(w.text()).not.toContain('登录态未知')
  })
})
