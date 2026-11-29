import { describe, it, expect, vi, beforeEach } from 'vitest'
import { setActivePinia, createPinia } from 'pinia'
import { nextTick } from 'vue'

// BUG-20261129-056 回归锁：fetchList / fetchDrafts 在飞共享 Promise。
// 旧实现「listLoading 时直接 return」让后到的强制刷新被静默吞掉——
// WorkflowList 手动刷新按钮 refresh() / 密码设置后的锁图标刷新均
// force=true，撞上前一轮在飞就被吞，用户点刷新无任何效果。session.ts
// 2026-11-07 同形态疤痕已修成在飞共享（session.fetchList.spec.ts），
// 本位是横向同族未同步点。共享后并发调用方 await 同一次拉取。

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  // initWSAPI：useWebSocket 模块加载时回注 sendRaw（auth store 引链触发），
  // 缺导出会让本 spec 在收集期就炸。
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
  initWSAPI: vi.fn(),
}))

import { useWorkflowStore } from '../../stores/workflow'

function wf(name: string): any {
  return { name, description: '', version: '1.0.0', triggers: [], nodes: [], edges: [] }
}

beforeEach(() => {
  setActivePinia(createPinia())
  requestMock.mockReset()
})

describe('workflow store fetchList 在飞共享', () => {
  it('并发 force 调用只发一次请求，全部拿到同一份结果', async () => {
    let resolveList!: (v: any) => void
    requestMock.mockImplementation(() => new Promise((res) => { resolveList = res }))

    const store = useWorkflowStore()
    const p1 = store.fetchList(true)
    const p2 = store.fetchList(true)
    const p3 = store.fetchList(true)
    resolveList({ workflows: [wf('a'), wf('b')], trigger_driver_status: {} })
    await Promise.all([p1, p2, p3])
    await nextTick()

    expect(requestMock).toHaveBeenCalledTimes(1)
    expect(store.workflows.map(w => w.name)).toEqual(['a', 'b'])
  })

  it('成功后 5s 缓存内非强制调用不再发请求；强制调用照样重发', async () => {
    requestMock.mockResolvedValue({ workflows: [wf('a')], trigger_driver_status: {} })
    const store = useWorkflowStore()

    await store.fetchList(true)
    await store.fetchList() // 缓存命中
    expect(requestMock).toHaveBeenCalledTimes(1)

    await store.fetchList(true) // 强制 → 重发
    expect(requestMock).toHaveBeenCalledTimes(2)
  })

  it('在飞结束后共享解除：新一轮调用发起新请求', async () => {
    let resolveList!: (v: any) => void
    requestMock.mockImplementationOnce(() => new Promise((res) => { resolveList = res }))

    const store = useWorkflowStore()
    const p1 = store.fetchList(true)
    resolveList({ workflows: [wf('a')], trigger_driver_status: {} })
    await p1

    requestMock.mockResolvedValueOnce({ workflows: [wf('a'), wf('b')], trigger_driver_status: {} })
    await store.fetchList(true)
    expect(requestMock).toHaveBeenCalledTimes(2)
    expect(store.workflows.map(w => w.name)).toEqual(['a', 'b'])
  })

  it('在飞失败也解除共享：下一轮调用发起新请求且落错误态', async () => {
    requestMock.mockRejectedValueOnce('boom')
    const store = useWorkflowStore()

    await store.fetchList(true)
    // string 错误原样透传（catch 分支：typeof e === 'string' ? e : 默认文案）
    expect(store.listError).toBe('boom')

    requestMock.mockResolvedValueOnce({ workflows: [wf('a')], trigger_driver_status: {} })
    await store.fetchList(true)
    expect(requestMock).toHaveBeenCalledTimes(2)
    expect(store.listError).toBeNull()
    expect(store.workflows.map(w => w.name)).toEqual(['a'])
  })
})

describe('workflow store fetchDrafts 在飞共享（BUG-20261129-056 横向同族）', () => {
  it('并发 force 调用只发一次 draft_list，全部拿到同一份结果', async () => {
    let resolveList!: (v: any) => void
    requestMock.mockImplementation(() => new Promise((res) => { resolveList = res }))

    const store = useWorkflowStore()
    const p1 = store.fetchDrafts(true)
    const p2 = store.fetchDrafts(true)
    resolveList({ drafts: [{ name: 'd1' }, { name: 'd2' }] })
    await Promise.all([p1, p2])
    await nextTick()

    const listCalls = requestMock.mock.calls.filter(c => c[1] === 'draft_list')
    expect(listCalls).toHaveLength(1)
    expect(store.drafts.map(d => d.name)).toEqual(['d1', 'd2'])
  })

  it('在飞结束后共享解除：新一轮调用发起新请求', async () => {
    let resolveList!: (v: any) => void
    requestMock.mockImplementationOnce(() => new Promise((res) => { resolveList = res }))

    const store = useWorkflowStore()
    const p1 = store.fetchDrafts(true)
    resolveList({ drafts: [{ name: 'd1' }] })
    await p1

    requestMock.mockResolvedValueOnce({ drafts: [{ name: 'd1' }, { name: 'd2' }] })
    await store.fetchDrafts(true)
    const listCalls = requestMock.mock.calls.filter(c => c[1] === 'draft_list')
    expect(listCalls).toHaveLength(2)
    expect(store.drafts.map(d => d.name)).toEqual(['d1', 'd2'])
  })
})
