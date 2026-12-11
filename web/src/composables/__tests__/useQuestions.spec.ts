import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'

// useQuestions（F7 提问卡状态单例）：
// - SSE `question-asked` → pendingQuestions 入列（去重保原到期时刻）；
// - `question.pending` 补拉（断线漏事件）；
// - respond 成功 → 本地移除 + 成功 toast；unknown/not wired 错误 → 也移除；
//   其他错误（后端校验拒绝，请求留在 pending 可重试）→ 卡片保留；
// - `question-resolved` 广播 → 静默摘卡；
// - 倒计时到期 → pruneExpired 摘卡片（服务端已超时放行）；
// - BUG-20261205-068：age>=timeout 死条目（仲裁宽限窗暴露面）不种卡；
// - B8（提问两形态）：fields 规约（type/required/options 缺省）+ respondForm
//   通路（成功/unknown 摘卡/校验拒绝留卡）。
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

import { useQuestions, _resetQuestionsForTest, isTerminalQuestion } from '../useQuestions'

function fireQuestion(data: Record<string, unknown>) {
  sseHandlers.get('question-asked')!(data)
}

function makePayload(questionId: string, overrides: Record<string, unknown> = {}) {
  return {
    question_id: questionId,
    question: '用哪个包管理器?',
    options: ['pnpm', 'npm'],
    multi: false,
    timeout_secs: 120,
    age_secs: 0,
    chat_id: 'chat-1',
    session_key: 'web:chat-1',
    ...overrides,
  }
}

beforeEach(() => {
  _resetQuestionsForTest()
  sseHandlers.clear()
  wsapiRequest.mockReset()
  toasts.length = 0
  vi.useFakeTimers()
})

afterEach(() => {
  vi.useRealTimers()
})

