import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { useToast } from '../../../composables/useToast'

// BUG-20261218-006 回归锁：节点身份两个读取面任一失败 = 显式错误态 + 写入口
// 停用。node.update_identity 是整体写回（后端 professions:[] 落盘、tier:null
// → auto）——旧形态 config.get 失败静默留空名/缺省角色/空标签，nodes.list
// 失败静默留空职能/空档位，点「更新身份」即把真实身份/职能/档位/后端宣告
// 整体抹掉。

const requestMock = vi.fn()
vi.mock('../../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
}))

import ClusterIdentity from '../ClusterIdentity.vue'

const FAIL = 'connection lost: websocket disconnected'
const LOCAL_NODE = {
  id: 'node-self',
  name: 'Self',
  role: 'worker',
  isLocal: true,
  professions: ['dev'],
  tier: 'normal',
  runtime_backend: 'vm',
}

function mockWith(failCmds: Record<string, boolean> = {}) {
  requestMock.mockImplementation(async (_m: string, cmd: string) => {
    if (failCmds[cmd]) return Promise.reject(FAIL)
    if (cmd === 'config.get') {
      return {
        node_id: 'node-self',
        name: 'Self',
        role: 'manager',
        category: 'development',
        node_type: 'agent',
        tags: ['edge'],
        capabilities: [],
      }
    }
    if (cmd === 'nodes.list') return { nodes: [LOCAL_NODE] }
    return {}
  })
}

async function mountEditor() {
  const w = mount(ClusterIdentity)
  await flushPromises()
  return w
}

function sent(cmd: string) {
  return requestMock.mock.calls.filter(c => c[1] === cmd)
}

beforeEach(() => {
  requestMock.mockReset()
  useToast().toasts.splice(0)
})

describe('ClusterIdentity 读失败错误态（BUG-20261218-006）', () => {
  it('config.get 失败 → 错误行 + 表单不渲染（不拿空名/缺省角色冒充现状）+ 函数级拦截 + 重试恢复', async () => {
    mockWith({ 'config.get': true })
    const w = await mountEditor()
    const notice = w.find('[data-test="identity-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)
    expect(w.find('[data-test="identity-form"]').exists()).toBe(false)

    const vm = w.vm as any
    expect(vm.nodeName).toBe('')
    requestMock.mockClear()
    await vm.saveIdentity()
    vm.toggleProfession('dev')
    vm.tagInput = 'new-tag'
    vm.addTag()
    await flushPromises()
    expect(sent('node.update_identity')).toHaveLength(0)
    // 编辑函数同拦：职能不被摘、标签不被加（基底是假的，编辑无意义）
    expect(vm.professions).toEqual(['dev'])
    expect(vm.tags).toEqual([])

    // 重试成功 → 表单恢复且反映真实身份
    mockWith({})
    await w.find('[data-test="identity-load-error-retry"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="identity-load-error"]').exists()).toBe(false)
    expect(w.find('[data-test="identity-form"]').exists()).toBe(true)
    const nameInput = w.findAll('input').find(i => (i.element as HTMLInputElement).value === 'Self')
    expect(nameInput).toBeDefined()
    expect(w.text()).toContain('edge')

    // 阳性对照：读取恢复后同一写路径放行（payload 携带真实身份）
    requestMock.mockClear()
    await vm.saveIdentity()
    await flushPromises()
    expect(sent('node.update_identity')).toHaveLength(1)
    const payload = sent('node.update_identity')[0][2]
    expect(payload.name).toBe('Self')
    expect(payload.role).toBe('manager')
    expect(payload.tags).toEqual(['edge'])
    expect(payload.professions).toEqual(['dev'])
    expect(payload.tier).toBe('normal')
    expect(payload.runtime_backend).toBe('vm')
    w.unmount()
  })

  it('nodes.list 失败（config.get 成功）→ 错误行 + 表单不渲染 + 更新身份函数级拦截 + 重试恢复', async () => {
    mockWith({ 'nodes.list': true })
    const w = await mountEditor()
    const notice = w.find('[data-test="identity-nodes-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(w.find('[data-test="identity-load-error"]').exists()).toBe(false)
    expect(w.find('[data-test="identity-form"]').exists()).toBe(false)

    // 函数级闸：职能/档位基底是空的（后端 professions:[] 落盘 = 职能清空）
    const vm = w.vm as any
    expect(vm.professions).toEqual([])
    requestMock.mockClear()
    await vm.saveIdentity()
    await flushPromises()
    expect(sent('node.update_identity')).toHaveLength(0)

    // 重试成功 → 职能按钮选中态恢复
    mockWith({})
    await w.find('[data-test="identity-nodes-load-error-retry"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="identity-nodes-load-error"]').exists()).toBe(false)
    const devBtn = w.findAll('button').find(b => b.text().includes('（dev）'))!
    expect(devBtn.classes()).toContain('btn-primary')

    // 阳性对照：读取恢复后同一写路径放行
    requestMock.mockClear()
    await vm.saveIdentity()
    await flushPromises()
    expect(sent('node.update_identity')).toHaveLength(1)
    expect(sent('node.update_identity')[0][2].professions).toEqual(['dev'])
    w.unmount()
  })

  it('读取全成功 → 无错误行、表单可用（回归护栏）', async () => {
    mockWith({})
    const w = await mountEditor()
    expect(w.findAll('.load-notice')).toHaveLength(0)
    expect(w.find('[data-test="identity-form"]').exists()).toBe(true)
    w.unmount()
  })
})
