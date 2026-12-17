import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { createRouter, createMemoryHistory } from 'vue-router'
import { useToast } from '../../composables/useToast'

// BUG-20261218-006 回归锁：安全总览页读失败 = 显式错误态 + 写入口停用。
// config.get 是「安全策略 JSON」整档写回基底——旧形态读失败静默，编辑钮
// 照常可点；overview 失败渲染全层「已关闭」「0 条告警」「暂无安全事件」的
// 假清洁现状；level.get 失败选择器停在假 Basic 且可切；agent.status 失败
// 谎报「启动中」，点开关 = 按假状态启停 Agent。

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
}))

const uploadZipMock = vi.hoisted(() => vi.fn())
const downloadZipMock = vi.hoisted(() => vi.fn())
vi.mock('../../composables/useConfigBackup', () => ({
  uploadConfigZip: (...args: any[]) => uploadZipMock(...args),
  downloadConfigExport: (...args: any[]) => downloadZipMock(...args),
}))

vi.mock('../../composables/useSSE', () => ({
  on: vi.fn(),
  off: vi.fn(),
}))

import SecurityOverviewView from '../SecurityOverviewView.vue'

const FAIL = 'connection lost: websocket disconnected'

function overviewResult() {
  return {
    layers: { injection: { enabled: true }, default_action: 'deny' },
    intercepts: { total: 42, denied: 7, by_policy: {} },
    chain: { present: true, segments: 12 },
    global: { available: true, enabled: true },
    events_timeline: [{ ts: '2026-12-04T10:00:00Z', kind: 'pipeline_intercept', level: 'high', session_key: 's1', tool: 'exec', tool_name: '', target: 'rm -rf /', summary: '危险命令拦截' }],
    alerts: { total: 7, by_kind: {}, by_level: {}, by_day: {} },
    trends: { days: [] },
  }
}

function makeRouter() {
  return createRouter({
    history: createMemoryHistory(),
    routes: [
      { path: '/', component: { template: '<div />' } },
      { path: '/settings', component: { template: '<div />' } },
      { path: '/security/approval', component: { template: '<div />' } },
    ],
  })
}

/** failCmds[cmd]=true → 该命令 reject（其余走正常应答）。 */
function mockWith(failCmds: Record<string, boolean> = {}) {
  requestMock.mockImplementation((_m: string, cmd: string, _d: any) => {
    if (failCmds[cmd]) return Promise.reject(FAIL)
    if (cmd === 'overview') return Promise.resolve(overviewResult())
    if (cmd === 'config.get') return Promise.resolve({ default_action: 'deny', layers: { ssrf: { enabled: true } } })
    if (cmd === 'config.save') return Promise.resolve({ saved: true })
    if (cmd === 'level.get') return Promise.resolve({ level: 'strict', invalid_note: null, effective_enabled: true, restrict_to_workspace: true, apply_semantics: 'restart' })
    if (cmd === 'level.set') return Promise.resolve({ applied: true })
    if (cmd === 'status') return Promise.resolve({ running: false })
    if (cmd === 'start') return Promise.resolve({ started: true })
    if (cmd === 'stop') return Promise.resolve({ stopped: true })
    return Promise.resolve({})
  })
}

async function mountView() {
  const router = makeRouter()
  const w = mount(SecurityOverviewView, { global: { plugins: [router] } })
  await flushPromises()
  return w
}

beforeEach(() => {
  requestMock.mockReset()
  uploadZipMock.mockReset()
  downloadZipMock.mockReset()
  useToast().toasts.splice(0)
})