describe('useQuestions', () => {
  it('SSE 事件入列；重复 question_id 去重且不重置到期时刻', () => {
    const { pendingQuestions, initQuestions } = useQuestions()
    initQuestions()

    vi.setSystemTime(new Date('2026-09-06T08:00:00'))
    fireQuestion(makePayload('q1'))
    expect(pendingQuestions).toHaveLength(1)
    const firstExpiry = pendingQuestions[0].expiresAt

    vi.setSystemTime(new Date('2026-09-06T08:00:05'))
    // 同一问题重放（重连重放场景）：age 更大也不改已有到期时刻。
    fireQuestion(makePayload('q1', { age_secs: 5 }))
    expect(pendingQuestions).toHaveLength(1)
    expect(pendingQuestions[0].expiresAt).toBe(firstExpiry)
  })

  it('expiresAt = now + (timeout_secs - age_secs)*1000；multi 缺省为单选', () => {
    const { pendingQuestions, initQuestions } = useQuestions()
    initQuestions()

    vi.setSystemTime(new Date('2026-09-06T08:00:00'))
    fireQuestion(makePayload('q-age', { timeout_secs: 60, age_secs: 10, multi: true }))
    expect(pendingQuestions[0].expiresAt - Date.now()).toBe(50_000)
    expect(pendingQuestions[0].multi).toBe(true)
    fireQuestion(makePayload('q-single', { multi: undefined }))
    expect(pendingQuestions[1].multi).toBe(false)
  })

  it('initQuestions 幂等：重复调用不重复订阅/补拉', () => {
    const { initQuestions } = useQuestions()
    initQuestions()
    initQuestions()
    expect(wsapiRequest).toHaveBeenCalledTimes(1)
    expect(wsapiRequest).toHaveBeenCalledWith('question', 'pending', {}, 5000)
  })

  it('补拉 pending 列表入列（断线漏事件恢复）', async () => {
    wsapiRequest.mockResolvedValue({ pending: [makePayload('seed-1'), makePayload('seed-2')] })
    const { pendingQuestions, initQuestions } = useQuestions()
    initQuestions()
    await vi.waitFor(() => expect(pendingQuestions).toHaveLength(2))
    expect(pendingQuestions.map(q => q.question_id)).toEqual(['seed-1', 'seed-2'])
  })

  it('respond 成功 → 本地移除 + 成功 toast；selected 原样透传', async () => {
    wsapiRequest.mockResolvedValue({ delivered: true })
    const { pendingQuestions, respondTo, initQuestions } = useQuestions()
    initQuestions()
    fireQuestion(makePayload('q-ok', { multi: true }))
    expect(pendingQuestions).toHaveLength(1)

    await respondTo('q-ok', ['pnpm', 'npm'])
    expect(wsapiRequest).toHaveBeenCalledWith('question', 'respond', {
      question_id: 'q-ok',
      selected: ['pnpm', 'npm'],
    })
    expect(pendingQuestions).toHaveLength(0)
    expect(toasts.some(t => t.type === 'success')).toBe(true)
  })

  it('question-resolved 事件 → 静默摘卡（竞速败方/服务端超时无感关闭）', () => {
    const { pendingQuestions, initQuestions } = useQuestions()
    initQuestions()
    fireQuestion(makePayload('q-loser'))
    fireQuestion(makePayload('q-keep'))
    expect(pendingQuestions).toHaveLength(2)

    sseHandlers.get('question-resolved')!({ question_id: 'q-loser', decision: 'answered' })
    expect(pendingQuestions.map(q => q.question_id)).toEqual(['q-keep'])
    expect(toasts.some(t => t.type === 'error')).toBe(false)
    // 非法 payload（缺 question_id）被忽略。
    sseHandlers.get('question-resolved')!({ decision: 'timeout' })
    expect(pendingQuestions).toHaveLength(1)
  })

  it('respond unknown/not wired → 卡片同步移除 + 错误 toast', async () => {
    wsapiRequest.mockRejectedValue('unknown question: q-gone')
    const { pendingQuestions, respondTo, initQuestions } = useQuestions()
    initQuestions()
    fireQuestion(makePayload('q-gone'))
    expect(pendingQuestions).toHaveLength(1)

    await respondTo('q-gone', ['pnpm'])
    expect(pendingQuestions).toHaveLength(0)
    expect(toasts.some(t => t.type === 'error')).toBe(true)
  })

  it('respond 校验拒绝（其他错误）→ 卡片保留（后端 pending 可重试）', async () => {
    wsapiRequest.mockRejectedValue("'yarn' is not one of the offered options")
    const { pendingQuestions, respondTo, initQuestions } = useQuestions()
    initQuestions()
    fireQuestion(makePayload('q-retry'))

    await respondTo('q-retry', ['yarn'])
    expect(pendingQuestions).toHaveLength(1)
    expect(toasts.some(t => t.type === 'error')).toBe(true)
  })

  it('倒计时到期 → pruneExpired 摘卡片（服务端已超时放行）', async () => {
    const { pendingQuestions, initQuestions } = useQuestions()
    initQuestions()
    fireQuestion(makePayload('q-exp', { timeout_secs: 2 }))
    expect(pendingQuestions).toHaveLength(1)

    vi.advanceTimersByTime(1000)
    expect(pendingQuestions).toHaveLength(1)
    vi.advanceTimersByTime(1100)
    expect(pendingQuestions).toHaveLength(0)
  })

  // -------------------------------------------------------------------------
  // B8（提问两形态）：fields 透传 + respondForm 通路
  // -------------------------------------------------------------------------

  it('fields 非空 = 表单卡：逐字段规约（type 缺省 text / required 缺省 false / options 缺省空）', () => {
    const { pendingQuestions, initQuestions } = useQuestions()
    initQuestions()
    fireQuestion(makePayload('q-form', {
      options: [],
      fields: [
        { key: 'env', label: '环境', type: 'select', required: true, options: ['prod', 'staging'] },
        { key: 'note', label: '备注' },
        { key: 'bad', label: '非数组 options', options: 'nope' },
      ],
    }))
    expect(pendingQuestions).toHaveLength(1)
    const fields = pendingQuestions[0].fields
    expect(fields).toHaveLength(3)
    expect(fields[0]).toEqual({
      key: 'env', label: '环境', type: 'select', required: true, options: ['prod', 'staging'],
    })
    expect(fields[1].type).toBe('text')
    expect(fields[1].required).toBe(false)
    expect(fields[1].options).toEqual([])
    expect(fields[2].options).toEqual([])

    // 选项卡（fields 缺席）规约为空数组。
    fireQuestion(makePayload('q-opts'))
    expect(pendingQuestions[1].fields).toEqual([])
  })

  it('respondForm 成功 → values 透传 + 本地移除 + 成功 toast', async () => {
    wsapiRequest.mockResolvedValue({ delivered: true })
    const { pendingQuestions, respondForm, initQuestions } = useQuestions()
    initQuestions()
    fireQuestion(makePayload('q-fok', { options: [], fields: [{ key: 'env', label: '环境' }] }))
    expect(pendingQuestions).toHaveLength(1)

    await respondForm('q-fok', { env: 'prod' })
    expect(wsapiRequest).toHaveBeenCalledWith('question', 'respond', {
      question_id: 'q-fok',
      values: { env: 'prod' },
    })
    expect(pendingQuestions).toHaveLength(0)
    expect(toasts.some(t => t.type === 'success')).toBe(true)
  })

  it('respondForm unknown/not wired → 卡片同步移除 + 错误 toast', async () => {
    wsapiRequest.mockRejectedValue('unknown question: q-fgone')
    const { pendingQuestions, respondForm, initQuestions } = useQuestions()
    initQuestions()
    fireQuestion(makePayload('q-fgone', { options: [], fields: [{ key: 'env', label: '环境' }] }))

    await respondForm('q-fgone', { env: 'x' })
    expect(pendingQuestions).toHaveLength(0)
    expect(toasts.some(t => t.type === 'error')).toBe(true)
  })

  it('respondForm 校验拒绝（其他错误）→ 卡片保留（后端 pending 可重试）', async () => {
    wsapiRequest.mockRejectedValue("field 'env' is required")
    const { pendingQuestions, respondForm, initQuestions } = useQuestions()
    initQuestions()
    fireQuestion(makePayload('q-fretry', { options: [], fields: [{ key: 'env', label: '环境' }] }))

    await respondForm('q-fretry', {})
    expect(pendingQuestions).toHaveLength(1)
    expect(toasts.some(t => t.type === 'error')).toBe(true)
  })

  // -------------------------------------------------------------------------
  // 终级卡（2026-10-24 循环干预阶梯）：timeout_secs=0 = 永不超时
  // -------------------------------------------------------------------------

  it('终级卡 timeout_secs=0：expiresAt=∞，倒计时推进永不本地摘卡，仅 resolved 能摘', () => {
    const { pendingQuestions, initQuestions } = useQuestions()
    initQuestions()
    fireQuestion(makePayload('q-terminal', { timeout_secs: 0, question: '循环无法打破：exec 已 24 次报相同错误，是否继续？' }))
    expect(pendingQuestions).toHaveLength(1)
    expect(isTerminalQuestion(pendingQuestions[0])).toBe(true)
    expect(pendingQuestions[0].expiresAt).toBe(Number.POSITIVE_INFINITY)

    // 任意长的时钟推进都不摘（普通卡 2s 就被 pruneExpired 收走）。
    vi.advanceTimersByTime(60 * 60 * 1000)
    expect(pendingQuestions).toHaveLength(1)

    // 唯一出口 = question-resolved 广播（服务端收到作答/急停 cancel）。
    sseHandlers.get('question-resolved')!({ question_id: 'q-terminal', decision: 'answered' })
    expect(pendingQuestions).toHaveLength(0)
  })

  it('isTerminalQuestion：doom-loop 前缀 + timeout_secs=0 = true；缺一不可', () => {
    // 双闸齐活（doom-loop 终极停车卡）。
    expect(isTerminalQuestion({ timeout_secs: 0, question: '循环无法打破：exec 已 24 次报相同错误，是否继续？' })).toBe(true)
    // timeout_secs=0 但无 doom-loop 前缀 = 良性卡（启动缺 key 提问，
    // 2026-12-11 误挂红色头部实录）。
    expect(isTerminalQuestion({ timeout_secs: 0, question: '默认模型 "x" 未配置 API key' })).toBe(false)
    // doom-loop 前缀但有超时窗口 = 非终级（历史上不存在该形态，判 false 保常态）。
    expect(isTerminalQuestion({ timeout_secs: 120, question: '循环无法打破：exec 已 24 次报相同错误，是否继续？' })).toBe(false)
  })

  // BUG-20261115-028 回归锁：L2 resync 契约——断线窗口滑出 1000 帧重放环后
  // question-asked 事件不可补发，resync 到场必须重拉 pending（此前只在页面
  // 初始化拉一次；终极卡 timeout_secs=0 错过 = agent 无限停车且前端无卡可裁）。
  it('resync → pending 重拉（环溢出窗口漏卡恢复）', async () => {
    // 初始补拉为空（页面加载时无卡）。
    wsapiRequest.mockResolvedValue({ pending: [] })
    const { pendingQuestions, initQuestions } = useQuestions()
    initQuestions()
    await vi.waitFor(() => expect(pendingQuestions).toHaveLength(0))

    // 断线窗口内错过的卡（事件已滑出环，SSE 不会重放）；重拉此时返回它。
    wsapiRequest.mockResolvedValue({ pending: [makePayload('q-late')] })
    sseHandlers.get('resync')!({})
    await vi.waitFor(() =>
      expect(pendingQuestions.map(q => q.question_id)).toEqual(['q-late']),
    )
  })

  // -------------------------------------------------------------------------
  // BUG-20261205-068：裁决窗口已过的死条目不种卡（审批侧同族闸横向补齐）。
  // BUG-20261118-088 仲裁宽限窗（timeout 到点后 2s）内条目仍留册，
  // question.pending 快照会吐 age>=timeout 的死行；无闸时种进来
  // expiresAt<=now、1s 内被 pruneExpired 摘走 = 「刷新页面闪一下提问卡」。
  // -------------------------------------------------------------------------

  it('补拉 pending 混批：age>=timeout 死条目不种卡，活条目照常入列', async () => {
    wsapiRequest.mockResolvedValue({
      pending: [
        makePayload('q-dead-1', { timeout_secs: 60, age_secs: 60 }),
        makePayload('q-dead-2', { timeout_secs: 60, age_secs: 61 }),
        makePayload('q-alive', { timeout_secs: 60, age_secs: 30 }),
      ],
    })
    const { pendingQuestions, initQuestions } = useQuestions()
    initQuestions()
    // waitFor 活条目证明补拉确实处理过（0 断言不空转）；死条目被闸拦在列外。
    await vi.waitFor(() =>
      expect(pendingQuestions.map(q => q.question_id)).toEqual(['q-alive']),
    )
  })

  it('SSE question-asked 死事件（age>=timeout）不种卡；活事件与终级卡不受闸影响', () => {
    const { pendingQuestions, initQuestions } = useQuestions()
    initQuestions()
    // 宽限窗内死行（age 恰等于 timeout）与已过窗死行都不种。
    fireQuestion(makePayload('q-dead-sse', { timeout_secs: 60, age_secs: 60 }))
    expect(pendingQuestions).toHaveLength(0)
    fireQuestion(makePayload('q-dead-sse2', { timeout_secs: 60, age_secs: 65 }))
    expect(pendingQuestions).toHaveLength(0)
    // 活事件照常入列。
    fireQuestion(makePayload('q-alive-sse', { timeout_secs: 60, age_secs: 59 }))
    expect(pendingQuestions.map(q => q.question_id)).toEqual(['q-alive-sse'])
    // 终级卡（timeout_secs=0）不设裁决窗，闸永不拦（age 任意大）。
    fireQuestion(makePayload('q-terminal-guard', { timeout_secs: 0, age_secs: 9999 }))
    expect(pendingQuestions.map(q => q.question_id)).toEqual(['q-alive-sse', 'q-terminal-guard'])
    expect(pendingQuestions[1].expiresAt).toBe(Number.POSITIVE_INFINITY)
  })
})
