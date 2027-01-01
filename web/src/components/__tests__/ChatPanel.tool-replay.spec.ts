import { describe, it, expect, vi, beforeEach } from 'vitest'
import { setActivePinia, createPinia } from 'pinia'
import { mount, flushPromises } from '@vue/test-utils'

// 2026-09-21 全面修复批次回归钉（P1a/P1c/P2/P4/P8）：
// - P2：receive assistant 帧到场 → detectPendingTurn 立即停轮清占位
//   （此前占位只能等 busy=false 兜底节奏，实测残留 4.6-6.8s）。
// - P1a：chat.sync 补拉路径的 tool 条目转回工具事件、assistant 行落地时
//   flush 挂载（此前补拉回复永远裸奔，pending 工具事件挂不上）。
// - P1c：全量重载后 primeSeqBaseline 按「倒数第二条 assistant 之后」回放
//   工具卡——最后一轮完成段挂回历史 assistant 消息、进行中段留占位区。
// - P4：currentId watch 识别「在飞的正是本会话历史」→ 跳过 reset+重拉。
// - P8：SSE chat.activity 落后端（seq > lastChatSeq）防抖全量刷新；
//   本端已追平（seq ≤ lastChatSeq）零开销短路。

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
}))

vi.mock('../../composables/useWebSocket', async () => {
  const { ref } = await import('vue')
  return {
    connect: vi.fn(),
    send: vi.fn(() => true),
    sendHistoryRequest: vi.fn(),
    onMessage: vi.fn(),
    addMessageHandler: vi.fn(),
    removeMessageHandler: vi.fn(),
    wsStatus: ref('connected'),
  }
})

// useSSE：捕获订阅 handler（P8 信号从测试直接派发）。
vi.mock('../../composables/useSSE', () => {
  const handlers: Record<string, any[]> = {}
  ;(globalThis as any).__sseHandlers = handlers
  return {
    on: (t: string, h: any) => {
      ;(handlers[t] ??= []).push(h)
    },
    off: (t: string, h: any) => {
      handlers[t] = (handlers[t] ?? []).filter((x: any) => x !== h)
    },
  }
})

import { onMessage, sendHistoryRequest } from '../../composables/useWebSocket'
import ChatPanel from '../ChatPanel.vue'
import { useSessionStore } from '../../stores/session'

function sseHandlers(): Record<string, any[]> {
  return (globalThis as any).__sseHandlers ?? {}
}

beforeEach(() => {
  setActivePinia(createPinia())
  requestMock.mockReset()
  requestMock.mockImplementation((_mod: string, cmd: string) => {
    if (cmd === 'inbox_status') return Promise.resolve({ available: true, busy: true })
    return Promise.resolve({})
  })
  vi.mocked(sendHistoryRequest).mockClear()
  vi.mocked(onMessage).mockClear()
  delete sseHandlers()['chat.activity']
})

function mountedHandler(): (msg: any) => void {
  return vi.mocked(onMessage).mock.calls[0][0] as any
}

function feedHistory(requestId: string, messages: any[], lastSeq?: number) {
  const data: Record<string, any> = {
    request_id: requestId,
    messages,
    has_more: false,
    oldest_index: 0,
  }
  if (typeof lastSeq === 'number') {
    data.last_seq = lastSeq
  }
  mountedHandler()({
    type: 'message',
    module: 'chat',
    cmd: 'history_response',
    data,
  })
}

function lastRequestId(): string {
  const calls = vi.mocked(sendHistoryRequest).mock.calls
  return calls[calls.length - 1][0] as string
}

function prepareSession() {
  const sessionStore = useSessionStore()
  sessionStore.sessions = [
    { id: 's1', channel: 'web', startTime: '', lastTime: '', messageCount: 0, firstMessage: 'A', model: '' },
  ] as any
  sessionStore.currentId = 's1'
}

function countHistoryRequests(): number {
  return vi.mocked(sendHistoryRequest).mock.calls.length
}

/** tool 条目（chat_event_log kind="tool" 形态：载荷为帧 data 原样）。 */
function toolEvent(seq: number, kind: string, data: any) {
  return { seq, kind: 'tool', role: '', content: '', tool: { kind, data } }
}

