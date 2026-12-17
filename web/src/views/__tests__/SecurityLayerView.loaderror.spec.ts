import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { useToast } from '../../composables/useToast'

// BUG-20261218-006 回归锁：读失败 = 显式错误态 + 编辑面停用（读不到现状
// 就不许改）。config.get 是整档写回基底——旧形态读失败静默留 {}，任何
// persist 都把 {} 整档写回 = 安全配置被重置；overview 失败则页头谎报
// 「已关闭」；audit 失败谎报「暂无记录」。

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
}))

import SecurityLayerView from '../SecurityLayerView.vue'

const FAIL = 'connection lost: websocket disconnected'

function configResult() {
  return {
    default_action: 'allow',
    log_all_operations: true,
    exec_unknown_policy: 'allow',
    layers: { ssrf: { enabled: true, allowed_hosts: ['a.local'] } },
  }
}

function overviewResult() {
  return {
    layers: {
      ssrf: { enabled: true, allowed_hosts: ['a.local'] },
      command_guard: { enabled: true },
    },
    intercepts: { total: 5, denied: 2, by_policy: { command_guard: { total: 5, denied: 2, last_ts: '' } } },
    chain: { present: false, segments: 0 },
  }
}

/** failCmds[cmd]=true → 该命令 reject（其余走正常应答）。 */
function mockWith(failCmds: Record<string, boolean> = {}) {
  requestMock.mockImplementation((_m: string, cmd: string, _d: any) => {
    if (failCmds[cmd]) return Promise.reject(FAIL)
    if (cmd === 'config.get') return Promise.resolve(configResult())
    if (cmd === 'config.save') return Promise.resolve({ saved: true })
    if (cmd === 'overview') return Promise.resolve(overviewResult())
    if (cmd === 'audit') return Promise.resolve({ entries: [], total: 0 })
    return Promise.resolve({})
  })
}

async function mountLayer(layer: string) {
  const w = mount(SecurityLayerView, { props: { layer } })
  await flushPromises()
  return w
}

beforeEach(() => {
  requestMock.mockReset()
  useToast().toasts.splice(0)
})

describe('SecurityLayerView 读失败错误态（BUG-20261218-006）', () => {
  it('config.get 失败 → 错误行 + 编辑面不渲染 + persist 函数级拦截 + 重试恢复', async () => {
    mockWith({ 'config.get': true })
    const w = await mountLayer('ssrf')
    const notice = w.find('[data-test="layer-config-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)
    expect(w.find('[data-test="layer-toggle"]').exists()).toBe(false)
    expect(w.find('[data-test="ssrf-hosts-block"]').exists()).toBe(false)
    // 函数级闸（disabled/不渲染只是 UX 闸——键盘/程序触发仍可到 persist）
    requestMock.mockClear()
    await (w.vm as any).persist('fn-guard')
    await flushPromises()
    expect(requestMock.mock.calls.filter((c) => c[1] === 'config.save')).toHaveLength(0)
    // 重试成功 → 错误行消失、编辑面恢复
    mockWith({})
    await w.find('[data-test="layer-config-load-error-retry"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="layer-config-load-error"]').exists()).toBe(false)
    expect(w.find('[data-test="layer-toggle"]').exists()).toBe(true)
    // 阳性对照：读取恢复后同一写路径放行（拦截来自错误态而非路径本身失效）
    requestMock.mockClear()
    await (w.vm as any).persist('fn-guard')
    await flushPromises()
    expect(requestMock.mock.calls.filter((c) => c[1] === 'config.save')).toHaveLength(1)
    w.unmount()
  })

  it('overview 失败 → 错误行 + 页头徽标「状态不可读」（不谎报「已关闭」）+ 编辑面停用 + persist 拦截', async () => {
    mockWith({ overview: true })
    const w = await mountLayer('ssrf')
    const notice = w.find('[data-test="layer-overview-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)
    const badge = w.find('[data-test="layer-status"]')
    expect(badge.text()).toContain('状态不可读')
    expect(badge.text()).not.toContain('已关闭')
    expect(w.find('[data-test="layer-toggle"]').exists()).toBe(false)
    requestMock.mockClear()
    await (w.vm as any).persist('fn-guard')
    await flushPromises()
    expect(requestMock.mock.calls.filter((c) => c[1] === 'config.save')).toHaveLength(0)
    mockWith({})
    await w.find('[data-test="layer-overview-load-error-retry"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="layer-overview-load-error"]').exists()).toBe(false)
    expect(w.find('[data-test="layer-status"]').text()).toContain('已启用')
    // 阳性对照：读取恢复后同一写路径放行
    requestMock.mockClear()
    await (w.vm as any).persist('fn-guard')
    await flushPromises()
    expect(requestMock.mock.calls.filter((c) => c[1] === 'config.save')).toHaveLength(1)
    w.unmount()
  })

  it('audit 失败 → 错误行替代「暂无记录」假空态', async () => {
    mockWith({ audit: true })
    const w = await mountLayer('command')
    const notice = w.find('[data-test="layer-audit-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)
    expect(w.text()).not.toContain('暂无记录')
    // 配置面不受只读清单失败影响
    expect(w.find('[data-test="exec-unknown-policy"]').exists()).toBe(true)
    mockWith({})
    await w.find('[data-test="layer-audit-load-error-retry"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="layer-audit-load-error"]').exists()).toBe(false)
    expect(w.text()).toContain('暂无记录')
    w.unmount()
  })

  it('读取全成功 → 无错误行（回归护栏）', async () => {
    mockWith({})
    const w = await mountLayer('ssrf')
    expect(w.findAll('.load-notice')).toHaveLength(0)
    expect(w.find('[data-test="layer-toggle"]').exists()).toBe(true)
    w.unmount()
  })
})
