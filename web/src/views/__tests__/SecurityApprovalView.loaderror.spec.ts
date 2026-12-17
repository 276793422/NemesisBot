import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { useToast } from '../../composables/useToast'

// BUG-20261218-006 回归锁：审批页四个读取面读失败 = 显式错误态 + 写入口
// 停用。config.get 是整档写回基底——旧形态读失败静默留 {}，免打扰开关
// 显示「关」且一切即把仅含 approvals 一键的对象整档写回 = 其余安全配置
// 全部回落缺省；approvals.list / eval_rules.list 失败谎报「暂无规则」，
// 且「清空」「恢复默认集」在看不见的现状上可点（破坏性操作）。

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
}))

import SecurityApprovalView from '../SecurityApprovalView.vue'

const FAIL = 'connection lost: websocket disconnected'

function configResult() {
  return {
    default_action: 'allow',
    log_all_operations: true,
    guardian_failure_policy: 'ask',
    guardian_mode: 'off',
    approvals: { auto_approve: true },
    file_rules: { read: [{ pattern: 'C:\\\\secret\\\\**', action: 'deny', comment: '', resource: '' }] },
  }
}

const APPROVAL_RULE = { op: 'process_exec', pattern: 'cargo test *', action: 'allow', created_at: '2026-12-01T00:00:00Z' }
const EVAL_RULE = {
  id: 'probe-aws-cli',
  description: '探测 aws cli',
  level: 'high',
  enabled: true,
  source: 'tool_trace',
  min_count: 1,
  conditions: [{ field: 'arguments.command', op: 'contains', value: 'aws' }],
}

function mockWith(failCmds: Record<string, boolean> = {}) {
  requestMock.mockImplementation((_m: string, cmd: string, _d: any) => {
    if (failCmds[cmd]) return Promise.reject(FAIL)
    if (cmd === 'config.get') return Promise.resolve(configResult())
    if (cmd === 'config.save') return Promise.resolve({ saved: true })
    if (cmd === 'approvals.status') return Promise.resolve({ injected: true, enabled: true, auto_approved_count: 0 })
    if (cmd === 'approvals.list') return Promise.resolve({ rules: [APPROVAL_RULE] })
    if (cmd === 'approvals.clear') return Promise.resolve({ cleared: 1 })
    if (cmd === 'eval_rules.list') return Promise.resolve({ rules: [EVAL_RULE], version: 3 })
    if (cmd === 'eval_rules.reset') return Promise.resolve({ replaced: 1, count: 9 })
    return Promise.resolve({})
  })
}

async function mountView() {
  const w = mount(SecurityApprovalView)
  await flushPromises()
  return w
}

let confirmSpy: ReturnType<typeof vi.spyOn>

beforeEach(() => {
  requestMock.mockReset()
  useToast().toasts.splice(0)
  confirmSpy = vi.spyOn(window, 'confirm').mockReturnValue(true)
})

afterEach(() => {
  confirmSpy.mockRestore()
})