describe('SecurityOverviewView 读失败错误态（BUG-20261218-006）', () => {
  it('config.get 失败 → JSON 卡错误行 + 编辑钮禁用 + saveConfig 函数级拦截 + 重试恢复', async () => {
    mockWith({ 'config.get': true })
    const w = await mountView()
    const notice = w.find('[data-test="json-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)
    expect(w.find('[data-test="json-edit"]').attributes('disabled')).toBeDefined()
    const vm = w.vm as any
    vm.editConfig = '{"default_action":"allow"}'
    vm.editing = true
    requestMock.mockClear()
    await vm.saveConfig()
    await flushPromises()
    expect(requestMock.mock.calls.filter((c) => c[1] === 'config.save')).toHaveLength(0)
    vm.editing = false
    mockWith({})
    await w.find('[data-test="json-load-error-retry"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="json-load-error"]').exists()).toBe(false)
    expect(w.find('[data-test="json-edit"]').attributes('disabled')).toBeUndefined()
    // 阳性对照：读取恢复后同一写路径放行（拦截来自错误态而非路径本身失效）
    vm.editConfig = '{"default_action":"deny"}'
    vm.editing = true
    requestMock.mockClear()
    await vm.saveConfig()
    await flushPromises()
    expect(requestMock.mock.calls.filter((c) => c[1] === 'config.save')).toHaveLength(1)
    w.unmount()
  })

  it('overview 失败 → 错误行 + 防线表/态势段不渲染（不谎报全层「已关闭」「暂无安全事件」）+ 重试恢复', async () => {
    mockWith({ overview: true })
    const w = await mountView()
    const notice = w.find('[data-test="overview-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)
    expect(w.find('[data-test="layers-table"]').exists()).toBe(false)
    expect(w.find('[data-test="situation-section"]').exists()).toBe(false)
    expect(w.text()).not.toContain('暂无安全事件')
    expect(w.find('[data-test="global-switch"]').text()).toContain('总闸不可读')
    mockWith({})
    await w.find('[data-test="overview-load-error-retry"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="overview-load-error"]').exists()).toBe(false)
    expect(w.find('[data-test="layers-table"]').findAll('tbody tr').length).toBeGreaterThan(0)
    w.unmount()
  })

  it('level.get 失败 → 档位卡错误行 + 选择器禁用 + applyLevel 函数级拦截（不发 level.set）+ 重试恢复', async () => {
    mockWith({ 'level.get': true })
    // confirm 放行：保证拦截只可能来自错误态闸（否则取消分支同样不发 level.set = 假绿）
    const confirmSpy = vi.spyOn(window, 'confirm').mockReturnValue(true)
    const w = await mountView()
    const notice = w.find('[data-test="level-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)
    expect(w.find('[data-test="level-select"]').attributes('disabled')).toBeDefined()
    const vm = w.vm as any
    vm.levelSel = 'off'
    requestMock.mockClear()
    await vm.applyLevel()
    await flushPromises()
    expect(confirmSpy).not.toHaveBeenCalled()
    expect(requestMock.mock.calls.filter((c) => c[1] === 'level.set')).toHaveLength(0)
    mockWith({})
    await w.find('[data-test="level-load-error-retry"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="level-load-error"]').exists()).toBe(false)
    expect(w.find('[data-test="level-select"]').attributes('disabled')).toBeUndefined()
    expect((w.find('[data-test="level-select"]').element as HTMLSelectElement).value).toBe('strict')
    // 阳性对照：读取恢复后同一写路径放行
    vm.levelSel = 'off'
    requestMock.mockClear()
    await vm.applyLevel()
    await flushPromises()
    expect(requestMock.mock.calls.filter((c) => c[1] === 'level.set')).toHaveLength(1)
    confirmSpy.mockRestore()
    w.unmount()
  })

  it('agent.status 失败 → 徽标「状态不可读」（不谎报「启动中」）+ 点开关不发 start/stop + 重试后按真实状态可用', async () => {
    mockWith({ status: true })
    const w = await mountView()
    // 阳性对照：状态读取确已发出且被拒（mock 键 = cmd 名 status，非 agent.status）
    expect(requestMock.mock.calls.filter((c) => c[1] === 'status').length).toBeGreaterThan(0)
    const badge = w.find('[data-test="agent-badge"]')
    expect(badge.text()).toContain('不可读')
    expect(badge.text()).not.toContain('启动中')
    expect(w.find('[data-test="agent-load-error"]').exists()).toBe(true)
    requestMock.mockClear()
    await w.find('[data-test="agent-toggle"]').trigger('click')
    await flushPromises()
    expect(requestMock.mock.calls.filter((c) => c[1] === 'start' || c[1] === 'stop')).toHaveLength(0)
    mockWith({})
    await w.find('[data-test="agent-load-error-retry"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="agent-load-error"]').exists()).toBe(false)
    expect(w.find('[data-test="agent-badge"]').text()).toContain('停止中')
    await w.find('[data-test="agent-toggle"]').trigger('click')
    await flushPromises()
    expect(requestMock.mock.calls.filter((c) => c[1] === 'start')).toHaveLength(1)
    w.unmount()
  })

  it('读取全成功 → 无错误行、写入口可用（回归护栏）', async () => {
    mockWith({})
    const w = await mountView()
    expect(w.findAll('.load-notice')).toHaveLength(0)
    expect(w.find('[data-test="json-edit"]').attributes('disabled')).toBeUndefined()
    expect(w.find('[data-test="level-select"]').attributes('disabled')).toBeUndefined()
    expect(w.find('[data-test="layers-table"]').exists()).toBe(true)
    w.unmount()
  })
})
