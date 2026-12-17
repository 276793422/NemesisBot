import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { setActivePinia, createPinia } from 'pinia'
import { useToast } from '../../composables/useToast'

// BUG-20261218-006 回归锁：hooks.json（hooks.set 整文件替换）读取失败 = 显式错误态 +
// 保存面停用。旧形态 catch 只弹 toast、rawJson 留 ''；空态序列化 {} 是合法 JSON——
// 前端语法闸拦不住，保存 = 已配置钩子全部被清。

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
  initWSAPI: () => {},
}))

import HookView from '../HookView.vue'

const FAIL = 'connection lost: websocket disconnected'
const REAL_JSON = JSON.stringify({
  hooks: { PreToolUse: [{ matcher: 'Bash', hooks: [{ type: 'command', command: 'echo hi', timeout: 30 }] }] },
})

function mockWith(fail: boolean) {
  requestMock.mockImplementation((_m: string, cmd: string) => {
    if (cmd === 'get') return fail ? Promise.reject(FAIL) : Promise.resolve({ exists: true, valid: true, content: REAL_JSON })
    if (cmd === 'set') return Promise.resolve({ summary: { total: 1 } })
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

describe('HookView 读失败错误态（BUG-20261218-006）', () => {
  it('hooks.get 失败 → 错误行替身假空态横幅 + 双 TAB 停用 + saveRaw 函数级拦截 + 重试恢复', async () => {
    mockWith(true)
    const w = mount(HookView)
    await flushPromises()
    const notice = w.find('[data-test="hooks-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)
    // 假空态/假零钩子文案不得出现
    expect(w.text()).not.toContain('尚未配置 hooks.json')
    expect(w.text()).not.toContain('暂无已配置的钩子')
    expect(w.find('textarea').exists()).toBe(false)

    // 设置 TAB 同样被闸（结构化编辑空态序列化 {} 是合法 JSON，语法闸拦不住）
    await w.findAll('button.tab').find(b => b.text() === '设置')!.trigger('click')
    await flushPromises()
    expect(notice.exists()).toBe(true)

    // 函数级闸：绕过停用面直接 saveRaw（塞合法空文档）也不得整文件覆盖
    const vm = w.vm as any
    vm.rawJson = '{"hooks":{}}'
    requestMock.mockClear()
    const ok = await vm.saveRaw()
    await flushPromises()
    expect(ok).toBe(false)
    expect(sent('set')).toHaveLength(0)

    // 重试成功 → 错误行消失、原文反映磁盘现状、保存原文恢复
    mockWith(false)
    await notice.find('button').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="hooks-load-error"]').exists()).toBe(false)
    await w.findAll('button.tab').find(b => b.text() === '总览')!.trigger('click')
    await flushPromises()
    const ta = w.find('textarea')
    expect((ta.element as HTMLTextAreaElement).value).toBe(REAL_JSON)
    requestMock.mockClear()
    await w.findAll('button').find(b => b.text() === '保存原文')!.trigger('click')
    await flushPromises()
    expect(sent('set')).toHaveLength(1)
    expect(sent('set')[0][2]).toEqual({ content: REAL_JSON })
    w.unmount()
  })

  it('读取成功 → 无错误行、钩子计数反映现状（回归护栏）', async () => {
    const w = mount(HookView)
    await flushPromises()
    expect(w.findAll('.load-notice')).toHaveLength(0)
    expect(w.text()).toContain('echo hi')
    w.unmount()
  })
})
