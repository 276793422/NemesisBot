import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { mount, flushPromises } from '@vue/test-utils'
import { ref } from 'vue'

// BUG-20261213-026 回归锁：无密码工作流聊天在 WS 连接被拒或超时时，
// phase 退回 resolving 必须把错误写入 resolveError，不能让界面永久停在
// 「正在解析工作流...」；超时放弃后必须 disconnect 停掉在途重连。

const wsStatus = ref<'disconnected' | 'connecting' | 'connected'>('disconnected')
const connectMock = vi.fn()
const disconnectMock = vi.fn()

vi.mock('../../composables/useWebSocket', () => ({
  useWebSocket: () => ({
    connect: connectMock,
    disconnect: disconnectMock,
    status: wsStatus,
  }),
}))

vi.mock('../../components/ChatPanel.vue', () => ({
  default: { name: 'ChatPanel', template: '<div class="chat-panel-stub" />' },
}))

import WorkflowChatStandalone from '../WorkflowChatStandalone.vue'

describe('WorkflowChatStandalone 连接失败与超时状态面（BUG-20261213-026）', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    wsStatus.value = 'disconnected'
    connectMock.mockReset()
    disconnectMock.mockReset()
  })

  afterEach(() => {
    vi.useRealTimers()
    vi.unstubAllGlobals()
  })

  function mockInfoResponse(needsPassword: boolean) {
    vi.stubGlobal(
      'fetch',
      vi.fn().mockResolvedValue({
        ok: true,
        status: 200,
        json: async () => ({
          found: true,
          chat_eligible: true,
          workflow_name: '测试工作流',
          description: '',
          needs_password: needsPassword,
        }),
      }),
    )
  }

  it('无密码工作流 WS 被拒 → 页面必须呈现拒绝错误而非滞留「正在解析工作流...」', async () => {
    mockInfoResponse(false)
    connectMock.mockImplementation(() => {
      wsStatus.value = 'connecting'
      setTimeout(() => {
        wsStatus.value = 'disconnected'
      }, 50)
    })

    const w = mount(WorkflowChatStandalone, { props: { index: 'abcd1234' } })
    await flushPromises()
    await vi.advanceTimersByTimeAsync(200)
    await flushPromises()

    expect(w.text()).toContain('连接被拒绝')
    expect(w.text()).not.toContain('正在解析工作流')
    w.unmount()
  })

  it('无密码工作流 WS 超时 → 呈现「连接超时」并调用 disconnect 清理在途连接', async () => {
    mockInfoResponse(false)
    connectMock.mockImplementation(() => {
      wsStatus.value = 'connecting'
    })

    const w = mount(WorkflowChatStandalone, { props: { index: 'abcd1234' } })
    await flushPromises()
    const callsBeforeTimeout = disconnectMock.mock.calls.length
    await vi.advanceTimersByTimeAsync(4500)
    await flushPromises()

    expect(w.text()).toContain('连接超时')
    expect(w.text()).not.toContain('正在解析工作流')
    expect(disconnectMock.mock.calls.length).toBeGreaterThan(callsBeforeTimeout)
    w.unmount()
  })

  it('有密码工作流验证通过后 WS 被拒 → 回落密码表单并展示错误', async () => {
    const fetchMock = vi
      .fn()
      .mockResolvedValueOnce({
        ok: true,
        status: 200,
        json: async () => ({
          found: true,
          chat_eligible: true,
          workflow_name: '私密工作流',
          description: '',
          needs_password: true,
        }),
      })
      .mockResolvedValueOnce({
        ok: true,
        status: 200,
        json: async () => ({ verified: true, workflow_name: '私密工作流' }),
      })
    vi.stubGlobal('fetch', fetchMock)
    connectMock.mockImplementation(() => {
      wsStatus.value = 'connecting'
      setTimeout(() => {
        wsStatus.value = 'disconnected'
      }, 50)
    })

    const w = mount(WorkflowChatStandalone, { props: { index: 'abcd1234' } })
    await flushPromises()
    await w.find('input[type="password"]').setValue('secret')
    await w.find('button').trigger('click')
    await flushPromises()
    await vi.advanceTimersByTimeAsync(200)
    await flushPromises()

    expect(w.find('.auth-error').text()).toContain('连接被拒绝')
    w.unmount()
  })
})