describe('P2：receive assistant 到场 → 占位即时消失', () => {
  it('悬空 user 占位轮询中，receive assistant 帧到达即停轮（不等兜底节奏）', async () => {
    prepareSession()
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()

    feedHistory(lastRequestId(), [{ role: 'user', content: 'long task' }])
    await flushPromises()
    expect(w.find('.typing-indicator').exists()).toBe(true)

    // 回复帧到达（带 seq 推进游标 + session_id 归属当前会话）→ 占位立即消失。
    mountedHandler()({
      type: 'message',
      module: 'chat',
      cmd: 'receive',
      data: { role: 'assistant', content: 'all done', seq: 3, session_id: 's1' },
    })
    await flushPromises()
    expect(w.find('.typing-indicator').exists()).toBe(false)
    expect(w.text()).toContain('all done')

    // 轮询已停：推进两个周期无新请求。
    const reqs = countHistoryRequests()
    await vi.advanceTimersByTimeAsync(8000)
    expect(countHistoryRequests()).toBe(reqs)
    w.unmount()
  })
})

describe('P1a：sync 补拉 tool 条目转回工具事件 + assistant flush 挂载', () => {
  it('补拉窗口的 tool 对 + assistant 行 → work 块挂到回复消息上', async () => {
    prepareSession()
    let syncN = 0
    requestMock.mockImplementation((_mod: string, cmd: string) => {
      if (cmd === 'inbox_status') return Promise.resolve({ available: true, busy: true })
      if (cmd === 'sync') {
        syncN += 1
        if (syncN === 1) return Promise.resolve({}) // primeSeqBaseline 基线（空）
        return Promise.resolve({
          events: [
            toolEvent(2, 'ToolStarted', { call_id: 'c1', tool: 'exec', args_preview: 'ls' }),
            toolEvent(3, 'ToolFinished', { call_id: 'c1', ok: true, duration_ms: 120 }),
            { seq: 4, role: 'assistant', content: 'recovered!', ts: '2026-09-21T00:00:00Z' },
          ],
        })
      }
      return Promise.resolve({})
    })
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()

    feedHistory(lastRequestId(), [{ role: 'user', content: 'reconnect case' }])
    await flushPromises()
    expect(w.find('.typing-indicator').exists()).toBe(true)

    // 轮询 tick：sync 补回 tool 对 + assistant → work 块挂到回复、占位消失。
    await vi.advanceTimersByTimeAsync(4000)
    await flushPromises()
    expect(w.text()).toContain('recovered!')
    expect(w.find('.typing-indicator').exists()).toBe(false)
    // 消息级 work 块存在（flush 挂载），pending 缓冲已清空（不再重复渲染）。
    const { useChatStore } = await import('../../stores/chat')
    expect(useChatStore().pendingWork).toBeNull()
    const block = w.find('.message .wt-block')
    expect(block.exists()).toBe(true)
    // 落地块默认折叠——点开验证 args_preview（ToolCallCard 时代同契约）。
    await block.find('.wt-header').trigger('click')
    expect(w.find('.message .wt-block .wt-body').text()).toContain('ls')
    w.unmount()
  })
})

