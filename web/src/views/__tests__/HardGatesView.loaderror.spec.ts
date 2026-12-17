import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { useToast } from '../../composables/useToast'

// BUG-20261218-006 回归锁：危险闸页读失败 = 显式错误态 + 整页编辑面停用。
// exec_deny_list 是保存基底——旧形态读失败只弹一次性 toast，页面照常渲染
// 「0/0 条生效 · 开启」的假现状；用户点总开关/保存即发 exec_deny_set
// {deny_enabled, disabled: [], extra: []} = 自定义追加规则与已关条目全被
// 抹掉、总开关按假现状翻转。

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
}))

import HardGatesView from '../HardGatesView.vue'

const FAIL = 'connection lost: websocket disconnected'

function entry(name: string, category: string, severity = 'high', enabled = true) {
  return { name, category, severity, reason: `${name} 拦截说明`, pattern: `\\b${name}\\b`, enabled }
}

function listResult() {
  return {
    entries: [entry('rm_recursive_force', 'destructive'), entry('sudo', 'privilege', 'medium', false)],
    extra: ['forbidden\\.exe'],
    custom_replacement_active: false,
    deny_enabled: false,
  }
}

function mockWith(fail: boolean) {
  requestMock.mockImplementation((_m: string, cmd: string, _d: any) => {
    if (fail && cmd === 'exec_deny_list') return Promise.reject(FAIL)
    if (cmd === 'exec_deny_list') return Promise.resolve(listResult())
    if (cmd === 'exec_deny_set') return Promise.resolve({ saved: true, hot: true })
    return Promise.resolve({})
  })
}

async function mountView() {
  const w = mount(HardGatesView)
  await flushPromises()
  return w
}

beforeEach(() => {
  requestMock.mockReset()
  useToast().toasts.splice(0)
})

describe('HardGatesView 读失败错误态（BUG-20261218-006）', () => {
  it('exec_deny_list 失败 → 错误行 + 总开关/词表/保存钮不渲染 + 页头「状态不可读」（不谎报「0/0 条生效」）', async () => {
    mockWith(true)
    const w = await mountView()
    const notice = w.find('[data-test="gate-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)
    expect(w.find('[data-test="gate-toggle"]').exists()).toBe(false)
    expect(w.find('[data-test="gate-state-badge"]').exists()).toBe(false)
    expect(w.find('[data-test="save-btn"]').exists()).toBe(false)
    expect(w.find('[data-test="extra-input"]').exists()).toBe(false)
    const badge = w.find('[data-test="layer-status"]')
    expect(badge.text()).toContain('状态不可读')
    expect(badge.text()).not.toContain('条生效')
    w.unmount()
  })

  it('exec_deny_list 失败 → save/addExtra/removeExtra/toggleRule 函数级拦截（空基底不得落盘）', async () => {
    mockWith(true)
    const w = await mountView()
    const vm = w.vm as any
    requestMock.mockClear()
    await vm.save()
    await flushPromises()
    expect(requestMock.mock.calls.filter((c) => c[1] === 'exec_deny_set')).toHaveLength(0)
    vm.newPattern = 'evil\\.exe'
    vm.addExtra()
    vm.toggleRule('rm_recursive_force')
    vm.removeExtra(0)
    expect(vm.extraDraft).toEqual([])
    expect(vm.disabledDraft.size).toBe(0)
    w.unmount()
  })

  it('重试成功 → 编辑面恢复且反映真实现状（总开关关 + 1 条已关 + 1 条追加）', async () => {
    mockWith(true)
    const w = await mountView()
    mockWith(false)
    await w.find('[data-test="gate-load-error-retry"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="gate-load-error"]').exists()).toBe(false)
    expect(w.find('[data-test="gate-toggle"]').exists()).toBe(true)
    expect(w.find('[data-test="gate-toggle"]').classes()).not.toContain('active')
    expect(w.find('[data-test="gate-state-badge"]').text()).toContain('已关闭')
    expect(w.find('[data-test="save-btn"]').attributes('disabled')).toBeDefined()
    expect(w.findAll('[data-test="extra-list"] .extra-row')).toHaveLength(1)
    // 阳性对照：读取恢复后同一写路径放行（改总开关 → dirty → save 落 exec_deny_set）
    const vm = w.vm as any
    vm.toggleGate()
    requestMock.mockClear()
    await vm.save()
    await flushPromises()
    expect(requestMock.mock.calls.filter((c) => c[1] === 'exec_deny_set')).toHaveLength(1)
    w.unmount()
  })

  it('读取成功 → 无错误行（回归护栏）', async () => {
    mockWith(false)
    const w = await mountView()
    expect(w.findAll('.load-notice')).toHaveLength(0)
    expect(w.find('[data-test="gate-toggle"]').exists()).toBe(true)
    w.unmount()
  })
})
