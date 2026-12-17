import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { createRouter, createMemoryHistory } from 'vue-router'
import { useToast } from '../../composables/useToast'

// BUG-20261218-006 回归锁：ABAC 页读失败 = 显式错误态 + 编辑面停用。
// config.get 是整档写回基底——旧形态读失败静默留 {}，页头谎报「共 0 条
// 规则」「未声明链条」，点保存即把空规则集整档写回 = 六族规则与链条
// 全部被清空；overview 失败谎报「未装配」。

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
}))

import SecurityAbacView from '../SecurityAbacView.vue'

const FAIL = 'config.security.json 解析失败: expected value'

function configResult() {
  return {
    default_action: 'deny',
    chains: [{ tool: 'web_fetch', resource: '', user: '', source: '', comment: '' }],
    file_rules: {
      read: [{ pattern: 'C:\\Projects\\**', action: 'allow', comment: '项目目录可读', resource: '' }],
      write: [],
      delete: [],
    },
  }
}

function makeRouter() {
  return createRouter({
    history: createMemoryHistory(),
    routes: [
      { path: '/', component: { template: '<div />' } },
      { path: '/settings', component: { template: '<div />' } },
    ],
  })
}

function mockWith(failCmds: Record<string, boolean> = {}) {
  requestMock.mockImplementation((_m: string, cmd: string, _d: any) => {
    if (failCmds[cmd]) return Promise.reject(FAIL)
    if (cmd === 'config.get') return Promise.resolve(configResult())
    if (cmd === 'config.save') return Promise.resolve({ saved: true })
    if (cmd === 'overview') return Promise.resolve({ editor: { injected: true, full_access: true, external_write: true } })
    return Promise.resolve({})
  })
}

async function mountView() {
  const w = mount(SecurityAbacView, { global: { plugins: [makeRouter()] } })
  await flushPromises()
  return w
}

beforeEach(() => {
  requestMock.mockReset()
  useToast().toasts.splice(0)
})

describe('SecurityAbacView 读失败错误态（BUG-20261218-006）', () => {
  it('config.get 失败 → 错误行 + 保存钮禁用 + 加规则/链条入口不渲染 + 不谎报「共 0 条」「未声明链条」', async () => {
    mockWith({ 'config.get': true })
    const w = await mountView()
    const notice = w.find('[data-test="abac-config-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)
    expect(w.find('[data-test="abac-save"]').attributes('disabled')).toBeDefined()
    expect(w.find('[data-test="abac-rule-add"]').exists()).toBe(false)
    expect(w.find('[data-test="abac-chain-add"]').exists()).toBe(false)
    expect(w.find('[data-test="abac-rules-table"]').exists()).toBe(false)
    expect(w.text()).not.toContain('共 0 条')
    expect(w.text()).not.toContain('未声明链条')
    w.unmount()
  })

  it('config.get 失败 → save/addRule/removeRule/moveRule/addChain/removeChain 函数级拦截（空基底不得被当编辑载体）', async () => {
    mockWith({ 'config.get': true })
    const w = await mountView()
    const vm = w.vm as any
    requestMock.mockClear()
    await vm.save()
    await flushPromises()
    expect(requestMock.mock.calls.filter((c) => c[1] === 'config.save')).toHaveLength(0)
    vm.addRule()
    vm.removeRule(0)
    vm.moveRule(0, 1)
    vm.addChain()
    vm.removeChain(0)
    expect(vm.config.file_rules).toBeUndefined()
    expect(vm.config.chains).toBeUndefined()
    w.unmount()
  })

  it('config.get 失败后重试成功 → 规则表/链条恢复真实配置', async () => {
    mockWith({ 'config.get': true })
    const w = await mountView()
    mockWith({})
    await w.find('[data-test="abac-config-load-error-retry"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="abac-config-load-error"]').exists()).toBe(false)
    expect(w.find('[data-test="abac-rules-table"]').findAll('tbody tr')).toHaveLength(1)
    expect(w.find('[data-test="abac-rule-add"]').exists()).toBe(true)
    expect(w.find('[data-test="abac-chain-add"]').exists()).toBe(true)
    // 阳性对照：读取恢复后同一写路径放行（拦截来自错误态而非路径本身失效）
    requestMock.mockClear()
    await (w.vm as any).save()
    await flushPromises()
    expect(requestMock.mock.calls.filter((c) => c[1] === 'config.save')).toHaveLength(1)
    w.unmount()
  })

  it('overview 失败 → Full Access 卡错误行（不谎报「未装配」）', async () => {
    mockWith({ overview: true })
    const w = await mountView()
    const notice = w.find('[data-test="abac-overview-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)
    expect(w.find('[data-test="editor-flags-card"]').text()).not.toContain('未装配')
    mockWith({})
    await w.find('[data-test="abac-overview-load-error-retry"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="abac-overview-load-error"]').exists()).toBe(false)
    expect(w.find('[data-test="editor-flags-card"]').text()).toContain('已开启（工具面解锁）')
    w.unmount()
  })

  it('读取全成功 → 无错误行（回归护栏）', async () => {
    mockWith({})
    const w = await mountView()
    expect(w.findAll('.load-notice')).toHaveLength(0)
    expect(w.find('[data-test="abac-rule-add"]').exists()).toBe(true)
    w.unmount()
  })
})
