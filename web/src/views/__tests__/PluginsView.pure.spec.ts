import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { useToast } from '../../composables/useToast'

// 纯轨插件面（P0.7 基建通用化）：目录自动发现的 plugin_<name> 库在「本地
// 插件库」Tab 的专属展示面。契约：request('plugins','list') 的 pure_plugins
// { loaded, unloaded }。后端裁决（签名闸 / 信任阶梯 / 双轨开关键）由
// nemesisbot pure_e2e_tests + native_ui_bridge 测试钉住；本文件钉前端投影：
// 签名徽标三态 → 信任按钮出现条件（只有非 Valid 才出）、信任切换契约、
// 已装载 / 未装载开关的双轨键契约与生效语义文案。

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
}))

import PluginsView from '../PluginsView.vue'

const SIG_VALID = { mode: 'warn', state: 'Valid', detail: '编译期根锚下验签 Valid（自声明静默信任）', valid: true }
const SIG_ABNORMAL = {
  mode: 'warn',
  state: 'Abnormal',
  detail: 'NoSignature: 无主签名（开发构建 / 未签产物）',
  valid: false,
}
const SIG_DORMANT = { mode: 'dormant', state: null, detail: '无密码学背书（verify 休眠）——自声明不默认信任', valid: false }

function loadedEntry(over: Record<string, any> = {}) {
  // path 恒随 id 派生（同卡片自洽）——覆盖 id 时残留基准 path 会让别的
  // 卡片文本混入本条身份串，cardOf 按文本匹配就会抓错卡片。
  const id: string = over.id ?? 'plugin_purefixture'
  return {
    id,
    prefix: 'purefixture',
    tools: ['ping'],
    path: `C:\\bot\\plugins\\${id}.dll`,
    enabled: true,
    immediate_effect: false,
    signature: SIG_ABNORMAL,
    ...over,
  }
}

beforeEach(() => {
  requestMock.mockReset()
  useToast().toasts.splice(0)
})

/** 纯轨载荷注入（其余清单为空——本文件只看纯轨分节）。 */
function mockList(pure: { loaded?: any[]; unloaded?: any[] } = {}) {
  requestMock.mockImplementation((_m: string, cmd: string) => {
    if (cmd === 'list')
      return Promise.resolve({
        plugins: [],
        pipeline_plugins: [],
        unrecognized_libraries: [],
        pure_plugins: { loaded: pure.loaded || [], unloaded: pure.unloaded || [] },
      })
    if (cmd === 'wasm.list') return Promise.resolve({ plugins: [] })
    return Promise.resolve({})
  })
}

async function mountNativeTab() {
  const w = mount(PluginsView)
  await flushPromises()
  const tab = w.findAll('.tab').find(b => b.text() === '本地插件库')
  expect(tab, '找不到 Tab「本地插件库」').toBeTruthy()
  await tab!.trigger('click')
  await flushPromises()
  return w
}

function cardOf(w: ReturnType<typeof mount>, needle: string) {
  const card = w.findAll('.plugin-card').find(c => c.text().includes(needle))
  expect(card, `找不到条目 ${needle}`).toBeTruthy()
  return card!
}

