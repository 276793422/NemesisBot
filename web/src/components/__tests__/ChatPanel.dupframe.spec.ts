import { describe, it, expect, vi, beforeEach } from 'vitest'
import { setActivePinia, createPinia } from 'pinia'
import { mount, flushPromises } from '@vue/test-utils'

// 九轮复查（2027-01-01）回归钉：isDuplicateRecovery 的 seq 精确化。
// - 同文比对加 seq 否定臂：seq 双方在场且不等 = 环里两条不同的行，必非
//   重复——此前纯文本比对把「连续两条逐字节同文的 assistant 回复」（排队
//   两 turn 转正 / 模型对同文提问输出相同短答）的第二条误吃：视图丢行，
//   且游标已推进到该帧 seq（L2 块先行），增量补拉恒跳过，此行直到全量
//   reload 才能回来。
// - 三类守卫形态语义不变：乐观回显盖章（seq 缺席）/ watchdog replace
//   恢复行去重（恢复行不透传 seq）/ 同 seq 重复推送去重。

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
}))

/** 捕获槽（vi.hoisted——mock 工厂在 import 期执行，普通顶层 let 会 TDZ）。 */
const h = vi.hoisted(() => ({
  wsHandler: null as ((data: any) => void) | null,
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  wsStatus: null as any,
}))

vi.mock('../../composables/useWebSocket', async () => {
  const { ref } = await import('vue')
  h.wsStatus = ref<'connected' | 'disconnected'>('connected')
  return {
    connect: vi.fn(),
    send: vi.fn(() => true),
    sendHistoryRequest: vi.fn(),
    onMessage: vi.fn((fn: (data: any) => void) => { h.wsHandler = fn }),
    addMessageHandler: vi.fn(),
    removeMessageHandler: vi.fn(),
    wsStatus: h.wsStatus,
  }
})

import ChatPanel from '../ChatPanel.vue'
import { useChatStore } from '../../stores/chat'
import { useSessionStore } from '../../stores/session'

function receive(data: any) {
  h.wsHandler!({
    type: 'message',
    module: 'chat',
    cmd: 'receive',
    data: { session_id: 's1', timestamp: new Date().toISOString(), ...data },
  })
}

beforeEach(() => {
  setActivePinia(createPinia())
  useSessionStore().currentId = 's1'
  requestMock.mockReset()
  requestMock.mockImplementation((_mod: string, _cmd: string) => Promise.resolve({}))
  h.wsHandler = null
  h.wsStatus.value = 'connected'
})

describe('receive 帧同文去重的 seq 精确化（九轮复查）', () => {
  it('连续同文 assistant 帧（无 user 行隔离，不同 seq）→ 两条都进视图', async () => {
    const w = await mount(ChatPanel)
    await flushPromises()
    const chat = useChatStore()
    // 真实触发形态：message 工具中途回复（mid_reply，role=assistant 占行）
    // 连续两条逐字节同文（「仍在执行中」类进度播报）——中间没有 user 行
    // 隔离，同文比对直接命中。修复前第二条被误吃：视图丢行，且游标已
    // 推进到该帧 seq（L2 块先行），增量补拉恒跳过——丢行直到全量 reload。
    receive({ role: 'user', content: '跑长任务', seq: 8 })
    receive({ role: 'assistant', content: '还在跑，第 2 步进行中。', seq: 9, note_kind: 'mid_reply' })
    receive({ role: 'assistant', content: '还在跑，第 2 步进行中。', seq: 10, note_kind: 'mid_reply' })
    await flushPromises()
    const msgs = chat.messages
    expect(msgs).toHaveLength(3)
    expect(msgs.filter(m => m.role === 'assistant').map(m => m.seq)).toEqual([9, 10])
    w.unmount()
  })

  it('守卫：乐观回显行 + 同文回声帧 → 仍去重 + 盖章（2026-11-16 修复③语义不变）', async () => {
    const w = await mount(ChatPanel)
    await flushPromises()
    const chat = useChatStore()
    // 发送链乐观回显（无 seq）先入视图；回声帧带环 seq 到达。
    chat.addMessage({
      role: 'user',
      content: '帮我跑测试',
      timestamp: new Date().toISOString(),
      optimistic: true,
    })
    receive({ role: 'user', content: '帮我跑测试', seq: 5 })
    await flushPromises()
    const msgs = chat.messages
    expect(msgs).toHaveLength(1)
    expect(msgs[0].seq).toBe(5)
    expect(msgs[0].optimistic).toBe(true)
    w.unmount()
  })

  it('守卫：watchdog 恢复行（无 seq）+ 同文迟到 live 帧 → 仍去重 + 盖章', async () => {
    const w = await mount(ChatPanel)
    await flushPromises()
    const chat = useChatStore()
    // watchdog replaceMessages 恢复形态：映射不透传 seq，恢复行无 seq。
    chat.replaceMessages([
      { role: 'user', content: '继续', timestamp: '2027-01-01T00:00:00Z' },
      { role: 'assistant', content: '好的，已继续。', timestamp: '2027-01-01T00:00:01Z' },
    ])
    receive({ role: 'assistant', content: '好的，已继续。', seq: 10 })
    await flushPromises()
    const msgs = chat.messages
    expect(msgs).toHaveLength(2)
    expect(msgs[1].seq).toBe(10)
    w.unmount()
  })

  it('守卫：已物化行 + 同文同 seq 重复推送 → 仍去重', async () => {
    const w = await mount(ChatPanel)
    await flushPromises()
    const chat = useChatStore()
    receive({ role: 'assistant', content: '回答甲', seq: 7 })
    receive({ role: 'assistant', content: '回答甲', seq: 7 })
    await flushPromises()
    expect(chat.messages).toHaveLength(1)
    w.unmount()
  })
})
