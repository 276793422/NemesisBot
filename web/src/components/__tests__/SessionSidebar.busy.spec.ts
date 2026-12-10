// （2026-12-10 会话列表实时状态显示）会话进行中徽标：busy 会话行渲染
// 呼吸绿点（.busy-dot），空闲行不渲染；与 ⏰ 暂停徽标共存不互斥。
// 数据源 = chat store serverBusyBySid（session_busy SSE 增量 +
// sessions.status 快照重播种，本 spec 直接驱动 store 验证渲染投影）。

import { describe, it, expect, vi, beforeEach } from 'vitest'
import { setActivePinia, createPinia } from 'pinia'
import { mount, flushPromises } from '@vue/test-utils'

vi.mock('vue-router', () => ({
  useRouter: () => ({ push: vi.fn() }),
}))
vi.mock('../../composables/useChatApi', () => ({
  useChatApi: () => ({
    list: (...a: any[]) => listMock(...a),
  }),
}))

import SessionSidebar from '../SessionSidebar.vue'
import { useChatStore } from '../../stores/chat'

const listMock = vi.fn()

beforeEach(() => {
  setActivePinia(createPinia())
  listMock.mockReset()
  localStorage.clear()
})

async function mountWith(sessions: any[]) {
  listMock.mockResolvedValue({ sessions })
  const w = mount(SessionSidebar)
  await flushPromises()
  return w
}

describe('SessionSidebar 会话进行中徽标（serverBusy）', () => {
  it('busy 会话行渲染绿点，空闲行不渲染；翻转跟随', async () => {
    const chat = useChatStore()
    const w = await mountWith([
      { id: 'a', firstMessage: '会话 A' },
      { id: 'b', firstMessage: '会话 B' },
    ])
    expect(w.findAll('.busy-dot')).toHaveLength(0)

    chat.setServerBusy('a', true)
    await flushPromises()
    const dots = w.findAll('.busy-dot')
    expect(dots).toHaveLength(1)
    expect(dots[0].attributes('title')).toBe('会话进行中')

    chat.setServerBusy('a', false)
    await flushPromises()
    expect(w.findAll('.busy-dot')).toHaveLength(0)
    w.unmount()
  })

  it('与 ⏰ 暂停徽标共存（busy 行同时有两个标记）', async () => {
    const chat = useChatStore()
    const future = new Date(Date.now() + 3600_000).toISOString()
    const w = await mountWith([
      { id: 'a', firstMessage: '会话 A', snoozedUntil: future },
    ])
    chat.setServerBusy('a', true)
    await flushPromises()
    expect(w.find('.busy-dot').exists()).toBe(true)
    expect(w.find('.snooze-badge').exists()).toBe(true)
    w.unmount()
  })
})