describe('PluginsView 纯轨插件面（P0.7 基建通用化）', () => {
  it('无纯轨条目：分节不渲染（不装样子）', async () => {
    mockList()
    const w = await mountNativeTab()
    expect(w.text()).not.toContain('纯轨插件')
    w.unmount()
  })

  it('已装载签名三态徽标 → 信任按钮出现条件（只有非 Valid 才出）', async () => {
    mockList({
      loaded: [
        loadedEntry({ id: 'plugin_signed', prefix: 'signed', tools: [], signature: SIG_VALID }),
        loadedEntry(),
        loadedEntry({ id: 'plugin_dormant', prefix: 'dormant', signature: SIG_DORMANT }),
      ],
    })
    const w = await mountNativeTab()
    expect(w.text()).toContain('纯轨插件（目录自动发现）')
    // Valid：静默信自声明——徽标点名可信，无信任按钮（信任位对它无意义）
    const signed = cardOf(w, 'plugin_signed')
    expect(signed.text()).toContain('已验签（自声明可信）')
    expect(signed.findAll('button').some(b => b.text().includes('信任'))).toBe(false)
    // 纯生命周期插件（无工具面）注记
    expect(signed.text()).toContain('纯生命周期插件（无工具面）')
    // Abnormal 未信任：示警徽标 + 「信任此插件」
    const abnormal = cardOf(w, 'plugin_purefixture')
    expect(abnormal.text()).toContain('签名异常（逐笔安全管线）')
    expect(abnormal.text()).toContain('NoSignature: 无主签名（开发构建 / 未签产物）')
    expect(abnormal.findAll('button').some(b => b.text() === '信任此插件')).toBe(true)
    expect(abnormal.text()).not.toContain('已信任（本次启动）')
    // 工具前缀与工具面投影
    expect(abnormal.text()).toContain('purefixture')
    expect(abnormal.text()).toContain('ping')
    // 休眠（无密码学背书）：同样出信任按钮（逐启动显式信任）
    const dormant = cardOf(w, 'plugin_dormant')
    expect(dormant.text()).toContain('无密码学背书（逐笔安全管线）')
    expect(dormant.findAll('button').some(b => b.text() === '信任此插件')).toBe(true)
    w.unmount()
  })

  it('已信任条目：「已信任（本次启动）」徽标 + 按钮翻为「撤销信任」', async () => {
    mockList({ loaded: [loadedEntry({ trusted: true })] })
    const w = await mountNativeTab()
    const card = cardOf(w, 'plugin_purefixture')
    expect(card.text()).toContain('已信任（本次启动）')
    expect(card.findAll('button').some(b => b.text() === '撤销信任')).toBe(true)
    expect(card.findAll('button').some(b => b.text() === '信任此插件')).toBe(false)
    w.unmount()
  })

  it('信任切换：走 plugins.native.trust {plugin, trusted}，成功后本地翻位（双向）', async () => {
    mockList({ loaded: [loadedEntry()] })
    const w = await mountNativeTab()
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'trust') return Promise.resolve({ ok: true })
      if (cmd === 'list') return Promise.resolve({ plugins: [], pipeline_plugins: [], unrecognized_libraries: [], pure_plugins: { loaded: [loadedEntry()], unloaded: [] } })
      if (cmd === 'wasm.list') return Promise.resolve({ plugins: [] })
      return Promise.resolve({})
    })
    const card = cardOf(w, 'plugin_purefixture')
    await card.findAll('button').find(b => b.text() === '信任此插件')!.trigger('click')
    await flushPromises()
    expect(requestMock).toHaveBeenCalledWith('plugins.native', 'trust', { plugin: 'plugin_purefixture', trusted: true })
    expect(card.text()).toContain('已信任（本次启动）')
    expect(useToast().toasts.some(t => t.message.includes('已信任') && t.message.includes('本次启动'))).toBe(true)
    // 撤销
    await card.findAll('button').find(b => b.text() === '撤销信任')!.trigger('click')
    await flushPromises()
    expect(requestMock).toHaveBeenLastCalledWith('plugins.native', 'trust', { plugin: 'plugin_purefixture', trusted: false })
    expect(card.text()).not.toContain('已信任（本次启动）')
    expect(useToast().toasts.some(t => t.message.includes('已撤销信任') && t.message.includes('逐笔过安全管线'))).toBe(true)
    w.unmount()
  })

  it('信任切换失败：错误 toast，信任位不翻（不乐观更新——信任是后端内存态）', async () => {
    mockList({ loaded: [loadedEntry()] })
    const w = await mountNativeTab()
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'trust') return Promise.reject(new Error('ws down'))
      if (cmd === 'wasm.list') return Promise.resolve({ plugins: [] })
      return Promise.resolve({})
    })
    const card = cardOf(w, 'plugin_purefixture')
    await card.findAll('button').find(b => b.text() === '信任此插件')!.trigger('click')
    await flushPromises()
    expect(card.text()).not.toContain('已信任（本次启动）')
    expect(card.findAll('button').some(b => b.text() === '信任此插件')).toBe(true)
    expect(useToast().toasts.some(t => t.type === 'error' && t.message.includes('信任切换失败'))).toBe(true)
    w.unmount()
  })

  it('已装载条目开关：native_set_enabled 双轨键（id = plugin_<name>）+ 重启生效文案', async () => {
    mockList({ loaded: [loadedEntry()] })
    const w = await mountNativeTab()
    requestMock.mockImplementation((_m: string, cmd: string, data?: any) => {
      if (cmd === 'native_set_enabled') return Promise.resolve({ id: data.id, enabled: data.enabled, immediate_effect: false })
      if (cmd === 'wasm.list') return Promise.resolve({ plugins: [] })
      return Promise.resolve({})
    })
    const card = cardOf(w, 'plugin_purefixture')
    await card.find('input[type="checkbox"]').setValue(false)
    await flushPromises()
    expect(requestMock).toHaveBeenCalledWith('plugins', 'native_set_enabled', { id: 'plugin_purefixture', enabled: false })
    expect(card.text()).toContain('已装载（开关已停用）')
    expect(useToast().toasts.some(t => t.message.includes('已停用') && t.message.includes('重启 gateway 后生效'))).toBe(true)
    w.unmount()
  })

  it('未装载条目：三态徽标；absent → on / on → off 写双轨键（文件名条目不猜名）', async () => {
    mockList({
      unloaded: [
        { id: 'plugin_absent', filename: 'plugin_absent.dll', switch_state: 'absent' },
        { id: 'plugin_off', filename: 'plugin_off.dll', switch_state: 'off' },
        { id: 'plugin_on', filename: 'plugin_on.dll', switch_state: 'on' },
      ],
    })
    const w = await mountNativeTab()
    expect(cardOf(w, 'plugin_absent.dll').text()).toContain('未启用（缺省不装载）')
    expect(cardOf(w, 'plugin_off.dll').text()).toContain('已停用')
    expect(cardOf(w, 'plugin_on.dll').text()).toContain('待重启装载')
    expect(w.text()).toContain('未装载文件（插件身份未读取——开启开关并重启后接入）')

    requestMock.mockImplementation((_m: string, cmd: string, data?: any) => {
      if (cmd === 'native_set_enabled') return Promise.resolve({ id: data.id, enabled: data.enabled, immediate_effect: false })
      if (cmd === 'wasm.list') return Promise.resolve({ plugins: [] })
      return Promise.resolve({})
    })
    // absent → on（缺省态被显式意志覆盖）
    const absent = cardOf(w, 'plugin_absent.dll')
    expect((absent.find('input[type="checkbox"]').element as HTMLInputElement).checked).toBe(false)
    await absent.find('input[type="checkbox"]').setValue(true)
    await flushPromises()
    expect(requestMock).toHaveBeenCalledWith('plugins', 'native_set_enabled', { id: 'plugin_absent', enabled: true })
    expect(cardOf(w, 'plugin_absent.dll').text()).toContain('待重启装载')
    expect(useToast().toasts.some(t => t.message.includes('已启用') && t.message.includes('重启 gateway 后装载'))).toBe(true)
    // on → off
    const on = cardOf(w, 'plugin_on.dll')
    expect((on.find('input[type="checkbox"]').element as HTMLInputElement).checked).toBe(true)
    await on.find('input[type="checkbox"]').setValue(false)
    await flushPromises()
    expect(requestMock).toHaveBeenLastCalledWith('plugins', 'native_set_enabled', { id: 'plugin_on', enabled: false })
    expect(cardOf(w, 'plugin_on.dll').text()).toContain('已停用')
    w.unmount()
  })
})
