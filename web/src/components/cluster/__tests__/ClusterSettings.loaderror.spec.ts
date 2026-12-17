import { mount, flushPromises } from '@vue/test-utils'
import type { VueWrapper } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { useToast } from '../../../composables/useToast'

// BUG-20261218-006 回归锁：集群基础设置 config.get 失败 = 显式错误态 + 写入口
// 停用。config.get 是整段写回基底——旧形态读失败静默留缺省（端口 11949/
// 21949、LLM 超时 7200、Token 空串），点「保存」即把真实端口/超时/Token 整段
// 覆盖（后端 config.save 顶层浅合并，空串 Token 直落盘）；「添加防火墙规则」
// 在缺省端口上加规则；总开关在未知现状上切换。

const requestMock = vi.fn()
vi.mock('../../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
}))
vi.mock('../ClusterRoaming.vue', () => ({
  default: { name: 'ClusterRoamingStub', render: () => null },
}))

import ClusterSettings from '../ClusterSettings.vue'

const FAIL = 'connection lost: websocket disconnected'
const CONFIG = {
  master_enabled: true,
  enabled: true,
  port: 11950,
  rpc_port: 21950,
  broadcast_interval: 45,
  llm_timeout_secs: 3600,
  token: 'tok-1',
}

function mockWith(failCmds: Record<string, boolean> = {}) {
  requestMock.mockImplementation((_m: string, cmd: string) => {
    if (failCmds[cmd]) return Promise.reject(FAIL)
    if (cmd === 'config.get') return Promise.resolve(CONFIG)
    if (cmd === 'snapshots.list') return Promise.resolve({ snapshots: [] })
    if (cmd === 'dead_list') return Promise.resolve({ dead_letters: [] })
    return Promise.resolve({})
  })
}

async function mountSettings() {
  const w = mount(ClusterSettings)
  await flushPromises()
  return w as VueWrapper<any>
}

function inputByValue(w: VueWrapper<any>, v: string) {
  return w.findAll('input').find(i => (i.element as HTMLInputElement).value === v)
}

function sent(cmd: string) {
  return requestMock.mock.calls.filter(c => c[1] === cmd)
}

beforeEach(() => {
  requestMock.mockReset()
  useToast().toasts.splice(0)
})

describe('ClusterSettings 读失败错误态（BUG-20261218-006）', () => {
  it('config.get 失败 → 错误行 + 编辑面不渲染（不拿缺省端口/空 Token 冒充现状）+ 函数级拦截 + 重试恢复', async () => {
    mockWith({ 'config.get': true })
    const w = await mountSettings()
    const notice = w.find('[data-test="cluster-config-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)
    // 编辑面不渲染：缺省值不得作为「现状」展示给用户改
    expect(inputByValue(w, '11949')).toBeUndefined()
    expect(inputByValue(w, 'tok-1')).toBeUndefined()
    expect(w.find('[data-test="cluster-settings-save"]').exists()).toBe(false)
    // 网络诊断卡不拿缺省端口冒充现状
    expect(w.find('[data-test="cluster-fw-ports-udp"]').text()).toBe('--')
    expect(w.find('[data-test="cluster-fw-ports-tcp"]').text()).toBe('--')
    expect(w.find('[data-test="cluster-fw-add"]').attributes('disabled')).toBeDefined()

    // 函数级闸：直接调写函数不得在缺省基底上发出写请求
    const vm = w.vm as any
    expect(vm.port).toBe(11949)
    expect(vm.authToken).toBe('')
    requestMock.mockClear()
    await vm.saveConfig()
    await vm.toggleMasterEnabled()
    await vm.addFirewallRules()
    await flushPromises()
    expect(sent('config.save')).toHaveLength(0)
    expect(sent('config.set_master_enabled')).toHaveLength(0)
    expect(sent('firewall.add_rules')).toHaveLength(0)

    // 重试成功 → 编辑面恢复且反映真实配置
    mockWith({})
    await w.find('[data-test="cluster-config-load-error-retry"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="cluster-config-load-error"]').exists()).toBe(false)
    expect(inputByValue(w, '11950')).toBeDefined()
    expect(inputByValue(w, '21950')).toBeDefined()
    expect(inputByValue(w, 'tok-1')).toBeDefined()
    expect(w.find('[data-test="cluster-fw-ports-udp"]').text()).toBe('11950')
    expect(w.find('[data-test="cluster-fw-ports-tcp"]').text()).toBe('21950')
    expect(w.find('[data-test="cluster-fw-add"]').attributes('disabled')).toBeUndefined()

    // 阳性对照：读取恢复后同一写路径放行（payload 携带真实端口与 Token）
    requestMock.mockClear()
    await vm.saveConfig()
    await flushPromises()
    expect(sent('config.save')).toHaveLength(1)
    const payload = sent('config.save')[0][2]
    expect(payload.port).toBe(11950)
    expect(payload.rpc_port).toBe(21950)
    expect(payload.llm_timeout_secs).toBe(3600)
    expect(payload.token).toBe('tok-1')
    w.unmount()
  })

  it('读取全成功 → 无错误行、编辑面可用（回归护栏）', async () => {
    mockWith({})
    const w = await mountSettings()
    expect(w.findAll('.load-notice')).toHaveLength(0)
    expect(inputByValue(w, '11950')).toBeDefined()
    expect(w.find('[data-test="cluster-settings-save"]').exists()).toBe(true)
    w.unmount()
  })
})
