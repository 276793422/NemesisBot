import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'

// useApprovals（M7 审批卡状态单例）：
// - SSE `approval-requested` → pendingApprovals 入列（去重保原到期时刻）；
// - `approval.pending` 补拉（断线漏事件）；
// - respond 成功 → 本地移除 + 成功 toast；unknown/not wired 错误 → 也移除；
// - 倒计时到期 → pruneExpired 摘卡片（服务端已自动拒绝）。
// useSSE / useWSAPI / useToast 全部打桩。

const sseHandlers = new Map<string, (data?: unknown) => void>()
const wsapiRequest = vi.fn()

vi.mock('../useSSE', () => ({
  on: vi.fn((type: string, handler: (data?: unknown) => void) => {
    sseHandlers.set(type, handler)
  }),
  off: vi.fn(),
}))

vi.mock('../useWSAPI', () => ({
  useWSAPI: () => ({ request: wsapiRequest }),
}))

const toasts: Array<{ msg: string; type: string }> = []
vi.mock('../useToast', () => ({
  useToast: () => ({
    toasts: [],
    info: (m: string) => toasts.push({ msg: m, type: 'info' }),
    success: (m: string) => toasts.push({ msg: m, type: 'success' }),
    warn: (m: string) => toasts.push({ msg: m, type: 'warn' }),
    error: (m: string) => toasts.push({ msg: m, type: 'error' }),
    remove: vi.fn(),
  }),
}))

import { useApprovals, _resetApprovalsForTest } from '../useApprovals'

function fireApproval(data: Record<string, unknown>) {
  sseHandlers.get('approval-requested')!(data)
}

function fireRemote(data: Record<string, unknown>) {
  sseHandlers.get('approval-remote-requested')!(data)
}

function makePayload(requestId: string, overrides: Record<string, unknown> = {}) {
  return {
    request_id: requestId,
    operation: 'process_exec',
    target: 'cargo publish',
    risk_level: 'HIGH',
    reason: 'rule: exec-publish',
    timeout_secs: 60,
    age_secs: 0,
    ...overrides,
  }
}

beforeEach(() => {
  _resetApprovalsForTest()
  sseHandlers.clear()
  wsapiRequest.mockReset()
  toasts.length = 0
  vi.useFakeTimers()
})

afterEach(() => {
  vi.useRealTimers()
})

