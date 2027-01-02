import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { setActivePinia, createPinia } from 'pinia'
import { mount, flushPromises } from '@vue/test-utils'

// 切页恢复（2026-09-21 切标签页丢消息修复）回归钉：
// 后端 user 行已在 turn 开始时落盘，assistant 行 turn 末才落——AI 处理中
// 切走路由再切回，loadHistory 拉到的历史尾部是「悬空 user 行」。契约：
// - 悬空 user 行（非本地发送态）→ 先探测 agent.inbox_status（2027-01-01
//   骨架先查后端再立）：busy=true → pendingTurn 占位（typing-indicator）+
//   定时重拉（L2 chat.sync 增量，append 语义不重复插行），assistant 行
//   落盘后自动出现并停轮；
// - 探测 idle + 无重试 + 发送超保护窗 = 确凿残局 → 直接清算（幻影乐观行
//   撤回 + 诚实停轮），占位/骨架从不出现；
// - 证据不足（查询失败/近期发送/限流重试）→ 回落旧形态（占位 + 轮询，
//   busy=false 连续 2 拍 → 死轮清算：幻影撤回 / 盘上悬空 user 行保留展示；
//   死轮计数同样尊重 30s 近期发送保护窗——窗口内不累计，四轮复查补）；
// - 本地发送态（streaming）不接管（占位由 streaming/watchdog 负责）；
// - 探测在途切会话：迟到旧探测回落只摘在途标记，不误杀新会话已立的轮询
//   （切换清场归 watch——watch 停轮同时摘 probing 标记，新会话 detect 不被挡）；
// - 接管世代（四轮复查）：stop = 轮询态清场 = 在途探测/在途拍全部作废——
//   发送接管后迟到的旧拍退位，不做任何轮询工作、不撤接管后发送的消息；
// - 轮询上下文的 work_current（五轮复查）：起轮首拉/拍内刷新挂起期间发送
//   接管 → 迟到的旧 turn 快照退位不采纳（不得污染新 turn 的过程视图）；
// - 拍内 retry_status 裸写（六轮复查）：fence①② 之间唯一无围栏 await——
//   挂起期间接管 → 迟到响应退位，不复活已清的重试条/秒级 tick、不继续拍体。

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

import { onMessage, sendHistoryRequest, wsStatus } from '../../composables/useWebSocket'
import ChatPanel from '../ChatPanel.vue'
import { useChatStore } from '../../stores/chat'
import { useSessionStore } from '../../stores/session'

beforeEach(() => {
  setActivePinia(createPinia())
  requestMock.mockReset()
  // 默认：inbox busy（轮询持续）、sync 无新事件；个别用例覆盖。
  requestMock.mockImplementation((_mod: string, cmd: string) => {
    if (cmd === 'inbox_status') return Promise.resolve({ available: true, busy: true })
    return Promise.resolve({})
  })
  vi.mocked(sendHistoryRequest).mockClear()
  vi.mocked(onMessage).mockClear()
})

afterEach(() => {
  vi.useRealTimers()
})

function mountedHandler(): (msg: any) => void {
  return vi.mocked(onMessage).mock.calls[0][0] as any
}

/** 用挂载时登记的 request_id 喂一次 history_response 帧（驱动应用回调）。
 *  帧必须带 type/module 字段——handleWSMessage 的模块路由门（type ===
 *  'message' && module === 活动模块）之内才有 history_response 分支。 */
function feedHistory(requestId: string, messages: any[]) {
  mountedHandler()({
    type: 'message',
    module: 'chat',
    cmd: 'history_response',
    data: { request_id: requestId, messages, has_more: false, oldest_index: 0 },
  })
}

function lastRequestId(): string {
  const calls = vi.mocked(sendHistoryRequest).mock.calls
  return calls[calls.length - 1][0] as string
}

/** 挂载前的公共准备：有活跃会话（syncMissedChat 的 sid 前置）。 */
function prepareSession() {
  const sessionStore = useSessionStore()
  sessionStore.sessions = [
    { id: 's1', channel: 'web', startTime: '', lastTime: '', messageCount: 0, firstMessage: 'A', model: '' },
  ] as any
  sessionStore.currentId = 's1'
}

/** 统计 requestMock 收到的 chat.sync 调用次数（含 primeSeqBaseline 的
 *  基线拉取——断言「轮询是否发生」时用 feed 前后差值，基线那次计入基数）。 */
function countSyncCalls(): number {
  return requestMock.mock.calls.filter((c: any[]) => c[1] === 'sync').length
}

/** 挂载 + 喂首个历史响应，返回 sync 调用基数（含 prime 基线那次）。 */
async function mountAndFeed(messages: any[]): Promise<number> {
  const w = mount(ChatPanel)
  await flushPromises()
  feedHistory(lastRequestId(), messages)
  await flushPromises()
  return countSyncCalls()
}