describe('P1c：全量重载后 primeSeqBaseline 回放尾部工具流程', () => {
  it('最后一轮完成段挂回历史 assistant；进行中段留占位区渲染', async () => {
    prepareSession()
    requestMock.mockImplementation((_mod: string, cmd: string) => {
      if (cmd === 'inbox_status') return Promise.resolve({ available: true, busy: true })
      if (cmd === 'work_current') {
        // detectPendingTurn 起轮即拉活累加器（权威 > 环回放重建）：turn 仍在
        // 跑，t2 在快照里——真实后端形态，null 会诚实清掉回放重建的残段。
        return Promise.resolve({
          work: {
            started_at_ms: 1,
            ended_at_ms: 2,
            rounds: [{ text: '', tools: [{ tool: 'exec', call_id: 't2', ok: false, duration_ms: 0, running: true }] }],
          },
        })
      }
      if (cmd === 'sync') {
        // primeSeqBaseline（after=0 全量）：倒数第二条 assistant 之后 =
        // 旧轮 assistant → T1 对 → a1（最后一轮回复）→ T2（进行中）。
        return Promise.resolve({
          events: [
            { seq: 1, role: 'assistant', content: 'ancient', ts: 'x' },
            toolEvent(2, 'ToolStarted', { call_id: 't1', tool: 'read', args_preview: 'main.rs' }),
            toolEvent(3, 'ToolFinished', { call_id: 't1', ok: true, duration_ms: 5 }),
            { seq: 4, role: 'assistant', content: 'a1 done', ts: 'x' },
            toolEvent(5, 'ToolStarted', { call_id: 't2', tool: 'exec' }),
          ],
        })
      }
      return Promise.resolve({})
    })
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()

    // 历史载入：user q1 / assistant a1 / user q2（悬空 → 占位）。
    feedHistory(lastRequestId(), [
      { role: 'user', content: 'q1' },
      { role: 'assistant', content: 'a1 done' },
      { role: 'user', content: 'q2 running' },
    ])
    await flushPromises()
    expect(w.find('.typing-indicator').exists()).toBe(true)

    // 回放后：T1 挂在 a1 消息上（不再裸奔），T2 在 live 块（占位旁）。
    const a1 = w.findAll('.message.assistant').find(d => d.text().includes('a1 done'))
    expect(a1).toBeTruthy()
    expect(a1!.findAll('.wt-block:not(.live)').length).toBe(1)
    // 落地块默认折叠——点开验证 main.rs。
    await a1!.find('.wt-block .wt-header').trigger('click')
    expect(a1!.find('.wt-block .wt-body').text()).toContain('main.rs')
    // pending 区：T2（callId t2）在 live 块渲染，且未误挂消息。
    const { useChatStore } = await import('../../stores/chat')
    const pendingTools = useChatStore().pendingWork?.rounds.flatMap(r => r.tools) ?? []
    expect(pendingTools.map(t => t.call_id)).toEqual(['t2'])
    const liveBlock = w.find('.wt-block.live')
    expect(liveBlock.exists()).toBe(true)
    w.unmount()
  })

  it('W6：history 在飞窗口实时帧推进游标并挂 work，A1 剔除后强制环回放补工具卡且游标单调', async () => {
    prepareSession()
    let syncCalls = 0
    const syncAfterArgs: number[] = []
    requestMock.mockImplementation((_mod: string, cmd: string, data?: Record<string, unknown>) => {
      if (cmd === 'inbox_status') return Promise.resolve({ available: true, busy: false })
      if (cmd === 'work_current') return Promise.resolve({ work: null })
      if (cmd === 'sync') {
        syncCalls += 1
        syncAfterArgs.push(Number(data?.after_seq ?? -1))
        // 由 W6 forceReplay 触发：从环形缓冲回放最后轮的工具卡。
        return Promise.resolve({
          events: [
            toolEvent(11, 'ToolStarted', { call_id: 't-w6', tool: 'read_file', args_preview: 'Cargo.toml' }),
            toolEvent(12, 'ToolFinished', { call_id: 't-w6', ok: true, duration_ms: 9 }),
            { seq: 13, role: 'assistant', content: 'a2-canonical', ts: 'x' },
          ],
        })
      }
      return Promise.resolve({})
    })
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()
    const reqId = lastRequestId()

    // 1. chat.history 仍在飞时，实时帧先到：tool_event (seq=11/12) + receive (seq=13)
    //    推进 lastChatSeq=13 并把 work 挂到视图里的 a2-live-variant 上。
    mountedHandler()({
      type: 'push',
      cmd: 'tool_event',
      data: {
        kind: 'ToolStarted',
        seq: 11,
        data: { call_id: 't-w6', tool: 'read_file', args_preview: 'Cargo.toml', session_id: 's1' },
      },
    })
    mountedHandler()({
      type: 'push',
      cmd: 'tool_event',
      data: {
        kind: 'ToolFinished',
        seq: 12,
        data: { call_id: 't-w6', ok: true, duration_ms: 9, session_id: 's1' },
      },
    })
    mountedHandler()({
      type: 'message',
      module: 'chat',
      cmd: 'receive',
      data: { role: 'assistant', content: 'a2-live-variant', seq: 13, session_id: 's1' },
    })
    await flushPromises()

    // 2. 在飞的 history_response 返回（last_seq=13，不含 work 字段，文本为规范化副本）：
    //    mergeHistoryTail 未认领 a2-live-variant，A1 dropAssistantBelowSeq(13) 将其剔除。
    feedHistory(
      reqId,
      [
        { role: 'user', content: 'q1' },
        { role: 'assistant', content: 'a2-canonical' },
      ],
      13,
    )
    await flushPromises()

    // W6：尽管 lastChatSeq 在 history 到达前已被实时帧推进到 13（>0），
    // 因 A1 剔除了带 work 的 live 行，primeSeqBaseline 仍必须触发环回放补工具卡。
    expect(syncCalls).toBe(1)
    expect(syncAfterArgs).toEqual([0])
    const a2 = w.findAll('.message.assistant').find(d => d.text().includes('a2-canonical'))
    expect(a2).toBeTruthy()
    expect(a2!.findAll('.wt-block:not(.live)').length).toBe(1)
    await a2!.find('.wt-block .wt-header').trigger('click')
    expect(a2!.find('.wt-block .wt-body').text()).toContain('Cargo.toml')

    // 游标保持单调（已推进到 ≥13）：收到 seq=12 的旧活动信号直接短路，不发 sync 也不重拉。
    for (const h of sseHandlers()['chat.activity'] ?? []) h({ session_id: 's1', seq: 12 })
    await vi.advanceTimersByTimeAsync(2000)
    expect(syncCalls).toBe(1)
    expect(countHistoryRequests()).toBe(1)
    w.unmount()
  })
})

