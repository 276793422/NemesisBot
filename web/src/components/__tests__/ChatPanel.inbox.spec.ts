import { describe, it, expect, vi, beforeEach } from 'vitest'
import { setActivePinia, createPinia } from 'pinia'
import { mount, flushPromises } from '@vue/test-utils'
import { nextTick } from 'vue'

// U7 inbox visibility (G1): ChatPanel 的排队 chip、steer hint、`!` 插队
// 按钮与 busy 发送解锁 —— 按后端 inbox_status 的 mode 驱动渲染。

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
    // H2 把 TodoPanel 挂进 ChatPanel（addMessageHandler 的消费方）——mock
    // 缺该导出会让所有用例 setup 即炸（2026-09-05 补）。
    addMessageHandler: vi.fn(),
    removeMessageHandler: vi.fn(),
    wsStatus: ref('connected'),
  }
})

import { send, wsStatus } from '../../composables/useWebSocket'
import type { InboxStatusData } from '../../composables/useInboxStatus'
import ChatPanel from '../ChatPanel.vue'
import { useChatStore } from '../../stores/chat'
import { useSessionStore } from '../../stores/session'

function status(over: Partial<InboxStatusData>): InboxStatusData {
  return {
    available: true,
    session_key: 'agent:main:session:s1',
    next_turn: 0,
    next_step: 0,
    capacity: 8,
    busy: false,
    mode: 'reject',
    ...over,
  }
}

async function mountPanel() {
  // D-3（2026-09-23 busy 按会话隔离）：`chat.streaming` 现在是「当前选中
  // 会话」的投影——先锚一个当前会话（与 status() 的 session_key 同域），
  // 测试的 streaming 写入才有落点；生产里默认聊天页 busy 必然有选中会话。
  useSessionStore().currentId = 's1'
  const wrapper = mount(ChatPanel)
  await flushPromises()
  return wrapper
}

beforeEach(() => {
  setActivePinia(createPinia())
  requestMock.mockReset()
  vi.mocked(send).mockReset()
  wsStatus.value = 'connected'
})

