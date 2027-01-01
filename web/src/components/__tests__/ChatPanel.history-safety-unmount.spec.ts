import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { setActivePinia, createPinia } from 'pinia'
import { mount, flushPromises } from '@vue/test-utils'

// BUG-20261213-002 回归钉：loadHistory 的 10s 安全超时此前是匿名
// setTimeout（无句柄、不在 onUnmounted 清理面），且卸载不清
// inFlightHistory——卸载时历史在飞，死实例的安全超时回调照常命中
// has(requestId)，置全局 historyLoading=false 后 scheduleHistoryRetry()
// 从死闭包再排重试 → 死实例重发 history_request，全局 flag 反复钉
// true（每次 ~10s），新实例的三条历史加载路径（重挂载补偿/会话切换
// watch/重连 watch）被入口守卫静默吞掉。
// 修复：句柄入 historySafetyTimer + onUnmounted 对称清理 + 清在飞表
// （BUG 2026-09-21 ③ 清 retry timer 的同族收编）。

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

import { sendHistoryRequest, onMessage } from '../../composables/useWebSocket'
import ChatPanel from '../ChatPanel.vue'
import { useChatStore } from '../../stores/chat'
import { useSessionStore } from '../../stores/session'

async function mountPanel() {
  const sessionStore = useSessionStore()
  sessionStore.sessions = [
    { id: 's1', channel: 'web', startTime: '', lastTime: '', messageCount: 0, firstMessage: 'A', model: '' },
  ] as any
  sessionStore.currentId = 's1'

  const wrapper = mount(ChatPanel)
  await vi.advanceTimersByTimeAsync(0)
  await flushPromises()
  return wrapper
}

function historyCalls(): number {
  return vi.mocked(sendHistoryRequest).mock.calls.length
}

beforeEach(() => {
  setActivePinia(createPinia())
  requestMock.mockReset()
  requestMock.mockResolvedValue({})
  vi.mocked(sendHistoryRequest).mockClear()
  vi.mocked(onMessage).mockClear()
  vi.useFakeTimers()
})

afterEach(() => {
  vi.useRealTimers()
})

describe('卸载清历史安全超时（BUG-20261213-002）', () => {
  it('卸载后死实例不复活：安全超时不再触发重试链、不重发 history_request', async () => {
    const wrapper = await mountPanel()
    // 挂载补偿触发 loadHistory：首拉在飞（mock 永不回落 = 响应丢失场景）。
    expect(historyCalls()).toBe(1)
    const chat = useChatStore()
    expect(chat.historyLoading).toBe(true)

    // 历史在飞窗口内卸载（网关重启/断连后用户切走聊天页的典型时序）。
    wrapper.unmount()

    // 死实例的 10s 安全超时 + 2s/4s 重试拍全部过完：不得产生任何新请求，
    // 也不得重排重试链（修复前：10s 到点 → has(requestId) 命中 →
    // scheduleHistoryRetry → +2s 死实例再发请求）。
    await vi.advanceTimersByTimeAsync(20_000)
    expect(historyCalls(), '死实例不得重发 history_request').toBe(1)
  })

  it('死实例窗口过后新挂载实例照常加载（全局 flag 不再被死链钉死）', async () => {
    const w1 = await mountPanel()
    expect(historyCalls()).toBe(1)
    const chat = useChatStore()
    w1.unmount()

    // 过掉整个干扰窗口后新实例挂载：补偿链 reset+loadHistory 正常发出
    // 恰好一次请求（修复前：死链先重发 1-2 次，且新实例 loadHistory 在
    // historyLoading 钉死窗口内被入口守卫静默吞掉）。
    await vi.advanceTimersByTimeAsync(20_000)
    expect(historyCalls(), '死实例静默').toBe(1)

    const sessionStore = useSessionStore()
    sessionStore.sessions = [
      { id: 's1', channel: 'web', startTime: '', lastTime: '', messageCount: 0, firstMessage: 'A', model: '' },
    ] as any
    sessionStore.currentId = 's1'
    const w2 = mount(ChatPanel)
    await vi.advanceTimersByTimeAsync(0)
    await flushPromises()
    expect(historyCalls(), '新实例补偿加载恰一次').toBe(2)
    // 新实例响应到场 → 全局闸正常抬起。
    const rid2 = vi.mocked(sendHistoryRequest).mock.calls[1][0] as string
    const handler = vi.mocked(onMessage).mock.calls.at(-1)![0] as (frame: any) => void
    handler({
      type: 'message',
      module: 'chat',
      cmd: 'history',
      data: {
        request_id: rid2,
        session_id: 's1',
        has_more: false,
        oldest_index: 0,
        total_count: 1,
        messages: [{ role: 'user', content: 'm', timestamp: '2026-12-13T00:00:00Z' }],
      },
    })
    await flushPromises()
    expect(chat.historyLoading, '新实例响应后闸抬起').toBe(false)
    w2.unmount()
  })
})