describe('P4：currentId watch 同会话免重拉', () => {
  it('在飞的正是本会话历史（loadingHistorySid === newId）→ 跳过 reset+重拉', async () => {
    prepareSession()
    const sessionStore = useSessionStore()
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()
    // 挂载首拉已发起（wsStatus connected + 未载入），目标会话 s1 在飞。
    expect(countHistoryRequests()).toBe(1)

    // 登录序列形态：currentId 抖动（'' → 's1'）——在飞的就是 s1 的历史，
    // 不再发第二发（P4 前：reset+重拉，双 history_request）。
    sessionStore.currentId = ''
    await flushPromises()
    sessionStore.currentId = 's1'
    await flushPromises()
    expect(countHistoryRequests()).toBe(1)
    w.unmount()
  })

  it('切到其他会话仍正常重拉（跳过条件不误伤真切换）', async () => {
    prepareSession()
    const sessionStore = useSessionStore()
    const syncN = { n: 0 }
    requestMock.mockImplementation((_mod: string, cmd: string) => {
      if (cmd === 'inbox_status') return Promise.resolve({ available: true, busy: true })
      if (cmd === 'sync') {
        syncN.n += 1
        return Promise.resolve({})
      }
      return Promise.resolve({})
    })
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()
    feedHistory(lastRequestId(), [
      { role: 'user', content: 'q' },
      { role: 'assistant', content: 'a' },
    ])
    await flushPromises()
    expect(countHistoryRequests()).toBe(1)

    // 切到新会话 s2：loadedHistorySid 是 s1 → 正常 reset+重拉。
    // s2 非零计数：2026-11-07 起切换已知零消息会话跳过重拉——本测试锚定
    // 「真切换不误伤」，目标行必须非零才命中重拉分支。
    sessionStore.sessions = [
      { id: 's1', channel: 'web', startTime: '', lastTime: '', messageCount: 0, firstMessage: 'A', model: '' },
      { id: 's2', channel: 'web', startTime: '', lastTime: '', messageCount: 3, firstMessage: 'B', model: '' },
    ] as any
    sessionStore.currentId = 's2'
    await flushPromises()
    expect(countHistoryRequests()).toBe(2)
    w.unmount()
  })
})