describe('useApprovals', () => {
  it('SSE 事件入列；重复 request_id 去重且不重置到期时刻', () => {
    const { pendingApprovals, initApprovals } = useApprovals()
    initApprovals()

    vi.setSystemTime(new Date('2026-09-06T08:00:00'))
    fireApproval(makePayload('r1'))
    expect(pendingApprovals).toHaveLength(1)
    const firstExpiry = pendingApprovals[0].expiresAt

    vi.setSystemTime(new Date('2026-09-06T08:00:05'))
    // 同一请求重放（重连重放场景）：age 更大也不改已有到期时刻。
    fireApproval(makePayload('r1', { age_secs: 5 }))
    expect(pendingApprovals).toHaveLength(1)
    expect(pendingApprovals[0].expiresAt).toBe(firstExpiry)
  })

  it('expiresAt = now + (timeout_secs - age_secs)*1000', () => {
    const { pendingApprovals, initApprovals } = useApprovals()
    initApprovals()

    vi.setSystemTime(new Date('2026-09-06T08:00:00'))
    fireApproval(makePayload('r-age', { timeout_secs: 60, age_secs: 10 }))
    // 2026-09-06T08:00:00 的 epoch 是确定的，直接比对增量。
    expect(pendingApprovals[0].expiresAt - Date.now()).toBe(50_000)
  })

  it('initApprovals 幂等：重复调用不重复订阅/补拉（本地+远程各一次）', () => {
    const { initApprovals } = useApprovals()
    initApprovals()
    initApprovals()
    expect(wsapiRequest).toHaveBeenCalledTimes(2)
    expect(wsapiRequest).toHaveBeenCalledWith('approval', 'pending', {}, 5000)
    expect(wsapiRequest).toHaveBeenCalledWith('approval', 'remote_list', {}, 5000)
  })

  it('补拉 pending 列表入列（断线漏事件恢复）', async () => {
    wsapiRequest.mockResolvedValue({ pending: [makePayload('seed-1'), makePayload('seed-2')] })
    const { pendingApprovals, initApprovals } = useApprovals()
    initApprovals()
    await vi.waitFor(() => expect(pendingApprovals).toHaveLength(2))
    expect(pendingApprovals.map(a => a.request_id)).toEqual(['seed-1', 'seed-2'])
  })

  // 2026-10-15 真机「刷新页面闪审批卡」回归锁：裁决窗口已过（age>=timeout）
  // 的死条目——本地与远程两条种子路径都不得种卡（种进来 1s 内必被摘）。
  // 死活混批：waitFor 等活条目入列，证明种子确实处理过，0 断言不空转。
  it('种子/事件里 age>=timeout 的死条目不种卡（本地+远程）', async () => {
    wsapiRequest.mockImplementation((_mod: string, cmd: string) =>
      cmd === 'pending'
        ? Promise.resolve({
            pending: [
              makePayload('dead-local', { timeout_secs: 300, age_secs: 300 }),
              makePayload('alive-local', { timeout_secs: 300, age_secs: 10 }),
            ],
          })
        : Promise.resolve({
            pending: [
              makeRemotePayload('dead-remote', { timeout_secs: 300, age_secs: 359 }),
              makeRemotePayload('alive-remote', { timeout_secs: 300, age_secs: 30 }),
            ],
          }),
    )
    const { pendingApprovals, pendingRemoteApprovals, initApprovals } = useApprovals()
    initApprovals()
    await vi.waitFor(() => expect(pendingApprovals.map(a => a.request_id)).toEqual(['alive-local']))
    expect(pendingRemoteApprovals.map(a => a.request_id)).toEqual(['alive-remote'])

    // SSE 实时事件同样拦：死条目不进列。
    fireApproval(makePayload('dead-live', { timeout_secs: 300, age_secs: 300 }))
    fireRemote(makeRemotePayload('dead-live-r', { timeout_secs: 300, age_secs: 300 }))
    expect(pendingApprovals.map(a => a.request_id)).toEqual(['alive-local'])
    expect(pendingRemoteApprovals.map(a => a.request_id)).toEqual(['alive-remote'])
  })

  it('respond 成功 → 本地移除 + 成功 toast', async () => {
    wsapiRequest.mockResolvedValue({ delivered: true })
    const { pendingApprovals, respondTo, initApprovals } = useApprovals()
    initApprovals()
    fireApproval(makePayload('r-ok'))
    expect(pendingApprovals).toHaveLength(1)

    await respondTo('r-ok', true)
    expect(wsapiRequest).toHaveBeenCalledWith('approval', 'respond', {
      request_id: 'r-ok',
      approved: true,
      always: false,
    })
    expect(pendingApprovals).toHaveLength(0)
    expect(toasts.some(t => t.type === 'success')).toBe(true)
  })

  it('F3: respondTo(r, true, true) → always 透传 + 「记住」toast', async () => {
    wsapiRequest.mockResolvedValue({ delivered: true })
    const { respondTo, initApprovals } = useApprovals()
    initApprovals()

    await respondTo('r-always', true, true)
    expect(wsapiRequest).toHaveBeenCalledWith('approval', 'respond', {
      request_id: 'r-always',
      approved: true,
      always: true,
    })
    const ok = toasts.find(t => t.type === 'success')
    expect(ok?.msg).toContain('记住')
  })

  it('F3: SSE payload 的 pattern 入列（总是允许确认串）', () => {
    const { pendingApprovals, initApprovals } = useApprovals()
    initApprovals()
    fireApproval(makePayload('r-pat', { pattern: 'cargo publish *' }))
    expect(pendingApprovals[0].pattern).toBe('cargo publish *')
    // 无 pattern = 不适用。
    fireApproval(makePayload('r-nopat'))
    expect(pendingApprovals[1].pattern).toBeUndefined()
  })

  it('F6: approval-resolved 事件 → 静默摘卡（竞速败方无感关闭）', () => {
    const { pendingApprovals, initApprovals } = useApprovals()
    initApprovals()
    fireApproval(makePayload('r-loser'))
    fireApproval(makePayload('r-keep'))
    expect(pendingApprovals).toHaveLength(2)

    // 另一窗口已裁决 r-loser → 广播到达 → 本地卡移除，另一张不受影响。
    sseHandlers.get('approval-resolved')!({ request_id: 'r-loser', decision: 'approved' })
    expect(pendingApprovals.map(a => a.request_id)).toEqual(['r-keep'])
    // 无错误 toast（静默语义）。
    expect(toasts.some(t => t.type === 'error')).toBe(false)
    // 非法 payload（缺 request_id）被忽略。
    sseHandlers.get('approval-resolved')!({ decision: 'denied' })
    expect(pendingApprovals).toHaveLength(1)
  })

  it('F6: respondTo 的 note 只在有值时进 payload', async () => {
    wsapiRequest.mockResolvedValue({ delivered: true })
    const { respondTo, initApprovals } = useApprovals()
    initApprovals()

    await respondTo('r-n1', false, false, '别动生产配置')
    expect(wsapiRequest).toHaveBeenLastCalledWith('approval', 'respond', {
      request_id: 'r-n1',
      approved: false,
      always: false,
      note: '别动生产配置',
    })
    // 未传 note = 缺键（与旧前端 payload 字节兼容）。
    await respondTo('r-n2', true, false)
    expect(wsapiRequest).toHaveBeenLastCalledWith('approval', 'respond', {
      request_id: 'r-n2',
      approved: true,
      always: false,
    })
  })

  it('respond 返回 unknown/not wired → 卡片同步移除 + 错误 toast', async () => {
    wsapiRequest.mockRejectedValue('unknown approval request: r-gone')
    const { pendingApprovals, respondTo, initApprovals } = useApprovals()
    initApprovals()
    fireApproval(makePayload('r-gone'))
    expect(pendingApprovals).toHaveLength(1)

    await respondTo('r-gone', false)
    expect(pendingApprovals).toHaveLength(0)
    expect(toasts.some(t => t.type === 'error')).toBe(true)
  })

  it('respond 其他错误 → 卡片保留（用户可重试）', async () => {
    wsapiRequest.mockRejectedValue('timeout: approval.respond')
    const { pendingApprovals, respondTo, initApprovals } = useApprovals()
    initApprovals()
    fireApproval(makePayload('r-keep'))

    await respondTo('r-keep', true)
    expect(pendingApprovals).toHaveLength(1)
    expect(toasts.some(t => t.type === 'error')).toBe(true)
  })

  it('倒计时到期 → pruneExpired 摘卡片（服务端已自动拒绝）', async () => {
    const { pendingApprovals, initApprovals } = useApprovals()
    initApprovals()
    fireApproval(makePayload('r-exp', { timeout_secs: 2 }))
    expect(pendingApprovals).toHaveLength(1)

    vi.advanceTimersByTime(1000)
    expect(pendingApprovals).toHaveLength(1)
    vi.advanceTimersByTime(1100)
    expect(pendingApprovals).toHaveLength(0)
  })

  // ---- M5（2026-10-10 集群无人值守硬化：远程审批列表）----

  function makeRemotePayload(requestId: string, overrides: Record<string, unknown> = {}) {
    return {
      request_id: requestId,
      short_id: requestId.slice(0, 8),
      worker: 'node-b',
      operation: 'process_exec',
      target: 'rm -rf build/',
      risk_level: 'CRITICAL',
      reason: '看板 #7',
      timeout_secs: 300,
      age_secs: 0,
      ...overrides,
    }
  }

  it('M5: approval-remote-requested → pendingRemoteApprovals 入列；缺 short_id 忽略', () => {
    const { pendingRemoteApprovals, initApprovals } = useApprovals()
    initApprovals()

    fireRemote(makeRemotePayload('m5-1'))
    expect(pendingRemoteApprovals).toHaveLength(1)
    expect(pendingRemoteApprovals[0].short_id).toBe('m5-1')
    expect(pendingRemoteApprovals[0].worker).toBe('node-b')
    // 缺 short_id（非法 payload）不入列。
    sseHandlers.get('approval-remote-requested')!({ request_id: 'm5-bad' })
    expect(pendingRemoteApprovals).toHaveLength(1)
  })

  it('M5: 远程列表与本地列表隔离；expiresAt 同公式', () => {
    const { pendingApprovals, pendingRemoteApprovals, initApprovals } = useApprovals()
    initApprovals()

    vi.setSystemTime(new Date('2026-09-06T08:00:00'))
    fireApproval(makePayload('local-x'))
    fireRemote(makeRemotePayload('remote-x', { timeout_secs: 300, age_secs: 60 }))
    expect(pendingApprovals).toHaveLength(1)
    expect(pendingRemoteApprovals).toHaveLength(1)
    expect(pendingRemoteApprovals[0].expiresAt - Date.now()).toBe(240_000)
  })

  it('M5: approval-remote-resolved → 远程卡移除（本地卡不受影响）', () => {
    const { pendingApprovals, pendingRemoteApprovals, initApprovals } = useApprovals()
    initApprovals()
    fireApproval(makePayload('local-keep'))
    fireRemote(makeRemotePayload('remote-gone'))
    expect(pendingRemoteApprovals).toHaveLength(1)

    sseHandlers.get('approval-remote-resolved')!({
      request_id: 'remote-gone',
      decision: 'approved',
      source: 'worker',
    })
    expect(pendingRemoteApprovals).toHaveLength(0)
    expect(pendingApprovals.map(a => a.request_id)).toEqual(['local-keep'])
  })

  it('M5: remote_list 兜底补拉入列（断线漏事件恢复）', async () => {
    wsapiRequest.mockImplementation((_mod: string, cmd: string) =>
      cmd === 'remote_list'
        ? Promise.resolve({ pending: [makeRemotePayload('m5-seed')] })
        : Promise.resolve({}),
    )
    const { pendingRemoteApprovals, initApprovals } = useApprovals()
    initApprovals()
    await vi.waitFor(() => expect(pendingRemoteApprovals).toHaveLength(1))
    expect(pendingRemoteApprovals[0].request_id).toBe('m5-seed')
  })

  it('M5: respondRemoteTo 成功 → 远程卡移除 + 成功 toast；unknown → 也移除', async () => {
    // 按 cmd+request_id 定向打桩（seed pending/remote_list 也在消费 mock，
    // Once 队列会被它们吃掉）。
    wsapiRequest.mockImplementation((mod: string, cmd: string, data: any) =>
      mod === 'approval' && cmd === 'remote_respond' && data?.request_id === 'm5-gone'
        ? Promise.reject('unknown remote approval: m5-gone')
        : Promise.resolve({ delivered: true }),
    )
    const { pendingRemoteApprovals, respondRemoteTo, initApprovals } = useApprovals()
    initApprovals()
    fireRemote(makeRemotePayload('m5-ok'))
    fireRemote(makeRemotePayload('m5-gone'))
    expect(pendingRemoteApprovals).toHaveLength(2)

    await respondRemoteTo('m5-ok', true)
    expect(wsapiRequest).toHaveBeenCalledWith('approval', 'remote_respond', {
      request_id: 'm5-ok',
      approved: true,
    })
    expect(pendingRemoteApprovals.map(a => a.request_id)).toEqual(['m5-gone'])
    expect(toasts.some(t => t.type === 'success')).toBe(true)

    // unknown = worker 已超时/已裁决 → 卡片同步摘除 + 错误 toast。
    await respondRemoteTo('m5-gone', false)
    expect(pendingRemoteApprovals).toHaveLength(0)
    expect(toasts.some(t => t.type === 'error')).toBe(true)
  })

  it('M5: respondRemoteTo 传输失败 → 卡保留（可重发）；note 只在有值时进 payload', async () => {
    // 首次（带 note 的拒绝）传输失败 → 卡保留；重发（批准）成功 → 摘除。
    wsapiRequest.mockImplementation((mod: string, cmd: string, data: any) =>
      mod === 'approval' && cmd === 'remote_respond' && data?.note === '先别删'
        ? Promise.reject('RPC call to node-b failed: timeout')
        : Promise.resolve({ delivered: true }),
    )
    const { pendingRemoteApprovals, respondRemoteTo, initApprovals } = useApprovals()
    initApprovals()
    fireRemote(makeRemotePayload('m5-retry'))
    expect(pendingRemoteApprovals).toHaveLength(1)

    await respondRemoteTo('m5-retry', false, '先别删')
    expect(wsapiRequest).toHaveBeenLastCalledWith('approval', 'remote_respond', {
      request_id: 'm5-retry',
      approved: false,
      note: '先别删',
    })
    expect(pendingRemoteApprovals).toHaveLength(1)
    expect(toasts.some(t => t.type === 'error')).toBe(true)

    await respondRemoteTo('m5-retry', true)
    expect(wsapiRequest).toHaveBeenLastCalledWith('approval', 'remote_respond', {
      request_id: 'm5-retry',
      approved: true,
    })
    expect(pendingRemoteApprovals).toHaveLength(0)
  })

  // ---- L07（2026-11-01：审批卡 diff 预览透传）----

  it('L07: SSE payload 的 preview/preview_format 入列；非法格式归 undefined', () => {
    const { pendingApprovals, initApprovals } = useApprovals()
    initApprovals()

    fireApproval(
      makePayload('l07-pv', {
        preview: '--- a/f\n+++ b/f\n@@ -1,1 +1,1 @@\n-old\n+new\n',
        preview_format: 'diff',
      }),
    )
    expect(pendingApprovals[0].preview).toContain('+new')
    expect(pendingApprovals[0].preview_format).toBe('diff')

    // 非法格式值（后端只产 diff/text，防御性归一）。
    fireApproval(makePayload('l07-bad', { preview: 'x', preview_format: 'html' }))
    const bad = pendingApprovals.find(a => a.request_id === 'l07-bad')!
    expect(bad.preview).toBe('x')
    expect(bad.preview_format).toBeUndefined()

    // 无 preview 键（旧链路/无 args）= undefined，卡片无预览区。
    fireApproval(makePayload('l07-none'))
    expect(pendingApprovals.find(a => a.request_id === 'l07-none')!.preview).toBeUndefined()
  })

  // ---- 并行批审批聚合（BUG-A 第三层，2026-11-05）----

  it('批聚合: SSE payload 的 batch_id 入列；缺省 undefined（单卡兼容）', () => {
    const { pendingApprovals, initApprovals } = useApprovals()
    initApprovals()

    fireApproval(makePayload('b-1', { batch_id: 'batch-x' }))
    fireApproval(makePayload('b-2', { batch_id: 'batch-x' }))
    fireApproval(makePayload('solo-1'))
    expect(pendingApprovals.find(a => a.request_id === 'b-1')!.batch_id).toBe('batch-x')
    expect(pendingApprovals.find(a => a.request_id === 'b-2')!.batch_id).toBe('batch-x')
    expect(pendingApprovals.find(a => a.request_id === 'solo-1')!.batch_id).toBeUndefined()

    // 空串批号（后端 skip 语义的防御镜像）= undefined。
    fireApproval(makePayload('b-empty', { batch_id: '' }))
    expect(pendingApprovals.find(a => a.request_id === 'b-empty')!.batch_id).toBeUndefined()
  })

  it('respondBatch 成功 → 同批整组摘卡 + 成功 toast（单卡/异批不受影响）', async () => {
    wsapiRequest.mockResolvedValue({ responded: 2, skipped: 0 })
    const { pendingApprovals, respondBatch, initApprovals } = useApprovals()
    initApprovals()
    fireApproval(makePayload('bx-1', { batch_id: 'batch-x' }))
    fireApproval(makePayload('bx-2', { batch_id: 'batch-x' }))
    fireApproval(makePayload('by-1', { batch_id: 'batch-y' }))
    fireApproval(makePayload('solo-k'))
    expect(pendingApprovals).toHaveLength(4)

    await respondBatch('batch-x', true)
    expect(wsapiRequest).toHaveBeenCalledWith('approval', 'respond_batch', {
      batch_id: 'batch-x',
      approved: true,
      always: false,
    })
    expect(pendingApprovals.map(a => a.request_id)).toEqual(['by-1', 'solo-k'])
    expect(toasts.some(t => t.type === 'success')).toBe(true)
  })

  it('respondBatch: always 透传；note 只在有值时进 payload', async () => {
    wsapiRequest.mockResolvedValue({ responded: 1, skipped: 0 })
    const { respondBatch, initApprovals } = useApprovals()
    initApprovals()

    await respondBatch('batch-d', false, false, '整批拒绝')
    expect(wsapiRequest).toHaveBeenLastCalledWith('approval', 'respond_batch', {
      batch_id: 'batch-d',
      approved: false,
      always: false,
      note: '整批拒绝',
    })
    // 批准 + 总是允许：always 透传、未传 note = 缺键。
    await respondBatch('batch-a', true, true)
    expect(wsapiRequest).toHaveBeenLastCalledWith('approval', 'respond_batch', {
      batch_id: 'batch-a',
      approved: true,
      always: true,
    })
  })

  it('respondBatch 返回 no pending approvals in batch → 整组同步摘卡 + 错误 toast', async () => {
    wsapiRequest.mockRejectedValue('no pending approvals in batch: batch-gone')
    const { pendingApprovals, respondBatch, initApprovals } = useApprovals()
    initApprovals()
    fireApproval(makePayload('bg-1', { batch_id: 'batch-gone' }))
    fireApproval(makePayload('bg-2', { batch_id: 'batch-gone' }))
    expect(pendingApprovals).toHaveLength(2)

    await respondBatch('batch-gone', false)
    expect(pendingApprovals).toHaveLength(0)
    expect(toasts.some(t => t.type === 'error')).toBe(true)
  })

  it('respondBatch 其他错误 → 卡保留（用户可重试）', async () => {
    wsapiRequest.mockRejectedValue('timeout: approval.respond_batch')
    const { pendingApprovals, respondBatch, initApprovals } = useApprovals()
    initApprovals()
    fireApproval(makePayload('bk-1', { batch_id: 'batch-keep' }))
    expect(pendingApprovals).toHaveLength(1)

    await respondBatch('batch-keep', true)
    expect(pendingApprovals).toHaveLength(1)
    expect(toasts.some(t => t.type === 'error')).toBe(true)
  })

  // BUG-20261115-028 回归锁：L2 resync 契约——断线窗口滑出 1000 帧重放环后
  // approval-requested 事件不可补发，resync 到场必须重拉本地+远程 pending
  // （此前只在页面初始化拉一次，窗口内错过的卡永不出现 → 服务端到点自动拒）。
  it('resync → 本地+远程 pending 重拉（环溢出窗口漏卡恢复）', async () => {
    // 初始补拉为空（页面加载时无卡）。
    wsapiRequest.mockResolvedValue({ pending: [] })
    const { pendingApprovals, initApprovals } = useApprovals()
    initApprovals()
    await vi.waitFor(() => expect(wsapiRequest).toHaveBeenCalledTimes(2))
    expect(pendingApprovals).toHaveLength(0)

    // 断线窗口内错过的卡（事件已滑出环，SSE 不会重放）；重拉此时返回它。
    wsapiRequest.mockImplementation((_mod: string, cmd: string) =>
      cmd === 'pending'
        ? Promise.resolve({ pending: [makePayload('late-1')] })
        : Promise.resolve({ pending: [] }),
    )
    sseHandlers.get('resync')!({})
    await vi.waitFor(() =>
      expect(pendingApprovals.map(a => a.request_id)).toEqual(['late-1']),
    )
  })

  // ---- #40 任务粒度授权（2026-12-05：task_scope 旗标透传）----
  // 契约：规则写入只在后端 approved && always 时发生，`task_scope` 只收窄
  // 作用域（会话键由后端从审批条目派生，客户端只送旗标）。前端镜像闸 =
  // `always && taskScope` 才发旗标——不带 always 的悬空 task_scope 不上线。

  it('#40: respondTo(r, true, true, undefined, true) → always + task_scope 双旗标 + toast 标注「仅本任务内」', async () => {
    wsapiRequest.mockResolvedValue({ delivered: true })
    const { respondTo, initApprovals } = useApprovals()
    initApprovals()

    await respondTo('r-task', true, true, undefined, true)
    expect(wsapiRequest).toHaveBeenLastCalledWith('approval', 'respond', {
      request_id: 'r-task',
      approved: true,
      always: true,
      task_scope: true,
    })
    const ok = toasts.find(t => t.type === 'success')
    expect(ok?.msg).toContain('仅本任务内')
  })

  it('#40: task_scope 不与 always 同用 → 不发悬空旗标（后端 approved&&always 才写规则）', async () => {
    wsapiRequest.mockResolvedValue({ delivered: true })
    const { respondTo, initApprovals } = useApprovals()
    initApprovals()

    // 批准本次（无 always）：旗标丢弃。
    await respondTo('r-task-na', true, false, undefined, true)
    expect(wsapiRequest).toHaveBeenLastCalledWith('approval', 'respond', {
      request_id: 'r-task-na',
      approved: true,
      always: false,
    })
    // 拒绝（无 always）：旗标丢弃，note 照常。
    await respondTo('r-task-rej', false, false, '不做', true)
    expect(wsapiRequest).toHaveBeenLastCalledWith('approval', 'respond', {
      request_id: 'r-task-rej',
      approved: false,
      always: false,
      note: '不做',
    })
  })

  it('#40: 既有调用形态零漂移——不带 task_scope 的 always 载荷无 task_scope 键 + 全局 toast', async () => {
    wsapiRequest.mockResolvedValue({ delivered: true })
    const { respondTo, initApprovals } = useApprovals()
    initApprovals()

    await respondTo('r-legacy', true, true)
    expect(wsapiRequest).toHaveBeenLastCalledWith('approval', 'respond', {
      request_id: 'r-legacy',
      approved: true,
      always: true,
    })
    const ok = toasts.find(t => t.type === 'success')
    expect(ok?.msg).toBe('已批准并记住该规则')
  })

  it('#40: SSE payload 的 session_key 入列（镜像闸数据源）', () => {
    const { pendingApprovals, initApprovals } = useApprovals()
    initApprovals()
    fireApproval(makePayload('r-sk', { session_key: 'agent:main:session:s-40' }))
    expect(pendingApprovals[0].session_key).toBe('agent:main:session:s-40')
    // 空串 = undefined（后端会降级成全局规则，前端镜像闸据此不给 🧷 钮）。
    fireApproval(makePayload('r-sk-empty', { session_key: '' }))
    expect(pendingApprovals[1].session_key).toBeUndefined()
  })

  it('#40: respondBatch(batch, true, true, undefined, true) → always + task_scope + toast 标注；拒绝路径不带旗标', async () => {
    wsapiRequest.mockResolvedValue({ responded: 2, skipped: 0 })
    const { respondBatch, initApprovals } = useApprovals()
    initApprovals()

    await respondBatch('batch-t', true, true, undefined, true)
    expect(wsapiRequest).toHaveBeenLastCalledWith('approval', 'respond_batch', {
      batch_id: 'batch-t',
      approved: true,
      always: true,
      task_scope: true,
    })
    expect(toasts.some(t => t.type === 'success' && t.msg.includes('仅在本任务内记住'))).toBe(true)

    toasts.length = 0
    await respondBatch('batch-t2', false, false, '不做', true)
    expect(wsapiRequest).toHaveBeenLastCalledWith('approval', 'respond_batch', {
      batch_id: 'batch-t2',
      approved: false,
      always: false,
      note: '不做',
    })
    // 全局整批批准（旧形态）toast 不带任务内注记。
    await respondBatch('batch-t3', true, true)
    expect(toasts.some(t => t.type === 'success' && t.msg.includes('本任务内'))).toBe(false)
  })
})
