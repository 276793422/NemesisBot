import { describe, it, expect, vi, beforeEach } from 'vitest'
import { setActivePinia, createPinia } from 'pinia'

// BUG-20261129-062 回归锁：fetchRuns 在飞共享 + 后到 filter 排队补发。
// 旧实现「runsLoading 时直接 return」让后到调用被静默吞掉——fetchRuns 带
// filter（WorkflowHistory 筛选 / WorkflowList 点工作流查历史 / 切 tab），
// 在飞窗口内的后到点击丢失 = 展示与点击目标不符的错误数据。056 已修
// fetchList/fetchDrafts 在飞共享（无 filter 参数）；本位多一步排队补发
// （后到 filter 最新胜出，与在飞 filter 不同才补发）。

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
  initWSAPI: vi.fn(),
}))

import { useWorkflowStore } from '../../stores/workflow'

beforeEach(() => {
  setActivePinia(createPinia())
  requestMock.mockReset()
})

function exec(id: string): any {
  return { execution_id: id, workflow_name: 'wf', state: 'done', started_at: '', ended_at: null, has_error: false }
}

/// 轮询等待补发完成（补发是 fire-and-forget，不外泄 promise）。
async function until(cond: () => boolean, what: string) {
  for (let i = 0; i < 100; i++) {
    if (cond()) return
    await new Promise((r) => setTimeout(r, 10))
  }
  throw new Error(`condition not met: ${what}`)
}

describe('workflow store fetchRuns 在飞共享 + 排队补发', () => {
  it('在飞期间后到调用不吞：await 同一份结果（同 filter 共享）', async () => {
    let resolveList!: (v: any) => void
    requestMock.mockImplementation(() => new Promise((res) => { resolveList = res }))

    const store = useWorkflowStore()
    const f = { state: 'done' }
    const p1 = store.fetchRuns(f)
    const p2 = store.fetchRuns(f)
    resolveList({ executions: [exec('1')] })
    await Promise.all([p1, p2])

    expect(requestMock).toHaveBeenCalledTimes(1)
    expect(store.runs.map(r => r.execution_id)).toEqual(['1'])
  })

  it('后到 filter 不丢：在飞完成后补发一次，runs 最终是排队 filter 的结果', async () => {
    const resolvers: Array<(v: any) => void> = []
    requestMock.mockImplementation(
      () => new Promise((res) => { resolvers.push(res) }),
    )

    const store = useWorkflowStore()
    const p1 = store.fetchRuns({ state: 'done' })
    // 在飞窗口内的后到点击（点工作流 B 查历史）——旧实现此处被静默吞掉。
    void store.fetchRuns({ workflow_name: 'B' })

    resolvers[0]({ executions: [exec('all-running')] })
    await p1
    // 第一发完成时 runs 先是在飞 filter 的结果……
    expect(store.runs.map(r => r.execution_id)).toEqual(['all-running'])

    // ……随后排队 filter 触发补发（第二次请求），完成后 runs 被覆盖为 B 的历史。
    await until(() => requestMock.mock.calls.length >= 2, 'queued refetch fired')
    expect(requestMock.mock.calls[1][2]).toEqual({ workflow_name: 'B' })
    resolvers[1]({ executions: [exec('b-1'), exec('b-2')] })
    await until(() => store.runs.map(r => r.execution_id).join() === 'b-1,b-2', 'queued result applied')
  })

  it('排队 filter 与在飞 filter 相同：不补发（省幂等请求）', async () => {
    let resolveList!: (v: any) => void
    requestMock.mockImplementation(() => new Promise((res) => { resolveList = res }))

    const store = useWorkflowStore()
    const p1 = store.fetchRuns({ state: 'done' })
    void store.fetchRuns({ state: 'done' }) // 同 filter——覆盖式排队

    resolveList({ executions: [exec('1')] })
    await p1
    await until(() => store.runsLoading === false, 'inflight settled')
    // 留出补发窗口再断言：没有第二次请求。
    await new Promise((r) => setTimeout(r, 50))
    expect(requestMock).toHaveBeenCalledTimes(1)
  })

  it('在飞结束后共享解除：新一轮调用发起新请求', async () => {
    requestMock.mockResolvedValue({ executions: [exec('1')] })
    const store = useWorkflowStore()

    await store.fetchRuns({})
    await store.fetchRuns({})
    expect(requestMock).toHaveBeenCalledTimes(2)
  })
})