describe('P8：SSE chat.activity 落后端防抖全量刷新', () => {
  function fireActivity(payload: any) {
    for (const h of sseHandlers()['chat.activity'] ?? []) h(payload)
  }

  it('落后信号（seq > 游标）→ 防抖后增量 sync；gap=true 才 reset+全量重载兜底', async () => {
    prepareSession()
    let syncN = 0
    requestMock.mockImplementation((_mod: string, cmd: string) => {
      if (cmd === 'inbox_status') return Promise.resolve({ available: true, busy: true })
      if (cmd === 'sync') {
        syncN += 1
        // syncN=1 是 mount 时 primeSeqBaseline 基线（空）；syncN=2 是落后
        // 信号触发的增量——P8 补全：user 行入环后增量全覆盖，缺口滑出窗
        // 口（gap）才全量。
        if (syncN === 2) return Promise.resolve({ gap: true })
        return Promise.resolve({})
      }
      return Promise.resolve({})
    })
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()
    feedHistory(lastRequestId(), [
      { role: 'user', content: 'q' },
      { role: 'assistant', content: 'a' },
    ])
    await flushPromises()

    // 另一端写入（本端没收到实时帧 → 游标落后于信号 seq）。
    fireActivity({ session_id: 's1', seq: 42, kind: 'chat' })
    // 防抖窗口内不刷新。
    await vi.advanceTimersByTimeAsync(500)
    expect(countHistoryRequests()).toBe(1)
    // 800ms 到 → sync 发现 gap → reset+loadHistory 全量兜底。
    await vi.advanceTimersByTimeAsync(500)
    expect(syncN).toBeGreaterThanOrEqual(1)
    expect(countHistoryRequests()).toBe(2)
    w.unmount()
  })

  it('P8 补全：kind=chat 落后信号 → 增量 sync 补 user+assistant 行（不整页重拉）', async () => {
    prepareSession()
    let syncN = 0
    requestMock.mockImplementation((_mod: string, cmd: string) => {
      if (cmd === 'inbox_status') return Promise.resolve({ available: true, busy: true })
      if (cmd === 'sync') {
        syncN += 1
        // 基线（after=0）返回空；落后信号触发的增量（after>0）返回另一端
        // 的 user 行 + 回复行（入环后 sync 可达，无需全量）。
        if (syncN === 1) return Promise.resolve({})
        return Promise.resolve({
          events: [
            { seq: 6, role: 'user', content: 'from tab1', ts: 'x' },
            { seq: 7, role: 'assistant', content: 'reply', ts: 'x' },
          ],
        })
      }
      return Promise.resolve({})
    })
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()
    feedHistory(lastRequestId(), [
      { role: 'user', content: 'q' },
      { role: 'assistant', content: 'a' },
    ])
    await flushPromises()

    fireActivity({ session_id: 's1', seq: 7, kind: 'chat' })
    await vi.advanceTimersByTimeAsync(1000)
    await flushPromises()
    // 增量通道生效：user 与回复都补进来，history_request（全量）未增加。
    expect(w.text()).toContain('from tab1')
    expect(w.text()).toContain('reply')
    expect(countHistoryRequests()).toBe(1)
    w.unmount()
  })

  it('P8 补全：user 回声帧本地已有同文行 → 不重复渲染且不打断发送态', async () => {
    prepareSession()
    const { useChatStore } = await import('../../stores/chat')
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()
    feedHistory(lastRequestId(), [
      { role: 'user', content: 'q' },
      { role: 'assistant', content: 'a' },
    ])
    await flushPromises()

    // 模拟本地发送：user 行 + streaming 态。
    const chat = useChatStore()
    chat.addMessage({ role: 'user', content: 'my own msg', timestamp: 'x' })
    chat.streaming = true

    // 服务端入环回声帧到达（同文）→ 尾行去重不重复添加，发送态保持。
    mountedHandler()({
      type: 'message',
      module: 'chat',
      cmd: 'receive',
      data: { role: 'user', content: 'my own msg', seq: 5, session_id: 's1' },
    })
    await flushPromises()
    const userRows = w.findAll('.message.user').filter(d => d.text().includes('my own msg'))
    expect(userRows.length).toBe(1)
    expect(chat.streaming).toBe(true)
    expect(chat.messages[chat.messages.length - 1].content).toBe('my own msg')
    w.unmount()
  })

  it('P8 补全：user 回声帧本地无该行（另一端发的）→ 正常添加', async () => {
    prepareSession()
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()
    feedHistory(lastRequestId(), [
      { role: 'user', content: 'q' },
      { role: 'assistant', content: 'a' },
    ])
    await flushPromises()

    mountedHandler()({
      type: 'message',
      module: 'chat',
      cmd: 'receive',
      data: { role: 'user', content: 'from other tab', seq: 6, session_id: 's1' },
    })
    await flushPromises()
    expect(w.text()).toContain('from other tab')
    // 尾行是回声 user 行——不触发完成语义（streaming 未被误关的场景由
    // 上一用例覆盖；这里断言添加本身）。
    w.unmount()
  })

  it('本端已追平（seq ≤ 游标）→ 零开销短路，不刷新', async () => {
    prepareSession()
    let syncN = 0
    requestMock.mockImplementation((_mod: string, cmd: string) => {
      if (cmd === 'inbox_status') return Promise.resolve({ available: true, busy: true })
      if (cmd === 'sync') {
        syncN += 1
        // primeSeqBaseline 基线返回尾 seq=10 → lastChatSeq=10。
        return Promise.resolve({
          events: [{ seq: 10, role: 'assistant', content: 'a', ts: 'x' }],
        })
      }
      return Promise.resolve({})
    })
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()
    feedHistory(lastRequestId(), [
      { role: 'user', content: 'q' },
      { role: 'assistant', content: 'a' },
    ])
    await flushPromises()
    expect(syncN).toBeGreaterThanOrEqual(1)

    // 自己的写入（实时帧已推进游标到 10）：seq=10 信号 → 短路。
    fireActivity({ session_id: 's1', seq: 10 })
    await vi.advanceTimersByTimeAsync(2000)
    expect(countHistoryRequests()).toBe(1)
    w.unmount()
  })

  it('异会话信号与本端发送态（streaming）均不触发刷新', async () => {
    prepareSession()
    const { useChatStore } = await import('../../stores/chat')
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()
    feedHistory(lastRequestId(), [
      { role: 'user', content: 'q' },
      { role: 'assistant', content: 'a' },
    ])
    await flushPromises()

    // 异会话信号：忽略。
    fireActivity({ session_id: 'other', seq: 99 })
    await vi.advanceTimersByTimeAsync(2000)
    expect(countHistoryRequests()).toBe(1)

    // 本会话落后信号但正在本地发送：不打断流式态。
    const chat = useChatStore()
    chat.streaming = true
    fireActivity({ session_id: 's1', seq: 99 })
    await vi.advanceTimersByTimeAsync(2000)
    expect(countHistoryRequests()).toBe(1)
    expect(chat.streaming).toBe(true)
    w.unmount()
  })

  it('P8 精修：本端 tool_event 实时帧推进游标 → 同 seq 信号短路（无谓刷新消除）', async () => {
    prepareSession()
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()
    feedHistory(lastRequestId(), [
      { role: 'user', content: 'q' },
      { role: 'assistant', content: 'a' },
    ])
    await flushPromises()

    // 本端实时收到 tool_event（seq=9，pump 注入）→ 游标推进到 9。
    mountedHandler()({
      type: 'push',
      cmd: 'tool_event',
      data: {
        kind: 'ToolStarted',
        seq: 9,
        data: { call_id: 'c9', tool: 'exec', session_id: 's1' },
      },
    })
    await flushPromises()
    expect(w.find('.wt-block.live').exists()).toBe(true)

    // 对应 chat.activity（seq=9）到达：游标已追平 → 短路，不刷新不重拉。
    fireActivity({ session_id: 's1', seq: 9, kind: 'tool' })
    await vi.advanceTimersByTimeAsync(2000)
    expect(countHistoryRequests()).toBe(1)
    w.unmount()
  })

  it('P8 精修：kind=tool 落后信号 → 增量 sync 补工具卡（不整页重拉）', async () => {
    prepareSession()
    let syncN = 0
    requestMock.mockImplementation((_mod: string, cmd: string) => {
      if (cmd === 'inbox_status') return Promise.resolve({ available: true, busy: true })
      if (cmd === 'sync') {
        syncN += 1
        // 基线（after=0）返回空；落后信号触发的增量（after>0）返回 tool。
        if (syncN === 1) return Promise.resolve({})
        return Promise.resolve({
          events: [toolEvent(7, 'ToolStarted', { call_id: 'c7', tool: 'exec', session_id: 's1' })],
        })
      }
      return Promise.resolve({})
    })
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()
    feedHistory(lastRequestId(), [
      { role: 'user', content: 'q' },
      { role: 'assistant', content: 'a' },
    ])
    await flushPromises()

    fireActivity({ session_id: 's1', seq: 7, kind: 'tool' })
    await vi.advanceTimersByTimeAsync(1000)
    await flushPromises()
    // 增量通道生效：工具进 live work 块，但 history_request（全量）未增加。
    expect(w.find('.wt-block.live').exists()).toBe(true)
    expect(countHistoryRequests()).toBe(1)
    w.unmount()
  })
})

