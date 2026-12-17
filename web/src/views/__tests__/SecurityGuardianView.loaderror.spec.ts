import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { useToast } from '../../composables/useToast'

// BUG-20261218-006 回归锁：Guardian 页读失败 = 显式错误态 + 编辑面停用。
// config.get 是整档写回基底——旧形态读失败静默留 {}，任一下拉改值即把
// 仅含 guardian_* 一键的对象整档写回 = 其余安全配置全部回落缺省；页头
// 同时谎报「未开启」；audit 失败谎报「暂无 guardian 审计事件」。

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
}))

import SecurityGuardianView from '../SecurityGuardianView.vue'

const FAIL = 'timeout: security.config.get'

function configResult() {
  return {
    default_action: 'allow',
    log_all_operations: true,
    guardian_failure_policy: 'ask',
    guardian_mode: 'critical',
    file_rules: { read: [{ pattern: 'C:\\\\secret\\\\**', action: 'deny', comment: '', resource: '' }] },
  }
}

function mockWith(failCmds: Record<string, boolean> = {}) {
  requestMock.mockImplementation((_m: string, cmd: string, _d: any) => {
    if (failCmds[cmd]) return Promise.reject(FAIL)
    if (cmd === 'config.get') return Promise.resolve(configResult())
    if (cmd === 'config.save') return Promise.resolve({ saved: true })
    if (cmd === 'audit') return Promise.resolve({ entries: [], total: 0 })
    return Promise.resolve({})
  })
}

async function mountView() {
  const w = mount(SecurityGuardianView)
  await flushPromises()
  return w
}

beforeEach(() => {
  requestMock.mockReset()
  useToast().toasts.splice(0)
})

describe('SecurityGuardianView 读失败错误态（BUG-20261218-006）', () => {
  it('config.get 失败 → 错误行 + 下拉不渲染 + 页头「状态不可读」（不谎报「未开启」）+ saveKey 函数级拦截 + 重试恢复', async () => {
    mockWith({ 'config.get': true })
    const w = await mountView()
    const notice = w.find('[data-test="guardian-config-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)
    expect(w.find('[data-test="guardian-mode"]').exists()).toBe(false)
    expect(w.find('[data-test="guardian-failure-policy"]').exists()).toBe(false)
    const badge = w.find('[data-test="layer-status"]')
    expect(badge.text()).toContain('状态不可读')
    expect(badge.text()).not.toContain('未开启')
    // 函数级闸：直接调 saveKey 不得发整档 config.save
    requestMock.mockClear()
    await (w.vm as any).saveKey('guardian_mode', 'high')
    await flushPromises()
    expect(requestMock.mock.calls.filter((c) => c[1] === 'config.save')).toHaveLength(0)
    expect((w.vm as any).config.guardian_mode).toBeUndefined()
    // 重试成功 → 下拉恢复且值来自真实配置
    mockWith({})
    await w.find('[data-test="guardian-config-load-error-retry"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="guardian-config-load-error"]').exists()).toBe(false)
    expect((w.find('[data-test="guardian-mode"]').element as HTMLSelectElement).value).toBe('critical')
    expect(w.find('[data-test="layer-status"]').text()).toContain('CRITICAL 全审')
    // 阳性对照：读取恢复后同一写路径放行（拦截来自错误态而非路径本身失效）
    requestMock.mockClear()
    await (w.vm as any).saveKey('guardian_mode', 'high')
    await flushPromises()
    expect(requestMock.mock.calls.filter((c) => c[1] === 'config.save')).toHaveLength(1)
    w.unmount()
  })

  it('audit 失败 → 裁决记录/误拦统计显示错误行（不谎报「暂无」）', async () => {
    mockWith({ audit: true })
    const w = await mountView()
    expect(w.find('[data-test="guardian-audit-load-error"]').exists()).toBe(true)
    expect(w.find('[data-test="guardian-stats-load-error"]').exists()).toBe(true)
    expect(w.text()).not.toContain('暂无 guardian 审计事件')
    expect(w.text()).not.toContain('暂无数据（Guardian 未开启')
    mockWith({})
    await w.find('[data-test="guardian-audit-load-error-retry"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="guardian-audit-load-error"]').exists()).toBe(false)
    expect(w.text()).toContain('暂无 guardian 审计事件')
    w.unmount()
  })

  it('读取全成功 → 无错误行（回归护栏）', async () => {
    mockWith({})
    const w = await mountView()
    expect(w.findAll('.load-notice')).toHaveLength(0)
    expect(w.find('[data-test="guardian-mode"]').exists()).toBe(true)
    w.unmount()
  })
})
