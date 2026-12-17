import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { setActivePinia, createPinia } from 'pinia'
import { useToast } from '../../composables/useToast'

// BUG-20261218-006 回归锁：设置页 config.get 读取失败 = 显式错误态 + 全页可改面停用。
// config.save 是整档替换语义——旧形态 loadConfig catch 只弹 toast、config 留 {}；
// 「原始 JSON」TAB 编辑框从 {} 序列化出 "{}"（合法 JSON），保存 = 整档重置为
// typed 出厂默认（require_object 只拦非 object，{} 直通 + 空文档零丢失叶 → 放行）。

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
  initWSAPI: () => {},
}))

vi.mock('../../composables/useEditorMode', () => ({
  useEditorMode: () => ({ fullAccess: { value: true }, externalWrite: { value: false }, editorAvailable: { value: true }, setEditorAccess: vi.fn() }),
}))

import SettingsView from '../SettingsView.vue'

const FAIL = 'connection lost: websocket disconnected'

const REAL_CONFIG = {
  agents: { image_downscale: true, defaults: { restrict_to_workspace: true } },
  logging: { general: { enabled: true, file: 'n.log' } },
  gateway: { port: 41300 },
}

function mockWith(fail: boolean) {
  requestMock.mockImplementation((_m: string, cmd: string) => {
    if (cmd === 'get') return fail ? Promise.reject(FAIL) : Promise.resolve(REAL_CONFIG)
    if (cmd === 'save') return Promise.resolve({ saved: true })
    if (cmd === 'cors.list') return Promise.resolve({ origins: [], development_mode: false })
    if (cmd === 'lease_status') return Promise.resolve({ supported: false })
    return Promise.resolve({})
  })
}

function sent(cmd: string) {
  return requestMock.mock.calls.filter(c => c[1] === cmd)
}

beforeEach(() => {
  setActivePinia(createPinia())
  requestMock.mockReset()
  useToast().toasts.splice(0)
  mockWith(false)
})

afterEach(() => {
  vi.restoreAllMocks()
})

describe('SettingsView 读失败错误态（BUG-20261218-006）', () => {
  it('config.get 失败 → 错误行替身全页 + 整档保存函数级拦截 + 重试恢复 + 编辑保存载荷=现状底', async () => {
    mockWith(true)
    const w = mount(SettingsView)
    await flushPromises()
    const notice = w.find('[data-test="settings-config-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)
    // 全页可改面停用：TAB bar 与开关栅格都不渲染（{} 假现状不冒充）
    expect(w.find('.tabs').exists()).toBe(false)
    expect(w.findAll('.toggle').length).toBe(0)

    // 函数级闸：绕过停用面直接 saveFullConfig（editConfig 塞合法 "{}"）也不得整档覆盖
    const vm = w.vm as any
    vm.editing = true
    vm.editConfig = '{}'
    requestMock.mockClear()
    await vm.saveFullConfig()
    await flushPromises()
    expect(sent('save')).toHaveLength(0)
    vm.editing = false
    await flushPromises()

    // 重试成功 → 错误行消失、TAB bar 回归、config 反映磁盘现状
    mockWith(false)
    await notice.find('button').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="settings-config-load-error"]').exists()).toBe(false)
    expect(w.find('.tabs').exists()).toBe(true)
    expect(vm.config).toEqual(REAL_CONFIG)

    // 阳性对照：读取恢复后同一整档编辑保存路径放行，载荷 = 现状 + 本地修改
    vm.activeTab = 'raw'
    await flushPromises()
    await w.findAll('button').find(b => b.text() === '编辑')!.trigger('click')
    await flushPromises()
    const ta = w.find('textarea')
    expect((ta.element as HTMLTextAreaElement).value).toBe(JSON.stringify(REAL_CONFIG, null, 2))
    const modified = JSON.parse(JSON.stringify(REAL_CONFIG))
    modified.gateway.port = 41301
    await ta.setValue(JSON.stringify(modified, null, 2))
    requestMock.mockClear()
    await w.findAll('button').find(b => b.text() === '保存')!.trigger('click')
    await flushPromises()
    await flushPromises()
    expect(sent('save')).toHaveLength(1)
    expect(sent('save')[0][2]).toEqual(modified)
    w.unmount()
  })

  it('读取成功 → 无错误行、TAB bar 可用（回归护栏）', async () => {
    const w = mount(SettingsView)
    await flushPromises()
    expect(w.findAll('.load-notice')).toHaveLength(0)
    expect(w.find('.tabs').exists()).toBe(true)
    w.unmount()
  })
})