// ---------------------------------------------------------------------------
// chat.activity 冷却/流式/重试状态机（2026-10-16 回检补口回归钉）：观察期
// e2e disconnect-recovery Test A 对时序概率敏感（多端写入须恰落 5s 冷却窗
// 内），以下四则用 fake timers 确定性钉死三支路——①冷却窗内信号保留
// pending 到期补跑（旧代码窗内丢弃=永不补拉）；②流式窗口有界自重试、流式
// 结束后第一个 tick 补拉（旧代码裸 return=永不补拉）；③重试预算随新信号
// 重置（防上一次事件耗尽预算后链永久死亡）；④会话切换清理残留（lag 游标/
// 重试链/在途 timer 不带进新会话）。
describe('chat.activity 冷却/流式/重试状态机（2026-10-16 回检补口）', () => {
  function fireActivity(payload: any) {
    for (const h of sseHandlers()['chat.activity'] ?? []) h(payload)
  }

  /** sync 响应可控的 requestMock：返回当前 sync 调用次数。 */
  function syncMock() {
    let syncN = 0
    requestMock.mockImplementation((_mod: string, cmd: string) => {
      if (cmd === 'inbox_status') return Promise.resolve({ available: true, busy: true })
      if (cmd === 'sync') {
        syncN += 1
        return Promise.resolve({})
      }
      return Promise.resolve({})
    })
    return () => syncN
  }

  function primeHistory() {
    feedHistory(lastRequestId(), [
      { role: 'user', content: 'q' },
      { role: 'assistant', content: 'a' },
    ])
    return flushPromises()
  }

  it('①冷却窗内信号保留 pending → 冷却到期补跑（旧代码窗内丢弃=永不补拉）', async () => {
    prepareSession()
    const getSyncN = syncMock()
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()
    await primeHistory()
    expect(getSyncN()).toBe(1) // mount 基线 sync

    // 第一次落后信号 → 800ms 防抖到期 → 不在冷却窗（上次刷新=0）→ sync#2。
    fireActivity({ session_id: 's1', seq: 42, kind: 'chat' })
    await vi.advanceTimersByTimeAsync(900)
    await flushPromises()
    expect(getSyncN()).toBe(2)

    // 第二次信号落 5s 冷却窗内：旧代码直接丢弃；修复后保留 pending，
    // 冷却到期补跑 sync#3。
    fireActivity({ session_id: 's1', seq: 43, kind: 'chat' })
    await vi.advanceTimersByTimeAsync(1000) // 防抖到期 → 命中冷却窗
    await flushPromises()
    expect(getSyncN()).toBe(2)
    await vi.advanceTimersByTimeAsync(4500) // 冷却到期 → 补跑
    await flushPromises()
    expect(getSyncN()).toBe(3)
    w.unmount()
  })

  it('②流式窗口内信号有界自重试 → 流式结束后的第一个 tick 补拉（旧代码裸 return=永不补拉）', async () => {
    prepareSession()
    const { useChatStore } = await import('../../stores/chat')
    const getSyncN = syncMock()
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()
    await primeHistory()

    // 本端发送中（流式态）：信号到达 → 防抖后进入流式分支自重试，不 sync。
    useChatStore().setBusy('s1', true)
    fireActivity({ session_id: 's1', seq: 42, kind: 'chat' })
    await vi.advanceTimersByTimeAsync(800)
    await flushPromises()
    expect(getSyncN()).toBe(1)
    await vi.advanceTimersByTimeAsync(3000) // 若干重试 tick，仍 busy
    expect(getSyncN()).toBe(1)

    // 流式结束：无需新信号，下一个重试 tick 补拉（旧代码此处置裸 return）。
    useChatStore().setBusy('s1', false)
    await vi.advanceTimersByTimeAsync(1600)
    await flushPromises()
    expect(getSyncN()).toBe(2)
    w.unmount()
  })

  it('③重试预算耗尽链死亡后，新信号重置预算复活（防链永久死亡）', async () => {
    prepareSession()
    const { useChatStore } = await import('../../stores/chat')
    const getSyncN = syncMock()
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()
    await primeHistory()

    // 烧完 20 次重试预算（防抖 800ms + 20×1.5s）→ 链死亡，不再调度。
    useChatStore().setBusy('s1', true)
    fireActivity({ session_id: 's1', seq: 42, kind: 'chat' })
    await vi.advanceTimersByTimeAsync(800 + 20 * 1500 + 500)
    await flushPromises()
    expect(getSyncN()).toBe(1)
    await vi.advanceTimersByTimeAsync(10_000) // 死亡链无 timer，确认不再动
    expect(getSyncN()).toBe(1)

    // 新信号 = 新预算（重置重试计数）：复活并最终补拉。若缺重置，
    // 预算残留 20 → 流式分支 <20 判false 裸 return → busy 释放后无链可补。
    fireActivity({ session_id: 's1', seq: 43, kind: 'chat' })
    await vi.advanceTimersByTimeAsync(800) // 防抖 → 流式分支重新武装
    useChatStore().setBusy('s1', false)
    await vi.advanceTimersByTimeAsync(1600)
    await flushPromises()
    expect(getSyncN()).toBe(2)
    w.unmount()
  })

  it('④会话切换清理 activity 残留：挂着的重试链不带到新会话空转', async () => {
    const sessionStore = useSessionStore()
    sessionStore.sessions = [
      { id: 's1', channel: 'web', startTime: '', lastTime: '', messageCount: 0, firstMessage: 'A', model: '' },
      { id: 's2', channel: 'web', startTime: '', lastTime: '', messageCount: 0, firstMessage: 'B', model: '' },
    ] as any
    sessionStore.currentId = 's1'
    const { useChatStore } = await import('../../stores/chat')
    const getSyncN = syncMock()
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()
    await primeHistory()
    expect(getSyncN()).toBe(1)

    // s1 流式中收到信号 → 防抖后重试链挂上。
    useChatStore().setBusy('s1', true)
    fireActivity({ session_id: 's1', seq: 42, kind: 'chat' })
    await vi.advanceTimersByTimeAsync(800)
    await flushPromises()
    expect(getSyncN()).toBe(1)

    // 切会话：残留清理（timer 取消 + lag/重试归零）——旧会话积压不再对
    // s2 触发多余 sync（activityLagSeq 是旧会话 seq 空间的值）。
    sessionStore.currentId = 's2'
    await flushPromises()
    // s2 是零消息行（2026-11-07 起切换跳过重拉，无新 history 请求，
    // historyLoading 本就为 false）——喂一个 stale requestId 的空响应，
    // 应被围栏丢弃、无副作用；s2 基线 sync（若有）落在这之后，n 从这里起算。
    feedHistory(lastRequestId(), [])
    await flushPromises()
    const n = getSyncN()
    useChatStore().setBusy('s1', false)
    await vi.advanceTimersByTimeAsync(10_000)
    await flushPromises()
    expect(getSyncN()).toBe(n)
    w.unmount()
  })
})