describe('ChatPanel U7 可见性', () => {
  it('steer 模式：工具栏出现「插队」按钮，点击给输入加 ⚡ 标记', async () => {
    requestMock.mockResolvedValue(status({ mode: 'steer' }))
    const wrapper = await mountPanel()
    const chat = useChatStore()

    const btn = wrapper.find('.steer-btn')
    expect(btn.exists()).toBe(true)

    chat.input = '别删那行'
    await btn.trigger('click')
    expect(chat.input).toBe('⚡ 别删那行')
    // 已有标记时不重复加（⚡ 与隐藏别名 `!` 都算已带）
    await btn.trigger('click')
    expect(chat.input).toBe('⚡ 别删那行')
    chat.input = '! 手写别名'
    await btn.trigger('click')
    expect(chat.input).toBe('! 手写别名')
    wrapper.unmount()
  })

  it('steer 模式：busy 中输入 ⚡/! 开头 → steer hint 出现', async () => {
    requestMock.mockResolvedValue(status({ mode: 'steer', busy: true }))
    const wrapper = await mountPanel()
    const chat = useChatStore()

    chat.input = '看看进度'
    await nextTick()
    expect(wrapper.find('.steer-hint').exists()).toBe(false)

    chat.input = '⚡ 停一下，别删'
    await nextTick()
    expect(wrapper.find('.steer-hint').exists()).toBe(true)
    expect(wrapper.find('.steer-hint').text()).toContain('插队')

    // `!` 隐藏别名同样点亮 hint
    chat.input = '! 停一下，别删'
    await nextTick()
    expect(wrapper.find('.steer-hint').exists()).toBe(true)
    wrapper.unmount()
  })

  it('steer 模式：busy 中可继续发送（textarea 不禁用、发送按钮在、点按走 send）', async () => {
    requestMock.mockResolvedValue(status({ mode: 'steer', busy: true }))
    const wrapper = await mountPanel()
    const chat = useChatStore()
    chat.streaming = true
    await nextTick()

    const textarea = wrapper.find('textarea')
    expect(textarea.attributes('disabled')).toBeUndefined()

    const sendBtn = wrapper.findAll('button').find(b => b.text() === '发送')
    expect(sendBtn).toBeDefined()

    chat.input = '插队消息'
    await nextTick() // 让 :disabled 绑定刷新，否则 jsdom 对 disabled 按钮不派发 click
    await sendBtn!.trigger('click')
    await flushPromises()
    expect(vi.mocked(send)).toHaveBeenCalledTimes(1)
    // busy 时【立即】按字面语义升级 steer——发送侧自动补 `⚡ ` 标记
    // （后端 admission 只认带标记的插队；空闲发送后端剥标记，补前缀
    // 无害）。旧断言停在补标记前的裸文本契约。
    expect(vi.mocked(send).mock.calls[0][0]).toBe('⚡ 插队消息')
    wrapper.unmount()
  })

  it('busy 中有排队消息 → chip 显示条数与插队数；满员追加「队列已满」', async () => {
    requestMock.mockResolvedValue(status({ mode: 'steer', busy: true, next_turn: 2, next_step: 1 }))
    const wrapper = await mountPanel()
    const chat = useChatStore()

    chat.streaming = true
    await flushPromises()
    const chip = wrapper.find('.queue-chip')
    expect(chip.exists()).toBe(true)
    expect(chip.text()).toContain('已排队 3 条')
    expect(chip.text()).toContain('插队 1')
    expect(chip.classes()).not.toContain('full')

    // 满员：换快照后经 streaming=false→true 的 watch（stopPolling+syncInboxMode）重新拉取
    requestMock.mockResolvedValue(status({ mode: 'steer', busy: true, next_turn: 8, capacity: 8 }))
    chat.streaming = false
    await flushPromises()
    chat.streaming = true
    await flushPromises()
    expect(wrapper.find('.queue-chip').classes()).toContain('full')
    expect(wrapper.find('.queue-chip').text()).toContain('队列已满')
    wrapper.unmount()
  })

  it('reject 模式：无插队按钮；busy 中 textarea 禁用且发送按钮消失', async () => {
    requestMock.mockResolvedValue(status({ mode: 'reject' }))
    const wrapper = await mountPanel()
    const chat = useChatStore()

    expect(wrapper.find('.steer-btn').exists()).toBe(false)

    chat.streaming = true
    await nextTick()
    expect(wrapper.find('textarea').attributes('disabled')).toBeDefined()
    expect(wrapper.findAll('button').find(b => b.text() === '发送')).toBeUndefined()
    wrapper.unmount()
  })

  it('reject 模式：空态不显示 chip，不显示 steer hint', async () => {
    requestMock.mockResolvedValue(status({ mode: 'reject', busy: false }))
    const wrapper = await mountPanel()
    const chat = useChatStore()
    chat.input = '!abc'
    chat.streaming = true
    await nextTick()
    expect(wrapper.find('.queue-chip').exists()).toBe(false)
    expect(wrapper.find('.steer-hint').exists()).toBe(false)
    wrapper.unmount()
  })

  // -------------------------------------------------------------------------
  // 2026-11-03 BUG ① 回归锁（两则）：mode 兜底翻转 steer + busy 轮询自愈。
  // 旧死锁链：默认 mode=reject + 快照缺席兜底 reject → busy 发送闸/轮询
  // 启动闸/输入框禁用全锁死，而轮询恰被自己的启动闸锁住无法自愈。
  // -------------------------------------------------------------------------

  it('快照缺席/刷新失败 → busy 输入不锁死（mode 兜底 steer 回归锁）', async () => {
    // inbox_status 刷新失败（后端短暂不可用/旧网关无命令），其余请求空响应。
    requestMock.mockImplementation(async (module: string, cmd: string) => {
      if (module === 'agent' && cmd === 'inbox_status') throw new Error('refresh failed')
      return {}
    })
    const wrapper = await mountPanel()
    const chat = useChatStore()
    chat.streaming = true
    await nextTick()

    // 无可用快照 → 兜底 steer（开放态，宁可放行让后端裁决）：textarea
    // 不禁用、发送按钮在场（旧兜底 reject：禁用 + 按钮消失）。
    expect(wrapper.find('textarea').attributes('disabled')).toBeUndefined()
    const sendBtn = wrapper.findAll('button').find(b => b.text() === '发送')
    expect(sendBtn).toBeDefined()

    // 发送链路真实放行（旧兜底 reject 下 sendMessage 在 busy 闸直接 return）。
    chat.input = '刷新失败期间也要能发'
    await nextTick() // 让 :disabled 绑定刷新，否则 jsdom 对 disabled 按钮不派发 click
    await sendBtn!.trigger('click')
    await flushPromises()
    expect(vi.mocked(send)).toHaveBeenCalledTimes(1)
    wrapper.unmount()
  })

  it('busy 开始 → 无条件启动 inbox 轮询（快照失败后的自愈通道）', async () => {
    requestMock.mockResolvedValue(status({ mode: 'steer', busy: true }))
    const wrapper = await mountPanel()
    const chat = useChatStore()

    const inboxCalls = () =>
      requestMock.mock.calls.filter(([m, c]) => m === 'agent' && c === 'inbox_status').length
    const before = inboxCalls()
    expect(before, 'mount 时 syncInboxMode 已拉过一次快照').toBeGreaterThan(0)

    // streaming 翻 true → watch(streaming) start 分支无条件 startPolling →
    // startPolling 内部立即 refresh。旧 gated 形态下快照失败时
    // queueEnabled=false，这条通道不存在——刷新失败后快照永不恢复。
    chat.streaming = true
    await flushPromises()
    expect(inboxCalls()).toBeGreaterThan(before)
    wrapper.unmount()
  })
})
