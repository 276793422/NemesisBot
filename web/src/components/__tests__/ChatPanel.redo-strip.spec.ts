import { describe, it, expect, vi, beforeEach } from 'vitest'
import { setActivePinia, createPinia } from 'pinia'
import { mount, flushPromises } from '@vue/test-utils'

// BUG-20261217-018：sessions.redo 前端零消费——后端 E3 redo 能力完整
//（undo 栈 cap8 LIFO + 冲突预检/force），UI 无按钮/无斜杠/无面板项：
// 用户回退后无法撤销回退，且 rewindActions 首轮守卫移除注释引用的
// 「重做兜底」实际不存在。修复：回退成功（receipt redoable=true）后当前
// 会话亮「撤销回退」条 → 点击调 sessions.redo（冲突臂 confirm+force 与
// rewindToTurnStart 同构）→ 成功 toast + 重同步 + 条收起。
// 本 spec 用后端真实响应形状（rewind.rs/redo 回执）钉住接线链路。

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
}))

/** 捕获槽（vi.hoisted——mock 工厂在 import 期执行，普通顶层 let 会 TDZ）。 */
const h = vi.hoisted(() => ({
  wsHandler: null as ((data: any) => void) | null,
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
import { sendHistoryRequest } from '../../composables/useWebSocket'
import { useSessionStore } from '../../stores/session'
import { useToast } from '../../composables/useToast'

beforeEach(() => {
  setActivePinia(createPinia())
  requestMock.mockReset()
  // 默认全成功空响应；用例内覆写。
  requestMock.mockResolvedValue({})
  h.wsHandler = null
  h.wsStatus.value = 'connected'
})

function prepareSessions() {
  const s = useSessionStore()
  s.sessions = [
    { id: 's1', channel: 'web', startTime: '', lastTime: '', messageCount: 0, firstMessage: 'A', model: '' },
    { id: 's2', channel: 'web', startTime: '', lastTime: '', messageCount: 0, firstMessage: 'B', model: '' },
  ] as any
  s.currentId = 's1'
}

function feedHistory(requestId: string, messages: any[]) {
  h.wsHandler!({
    type: 'message',
    module: 'chat',
    cmd: 'history_response',
    data: { request_id: requestId, messages, has_more: false, oldest_index: 0 },
  })
}

function lastHistoryRequestId(): string {
  const calls = vi.mocked(sendHistoryRequest).mock.calls
  return calls[calls.length - 1][0] as string
}

/** 回退按钮在「⋯」菜单（Teleport to body → 须经 document.body）。 */
async function clickMsgMenuItem(w: any, role: 'user' | 'assistant', itemText: string) {
  const row = w.findAll('.message.' + role).at(-1)
  expect(row, role + ' 消息行应存在').toBeTruthy()
  await row!.find('.msg-menu-trigger').trigger('click')
  await flushPromises()
  const item = Array.from(document.querySelectorAll('.msg-menu-item')).find(b =>
    b.textContent?.includes(itemText),
  )
  expect(item, '「⋯」菜单应含「' + itemText + '」项').toBeTruthy()
  ;(item as HTMLElement).dispatchEvent(new MouseEvent('click', { bubbles: true }))
  await flushPromises()
}

const REWIND_OK = {
  session_key: 's1',
  message_index: 0,
  kept_count: 0,
  removed_count: 2,
  file_restore: 'applied',
  restored_files: { written: [], deleted: [] },
  redoable: true,
  forced: false,
}

const REDO_OK = {
  session_key: 's1',
  kept_count: 0,
  restored_count: 2,
  file_restore: 'applied',
  file_restore_note: null,
  restored_files: { written: ['q1 行', 'a1 行'], deleted: [] },
  forced: false,
}

describe('ChatPanel 撤销回退条（sessions.redo 接线，BUG-20261217-018）', () => {
  it('rewind 成功（redoable=true）→ 条亮起 → 点击调 sessions.redo → toast+条收起', async () => {
    prepareSessions()
    const w = mount(ChatPanel)
    await flushPromises()
    feedHistory(lastHistoryRequestId(), [
      { role: 'user', content: 'q1' },
      { role: 'assistant', content: 'a1' },
    ])
    await flushPromises()

    expect(w.find('.redo-strip').exists(), '初始不亮条').toBe(false)

    requestMock.mockImplementation(async (_mod: string, cmd: string) => {
      if (cmd === 'rewind_to_message') return { ...REWIND_OK }
      if (cmd === 'redo') return { ...REDO_OK }
      return {}
    })

    await clickMsgMenuItem(w, 'user', '撤销此问')
    await flushPromises()

    expect(w.find('.redo-strip').exists(), '回退成功后条应亮起').toBe(true)
    // 回退链的 resync 在飞窗内 rewinding 守卫把按钮 disabled——喂 resync
    // 回包放行（生产里 history_response 即时到达）。
    feedHistory(lastHistoryRequestId(), [])
    await flushPromises()
    expect(w.find('.redo-btn').attributes('disabled')).toBeUndefined()

    await w.find('.redo-btn').trigger('click')
    await flushPromises()

    expect(requestMock).toHaveBeenCalledWith('sessions', 'redo', { session_id: 's1' })
    const toasts = useToast().toasts
    expect(
      toasts.some(t => t.message.includes('恢复 2 条消息')),
      `toast 应显示恢复计数，实际：${toasts.map(t => t.message).join(' | ')}`,
    ).toBe(true)
    expect(w.find('.redo-strip').exists(), '重做成功后条应收起').toBe(false)
    w.unmount()
  })

  it('redo blocked(conflict) → confirm 列 drifted_paths → force 重试成功', async () => {
    prepareSessions()
    const w = mount(ChatPanel)
    await flushPromises()
    feedHistory(lastHistoryRequestId(), [
      { role: 'user', content: 'q1' },
      { role: 'assistant', content: 'a1' },
    ])
    await flushPromises()

    const confirmSpy = vi.spyOn(window, 'confirm').mockReturnValue(true)
    let redoCalls = 0
    requestMock.mockImplementation(async (_mod: string, cmd: string, data: any) => {
      if (cmd === 'redo') {
        redoCalls++
        if (!data?.force) {
          return {
            blocked: true,
            reason: 'conflict',
            session_key: 's1',
            drifted_paths: ['src/lib.rs'],
            note: '回退窗口内外部修改了以上文件，redo 的文件恢复将覆盖这些改动；确认覆盖请带 force 重试',
          }
        }
        return { ...REDO_OK, forced: true }
      }
      if (cmd === 'rewind_to_message') return { ...REWIND_OK }
      return {}
    })

    await clickMsgMenuItem(w, 'user', '撤销此问')
    await flushPromises()
    feedHistory(lastHistoryRequestId(), [])
    await flushPromises()

    await w.find('.redo-btn').trigger('click')
    await flushPromises()

    expect(confirmSpy).toHaveBeenCalled()
    expect(confirmSpy.mock.calls[0][0]).toContain('src/lib.rs')
    expect(redoCalls).toBe(2)
    expect(requestMock).toHaveBeenCalledWith('sessions', 'redo', {
      session_id: 's1',
      force: true,
    })
    const toasts = useToast().toasts
    expect(toasts.some(t => t.message.includes('重做成功'))).toBe(true)
    w.unmount()
  })

  it('切换会话 → 条收起（粘滞不跨会话）', async () => {
    prepareSessions()
    const w = mount(ChatPanel)
    await flushPromises()
    feedHistory(lastHistoryRequestId(), [
      { role: 'user', content: 'q1' },
      { role: 'assistant', content: 'a1' },
    ])
    await flushPromises()

    requestMock.mockImplementation(async (_mod: string, cmd: string) => {
      if (cmd === 'rewind_to_message') return { ...REWIND_OK }
      return {}
    })
    await clickMsgMenuItem(w, 'user', '撤销此问')
    await flushPromises()
    feedHistory(lastHistoryRequestId(), [])
    await flushPromises()
    expect(w.find('.redo-strip').exists()).toBe(true)

    const s = useSessionStore()
    s.currentId = 's2'
    await flushPromises()
    expect(
      w.find('.redo-strip').exists(),
      '会话切换后条应收起（undo 栈按会话隔离，条不得跨会话误导）',
    ).toBe(false)
    w.unmount()
  })
})