describe('切页恢复：悬空 user 行的「处理中」占位与轮询', () => {
  it('历史尾部悬空 user → 占位出现 + 4s 轮询（chat.sync 增量）', async () => {
    prepareSession()
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()
    expect(sendHistoryRequest).toHaveBeenCalledTimes(1)

    // 模拟切回时刻：AI 仍在处理，历史只有 user 行。
    const syncBase = countSyncCalls()
    feedHistory(lastRequestId(), [{ role: 'user', content: 'help me build' }])
    await flushPromises()

    // 占位（typing-indicator）出现，user 行在列表里。
    expect(w.find('.typing-indicator').exists()).toBe(true)
    expect(w.text()).toContain('help me build')

    // 轮询：4s 后自动重拉（chat.sync 增量通道，不是 prepend 翻页）。
    await vi.advanceTimersByTimeAsync(4000)
    expect(countSyncCalls()).toBeGreaterThan(syncBase)
    w.unmount()
  })

  it('assistant 行落盘（sync 增量返回）→ 占位消失 + 轮询停止', async () => {
    prepareSession()
    // sync 第 1 次（primeSeqBaseline 基线）返回空；之后（轮询 tick）返回
    // assistant 事件（AI 完成，行已落盘）。
    let syncN = 0
    requestMock.mockImplementation((_mod: string, cmd: string) => {
      if (cmd === 'inbox_status') return Promise.resolve({ available: true, busy: true })
      if (cmd === 'sync') {
        syncN += 1
        if (syncN === 1) return Promise.resolve({})
        return Promise.resolve({
          events: [{ role: 'assistant', content: 'done!', seq: 5, ts: '2026-09-21T00:00:00Z' }],
        })
      }
      return Promise.resolve({})
    })
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()

    feedHistory(lastRequestId(), [{ role: 'user', content: 'help me build' }])
    await flushPromises()
    expect(w.find('.typing-indicator').exists()).toBe(true)

    // 下一个轮询 tick：sync 增量补到 assistant 行 → 占位消失。
    await vi.advanceTimersByTimeAsync(4000)
    await flushPromises()
    expect(w.find('.typing-indicator').exists()).toBe(false)
    expect(w.text()).toContain('done!')

    // 轮询已停：再推进两个周期 sync 不再被调用。
    const syncCalls = countSyncCalls()
    await vi.advanceTimersByTimeAsync(8000)
    expect(countSyncCalls()).toBe(syncCalls)
    w.unmount()
  })

  it('历史尾部是 assistant（正常完整历史）→ 不置占位不轮询', async () => {
    prepareSession()
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()

    feedHistory(lastRequestId(), [
      { role: 'user', content: 'q' },
      { role: 'assistant', content: 'a' },
    ])
    await flushPromises()
    expect(w.find('.typing-indicator').exists()).toBe(false)

    // 基线在 feed 后取（primeSeqBaseline 的基线 sync 在 feed 时同步触发）。
    const syncBase = countSyncCalls()
    await vi.advanceTimersByTimeAsync(12000)
    expect(countSyncCalls()).toBe(syncBase)
    w.unmount()
  })

  it('探测 idle（盘上悬空 user 行）→ 直接诚实停轮，占位从不出现', async () => {
    prepareSession()
    // 轮次已死（agent 重启/异常）：inbox busy=false。2027-01-01 起 detect
    // 先探测后裁决——idle + 无重试 + 无在飞登记（无近期发送）= 确凿残局，
    // 不立占位直接清算。
    requestMock.mockImplementation((_mod: string, cmd: string) => {
      if (cmd === 'inbox_status') return Promise.resolve({ available: true, busy: false })
      return Promise.resolve({})
    })
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()

    feedHistory(lastRequestId(), [{ role: 'user', content: 'lost turn' }])
    await flushPromises()
    // 占位/骨架从不出现（探测 idle 即清算，不再「先亮后灭」）。
    expect(w.find('.typing-indicator').exists()).toBe(false)
    expect(w.find('.work-restoring').exists()).toBe(false)
    // 盘上悬空 user 行保留展示（不编造回复，既有诚实语义）。
    expect(w.text()).toContain('lost turn')
    // 无轮询节拍（基线在 feed 后取——primeSeqBaseline 的基线 sync 在 feed
    // 时触发，须计入基数）。
    const afterSettle = countSyncCalls()
    await vi.advanceTimersByTimeAsync(12000)
    expect(countSyncCalls()).toBe(afterSettle)
    w.unmount()
  })

  it('幻影乐观行（发送超保护窗 + 后端 idle）→ 撤回 + toast，不立占位', async () => {
    prepareSession()
    requestMock.mockImplementation((_mod: string, cmd: string) => {
      if (cmd === 'inbox_status') return Promise.resolve({ available: true, busy: false })
      return Promise.resolve({})
    })
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()

    // 事故形态（2027-01-01）：消息发进半开僵尸连接被静默吞没——乐观行无
    // seq（从未被环认领）+ 在飞登记在场 + 发送已超 30s 保护窗。
    const chat = useChatStore()
    chat.messages.push({
      role: 'user', content: '在么', timestamp: new Date().toISOString(), optimistic: true,
    } as any)
    chat.inflightTurns['s1'] = { sentAt: Date.now() - 31_000, content: '在么' }

    // detect 触发：喂一次空历史（不动已种子化的视图行）。
    feedHistory(lastRequestId(), [])
    await flushPromises()

    // 幻影撤回：行消失 + toast 告知；占位从不出现。
    expect(w.text()).not.toContain('在么')
    const { useToast } = await import('../../composables/useToast')
    expect(useToast().toasts.some(t => t.message.includes('未能送达'))).toBe(true)
    expect(w.find('.typing-indicator').exists()).toBe(false)
    w.unmount()
  })

  it('近期发送（30s 保护窗内）+ 后端 idle → 回落旧形态立占位，死轮清算时撤回幻影', async () => {
    prepareSession()
    requestMock.mockImplementation((_mod: string, cmd: string) => {
      if (cmd === 'inbox_status') return Promise.resolve({ available: true, busy: false })
      return Promise.resolve({})
    })
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()

    // 刚发出去 1s（turn 准入延迟窗口内）——idle 不判死，回落旧形态。
    const chat = useChatStore()
    chat.messages.push({
      role: 'user', content: '在么', timestamp: new Date().toISOString(), optimistic: true,
    } as any)
    chat.inflightTurns['s1'] = { sentAt: Date.now() - 1_000, content: '在么' }

    feedHistory(lastRequestId(), [])
    await flushPromises()
    // 保护窗内：占位照常出现（保守，不误杀刚发的消息）。
    expect(w.find('.typing-indicator').exists()).toBe(true)
    expect(w.text()).toContain('在么')

    // toast 是模块级单例，跨用例残留——负向断言前先清场。
    const { useToast } = await import('../../composables/useToast')
    useToast().toasts.splice(0)

    // 窗口内（起轮后 8s，距发送 9s）：死轮不累计——后端 idle 不判死（四轮
    // 复查补：死轮清算会撤回乐观尾行，准入延迟窗口内误撤刚送达的消息 =
    // 假「未能送达」诱导重发）。
    await vi.advanceTimersByTimeAsync(8000)
    await flushPromises()
    expect(w.text()).toContain('在么')
    expect(useToast().toasts.some(t => t.message.includes('未能送达'))).toBe(false)
    expect(w.find('.typing-indicator').exists()).toBe(true)

    // 窗口过后：死轮计数恢复累计（真被吞没的消息仍会被诚实清算——30s 窗
    // + 2 拍）。
    await vi.advanceTimersByTimeAsync(28000)
    await flushPromises()
    expect(w.text()).not.toContain('在么')
    expect(useToast().toasts.some(t => t.message.includes('未能送达'))).toBe(true)
    expect(w.find('.typing-indicator').exists()).toBe(false)
    w.unmount()
  })

  it('本地发送态（streaming）不接管：悬空 user 响应不触发轮询', async () => {
    prepareSession()
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()

    // 用户刚本地发送：streaming=true（占位由 streaming 渲染 + watchdog 兜底）。
    const chat = useChatStore()
    chat.streaming = true

    feedHistory(lastRequestId(), [{ role: 'user', content: 'local send' }])
    await flushPromises()
    // 占位存在（streaming 驱动），但轮询未启动——streaming 结束路径不归本机制。
    expect(w.find('.typing-indicator').exists()).toBe(true)

    // 基线在 feed 后取（primeSeqBaseline 的基线 sync 在 feed 时同步触发）。
    const syncBase = countSyncCalls()
    await vi.advanceTimersByTimeAsync(12000)
    // 轮询未启动：无新增 chat.sync（detect 拒绝在 streaming 态启动）。
    expect(countSyncCalls()).toBe(syncBase)
    w.unmount()
  })

  it('探测在途切会话：旧探测迟到回落不误杀新会话已立的轮询', async () => {
    const sessionStore = useSessionStore()
    sessionStore.sessions = [
      { id: 's1', channel: 'web', startTime: '', lastTime: '', messageCount: 2, firstMessage: 'A', model: '' },
      { id: 's2', channel: 'web', startTime: '', lastTime: '', messageCount: 2, firstMessage: 'B', model: '' },
    ] as any
    sessionStore.currentId = 's1'

    // 探测 A（s1）的 inbox_status 挂起（半开连接请求悬挂形态）；其余
    // inbox_status（挂载刷新 #1 + s2 的探测 #3）busy=true → 正常裁决。
    let releaseA!: (v: any) => void
    let inboxN = 0
    requestMock.mockImplementation((_mod: string, cmd: string) => {
      if (cmd === 'inbox_status') {
        inboxN += 1
        if (inboxN === 2) return new Promise(res => { releaseA = res })
        return Promise.resolve({ available: true, busy: true })
      }
      return Promise.resolve({})
    })

    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()
    feedHistory(lastRequestId(), [{ role: 'user', content: 'lost in A' }])
    await flushPromises()
    // 探测 A 挂起中：占位不立（probe-first，先查后端再亮骨架）。
    expect(w.find('.typing-indicator').exists()).toBe(false)

    // 切到 s2：watch 停轮（同时摘 probing 标记）+ 重拉历史 → 悬空 user 行
    // → 探测 B（busy）→ 骨架立起 + 轮询启动。
    sessionStore.currentId = 's2'
    await flushPromises()
    feedHistory(lastRequestId(), [{ role: 'user', content: 'lost in B' }])
    await flushPromises()
    expect(w.find('.typing-indicator').exists()).toBe(true)

    // 旧探测迟到回落（悬挂请求在重连后失败返回）：只摘自己的在途标记，
    // 不得停掉 s2 正在恢复的骨架与轮询。
    releaseA(undefined)
    await flushPromises()
    expect(w.find('.typing-indicator').exists()).toBe(true)
    const syncBase = countSyncCalls()
    await vi.advanceTimersByTimeAsync(4000)
    expect(countSyncCalls()).toBeGreaterThan(syncBase)
    w.unmount()
  })

  it('队列中消息（待送达标记）不被残局清算误撤', async () => {
    prepareSession()
    requestMock.mockImplementation((_mod: string, cmd: string) => {
      if (cmd === 'inbox_status') return Promise.resolve({ available: true, busy: false })
      return Promise.resolve({})
    })
    // toast 是模块级单例，跨用例残留——负向断言前先清场。
    const { useToast } = await import('../../composables/useToast')
    useToast().toasts.splice(0)
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()

    // 断线入队形态（2027-01-01 修复 1）：乐观行带 pendingDelivery（sendRaw
    // 返 false 的诚实标记）——消息仍在前端队列等重连 flush 投递。发送已超
    // 保护窗 + 后端 idle = 死轮/残局清算条件齐备，但撤回=说谎（消息未丢，
    // 重连后照常送达；撤回+「请重发」诱导重复投递）。
    const chat = useChatStore()
    chat.messages.push({
      role: 'user', content: '在么', timestamp: new Date().toISOString(),
      optimistic: true, pendingDelivery: true,
    } as any)
    chat.inflightTurns['s1'] = { sentAt: Date.now() - 31_000, content: '在么' }

    feedHistory(lastRequestId(), [])
    await flushPromises()

    // 行与徽标保留（消息待投递），无「未能送达」toast；清算照常诚实停轮。
    expect(w.text()).toContain('在么')
    expect(w.find('.pending-delivery-badge').exists()).toBe(true)
    expect(useToast().toasts.some(t => t.message.includes('未能送达'))).toBe(false)
    expect(w.find('.typing-indicator').exists()).toBe(false)
    w.unmount()
  })

  it('多条幻影同吞（BUG-20270101-018 busy 连发覆盖登记）→ 连段撤回 + 条数 toast', async () => {
    prepareSession()
    requestMock.mockImplementation((_mod: string, cmd: string) => {
      if (cmd === 'inbox_status') return Promise.resolve({ available: true, busy: false })
      return Promise.resolve({})
    })
    // toast 是模块级单例，跨用例残留——负向断言前先清场。
    const { useToast } = await import('../../composables/useToast')
    useToast().toasts.splice(0)
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()

    // 事故形态：steer/queue 模式 busy 连发两条，均被半开连接静默吞没——
    // 两条都是无 seq 乐观行，后发 markInflightTurn 覆盖前发登记。只撤尾行
    // 的旧形态把前发幻影永久留在视图里（假「已发送」= 静默丢失）。
    const chat = useChatStore()
    chat.messages.push(
      { role: 'user', content: '第一条吞没', timestamp: new Date().toISOString(), optimistic: true } as any,
      { role: 'user', content: '第二条吞没', timestamp: new Date().toISOString(), optimistic: true } as any,
    )
    chat.inflightTurns['s1'] = { sentAt: Date.now() - 31_000, content: '第二条吞没' }

    feedHistory(lastRequestId(), [])
    await flushPromises()

    // 连段撤回：两条都消失 + 条数 toast；占位从不出现。
    expect(w.text()).not.toContain('第一条吞没')
    expect(w.text()).not.toContain('第二条吞没')
    expect(useToast().toasts.some(t => t.message.includes('2 条消息未能送达'))).toBe(true)
    expect(w.find('.typing-indicator').exists()).toBe(false)
    w.unmount()
  })

  it('段边界：认领行截断连段扩展（BUG-20270101-018）', async () => {
    prepareSession()
    requestMock.mockImplementation((_mod: string, cmd: string) => {
      if (cmd === 'inbox_status') return Promise.resolve({ available: true, busy: false })
      return Promise.resolve({})
    })
    const { useToast } = await import('../../composables/useToast')
    useToast().toasts.splice(0)
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()

    const chat = useChatStore()
    chat.messages.push(
      { role: 'user', content: '已认领行', timestamp: new Date().toISOString(), optimistic: true, seq: 5 } as any,
      { role: 'user', content: '尾幻影', timestamp: new Date().toISOString(), optimistic: true } as any,
    )
    chat.inflightTurns['s1'] = { sentAt: Date.now() - 31_000, content: '尾幻影' }

    feedHistory(lastRequestId(), [])
    await flushPromises()

    // 尾幻影撤回，认领行（seq 在场 = 环里出现过）保留。
    expect(w.text()).not.toContain('尾幻影')
    expect(w.text()).toContain('已认领行')
    expect(useToast().toasts.some(t => t.message.includes('未能送达'))).toBe(true)
    w.unmount()
  })

  it('段边界：pendingDelivery 行截断连段扩展，徽标行保留（BUG-20270101-018）', async () => {
    prepareSession()
    requestMock.mockImplementation((_mod: string, cmd: string) => {
      if (cmd === 'inbox_status') return Promise.resolve({ available: true, busy: false })
      return Promise.resolve({})
    })
    const { useToast } = await import('../../composables/useToast')
    useToast().toasts.splice(0)
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()

    // 在队行（待投递）在前、吞没幻影在尾：只撤幻影，队列行不受清算波及。
    const chat = useChatStore()
    chat.messages.push(
      { role: 'user', content: '排队行', timestamp: new Date().toISOString(), optimistic: true, pendingDelivery: true } as any,
      { role: 'user', content: '尾幻影', timestamp: new Date().toISOString(), optimistic: true } as any,
    )
    chat.inflightTurns['s1'] = { sentAt: Date.now() - 31_000, content: '尾幻影' }

    feedHistory(lastRequestId(), [])
    await flushPromises()

    expect(w.text()).not.toContain('尾幻影')
    expect(w.text()).toContain('排队行')
    expect(w.find('.pending-delivery-badge').exists()).toBe(true)
    w.unmount()
  })

  // BUG-20270101-020 复合残局：吞没孤儿行在认领行上方——018 修复的尾部闸
  // 清算对它恒 return 0（认领行 seq 封住首闸 + 连段扩展在认领行截断），
  // 幻影「已发送」滞留整会话。认领序反转（后发行已认领、前发行未认领）
  // = 前发行帧必未到达服务器（回声/补拉按入站序盖 seq），可证孤儿，撤回不诬。

  it('孤儿在认领行上方（残局清算路径）→ 孤儿清扫撤回（BUG-20270101-020）', async () => {
    prepareSession()
    requestMock.mockImplementation((_mod: string, cmd: string) => {
      if (cmd === 'inbox_status') return Promise.resolve({ available: true, busy: false })
      return Promise.resolve({})
    })
    const { useToast } = await import('../../composables/useToast')
    useToast().toasts.splice(0)
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()

    // A 半开吞没（optimistic 无 seq）；B 断线入队→重连 flush 认领（seq 在场）。
    // 尾部 = 已认领 B：旧尾部闸清算 return 0，A 永滞假「已发送」。
    const chat = useChatStore()
    chat.messages.push(
      { role: 'user', content: '吞没孤儿甲', timestamp: new Date().toISOString(), optimistic: true } as any,
      { role: 'user', content: '已认领行乙', timestamp: new Date().toISOString(), optimistic: true, seq: 7 } as any,
    )
    chat.inflightTurns['s1'] = { sentAt: Date.now() - 31_000, content: '已认领行乙' }

    feedHistory(lastRequestId(), [])
    await flushPromises()

    // 孤儿清扫：A 撤回 + toast；已认领 B 保留。
    expect(w.text()).not.toContain('吞没孤儿甲')
    expect(w.text()).toContain('已认领行乙')
    expect(useToast().toasts.some(t => t.message.includes('未能送达'))).toBe(true)
    w.unmount()
  })

  it('孤儿在认领行上方且回复已到场（assistant 尾）→ 就地孤儿清扫（BUG-20270101-020）', async () => {
    prepareSession()
    requestMock.mockImplementation((_mod: string, cmd: string) => {
      if (cmd === 'inbox_status') return Promise.resolve({ available: true, busy: false })
      return Promise.resolve({})
    })
    const { useToast } = await import('../../composables/useToast')
    useToast().toasts.splice(0)
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()

    // 最常见结局：B 认领后 turn 完成、回复到场——尾部 assistant 使守卫
    // 就地返回，清算/探测根本不触发，A 原样滞留。孤儿清扫必须挂在守卫
    // assistant 尾分支（补拉在重连秒级完成，回复到场时仍未认领 = 可证孤儿）。
    const chat = useChatStore()
    chat.messages.push(
      { role: 'user', content: '吞没孤儿甲', timestamp: new Date().toISOString(), optimistic: true } as any,
      { role: 'user', content: '已认领行乙', timestamp: new Date().toISOString(), optimistic: true, seq: 7 } as any,
      { role: 'assistant', content: '回复丙', timestamp: new Date().toISOString(), seq: 8 } as any,
    )
    chat.inflightTurns['s1'] = { sentAt: Date.now() - 31_000, content: '已认领行乙' }

    feedHistory(lastRequestId(), [])
    await flushPromises()

    expect(w.text()).not.toContain('吞没孤儿甲')
    expect(w.text()).toContain('已认领行乙')
    expect(w.text()).toContain('回复丙')
    expect(useToast().toasts.some(t => t.message.includes('未能送达'))).toBe(true)
    w.unmount()
  })

  it('孤儿清扫不误撤：最后认领行下方的健康在飞行保留（BUG-20270101-020）', async () => {
    prepareSession()
    requestMock.mockImplementation((_mod: string, cmd: string) => {
      if (cmd === 'inbox_status') return Promise.resolve({ available: true, busy: false })
      return Promise.resolve({})
    })
    const { useToast } = await import('../../composables/useToast')
    useToast().toasts.splice(0)
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()

    // 丁 = 后于乙发送的健康行（回声可能在途），位于最后认领行下方——
    // 认领序未反转，清扫不得波及（否则诬撤将被 agent 处理的消息）。
    const chat = useChatStore()
    chat.messages.push(
      { role: 'user', content: '吞没孤儿甲', timestamp: new Date().toISOString(), optimistic: true } as any,
      { role: 'user', content: '已认领行乙', timestamp: new Date().toISOString(), optimistic: true, seq: 7 } as any,
      { role: 'user', content: '在飞行丁', timestamp: new Date().toISOString(), optimistic: true } as any,
      { role: 'assistant', content: '回复丙', timestamp: new Date().toISOString(), seq: 8 } as any,
    )
    chat.inflightTurns['s1'] = { sentAt: Date.now() - 31_000, content: '在飞行丁' }

    feedHistory(lastRequestId(), [])
    await flushPromises()

    expect(w.text()).not.toContain('吞没孤儿甲')
    expect(w.text()).toContain('已认领行乙')
    expect(w.text()).toContain('在飞行丁')
    expect(w.text()).toContain('回复丙')
    w.unmount()
  })

  it('孤儿清扫不误撤：认领行上方的待投递行保留（BUG-20270101-020）', async () => {
    prepareSession()
    requestMock.mockImplementation((_mod: string, cmd: string) => {
      if (cmd === 'inbox_status') return Promise.resolve({ available: true, busy: false })
      return Promise.resolve({})
    })
    const { useToast } = await import('../../composables/useToast')
    useToast().toasts.splice(0)
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()

    // 在队行（pendingDelivery）在认领锚上方：消息还在队列等 flush，
    // 撤回 = 说谎——pendingDelivery 排除对孤儿清扫同样生效。
    const chat = useChatStore()
    chat.messages.push(
      { role: 'user', content: '排队行戊', timestamp: new Date().toISOString(), optimistic: true, pendingDelivery: true } as any,
      { role: 'user', content: '已认领行乙', timestamp: new Date().toISOString(), optimistic: true, seq: 7 } as any,
      { role: 'assistant', content: '回复丙', timestamp: new Date().toISOString(), seq: 8 } as any,
    )
    chat.inflightTurns['s1'] = { sentAt: Date.now() - 31_000, content: '已认领行乙' }

    feedHistory(lastRequestId(), [])
    await flushPromises()

    expect(w.text()).toContain('排队行戊')
    expect(w.find('.pending-delivery-badge').exists()).toBe(true)
    expect(w.text()).toContain('已认领行乙')
    w.unmount()
  })

  it('迟到旧轮询拍不误杀新会话骨架（会话围栏）', async () => {
    const sessionStore = useSessionStore()
    sessionStore.sessions = [
      { id: 's1', channel: 'web', startTime: '', lastTime: '', messageCount: 2, firstMessage: 'A', model: '' },
      { id: 's2', channel: 'web', startTime: '', lastTime: '', messageCount: 2, firstMessage: 'B', model: '' },
    ] as any
    sessionStore.currentId = 's1'

    // inbox_status 旗标锚定编排（不用硬编码序号——切换 watch 会经
    // syncInboxMode 追加一次刷新调用，序号易错位）：gateArmed 置位后的下一
    // 次调用挂起（轮询拍 2），rejectArmed 置位后的下一次调用失败（s2 探测，
    // 模拟断线 → snap null → 保守起轮）；其余全部 busy=false。
    let releaseTick!: (v: any) => void
    let gateArmed = false
    let rejectArmed = false
    requestMock.mockImplementation((_mod: string, cmd: string) => {
      if (cmd === 'inbox_status') {
        if (rejectArmed) {
          rejectArmed = false
          return Promise.reject(new Error('ws down'))
        }
        if (gateArmed) {
          gateArmed = false
          return new Promise(res => { releaseTick = res })
        }
        return Promise.resolve({ available: true, busy: false })
      }
      return Promise.resolve({})
    })

    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()

    // s1 近期发送形态：乐观尾行 + 在飞登记（保护窗内）。
    const chat = useChatStore()
    chat.messages.push({
      role: 'user', content: 'in flight A', timestamp: new Date().toISOString(), optimistic: true,
    } as any)
    chat.inflightTurns['s1'] = { sentAt: Date.now(), content: 'in flight A' }
    feedHistory(lastRequestId(), [{ role: 'user', content: 'in flight A' }])
    await flushPromises()
    expect(w.find('.typing-indicator').exists()).toBe(true)

    // 轮询拍 1：idle → 死轮计数 1（未达清算线 2）。
    await vi.advanceTimersByTimeAsync(4000)
    await flushPromises()
    expect(w.find('.typing-indicator').exists()).toBe(true)

    // 轮询拍 2 挂起在途；挂起期间切到 s2（断线探测 snap null → 保守起轮）。
    gateArmed = true
    await vi.advanceTimersByTimeAsync(4000)
    sessionStore.currentId = 's2'
    await flushPromises()
    rejectArmed = true
    feedHistory(lastRequestId(), [{ role: 'user', content: 'dangling B' }])
    await flushPromises()
    expect(w.find('.typing-indicator').exists()).toBe(true)

    // s2 自己的第一拍：idle（断线）→ s2 死轮计数 1（起轮时已归零）。
    await vi.advanceTimersByTimeAsync(4000)
    await flushPromises()
    expect(w.find('.typing-indicator').exists()).toBe(true)

    // 挂起旧拍迟到回落：围栏拦截——旧拍不得给 s2 的死轮计数添数（危害路径
    // 实证：s2 起轮时计数归零，s2 自身第一拍 idle → 计数 1；无围栏时旧拍
    // +1 凑满清算线 2 → 误清算 s2 刚立起的骨架+轮询）。
    releaseTick({ available: true, busy: false })
    await flushPromises()
    expect(w.find('.typing-indicator').exists()).toBe(true)

    // s2 自己的轮询节拍仍在走（下一拍 chat.sync 照常发出）。
    const syncBase = countSyncCalls()
    await vi.advanceTimersByTimeAsync(4000)
    expect(countSyncCalls()).toBeGreaterThan(syncBase)
    w.unmount()
  })

  it('重连开闸（wsStatus→connected）解除待送达标记', async () => {
    prepareSession()
    requestMock.mockImplementation((_mod: string, cmd: string) => {
      if (cmd === 'inbox_status') return Promise.resolve({ available: true, busy: false })
      return Promise.resolve({})
    })
    // 断线形态挂载（immediate watcher 见 disconnected 不动作）。
    wsStatus.value = 'disconnected'
    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()
    const chat = useChatStore()
    chat.messages.push({
      role: 'user', content: '排队消息', timestamp: new Date().toISOString(),
      optimistic: true, pendingDelivery: true,
    } as any)
    await flushPromises()
    expect(w.find('.pending-delivery-badge').exists()).toBe(true)

    // auth_ok 开闸（flushQueue 出队）→ 标记解除：正常送达由回声盖章收编；
    // 被半开吞没则行退化为普通幻影乐观行（切页清算的撤回能力恢复——
    // pendingDelivery 排除只保护「确在队列中」的窗口）。
    wsStatus.value = 'connected'
    await flushPromises()
    expect(w.find('.pending-delivery-badge').exists()).toBe(false)
    expect((chat.messages[0] as any).pendingDelivery).toBe(false)
    w.unmount()
    // 还原模块级 wsStatus（mock ref 跨用例共享，前序用例假定 connected 初值）。
    wsStatus.value = 'connected'
  })

  it('发送接管后迟到的旧拍退位（接管世代）：不撤刚发的消息、不做轮询工作', async () => {
    prepareSession()
    // toast 是模块级单例，跨用例残留——负向断言前先清场。
    const { useToast } = await import('../../composables/useToast')
    useToast().toasts.splice(0)

    // 旗标锚定编排（同用例 10）：gateArmed 置位后下一次 inbox_status 挂起；
    // busyFlag 控制其余快照。
    let releaseTick!: (v: any) => void
    let gateArmed = false
    let busyFlag = true
    requestMock.mockImplementation((_mod: string, cmd: string) => {
      if (cmd === 'inbox_status') {
        if (gateArmed) {
          gateArmed = false
          return new Promise(res => { releaseTick = res })
        }
        return Promise.resolve({ available: true, busy: busyFlag })
      }
      return Promise.resolve({})
    })

    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()

    // 悬空 user 行 → 探测 busy=true → 骨架 + 轮询。
    feedHistory(lastRequestId(), [{ role: 'user', content: '悬空A' }])
    await flushPromises()
    expect(w.find('.typing-indicator').exists()).toBe(true)

    // 拍 1：后端转 idle → 死轮计数 1（无在飞登记，保护窗不庇护）。
    busyFlag = false
    await vi.advanceTimersByTimeAsync(4000)
    await flushPromises()
    expect(w.find('.typing-indicator').exists()).toBe(true)

    // 拍 2 挂起在途；挂起窗口内用户发送（WS 正常，sendRaw true 已发出，
    // 无 pendingDelivery 标记）——stopPendingTurnPolling 递增接管世代。
    gateArmed = true
    await vi.advanceTimersByTimeAsync(4000)
    const chat = useChatStore()
    const ta = w.find('textarea')
    await ta.setValue('新消息')
    await ta.trigger('keydown', { key: 'Enter', ctrlKey: true })
    await flushPromises()
    expect(chat.streaming).toBe(true)
    expect(w.text()).toContain('新消息')

    // 挂起旧拍迟到回落（busy=false 旧世界快照）：世代不符 → 纯退位——
    // 不执行任何轮询工作（无 chat.sync）、不累计死轮、不撤刚发送的乐观行。
    // （刚发消息还有 30s 保护窗兜底，但旧拍连 sync/retry 查询都不该做。）
    const syncAtRelease = countSyncCalls()
    releaseTick({ available: true, busy: false })
    await flushPromises()
    expect(countSyncCalls()).toBe(syncAtRelease)
    expect(useToast().toasts.some(t => t.message.includes('未能送达'))).toBe(false)
    expect(w.text()).toContain('新消息')

    // 轮询已随发送接管停止：不再有节拍。
    await vi.advanceTimersByTimeAsync(8000)
    expect(countSyncCalls()).toBe(syncAtRelease)
    w.unmount()
  })

  it('起轮首拉 work_current 挂起期间发送接管 → 迟到旧 turn 快照不得采纳', async () => {
    prepareSession()
    // work_current 挂起（半开连接请求悬挂形态）；inbox busy=true（探测裁决
    // 起轮），其余即时回。
    let releaseWork!: (v: any) => void
    requestMock.mockImplementation((_mod: string, cmd: string) => {
      if (cmd === 'inbox_status') return Promise.resolve({ available: true, busy: true })
      if (cmd === 'work_current') return new Promise(res => { releaseWork = res })
      return Promise.resolve({})
    })

    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()

    // 悬空 user 行 → 探测 busy=true → 骨架 + 轮询 + 起轮首拉（work_current
    // 在途挂起）。
    feedHistory(lastRequestId(), [{ role: 'user', content: '悬空B' }])
    await flushPromises()
    expect(w.find('.work-restoring').exists()).toBe(true)

    // 挂起窗口内用户发送（接管：stop 清 pendingTurn、streaming=true）。
    const chat = useChatStore()
    const ta = w.find('textarea')
    await ta.setValue('新消息')
    await ta.trigger('keydown', { key: 'Enter', ctrlKey: true })
    await flushPromises()
    expect(chat.streaming).toBe(true)

    // 挂起的旧 turn 快照迟到回落：轮询上下文闸（expectPollAlive）退位——
    // 旧 turn 的时间线不得 adopt 进新 turn 的过程视图，骨架让位信号也不得
    // 被迟到响应触碰（危害形态：旧轮内容残留整个新 turn，与真过程流交错）。
    releaseWork({ work: { started_at_ms: 1000, rounds: [{ text: '旧turn的轮', tools: [] }] } })
    await flushPromises()
    expect(chat.pendingWork).toBeNull()
    expect(chat.workRestoring).toBe(false)
    w.unmount()
  })

  it('拍内 retry_status 挂起期间发送接管 → 迟到响应退位（不复活重试条/泄漏 tick/继续拍体）', async () => {
    prepareSession()
    // retry_status 旗标挂起（半开悬挂形态）；inbox 保持 busy（轮询存活）。
    let releaseRetry!: (v: any) => void
    let gateArmed = false
    requestMock.mockImplementation((_mod: string, cmd: string) => {
      if (cmd === 'inbox_status') return Promise.resolve({ available: true, busy: true })
      if (cmd === 'retry_status') {
        if (gateArmed) {
          gateArmed = false
          return new Promise(res => { releaseRetry = res })
        }
        return Promise.resolve({})
      }
      return Promise.resolve({})
    })

    vi.useFakeTimers()
    const w = mount(ChatPanel)
    await flushPromises()

    // 悬空 user 行 → 探测 busy=true → 占位 + 轮询。
    feedHistory(lastRequestId(), [{ role: 'user', content: '悬空C' }])
    await flushPromises()
    expect(w.find('.typing-indicator').exists()).toBe(true)

    // 拍 1：retry_status 挂起在途；挂起窗口内用户发送（接管，世代+1——
    // stop 已清 retryStatus 与秒级 tick）。
    gateArmed = true
    await vi.advanceTimersByTimeAsync(4000)
    await flushPromises()
    const chat = useChatStore()
    const ta = w.find('textarea')
    await ta.setValue('新消息')
    await ta.trigger('keydown', { key: 'Enter', ctrlKey: true })
    await flushPromises()
    expect(chat.streaming).toBe(true)

    // 迟到 retry_status 回落（retrying=true 最毒形态）：围栏③退位——不写
    // retryStatus、不重启秒级 tick（无新 setInterval）、本拍后续轮询工作
    // （work_current/sync）也不做。
    const syncAtRelease = countSyncCalls()
    const siSpy = vi.spyOn(window, 'setInterval')
    releaseRetry({ retrying: true, retry: 1, max_retries: 3, wait_secs: 60, remaining_secs: 50, model: 'test-model' })
    await flushPromises()
    expect(countSyncCalls()).toBe(syncAtRelease)
    expect(siSpy).not.toHaveBeenCalled()
    siSpy.mockRestore()
    w.unmount()
  })
})