describe('SecurityApprovalView 读失败错误态（BUG-20261218-006）', () => {
  it('config.get 失败 → 免打扰卡错误行 + 开关不渲染（不谎报「关」）+ onAutoApproveToggle 函数级拦截 + 重试恢复', async () => {
    mockWith({ 'config.get': true })
    const w = await mountView()
    const notice = w.find('[data-test="approval-config-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)
    expect(w.find('[data-test="auto-approve-toggle"]').exists()).toBe(false)
    // 函数级闸：直接调开关处理器不得发整档 config.save
    const vm = w.vm as any
    requestMock.mockClear()
    await vm.onAutoApproveToggle({ target: { checked: false } })
    await flushPromises()
    expect(requestMock.mock.calls.filter((c) => c[1] === 'config.save')).toHaveLength(0)
    expect(vm.config.approvals).toBeUndefined()
    // 重试成功 → 开关恢复且反映真实配置（auto_approve=true）
    mockWith({})
    await w.find('[data-test="approval-config-load-error-retry"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="approval-config-load-error"]').exists()).toBe(false)
    expect((w.find('[data-test="auto-approve-toggle"]').element as HTMLInputElement).checked).toBe(true)
    // 阳性对照：读取恢复后同一写路径放行（拦截来自错误态而非路径本身失效）
    requestMock.mockClear()
    await vm.onAutoApproveToggle({ target: { checked: false } })
    await flushPromises()
    expect(requestMock.mock.calls.filter((c) => c[1] === 'config.save')).toHaveLength(1)
    w.unmount()
  })

  it('approvals.status 失败 → 运行态错误行（不谎报「未装配」）', async () => {
    mockWith({ 'approvals.status': true })
    const w = await mountView()
    expect(w.find('[data-test="approval-status-load-error"]').exists()).toBe(true)
    expect(w.text()).not.toContain('运行态未装配')
    mockWith({})
    await w.find('[data-test="approval-status-load-error-retry"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="approval-status-load-error"]').exists()).toBe(false)
    expect(w.find('[data-test="auto-approve-status"]').exists()).toBe(true)
    w.unmount()
  })

  it('approvals.list 失败 → 错误行替代「暂无规则」；清空钮禁用；add/clear 函数级拦截', async () => {
    mockWith({ 'approvals.list': true })
    const w = await mountView()
    const notice = w.find('[data-test="approval-rules-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)
    expect(w.find('[data-test="approval-rules-card"]').text()).not.toContain('暂无规则')
    expect(w.find('[data-test="approval-rules-clear"]').attributes('disabled')).toBeDefined()
    expect(w.find('[data-test="approval-rule-add"]').attributes('disabled')).toBeDefined()
    const vm = w.vm as any
    vm.arForm = { op: 'process_exec', pattern: 'cargo test *' }
    requestMock.mockClear()
    await vm.addApprovalRule()
    await vm.clearApprovalRules()
    await flushPromises()
    expect(requestMock.mock.calls.filter((c) => c[1] === 'approvals.add' || c[1] === 'approvals.clear')).toHaveLength(0)
    mockWith({})
    await w.find('[data-test="approval-rules-load-error-retry"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="approval-rules-load-error"]').exists()).toBe(false)
    expect(w.find('[data-test="approval-rules-table"]').exists()).toBe(true)
    expect(w.find('[data-test="approval-rule-add"]').attributes('disabled')).toBeUndefined()
    // 阳性对照：读取恢复后同一写路径放行
    vm.arForm = { op: 'process_exec', pattern: 'cargo test *' }
    requestMock.mockClear()
    await vm.addApprovalRule()
    await flushPromises()
    expect(requestMock.mock.calls.filter((c) => c[1] === 'approvals.add')).toHaveLength(1)
    w.unmount()
  })

  it('eval_rules.list 失败 → 错误行替代「暂无规则」；新增/恢复默认集禁用 + 函数级拦截', async () => {
    mockWith({ 'eval_rules.list': true })
    const w = await mountView()
    const notice = w.find('[data-test="eval-rules-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)
    expect(w.find('[data-test="eval-rules-card"]').text()).not.toContain('暂无规则')
    expect(w.find('[data-test="eval-rule-new"]').attributes('disabled')).toBeDefined()
    expect(w.find('[data-test="eval-rule-reset"]').attributes('disabled')).toBeDefined()
    const vm = w.vm as any
    requestMock.mockClear()
    await vm.resetEvalRules()
    vm.openEvalNew()
    await flushPromises()
    expect(requestMock.mock.calls.filter((c) => c[1] === 'eval_rules.reset')).toHaveLength(0)
    expect(vm.erModal.open).toBe(false)
    mockWith({})
    await w.find('[data-test="eval-rules-load-error-retry"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="eval-rules-load-error"]').exists()).toBe(false)
    expect(w.find('[data-test="eval-rules-table"]').exists()).toBe(true)
    expect(w.find('[data-test="eval-rule-reset"]').attributes('disabled')).toBeUndefined()
    // 阳性对照：读取恢复后同一写路径放行
    requestMock.mockClear()
    await vm.resetEvalRules()
    await flushPromises()
    expect(requestMock.mock.calls.filter((c) => c[1] === 'eval_rules.reset')).toHaveLength(1)
    w.unmount()
  })

  it('读取全成功 → 无错误行、写入口可用（回归护栏）', async () => {
    mockWith({})
    const w = await mountView()
    expect(w.findAll('.load-notice')).toHaveLength(0)
    expect(w.find('[data-test="auto-approve-toggle"]').exists()).toBe(true)
    expect(w.find('[data-test="approval-rules-clear"]').attributes('disabled')).toBeUndefined()
    expect(w.find('[data-test="eval-rule-reset"]').attributes('disabled')).toBeUndefined()
    w.unmount()
  })
})
