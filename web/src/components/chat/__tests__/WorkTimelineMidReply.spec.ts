// message 工具中途回复 · store→组件集成测试（2026-12-07 接线批）。
//
// 与 WorkTimelineSteerFlow.spec.ts 同款纪律：**不手搓 work prop**，按后端
// 真实帧序驱动 chat store 的摄取函数（ingestWorkRoundText /
// ingestWorkToolStart / ingestWorkToolFinish / ingestMidReply——与 gateway
// WorkRecorder 事件同构），再用 store 构建的 pendingWork（真实数据形状）
// 渲染真实组件，数 DOM。
import { describe, it, expect, beforeEach, vi } from 'vitest'
import { setActivePinia, createPinia } from 'pinia'
import { mount } from '@vue/test-utils'

const requestMock = vi.fn()
vi.mock('../../../composables/useWSAPI', async (importOriginal) => {
  const actual = await importOriginal<Record<string, unknown>>()
  return { ...actual, useWSAPI: () => ({ request: requestMock, connected: { value: true } }) }
})
vi.mock('vue-router', () => ({
  useRouter: () => ({ push: vi.fn() }),
}))

import { useChatStore, type WorkTimeline } from '../../../stores/chat'
import WorkTimelineBlock from '../WorkTimelineBlock.vue'

function mountLive(work: WorkTimeline | null) {
  return mount(WorkTimelineBlock, {
    props: { work: work!, live: true, liveThinking: '', steerLiveText: '' },
  })
}

beforeEach(() => {
  setActivePinia(createPinia())
  requestMock.mockReset()
})

describe('message 中途回复 · store 摄取帧序 → 组件渲染（2026-12-07）', () => {
  it('独立回复轮：不被后续工具批次复用、不被输出并入', () => {
    const store = useChatStore()
    store.reset()
    store.ingestWorkRoundText('开始长任务')
    store.ingestWorkToolStart('c1', 'exec', '{"cmd":"build"}')
    store.ingestWorkToolFinish('c1', true, 100, 'ok')
    // mid_reply live 帧到场（ChatPanel 会话过滤后摄取）
    store.ingestMidReply('阶段性结论：构建已通过')
    // 回复后的工具批次：开纯工具轮（不误挂回复轮）
    store.ingestWorkToolStart('c2', 'grep', '{"pattern":"x"}')
    store.ingestWorkToolFinish('c2', true, 50, 'hits')

    const rounds = store.pendingWork!.rounds
    expect(rounds).toHaveLength(3)
    expect(rounds[1].mid_reply).toBe('阶段性结论：构建已通过')
    expect(rounds[1].text).toBe('')
    expect(rounds[1].tools).toHaveLength(0)
    expect(rounds[2].tools).toHaveLength(1)
    expect(rounds[2].mid_reply).toBeUndefined()
  })

  it('组件渲染：绿色段恰 1 条 + 头部 💬 N 徽标', () => {
    const store = useChatStore()
    store.reset()
    store.ingestWorkRoundText('干活中')
    store.ingestMidReply('进度：一半完成')
    const w = mountLive(store.pendingWork)
    // 头部徽标 💬 1
    expect(w.find('.wt-badge.wt-mid-reply').text()).toBe('💬 1')
    // 过程流内回复段恰 1 条（徽标 span 同类名，段查询圈定 wt-body），
    // 内容透传
    const segments = w.findAll('.wt-body .wt-mid-reply')
    expect(segments).toHaveLength(1)
    expect(segments[0].find('.wt-mid-reply-tag').text()).toBe('💬 中途回复')
    expect(segments[0].find('.wt-mid-reply-body').text()).toBe('进度：一半完成')
    w.unmount()
  })

  it('多条中途回复：各归各轮，徽标计数正确', () => {
    const store = useChatStore()
    store.reset()
    store.ingestMidReply('第一条')
    store.ingestWorkToolStart('c1', 'exec', '{}')
    store.ingestWorkToolFinish('c1', true, 10, 'ok')
    store.ingestMidReply('第二条')
    const w = mountLive(store.pendingWork)
    expect(w.find('.wt-badge.wt-mid-reply').text()).toBe('💬 2')
    expect(w.findAll('.wt-body .wt-mid-reply')).toHaveLength(2)
    w.unmount()
  })
})
