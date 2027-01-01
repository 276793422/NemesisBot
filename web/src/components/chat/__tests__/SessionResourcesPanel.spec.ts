import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { setActivePinia, createPinia } from 'pinia'
import { mount, flushPromises } from '@vue/test-utils'
import { ref } from 'vue'

// SessionResourcesPanel（2026-11-17 会话资源盘点看板 B3 前端主体）：
// - 渲染分区：identity 头部 / 执行态大卡 / 在途区（只展示）/ 资源卡流 /
//   空徽标流 / Unavailable ⚠ 行 / CTA 矩阵；
// - B4 活态：WS tool_event 帧会话过滤 → debounce 重拉；SSE approval/
//   question 四事件 session_key 匹配 → 重拉；revision 乱序丢弃；
// - 会话切换清态（旧回包丢弃）；
// - durable_loops 空态内联表单（loops.create 初始排程入参透传）；
// - session_allow 卡内开关。
//
// 红线回归钉：在途区只展示清单，绝不渲染审批交互按钮（审批走既有弹窗
// 链路——面板里出现「批准/拒绝」按钮 = 红线破）。

// vi.mock 工厂被提升到 import 之前执行——工厂内引用的句柄必须走
// vi.hoisted（直接 const 声明会 TDZ ReferenceError）。
const { requestMock, pushMock, setAllowMock, sseHandlers, toastMocks } = vi.hoisted(() => ({
  requestMock: vi.fn(),
  pushMock: vi.fn(),
  setAllowMock: vi.fn(),
  sseHandlers: {} as Record<string, ((d: any) => void)[]>,
  toastMocks: { success: vi.fn(), error: vi.fn(), info: vi.fn(), warn: vi.fn() },
}))

vi.mock('../../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
}))

// 头部路径行（2026-11-25）成功/失败 toast 断言用；既有用例不断言 toast，
// mock 不影响其行为。
vi.mock('../../../composables/useToast', () => ({
  useToast: () => ({
    toasts: [],
    info: toastMocks.info,
    success: toastMocks.success,
    warn: toastMocks.warn,
    error: toastMocks.error,
    remove: vi.fn(),
  }),
}))

vi.mock('../../../composables/useWebSocket', async () => {
  const vue = await import('vue')
  return {
    connect: vi.fn(),
    send: vi.fn(() => true),
    sendHistoryRequest: vi.fn(),
    onMessage: vi.fn(),
    addMessageHandler: vi.fn(),
    removeMessageHandler: vi.fn(),
    wsStatus: vue.ref('connected'),
  }
})

vi.mock('../../../composables/useSSE', () => ({
  on: (type: string, h: (d: any) => void) => {
    ;(sseHandlers[type] ??= []).push(h)
  },
  off: (type: string, h?: (d: any) => void) => {
    if (!h) { delete sseHandlers[type]; return }
    sseHandlers[type] = (sseHandlers[type] ?? []).filter(x => x !== h)
  },
}))

vi.mock('vue-router', () => ({
  useRouter: () => ({ push: pushMock }),
}))

// 九键全迁（2026-11-19）后面板新增消费 allowAllBySession/sessionAllowAvailable
//（会话工具行「全部放行」键的激活态）——mock 必须补齐两个 ref，缺键 =
// sessionAllowActive computed 解引用 undefined 崩渲染。
vi.mock('../../../composables/useSessionAllowAll', async () => {
  const { ref } = await import('vue')
  return {
    useSessionAllowAll: () => ({
      allowAllBySession: ref<Record<string, unknown>>({}),
      sessionAllowAvailable: ref(true),
      setSessionAllow: setAllowMock,
      refreshSessionAllow: vi.fn(),
    }),
  }
})

import { addMessageHandler, wsStatus } from '../../../composables/useWebSocket'
import { useChatStore } from '../../../stores/chat'
import { useSessionStore } from '../../../stores/session'
import SessionResourcesPanel from '../SessionResourcesPanel.vue'
import ProjectCreateModal from '../../ProjectCreateModal.vue'

function wsHandler(): (frame: any) => void {
  const calls = vi.mocked(addMessageHandler).mock.calls
  expect(calls.length, 'addMessageHandler must have been called on mount').toBeGreaterThan(0)
  return calls[calls.length - 1][0] as (frame: any) => void
}

/** 全 16 类目形状的一次响应（按测试需要微调）。 */
function resourcesPayload(revision: number): any {
  return {
    session_id: 's1',
    session_key: 'agent:main:session:s1',
    revision,
    categories: {
      execution: { label: '执行态', order: 0, transient: true, status: 'ok', total: 2, summary: { running: true, turn: { turn_started_ms: Date.now() - 125_000, current_tool: { name: 'exec', started_ms: 2 } }, steer_pending: 1, followup_pending: 0 } },
      approvals_pending: { label: '待审批', order: 10, transient: true, status: 'ok', total: 1, summary: { rows: [{ session_key: 'agent:main:session:s1', pattern: 'git push *' }], omitted: 0 } },
      questions_pending: { label: '待提问', order: 20, transient: true, status: 'empty', total: 0 },
      hooks_session: { label: '会话钩子', order: 30, transient: false, status: 'empty', total: 0 },
      hooks_global: { label: '全局钩子', order: 40, transient: false, status: 'empty', total: 0 },
      cron: { label: '定时任务', order: 50, transient: false, status: 'empty', total: 0 },
      background: { label: '后台进程', order: 60, transient: false, status: 'empty', total: 0 },
      subagents: { label: '子代理', order: 70, transient: false, status: 'empty', total: 0 },
      durable_loops: { label: '常驻目标', order: 80, transient: false, status: 'ok', total: 0, summary: { loops: [], omitted: 0, active: 0 } },
      todos: { label: 'Todo', order: 90, transient: false, status: 'empty', total: 0 },
      file_changes: { label: '文件变更', order: 100, transient: false, status: 'ok', total: 2, summary: { rows: [{ path: 'a.rs', kind: 'write' }, { path: 'b.rs', kind: 'edit' }], omitted: 0 } },
      checkpoint: { label: '检查点', order: 110, transient: false, status: 'empty', total: 0 },
      context: { label: '上下文', order: 120, transient: false, status: 'unavailable', reason: '上下文快照不可用' },
      usage: { label: '用量', order: 130, transient: false, status: 'ok', total: 1, summary: { requests: 3, input_tokens: 100, output_tokens: 50, total_cost_usd: 0.02 } },
      session_allow: { label: '全部放行', order: 140, transient: false, status: 'ok', total: 1, summary: { enabled: true, since: null, auto_approved: 3 } },
      identity: { label: '会话信息', order: 200, transient: false, status: 'ok', total: 1, summary: { title: '修 bug 会话', project_path: 'C:/proj/a', home: 'C:/ws/agents/chat/h1', home_exists: true } },
    },
  }
}

async function mountPanel(
  sessionId: string | null,
  payload = resourcesPayload(1),
  /** 额外命令处理（先于默认臂；返回 undefined = 落默认臂）——知识库等
   *  新增 WSAPI 面（knowledge.*）用，避免覆盖 mountPanel 的默认 mock。 */
  extra?: (mod: string, cmd: string, data?: any) => any,
) {
  requestMock.mockImplementation(async (mod: string, cmd: string, data?: any) => {
    if (extra) {
      const r = await extra(mod, cmd, data)
      if (r !== undefined) return r
    }
    if (mod === 'session' && cmd === 'resources') return payload
    if (mod === 'system' && cmd === 'status') return { workspace: 'C:/ws' }
    return {}
  })
  const wrapper = mount(SessionResourcesPanel, { props: { sessionId } })
  await flushPromises()
  return wrapper
}

beforeEach(() => {
  setActivePinia(createPinia())
  requestMock.mockReset()
  pushMock.mockReset()
  setAllowMock.mockReset().mockResolvedValue(undefined)
  toastMocks.success.mockReset()
  toastMocks.error.mockReset()
  toastMocks.info.mockReset()
  toastMocks.warn.mockReset()
  for (const k of Object.keys(sseHandlers)) delete sseHandlers[k]
})

afterEach(() => {
  vi.useRealTimers()
})

describe('渲染分区', () => {
  it('identity 头部：标题 + 项目 + 会话目录（identity.summary.home，非 system.status 全局 workspace）', async () => {
    const w = await mountPanel('s1')
    expect(w.find('.srp-title').text()).toBe('修 bug 会话')
    expect(w.text()).toContain('C:/proj/a')
    // 目录行 = 会话自身 home（identity summary.home）；system.status 的
    // 全局 workspace 不再驱动该行（home 路径含 C:/ws 前缀，负向断言用
    // 行作用域：旧行为下该行只会是 'C:/ws'，不含 agents 段）。
    expect(w.text()).toContain('C:/ws/agents/chat/h1')
    const homeRow = w.find('[data-test="srp-open-session-home"]')
    expect(homeRow.exists()).toBe(true)
    expect(homeRow.text()).toContain('agents/chat/h1')
    // fetchWorkdir 仍在（知识库 code_root 下拉候选消费），但不再驱动头部行。
    expect(requestMock).toHaveBeenCalledWith('system', 'status')
    w.unmount()
  })

  it('会话未绑定 home（旧版平面会话）→ 置灰自解释提示行', async () => {
    const p = resourcesPayload(1)
    delete p.categories.identity.summary.home
    delete p.categories.identity.summary.home_exists
    const w = await mountPanel('s1', p)
    // 旧形态提示行：不可点（无目录可开）、带解释 title，替代静默隐藏。
    const flatRow = w.find('[data-test="srp-session-home-flat"]')
    expect(flatRow.exists()).toBe(true)
    expect(flatRow.text()).toContain('旧形态会话')
    expect(flatRow.attributes('title')).toContain('没有独立的会话目录')
    expect(flatRow.classes()).toContain('srp-sub-dim')
    // 可点目录行不存在；项目行不受影响。
    expect(w.find('[data-test="srp-open-session-home"]').exists()).toBe(false)
    expect(w.text()).toContain('C:/proj/a')
    w.unmount()
  })

  it('identity Empty（meta 全缺）→ 目录行与提示行都不显示', async () => {
    const p = resourcesPayload(1)
    p.categories.identity = { label: '会话信息', order: 200, transient: false, status: 'empty', total: 0 }
    const w = await mountPanel('s1', p)
    expect(w.find('[data-test="srp-open-session-home"]').exists()).toBe(false)
    expect(w.find('[data-test="srp-session-home-flat"]').exists()).toBe(false)
    w.unmount()
  })

  it('home 尚未物化（home_exists=false）→ title 注记，不拦点击', async () => {
    const p = resourcesPayload(1)
    p.categories.identity.summary.home_exists = false
    const w = await mountPanel('s1', p)
    const title = w.find('[data-test="srp-open-session-home"]').attributes('title')
    expect(title).toContain('尚未生成')
    await w.find('[data-test="srp-open-session-home"]').trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.find((c: any[]) => c[0] === 'fs' && c[1] === 'open')
    expect(call).toEqual(['fs', 'open', { path: 'C:/ws/agents/chat/h1' }])
    w.unmount()
  })

  it('#7 面板级 ✕ 住 header 行（与 ＋项目 同排），会话工具卡头无 ✕', async () => {
    const w = await mountPanel('s1')
    // ✕ 是面板级动作：必须在 .srp-header 内、与 ＋项目 同排。
    const header = w.find('.srp-header')
    expect(header.exists()).toBe(true)
    const closeInHeader = header.findAll('.srp-tools-close')
    expect(closeInHeader.length, 'header 行必须恰好一个 ✕').toBe(1)
    expect(header.text()).toContain('＋项目')
    // 卡头（.srp-card-head）不再是关闭按钮宿主。
    const closeInCards = w.findAll('.srp-card-head .srp-tools-close')
    expect(closeInCards.length, '业务卡头不得再有面板级 ✕').toBe(0)
    closeInHeader[0].trigger('click')
    await flushPromises()
    expect(w.emitted('close')).toHaveLength(1)
    w.unmount()
  })

  it('执行态大卡：running 点 + 当前工具名 + 插队徽标 + ⏱ 计时徽标', async () => {
    const w = await mountPanel('s1')
    expect(w.find('.srp-exec').exists()).toBe(true)
    expect(w.find('.srp-dot').classes()).toContain('running')
    expect(w.text()).toContain('执行中：exec')
    expect(w.text()).toContain('插队 1')
    // ⏱ 计时徽标（2026-11-24）：锚 turn_started_ms = now-125s → 2m05s。
    const elapsed = w.find('.srp-exec-elapsed')
    expect(elapsed.exists()).toBe(true)
    expect(elapsed.text()).toContain('2m05s')
    w.unmount()
  })

  it('执行态 ⏱ 计时：随时间走表；空闲/turn 缺失诚实不渲染', async () => {
    vi.useFakeTimers()
    const w = await mountPanel('s1')
    expect(w.find('.srp-exec-elapsed').text()).toContain('2m05s')
    await vi.advanceTimersByTimeAsync(60_000)
    expect(w.find('.srp-exec-elapsed').text()).toContain('3m05s')
    w.unmount()

    // 空闲（running=false，无 turn 数据）：无计时徽标。
    const idle = resourcesPayload(2)
    idle.categories.execution.summary = { running: false, steer_pending: 1, followup_pending: 0 }
    const w2 = await mountPanel('s1', idle)
    expect(w2.find('.srp-exec-elapsed').exists()).toBe(false)
    expect(w2.text()).toContain('空闲')
    w2.unmount()

    // turn_started_ms 缺失/非法（后端时钟异常锚 0 等）：诚实不渲染，不显示荒唐值。
    const bad = resourcesPayload(3)
    bad.categories.execution.summary = { running: true, turn: { turn_started_ms: 0 }, steer_pending: 0, followup_pending: 0 }
    const w3 = await mountPanel('s1', bad)
    expect(w3.find('.srp-exec-elapsed').exists()).toBe(false)
    w3.unmount()
  })

  it('在途区：待审批行渲染，红线——面板内无审批交互按钮', async () => {
    const w = await mountPanel('s1')
    expect(w.find('.srp-pending').exists()).toBe(true)
    expect(w.text()).toContain('git push *')
    // 红线：审批交互走既有弹窗链路，面板内绝不出现批准/拒绝按钮。
    const btnTexts = w.findAll('button').map(b => b.text())
    expect(btnTexts.some(t => t.includes('批准') || t.includes('拒绝'))).toBe(false)
    w.unmount()
  })

  it('资源卡流按 order 排 + file_changes/usage/session_allow 内容渲染', async () => {
    const w = await mountPanel('s1')
    // 卡流 = 排除会话工具卡 / 执行态大卡 / 在途区 / CTA 空态小卡后的正文卡。
    const cards = w.findAll('.srp-card').filter(c =>
      !c.classes().includes('srp-tools')
      && !c.classes().includes('srp-exec')
      && !c.classes().includes('srp-pending')
      && !c.text().includes('前往'))
    const titles = cards.map(c => c.find('.srp-card-title').text())
    // ok 类目 order：durable_loops(80) < file_changes(100) < usage(130) < session_allow(140)
    // 知识库伪卡：本夹具无检查点卡 → 尾部兜底（有检查点时紧随其后，见下方位置锁定测试）。
    expect(titles).toEqual(['常驻目标', '文件变更', '用量', '全部放行', '知识库'])
    expect(w.text()).toContain('a.rs')
    expect(w.text()).toContain('$0.0200')
    const cb = w.find('.srp-switch-row input[type="checkbox"]')
    expect((cb.element as HTMLInputElement).checked).toBe(true)
    w.unmount()
  })

  it('空徽标流（cron/hooks_global 走 CTA 空态卡，不进徽标）+ Unavailable ⚠', async () => {
    const w = await mountPanel('s1')
    // empty 且非 CTA 类目：questions/hooks_session/background/subagents/todos/checkpoint = 6
    expect(w.find('.srp-empty-row').text()).toContain('无资源 6 项')
    // CTA 空态卡两张（cron / hooks_global）。
    const ctaCards = w.findAll('.srp-card').filter(c => c.text().includes('前往'))
    expect(ctaCards.length).toBe(2)
    w.find('.srp-empty-row').trigger('click')
    await flushPromises()
    expect(w.findAll('.srp-empty-detail .srp-chip').length).toBe(6)
    // Unavailable ⚠ 行：reason 诚实透传。
    expect(w.find('.srp-unavail').text()).toContain('上下文快照不可用')
    w.unmount()
  })

  it('未装配诚实错误：request reject → 错误行渲染', async () => {
    requestMock.mockRejectedValue('资源盘点未装配（本网关形态未启用）')
    const w = mount(SessionResourcesPanel, { props: { sessionId: 's1' } })
    await flushPromises()
    expect(w.find('.srp-error').text()).toContain('资源盘点未装配')
    w.unmount()
  })

  // 明细行（2026-11-19「只有个数不知道是啥」补齐）：事件·类型 + 内容
  // 预览，长内容头截断，悬浮 title 带 matcher/timeout。
  it('hooks_session 明细行：事件·类型 + 内容（prompt/command 两形态 + 头截断）', async () => {
    const p = resourcesPayload(1)
    p.categories.hooks_session = {
      label: '会话钩子', order: 30, transient: false, status: 'ok', total: 2,
      summary: {
        count: 2,
        rows: [
          { event: 'Stop', kind: 'prompt', content: '现在几点了', matcher: '', timeout: null },
          { event: 'PreToolUse', kind: 'command', content: 'echo ' + 'x'.repeat(60), matcher: 'Bash', timeout: 30 },
        ],
      },
    }
    const w = await mountPanel('s1', p)
    expect(w.text()).toContain('本会话钩子 2 个')
    expect(w.text()).toContain('Stop·提示词')
    expect(w.text()).toContain('现在几点了')
    expect(w.text()).toContain('PreToolUse·命令')
    // 60 字符命令被头截到 48 + 省略号（全文在 title 悬浮可见）。
    const truncated = w.findAll('.srp-row').map(r => r.text()).join('\n')
    expect(truncated).toContain('…')
    const longRow = w.findAll('.srp-row').find(r => r.text().includes('PreToolUse'))
    const title = longRow?.find('span[title]')?.attributes('title')
    expect(title).toContain('matcher=Bash')
    expect(title).toContain('timeout=30s')
    w.unmount()
  })

  // 回归锁（2026-11-17 自查修复）：session_allow 是状态开关不是资源清单
  // ——empty（未开启=常态）也必须渲染开关卡，只 ok 可见 = 面板上没有
  // 开启入口（死锁）；且不进「无资源」徽标流。
  it('session_allow empty 态仍渲染开关（未勾选）且不进空徽标流', async () => {
    const p = resourcesPayload(1)
    p.categories.session_allow = { label: '全部放行', order: 140, transient: false, status: 'empty', total: 0 }
    const w = await mountPanel('s1', p)
    const cb = w.find('.srp-switch-row input[type="checkbox"]')
    expect(cb.exists()).toBe(true)
    expect((cb.element as HTMLInputElement).checked).toBe(false)
    expect(w.find('.srp-empty-row').text()).not.toContain('全部放行')
    // 开关可开：change → setSessionAllow(sid, true)。
    await cb.setValue(true)
    await flushPromises()
    expect(setAllowMock).toHaveBeenCalledWith('s1', true)
    w.unmount()
  })
})

describe('等待队列气泡（2026-11-24）', () => {
  /** 带 waiting_queue ok 类目的响应（插队 1 + 排队 2，末条长文本测预览截断）。 */
  function wqPayload(): any {
    const p = resourcesPayload(5)
    p.categories.waiting_queue = {
      label: '等待队列',
      order: 5,
      transient: true,
      status: 'ok',
      total: 3,
      summary: {
        steer: [
          { content: '!帮我把测试跑一遍然后把结果发给我', sender_id: 'web', timestamp: '14:32:05', priority: 'normal' },
        ],
        follow_up: [
          { content: '顺便看下 CI 为什么红了', sender_id: 'web', timestamp: '14:35:00', priority: 'normal' },
          { content: '再'.repeat(60), sender_id: 'web', timestamp: '14:36:00', priority: 'high' },
        ],
        capacity: 8,
      },
    }
    return p
  }

  it('有等待才渲染：插队在上、排队在下（组内序 = 真实执行序），徽标计数 + 行预览截断', async () => {
    const w = await mountPanel('s1', wqPayload())
    const card = w.find('.srp-queue')
    expect(card.exists()).toBe(true)
    expect(card.text()).toContain('插队 1')
    expect(card.text()).toContain('排队 2')
    const keys = card.findAll('.srp-key')
    expect(keys.length).toBe(3)
    expect(keys[0].text()).toBe('⚡')
    expect(keys[1].text()).toBe('⏳')
    expect(keys[2].text()).toBe('⏳')
    // 行预览 48 字符截断（第三条 60 字符 → 48 + 省略号）；全文只在弹层。
    const previews = card.findAll('.srp-wq-preview')
    expect(previews[2].text()).toBe(`${'再'.repeat(48)}…`)
    w.unmount()
  })

  it('hover 行出全文弹层（fixed 挂根级）：全文 + meta；离开延迟隐藏、悬入弹层取消', async () => {
    vi.useFakeTimers()
    const w = await mountPanel('s1', wqPayload())
    expect(w.find('.srp-wq-pop').exists()).toBe(false)
    await w.findAll('.srp-wq-row')[0].trigger('mouseenter')
    const pop = w.find('.srp-wq-pop')
    expect(pop.exists()).toBe(true)
    expect(pop.text()).toContain('!帮我把测试跑一遍然后把结果发给我')
    expect(pop.text()).toContain('插队 · 14:32:05')
    // 行离开：hover-intent 延迟 200ms 再藏（防指针移入弹层时闪烁）。
    await w.findAll('.srp-wq-row')[0].trigger('mouseleave')
    expect(w.find('.srp-wq-pop').exists()).toBe(true)
    await vi.advanceTimersByTimeAsync(250)
    expect(w.find('.srp-wq-pop').exists()).toBe(false)
    // 悬入弹层取消隐藏：行离开 → 弹层悬入 → 越过延迟窗仍不消失。
    await w.findAll('.srp-wq-row')[1].trigger('mouseenter')
    expect(w.find('.srp-wq-pop').exists()).toBe(true)
    await w.findAll('.srp-wq-row')[1].trigger('mouseleave')
    await w.find('.srp-wq-pop').trigger('mouseenter')
    await vi.advanceTimersByTimeAsync(250)
    expect(w.find('.srp-wq-pop').exists()).toBe(true)
    // 弹层自身离开即时藏。
    await w.find('.srp-wq-pop').trigger('mouseleave')
    expect(w.find('.srp-wq-pop').exists()).toBe(false)
    w.unmount()
  })

  it('无等待（empty）不渲染气泡且不进空徽标流', async () => {
    const p = resourcesPayload(5)
    p.categories.waiting_queue = { label: '等待队列', order: 5, transient: true, status: 'empty', total: 0 }
    const w = await mountPanel('s1', p)
    expect(w.find('.srp-queue').exists()).toBe(false)
    const chips = w.findAll('.srp-chip').map(c => c.text())
    expect(chips).not.toContain('等待队列')
    w.unmount()
  })

  it('ok 态无双渲染：等待队列不进通用资源卡流', async () => {
    const w = await mountPanel('s1', wqPayload())
    expect(w.findAll('.srp-queue').length).toBe(1)
    const genericTitles = w.findAll('.srp-card-head.clickable .srp-card-title').map(t => t.text())
    expect(genericTitles).not.toContain('等待队列')
    w.unmount()
  })

  // 逐条删除（2026-11-27）：行尾 ✕ → session.queue_remove，随行身份复
  // 核对（sender_id + timestamp 快照行原样回传）；成功/失败都 debounce 重拉。
  it('每行渲染 ✕ 删除钮（title 提示不再执行）', async () => {
    const w = await mountPanel('s1', wqPayload())
    const dels = w.findAll('.srp-wq-del')
    expect(dels.length).toBe(3)
    expect(dels[0].attributes('title')).toContain('不再执行')
    w.unmount()
  })

  it('点击 ✕ 发出随行寻址载荷 + 成功 toast + 单飞防双发 + debounce 重拉', async () => {
    vi.useFakeTimers()
    // 受控挂起 promise：请求在途期间双击，第二次必须落单飞锁
    // （mock 立即 resolve 的话 finally 先放锁，压不到窗口）。
    let release!: () => void
    const gate = new Promise<void>(r => { release = r })
    const w = await mountPanel('s1', wqPayload(), (_mod, cmd) => {
      if (cmd === 'queue_remove') return gate.then(() => ({}))
      return undefined
    })
    const resourcesCallsBefore = requestMock.mock.calls.filter(c => c[1] === 'resources').length
    const del0 = w.findAll('.srp-wq-row')[0].find('.srp-wq-del')
    await del0.trigger('click')
    await del0.trigger('click')
    await flushPromises()
    const qr = requestMock.mock.calls.filter(c => c[1] === 'queue_remove')
    expect(qr.length, '单飞锁：请求在途双击只发一次').toBe(1)
    expect(qr[0][0]).toBe('session')
    expect(qr[0][2]).toEqual({
      session_id: 's1', queue: 'steer', index: 0, sender_id: 'web', timestamp: '14:32:05',
    })
    release()
    await flushPromises()
    expect(toastMocks.success).toHaveBeenCalledTimes(1)
    expect(toastMocks.error).not.toHaveBeenCalled()
    // 成功也 debounce 400ms 重拉（确认新队列序）。
    await vi.advanceTimersByTimeAsync(450)
    await flushPromises()
    expect(requestMock.mock.calls.filter(c => c[1] === 'resources').length)
      .toBeGreaterThan(resourcesCallsBefore)
    w.unmount()
  })

  it('follow_up 行寻址 = 组内下标（steer 数不计入）', async () => {
    vi.useFakeTimers()
    const w = await mountPanel('s1', wqPayload())
    await w.findAll('.srp-wq-row')[2].find('.srp-wq-del').trigger('click')
    await flushPromises()
    const qr = requestMock.mock.calls.filter(c => c[1] === 'queue_remove')
    expect(qr[0][2]).toEqual({
      session_id: 's1', queue: 'follow_up', index: 1, sender_id: 'web', timestamp: '14:36:00',
    })
    w.unmount()
  })

  it('失败（快照过期被后端拒绝）→ error toast + 仍重拉自愈', async () => {
    vi.useFakeTimers()
    const w = await mountPanel('s1', wqPayload(), (_mod, cmd) => {
      if (cmd === 'queue_remove') {
        return Promise.reject(new Error('队列已变化（该条位置已移动或已被消费），请刷新后重试'))
      }
      return undefined
    })
    const resourcesCallsBefore = requestMock.mock.calls.filter(c => c[1] === 'resources').length
    await w.findAll('.srp-wq-row')[0].find('.srp-wq-del').trigger('click')
    await flushPromises()
    expect(toastMocks.error).toHaveBeenCalledTimes(1)
    expect(String(toastMocks.error.mock.calls[0][0])).toContain('删除失败')
    expect(String(toastMocks.error.mock.calls[0][0])).toContain('队列已变化')
    expect(toastMocks.success).not.toHaveBeenCalled()
    // 失败也重拉（重拿新快照 = 自愈）。
    await vi.advanceTimersByTimeAsync(450)
    await flushPromises()
    expect(requestMock.mock.calls.filter(c => c[1] === 'resources').length)
      .toBeGreaterThan(resourcesCallsBefore)
    w.unmount()
  })
})

describe('C1 subagents 专用渲染', () => {
  function subagentsPayload(): any {
    const p = resourcesPayload(1)
    p.categories.subagents = {
      label: '子代理', order: 70, transient: false, status: 'ok', total: 3,
      summary: {
        running: 1,
        finished_total: 2,
        rows: [
          { id: 't1', task: '跑长任务 A', role: 'dev', status: 'running', background: true, bg_task_id: 'bg-9', started_at_ms: Date.now() - 5000, finished_at_ms: null, summary: null, error: null },
          { id: 't2', task: '分析模块 B', role: 'dev', status: 'done', background: false, bg_task_id: null, started_at_ms: Date.now() - 60000, finished_at_ms: Date.now() - 30000, summary: '模块 B 分析完成：3 处疑点', error: null },
          { id: 't3', task: '重构 C', role: 'dev', status: 'failed', background: false, bg_task_id: null, started_at_ms: Date.now() - 90000, finished_at_ms: Date.now() - 60000, summary: null, error: '编译错误：E0382' },
        ],
        omitted: 5,
      },
    }
    return p
  }

  function subagentsCard(w: ReturnType<typeof mount>): any {
    const card = w.findAll('.srp-card').find(c => c.find('.srp-card-title').text() === '子代理')
    expect(card, 'subagents 卡必须在资源卡流中').toBeTruthy()
    return card!
  }

  it('卡头徽标 = 运行中 N / 历史 M；行渲染 ⏳/✅/❌ + summary/error，无 raw dump', async () => {
    vi.useFakeTimers()
    const w = await mountPanel('s1', subagentsPayload())
    const card = subagentsCard(w)
    // 卡头计数（新 summary 契约：running + finished_total）。
    expect(card.find('.srp-badge').text()).toBe('运行中 1 / 历史 2')
    const rows = card.findAll('.subagent-row')
    expect(rows).toHaveLength(3)
    // running 行：⏳ + running 状态点 + live 用时。
    expect(rows[0].find('.subagent-icon').text()).toBe('⏳')
    expect(rows[0].find('.srp-dot').classes()).toContain('running')
    expect(rows[0].find('.subagent-meta.live').text()).toContain('运行中')
    expect(rows[0].find('.subagent-meta.live').text()).toContain('5s')
    // done 行：✅ + summary 摘录。
    expect(rows[1].find('.subagent-icon').text()).toBe('✅')
    expect(rows[1].find('.subagent-meta.ok').text()).toBe('模块 B 分析完成：3 处疑点')
    // failed 行：❌ + error 原文。
    expect(rows[2].find('.subagent-icon').text()).toBe('❌')
    expect(rows[2].find('.subagent-meta.err').text()).toBe('编译错误：E0382')
    // 红线（计划 C 批）：raw 字段 dump 禁令——行文本不得出现字段名=值形态。
    expect(card.text()).not.toContain('bg_task_id=')
    expect(card.text()).not.toContain('background=')
    expect(card.text()).not.toContain('started_at_ms=')
    // omitted 提示。
    expect(card.text()).toContain('…还有 5 条历史')
    w.unmount()
  })

  it('running 实时用时随时间走表（nowTick 驱动）', async () => {
    vi.useFakeTimers()
    const w = await mountPanel('s1', subagentsPayload())
    expect(w.find('.subagent-meta.live').text()).toContain('5s')
    await vi.advanceTimersByTimeAsync(60000)
    expect(w.find('.subagent-meta.live').text()).toContain('1m05s')
    w.unmount()
  })

  it('ok 态 rows 空 → 「暂无子代理」兜底（徽标 0/0）', async () => {
    const p = resourcesPayload(1)
    p.categories.subagents = { label: '子代理', order: 70, transient: false, status: 'ok', total: 0, summary: { running: 0, finished_total: 0, rows: [], omitted: 0 } }
    const w = await mountPanel('s1', p)
    const card = subagentsCard(w)
    expect(card.text()).toContain('暂无子代理')
    expect(card.find('.srp-badge').text()).toBe('运行中 0 / 历史 0')
    w.unmount()
  })

  // 回归钉：C1 不改空态分类——subagents empty 仍进「无资源」徽标流。
  it('empty 态不破空徽标计数（仍是 6 项）', async () => {
    const w = await mountPanel('s1')
    expect(w.find('.srp-empty-row').text()).toContain('无资源 6 项')
    w.unmount()
  })
})

describe('CTA 矩阵', () => {
  it('durable_loops 空态：内联表单提交透传 goal + cron 到 loops.create', async () => {
    const w = await mountPanel('s1')
    await w.find('.srp-cta').trigger('click') // 「＋ 设置目标」
    expect(w.find('.srp-form').exists()).toBe(true)
    const inputs = w.findAll('.srp-input')
    await inputs[0].setValue('盯着 CI')
    await inputs[1].setValue('0 9 * * *')
    await w.findAll('.srp-cta').filter(b => b.text() === '创建')[0].trigger('click')
    await flushPromises()
    expect(requestMock).toHaveBeenCalledWith('loops', 'create', {
      goal: '盯着 CI',
      session_id: 's1',
      cron: '0 9 * * *',
    })
    w.unmount()
  })

  it('durable_loops 空态：delay_secs 入参（无 cron 时）', async () => {
    const w = await mountPanel('s1')
    await w.find('.srp-cta').trigger('click')
    const inputs = w.findAll('.srp-input')
    await inputs[0].setValue('清理临时目录')
    await inputs[2].setValue('300')
    await w.findAll('.srp-cta').filter(b => b.text() === '创建')[0].trigger('click')
    await flushPromises()
    expect(requestMock).toHaveBeenCalledWith('loops', 'create', {
      goal: '清理临时目录',
      session_id: 's1',
      delay_secs: 300,
    })
    w.unmount()
  })

  it('loops.create 失败诚实显示错误不关表单', async () => {
    const w = await mountPanel('s1')
    await w.find('.srp-cta').trigger('click')
    const inputs = w.findAll('.srp-input')
    await inputs[0].setValue('x')
    requestMock.mockRejectedValueOnce('排程无效：bad cron')
    await w.findAll('.srp-cta').filter(b => b.text() === '创建')[0].trigger('click')
    await flushPromises()
    expect(w.find('.srp-sub.err').exists()).toBe(true)
    expect(w.find('.srp-form').exists()).toBe(true)
    w.unmount()
  })

  it('session_allow 开关：change → setSessionAllow(sid, false)', async () => {
    const w = await mountPanel('s1')
    await w.find('.srp-switch-row input[type="checkbox"]').setValue(false)
    await flushPromises()
    expect(setAllowMock).toHaveBeenCalledWith('s1', false)
    w.unmount()
  })

  it('cron/hooks_global 空态卡跳转 /tasks、/hooks', async () => {
    const w = await mountPanel('s1')
    const ctaBtns = w.findAll('button').filter(b => b.text().includes('前往'))
    expect(ctaBtns.length).toBe(2)
    await ctaBtns.filter(b => b.text().includes('定时任务'))[0].trigger('click')
    await ctaBtns.filter(b => b.text().includes('Hooks'))[0].trigger('click')
    expect(pushMock).toHaveBeenCalledWith('/tasks')
    expect(pushMock).toHaveBeenCalledWith('/hooks')
    w.unmount()
  })
})

describe('goals 目标系统接线（2026-12-15）', () => {
  /** 全 fixture + goals 类目注入（label=目标 order=79，与 Rust meta 对齐）。 */
  function payloadWithGoals(status: string): any {
    const p = resourcesPayload(1)
    p.categories.goals = {
      label: '目标',
      order: 79,
      transient: false,
      status: status === 'empty' ? 'empty' : 'ok',
      total: status === 'empty' ? 0 : 1,
      summary:
        status === 'empty'
          ? null
          : {
              goals: [
                {
                  id: 'G1',
                  status,
                  created_by: 'human',
                  rounds_used: 3,
                  max_rounds: 256,
                  blocked_code: status === 'blocked' ? 'round-limit' : null,
                  blocked_message: status === 'blocked' ? '轮数预算耗尽' : null,
                  updated_at_ms: 1_700_000_000_000,
                },
              ],
              omitted: 0,
              active: status === 'done' ? 0 : 1,
            },
    }
    return p
  }

  it('ok 卡渲染：id + 状态中文 + 轮数；active 显暂停钮、done 只读', async () => {
    const w = await mountPanel('s1', payloadWithGoals('active'))
    const row = w.find('.srp-goal-row')
    expect(row.exists()).toBe(true)
    expect(row.text()).toContain('G1')
    expect(row.text()).toContain('进行中')
    expect(row.text()).toContain('3/256')
    expect(row.find('button').text()).toBe('暂停')
    w.unmount()

    const w2 = await mountPanel('s1', payloadWithGoals('done'))
    const row2 = w2.find('.srp-goal-row')
    expect(row2.text()).toContain('已完成')
    expect(row2.find('button').exists()).toBe(false)
    w2.unmount()
  })

  it('paused/blocked 显启用钮；blocked 注记进 title', async () => {
    const w = await mountPanel('s1', payloadWithGoals('blocked'))
    const row = w.find('.srp-goal-row')
    expect(row.text()).toContain('已停车')
    expect(row.find('button').text()).toBe('启用')
    expect(row.attributes('title')).toContain('轮数预算耗尽')
    w.unmount()
  })

  it('行点击 → router.push /goals?focus=<id>', async () => {
    const w = await mountPanel('s1', payloadWithGoals('active'))
    await w.find('.srp-goal-row').trigger('click')
    expect(pushMock).toHaveBeenCalledWith({ path: '/goals', query: { focus: 'G1' } })
    w.unmount()
  })

  it('行内暂停：goals.disable {id} 透传 + 成功重拉', async () => {
    const w = await mountPanel('s1', payloadWithGoals('active'))
    requestMock.mockClear()
    await w.find('.srp-goal-row button').trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.find((c: any[]) => c[0] === 'goals' && c[1] === 'disable')
    expect(call, 'goals.disable must be issued').toBeTruthy()
    expect(call![2]).toEqual({ id: 'G1' })
    // 成功后 debounce 重拉 session.resources（fetchResources 被 goalAct 触发）。
    const refetch = requestMock.mock.calls.filter((c: any[]) => c[0] === 'session' && c[1] === 'resources')
    expect(refetch.length, 'panel must refetch after action').toBeGreaterThan(0)
    w.unmount()
  })

  it('goals empty → 空态跳转卡「前往目标页设置」，不进无资源徽标流', async () => {
    const w = await mountPanel('s1', payloadWithGoals('empty'))
    const ctaCards = w.findAll('.srp-card').filter(c => c.text().includes('前往目标页设置'))
    expect(ctaCards.length).toBe(1)
    await ctaCards[0].find('button').trigger('click')
    expect(pushMock).toHaveBeenCalledWith({ path: '/goals', query: undefined })
    // 默认 fixture 六项空徽标 + goals 被 CTA 卡收编仍为 6。
    expect(w.find('.srp-empty-row').text()).toContain('无资源 6 项')
    w.unmount()
  })

  it('VITE_FEATURE_GOALS=false（前端裁剪）→ 行点击 toast 诚实说明不跳', async () => {
    vi.stubEnv('VITE_FEATURE_GOALS', 'false')
    const w = await mountPanel('s1', payloadWithGoals('active'))
    await w.find('.srp-goal-row').trigger('click')
    expect(pushMock).not.toHaveBeenCalled()
    expect(toastMocks.error).toHaveBeenCalled()
    w.unmount()
    vi.unstubAllEnvs()
  })
})

describe('B4 活态刷新', () => {
  beforeEach(() => { vi.useFakeTimers() })

  it('tool_event 帧本会话命中 → debounce 后重拉；异会话帧不重拉', async () => {
    const w = await mountPanel('s1')
    const calls0 = requestMock.mock.calls.filter((c: any[]) => c[0] === 'session').length
    const h = wsHandler()
    h({ type: 'push', cmd: 'tool_event', data: { kind: 'ToolStarted', data: { session_id: 's1', chat_id: 'web:s1' } } })
    await vi.advanceTimersByTimeAsync(399)
    expect(requestMock.mock.calls.filter((c: any[]) => c[0] === 'session').length).toBe(calls0)
    await vi.advanceTimersByTimeAsync(1)
    expect(requestMock.mock.calls.filter((c: any[]) => c[0] === 'session').length).toBeGreaterThan(calls0)

    // 异会话帧：不触发。
    const calls1 = requestMock.mock.calls.filter((c: any[]) => c[0] === 'session').length
    h({ type: 'push', cmd: 'tool_event', data: { kind: 'ToolStarted', data: { session_id: 'other' } } })
    await vi.advanceTimersByTimeAsync(1000)
    expect(requestMock.mock.calls.filter((c: any[]) => c[0] === 'session').length).toBe(calls1)
    w.unmount()
  })

  it('旧帧无 session_id：chat_id `web:{sid}` 兜底命中', async () => {
    const w = await mountPanel('s1')
    const calls0 = requestMock.mock.calls.filter((c: any[]) => c[0] === 'session').length
    wsHandler()({ type: 'push', cmd: 'tool_event', data: { kind: 'TodoUpdated', data: { chat_id: 'web:s1', todos: [] } } })
    await vi.advanceTimersByTimeAsync(500)
    expect(requestMock.mock.calls.filter((c: any[]) => c[0] === 'session').length).toBe(calls0 + 1)
    w.unmount()
  })

  it('SSE approval/question 四事件：session_key 匹配重拉、不匹配忽略', async () => {
    const w = await mountPanel('s1')
    const calls0 = requestMock.mock.calls.filter((c: any[]) => c[0] === 'session').length
    const evt = { session_key: 'agent:main:session:s1' }
    for (const type of ['approval-requested', 'approval-resolved', 'question-asked', 'question-resolved']) {
      expect(sseHandlers[type]?.length, `SSE ${type} 应有订阅`).toBeGreaterThan(0)
      sseHandlers[type][0](evt)
    }
    await vi.advanceTimersByTimeAsync(500)
    const calls1 = requestMock.mock.calls.filter((c: any[]) => c[0] === 'session').length
    expect(calls1).toBeGreaterThan(calls0)

    // 异会话 session_key：不触发。
    const calls2 = requestMock.mock.calls.filter((c: any[]) => c[0] === 'session').length
    for (const type of ['approval-requested', 'question-asked']) {
      sseHandlers[type][0]({ session_key: 'agent:main:session:zzz' })
    }
    await vi.advanceTimersByTimeAsync(1000)
    expect(requestMock.mock.calls.filter((c: any[]) => c[0] === 'session').length).toBe(calls2)
    w.unmount()
  })

  it('revision 乱序丢弃：旧 revision 回包不覆盖新视图', async () => {
    const w = await mountPanel('s1', resourcesPayload(5))
    // 视图当前是 revision 5 的内容。
    expect(w.text()).toContain('修 bug 会话')
    // WS 帧触发重拉，回包是旧 revision 3 → 应用层丢弃。
    requestMock.mockImplementation(async (mod: string, cmd: string) => {
      if (mod === 'session' && cmd === 'resources') return resourcesPayload(3)
      if (mod === 'system' && cmd === 'status') return { workspace: 'C:/ws' }
      return {}
    })
    wsHandler()({ type: 'push', cmd: 'tool_event', data: { kind: 'ToolStarted', data: { session_id: 's1' } } })
    await vi.advanceTimersByTimeAsync(500)
    await flushPromises()
    // 视图仍是 revision 5 数据（标题仍在）；后续 revision 6 正常应用。
    requestMock.mockImplementation(async (mod: string, cmd: string) => {
      if (mod === 'session' && cmd === 'resources') {
        const p = resourcesPayload(6)
        p.categories.identity.summary.title = '新标题'
        return p
      }
      if (mod === 'system' && cmd === 'status') return { workspace: 'C:/ws' }
      return {}
    })
    wsHandler()({ type: 'push', cmd: 'tool_event', data: { kind: 'ToolStarted', data: { session_id: 's1' } } })
    await vi.advanceTimersByTimeAsync(500)
    await flushPromises()
    expect(w.text()).toContain('新标题')
    w.unmount()
  })

  it('WS 重连归零 revision 高水位：跨 gateway 重启不冻结（2026-11-19 修「钩子设了面板不显示」）', async () => {
    // 旧进程代拿到高水位 revision=500；gateway 重启后新进程 seq 归零，
    // 回包 revision=3（带会话钩子变化）。无归零修复时 3 < 500 恒被当
    // 乱序旧包丢弃 = 面板永久冻结在重启前数据。
    const w = await mountPanel('s1', resourcesPayload(500))
    expect(w.text()).toContain('修 bug 会话')
    const p3 = resourcesPayload(3)
    p3.categories.hooks_session = { label: '会话钩子', order: 30, transient: false, status: 'ok', total: 1, summary: { count: 1 } }
    requestMock.mockImplementation(async (mod: string, cmd: string) => {
      if (mod === 'session' && cmd === 'resources') return p3
      if (mod === 'system' && cmd === 'status') return { workspace: 'C:/ws' }
      return {}
    })
    wsStatus.value = 'disconnected'
    await vi.advanceTimersByTimeAsync(10)
    wsStatus.value = 'connected'
    await vi.advanceTimersByTimeAsync(10)
    await flushPromises()
    expect(w.text()).toContain('本会话钩子 1 个')
    w.unmount()
  })

  it('SSE resync 归零 revision 高水位：缺口提示后旧代回包照常应用', async () => {
    const w = await mountPanel('s1', resourcesPayload(500))
    expect(w.text()).toContain('修 bug 会话')
    const p3 = resourcesPayload(3)
    p3.categories.hooks_session = { label: '会话钩子', order: 30, transient: false, status: 'ok', total: 1, summary: { count: 1 } }
    requestMock.mockImplementation(async (mod: string, cmd: string) => {
      if (mod === 'session' && cmd === 'resources') return p3
      if (mod === 'system' && cmd === 'status') return { workspace: 'C:/ws' }
      return {}
    })
    expect(sseHandlers['resync']?.length, 'SSE resync 应有订阅').toBeGreaterThan(0)
    sseHandlers['resync'][0](undefined)
    await flushPromises()
    expect(w.text()).toContain('本会话钩子 1 个')
    w.unmount()
  })

  it('30s 兜底轮询 + 会话切换清态（旧回包丢弃）', async () => {
    const w = await mountPanel('s1')
    const calls0 = requestMock.mock.calls.filter((c: any[]) => c[0] === 'session').length
    await vi.advanceTimersByTimeAsync(30000)
    expect(requestMock.mock.calls.filter((c: any[]) => c[0] === 'session').length)
      .toBeGreaterThan(calls0)

    // 切会话：清态重拉新 sid；挂起的旧回包落地不覆盖。
    requestMock.mockImplementation(() => new Promise(() => {}))
    await w.setProps({ sessionId: 's2' })
    await flushPromises()
    // 切换即发新拉取（fetchResources 先于 fetchWorkdir，两者都在场即可）。
    expect(requestMock).toHaveBeenCalledWith('session', 'resources', { session_id: 's2' })
    expect(requestMock).toHaveBeenCalledWith('system', 'status')
    expect(w.find('.srp-root').text()).not.toContain('修 bug 会话')
    w.unmount()
  })
})

// -------------------------------------------------------------------------
// 发送方式卡（2026-11-24 三键迁移资源窗）：立即/插队/排队三键，状态真值
// chat store sendMode（与 ChatPanel 发送链 applySendMode 同源——此处切换
// 即时生效）；「立即」忙碌字面降级（BUG-1 同源口径，busy 读 store
// busyBySid 实时）；reject（queueEnabled=false）卡片整体不渲染。
// 本 spec 未 mock useInboxStatus——requestMock 对 agent.inbox_status 返
// {} → 快照 available 缺席 → mode 兜底 'steer'（开放态），三键全渲染。
describe('发送方式卡（三键迁移）', () => {
  // wrapper 结构走 any（VueWrapper 泛型在此处无谓纠缠；DOMWrapper 数组
  // 上的 find/findAll/text 链直接消费即可，本文件 resourcesPayload 同款口径）。
  function findSendModeCard(w: any) {
    return w.findAll('.srp-card').find((c: any) => c.find('.srp-card-title').text() === '发送方式')
  }

  it('三键渲染：默认「立即」active；点击写 chat store（与 ChatPanel 发送链同源）', async () => {
    const w = await mountPanel('s1')
    const card = findSendModeCard(w)
    expect(card, '发送方式卡必须渲染（快照缺席 → steer 兜底 → queueEnabled）').toBeTruthy()
    const btns = card!.findAll('.srp-tool-btn')
    expect(btns.map((b: { text: () => string }) => b.text())).toEqual(['立即', '⚡插队', '⏭排队'])
    expect(btns[0].classes()).toContain('active')
    const chat = useChatStore()
    expect(chat.sendMode).toBe('now')
    await btns[1].trigger('click')
    expect(chat.sendMode).toBe('steer')
    expect(btns[1].classes()).toContain('active')
    expect(btns[0].classes()).not.toContain('active')
    await btns[2].trigger('click')
    expect(chat.sendMode).toBe('queue')
    await btns[0].trigger('click')
    expect(chat.sendMode).toBe('now')
    w.unmount()
  })

  it('busy 字面降级：「立即」↔「立即→插队」（快照缺席兜底 steer 模式）', async () => {
    const chat = useChatStore()
    const w = await mountPanel('s1')
    const nowBtn = findSendModeCard(w)!.findAll('.srp-tool-btn')[0]
    expect(nowBtn.text()).toBe('立即')
    chat.setBusy('s1', true)
    await w.vm.$nextTick()
    expect(nowBtn.text()).toBe('立即→插队')
    chat.setBusy('s1', false)
    await w.vm.$nextTick()
    expect(nowBtn.text()).toBe('立即')
    w.unmount()
  })

  it('reject 模式（显式快照 mode=reject）：queueEnabled=false → 卡片整体不渲染', async () => {
    requestMock.mockImplementation(async (mod: string, cmd: string) => {
      if (mod === 'session' && cmd === 'resources') return resourcesPayload(1)
      if (mod === 'system' && cmd === 'status') return { workspace: 'C:/ws' }
      if (mod === 'agent' && cmd === 'inbox_status') {
        return {
          available: true,
          session_key: 'agent:main:session:s1',
          next_turn: 0,
          next_step: 0,
          capacity: 8,
          busy: false,
          mode: 'reject',
        }
      }
      return {}
    })
    const w = mount(SessionResourcesPanel, { props: { sessionId: 's1' } })
    await flushPromises()
    expect(w.findAll('.srp-card').find((c) => c.find('.srp-card-title').text() === '发送方式'))
      .toBeUndefined()
    w.unmount()
  })
})

describe('头部路径行点击打开目录（2026-11-25）', () => {
  /** 从 fs.open 调用里挑出 path 入参（无调用 = undefined）。 */
  function fsOpenCall(): any[] | undefined {
    return requestMock.mock.calls.find((c: any[]) => c[0] === 'fs' && c[1] === 'open')
  }

  it('项目行点击 → fs.open {path: 项目路径}（可点 affordance 类在场）', async () => {
    const w = await mountPanel('s1')
    const row = w.find('[data-test="srp-open-project"]')
    expect(row.exists()).toBe(true)
    expect(row.classes()).toContain('srp-sub-link')
    await row.trigger('click')
    await flushPromises()
    expect(fsOpenCall()).toEqual(['fs', 'open', { path: 'C:/proj/a' }])
    expect(toastMocks.success).toHaveBeenCalledWith('已在文件管理器中打开目录')
    w.unmount()
  })

  it('目录行点击 → fs.open {path: 会话自身 home}', async () => {
    const w = await mountPanel('s1')
    await w.find('[data-test="srp-open-session-home"]').trigger('click')
    await flushPromises()
    expect(fsOpenCall()).toEqual(['fs', 'open', { path: 'C:/ws/agents/chat/h1' }])
    w.unmount()
  })

  it('fs.open 失败 → 诚实 error toast，不冒充成功', async () => {
    const w = await mountPanel('s1')
    // mount 后覆写：fs.open 抛错（面板挂载取数不受影响，点击路径才走 fs.open）。
    requestMock.mockImplementation(async (mod: string, cmd: string) => {
      if (mod === 'fs' && cmd === 'open') throw new Error('path 越出 workspace')
      return {}
    })
    await w.find('[data-test="srp-open-session-home"]').trigger('click')
    await flushPromises()
    expect(toastMocks.error).toHaveBeenCalledWith('打开失败：path 越出 workspace')
    expect(toastMocks.success).not.toHaveBeenCalled()
    w.unmount()
  })
})

describe('执行态计时 ≥1h 保留秒 + ＋项目分叉（2026-11-25）', () => {
  /** 最小合法 SessionEntry（store 直种用）。 */
  function sessionEntry(id: string, projectId?: string): any {
    return {
      id,
      channel: 'web',
      startTime: 't',
      lastTime: 't',
      messageCount: 0,
      firstMessage: '',
      model: 'm',
      ...(projectId ? { projectId } : {}),
    }
  }
  function project(id: string, name: string, path: string): any {
    return { id, name, path, created_at: '', running: false }
  }

  it('执行态计时 ≥1h：秒位保留（1h03m00s），不再丢秒', async () => {
    const p = resourcesPayload(1)
    p.categories.execution.summary.turn.turn_started_ms = Date.now() - 3_780_000 // 63min
    const w = await mountPanel('s1', p)
    expect(w.find('.srp-exec-elapsed').text()).toContain('1h03m00s')
    w.unmount()
  })

  it('项目会话点 ＋项目 → add-dir 弹窗（添加目录 — <项目名>），不是新建项目', async () => {
    const store = useSessionStore()
    store.sessions = [sessionEntry('s1', 'p1')]
    store.projects = [project('p1', '演示项目', 'C:/proj/a')]
    const w = await mountPanel('s1')
    const btn = w.find('.srp-add-project')
    expect(btn.attributes('title')).toBe('给当前项目添加目录')
    await btn.trigger('click')
    await flushPromises()
    const h3s = w.findAll('h3').map(x => x.text())
    expect(h3s.some(t => t.startsWith('添加目录 —'))).toBe(true)
    expect(h3s).not.toContain('新建项目')
    w.unmount()
  })

  it('非项目会话点 ＋项目 → 新建项目弹窗（原语义不变）', async () => {
    const store = useSessionStore()
    store.sessions = [sessionEntry('s1')]
    store.projects = [project('p1', '别家项目', 'C:/proj/a')]
    const p = resourcesPayload(1)
    delete p.categories.identity.summary.project_path // 非项目会话
    const w = await mountPanel('s1', p)
    expect(w.find('.srp-add-project').attributes('title')).toBe('新建项目')
    await w.find('.srp-add-project').trigger('click')
    await flushPromises()
    expect(w.findAll('h3').map(x => x.text())).toContain('新建项目')
    w.unmount()
  })

  it('孤儿会话（projectId 失联 + path 无匹配）→ 回落新建项目弹窗', async () => {
    const store = useSessionStore()
    store.sessions = [sessionEntry('s1', 'gone')]
    store.projects = [project('p2', '无关项目', 'C:/other')]
    const w = await mountPanel('s1') // identity project_path=C:/proj/a，注册表无此 path
    await w.find('.srp-add-project').trigger('click')
    await flushPromises()
    expect(w.findAll('h3').map(x => x.text())).toContain('新建项目')
    w.unmount()
  })
})

describe('附加放行目录显示（2026-11-25：注册表 extra_dirs 投影）', () => {
  function sessionEntry(id: string, projectId?: string): any {
    return {
      id,
      channel: 'web',
      startTime: 't',
      lastTime: 't',
      messageCount: 0,
      firstMessage: '',
      model: 'm',
      ...(projectId ? { projectId } : {}),
    }
  }
  function project(id: string, name: string, path: string): any {
    return { id, name, path, created_at: '', running: false }
  }
  /** 从 fs.open 调用里挑出 path 入参（无调用 = undefined）。 */
  function fsOpenCall(): any[] | undefined {
    return requestMock.mock.calls.find((c: any[]) => c[0] === 'fs' && c[1] === 'open')
  }

  it('项目行下方逐条渲染注册表 extra_dirs（附加：前缀 + 可点开目录）', async () => {
    const store = useSessionStore()
    store.sessions = [sessionEntry('s1', 'p1')]
    store.projects = [
      { ...project('p1', '演示项目', 'C:/proj/a'), extra_dirs: ['C:/Zoo', 'C:/proj/b'] },
    ]
    const w = await mountPanel('s1')
    const rows = w.findAll('[data-test="srp-extra-dir"]')
    expect(rows.length).toBe(2)
    expect(rows[0].text()).toContain('C:/Zoo')
    expect(rows[0].classes()).toContain('srp-extra-dir')
    expect(rows[0].attributes('title')).toContain('重启网关后围栏与模型目录清单生效')
    await rows[0].trigger('click')
    await flushPromises()
    expect(fsOpenCall()).toEqual(['fs', 'open', { path: 'C:/Zoo' }])
    expect(toastMocks.success).toHaveBeenCalledWith('已在文件管理器中打开目录')
    w.unmount()
  })

  it('无 extra_dirs 的项目不渲染附加行（不占位）', async () => {
    const store = useSessionStore()
    store.sessions = [sessionEntry('s1', 'p1')]
    store.projects = [project('p1', '演示项目', 'C:/proj/a')]
    const w = await mountPanel('s1')
    expect(w.findAll('[data-test="srp-extra-dir"]').length).toBe(0)
    w.unmount()
  })

  it('非项目会话（注册表解析不到归属项目）不渲染附加行', async () => {
    const store = useSessionStore()
    store.sessions = [sessionEntry('s1')]
    store.projects = [{ ...project('p1', '别家项目', 'C:/elsewhere'), extra_dirs: ['C:/Zoo'] }]
    const w = await mountPanel('s1') // identity project_path=C:/proj/a 无匹配
    expect(w.findAll('[data-test="srp-extra-dir"]').length).toBe(0)
    w.unmount()
  })

  it('add-dir updated 回传 → 附加行即时出现（store 原位同步，不必重开面板）', async () => {
    const store = useSessionStore()
    store.sessions = [sessionEntry('s1', 'p1')]
    store.projects = [project('p1', '演示项目', 'C:/proj/a')]
    const w = await mountPanel('s1')
    expect(w.findAll('[data-test="srp-extra-dir"]').length).toBe(0)
    await w.find('.srp-add-project').trigger('click')
    await flushPromises()
    // 模拟弹窗内追加成功后的 updated 回传
    w.getComponent(ProjectCreateModal).vm.$emit('updated', {
      ...store.projects[0],
      extra_dirs: ['C:/Zoo'],
    })
    await flushPromises()
    const rows = w.findAll('[data-test="srp-extra-dir"]')
    expect(rows.length).toBe(1)
    expect(rows[0].text()).toContain('C:/Zoo')
    expect(store.projects[0].extra_dirs).toEqual(['C:/Zoo'])
    w.unmount()
  })
})

// ---------------------------------------------------------------------------
// 知识库（天工系统 v1，2026-11-26）：knowledge.get/set 前端面。
// - 卡片两分支：正常态（开关徽标+设置入口；项目会话 2026-12-01 项目臂同面，
//   镜像记录缺位=后端诚实报错→暂不可用卡）/ 后端缺席暂不可用；
// - 设置窗：关窗校验（开关开无有效配对 → 阻止退出）+ 保存走 knowledge.set
//   + saved 后原位重拉。
// ---------------------------------------------------------------------------
describe('知识库（天工系统 v1）', () => {
  const kbConfig = (enabled: boolean, pairs: any[] = []) => ({
    enabled,
    pairs: pairs.map(p => ({ tiangong_load: 'pointer', ...p })),
  })

  function mockKnowledge(config: any, setErr?: string) {
    return async (mod: string, cmd: string, _data?: any) => {
      if (mod === 'knowledge' && cmd === 'get') {
        return { scope: 'main', config_path: 'C:/ws/config/config.knowledge.json', config }
      }
      if (mod === 'knowledge' && cmd === 'set') {
        if (setErr) throw new Error(setErr)
        return { saved: true, config_path: 'C:/ws/config/config.knowledge.json' }
      }
      return undefined
    }
  }

  it('关态卡片：徽标「关」+ 关闭注记；设置按钮打开设置窗', async () => {
    const w = await mountPanel('s1', resourcesPayload(1), mockKnowledge(kbConfig(false)))
    const card = w.find('[data-test="srp-knowledge-card"]')
    expect(card.exists()).toBe(true)
    expect(card.find('.srp-badge').text()).toBe('关')
    expect(card.text()).toContain('重定向关闭')
    await card.find('.srp-knowledge-settings').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="kb-enabled"]').exists()).toBe(true)
    expect((w.find('[data-test="kb-enabled"]').element as HTMLInputElement).checked).toBe(false)
    w.unmount()
  })

  it('开态卡片：徽标「开 · N 配对」', async () => {
    const w = await mountPanel('s1', resourcesPayload(1), mockKnowledge(kbConfig(true, [
      { code_root: 'C:/proj/a', info_root: 'C:/kb/a' },
      { code_root: 'C:/proj/b', info_root: 'C:/kb/b' },
    ])))
    const card = w.find('[data-test="srp-knowledge-card"]')
    expect(card.find('.srp-badge').text()).toBe('开 · 2 配对')
    expect(card.text()).toContain('已启用')
    w.unmount()
  })

  it('设置窗保存：knowledge.set 收到编辑后的配置；saved 后原位重拉 get', async () => {
    const w = await mountPanel('s1', resourcesPayload(1), mockKnowledge(kbConfig(false)))
    await w.find('.srp-knowledge-settings').trigger('click')
    await flushPromises()
    // 开开关 + 添加一对配对
    await w.find('[data-test="kb-enabled"]').setValue(true)
    await w.find('[data-test="kb-add-pair"]').trigger('click')
    const inputs = w.findAll('[data-test="kb-pair"] input')
    await inputs[0].setValue('C:/proj/a') // code_root
    await inputs[1].setValue('C:/kb/a') // info_root
    await w.find('[data-test="kb-save"]').trigger('click')
    await flushPromises()
    const setCall = requestMock.mock.calls.find((c: any[]) => c[0] === 'knowledge' && c[1] === 'set')
    expect(setCall).toBeTruthy()
    expect(setCall![2]).toEqual({
      session_id: 's1',
      config: {
        enabled: true,
        pairs: [{ code_root: 'C:/proj/a', info_root: 'C:/kb/a', tiangong_load: 'pointer' }],
      },
    })
    // saved → Modal 关 + get 重拉（set 后 get 再次被调）。
    const getCalls = requestMock.mock.calls.filter((c: any[]) => c[0] === 'knowledge' && c[1] === 'get')
    expect(getCalls.length).toBeGreaterThanOrEqual(2)
    expect(w.find('[data-test="kb-enabled"]').exists()).toBe(false) // modal 已关
    w.unmount()
  })

  it('关窗校验（用户裁决）：开关开但无有效配对 → 取消被阻止并提示；关开关后可退出', async () => {
    const w = await mountPanel('s1', resourcesPayload(1), mockKnowledge(kbConfig(false)))
    await w.find('.srp-knowledge-settings').trigger('click')
    await flushPromises()
    await w.find('[data-test="kb-enabled"]').setValue(true)
    await w.find('[data-test="kb-cancel"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="kb-error"]').exists()).toBe(true)
    expect(w.find('[data-test="kb-enabled"]').exists()).toBe(true) // modal 未关
    // 关开关 → 校验放行，Modal 关闭。
    await w.find('[data-test="kb-enabled"]').setValue(false)
    await w.find('[data-test="kb-cancel"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="kb-enabled"]').exists()).toBe(false)
    w.unmount()
  })

  it('保存前置校验：开关开无配对时保存同样被阻止（不发 set）', async () => {
    const w = await mountPanel('s1', resourcesPayload(1), mockKnowledge(kbConfig(false)))
    await w.find('.srp-knowledge-settings').trigger('click')
    await flushPromises()
    await w.find('[data-test="kb-enabled"]').setValue(true)
    await w.find('[data-test="kb-save"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="kb-error"]').exists()).toBe(true)
    expect(requestMock.mock.calls.some((c: any[]) => c[1] === 'set')).toBe(false)
    w.unmount()
  })

  it('get 失败（后端命令缺席）→ 暂不可用卡，不弹错误', async () => {
    const w = await mountPanel('s1', resourcesPayload(1), async (mod: string) => {
      if (mod === 'knowledge') throw new Error('unknown command: knowledge.get')
      return undefined
    })
    expect(w.find('[data-test="srp-knowledge-card"]').exists()).toBe(false)
    expect(w.text()).toContain('暂不可用')
    expect(toastMocks.error).not.toHaveBeenCalled()
    w.unmount()
  })

  it('项目会话（2026-12-01 项目臂）：与主会话同面，knowledge.get 照发 + 正常态卡片', async () => {
    const store = useSessionStore()
    store.sessions = [{ id: 's1', channel: 'web', startTime: 't', lastTime: 't', messageCount: 0, firstMessage: '', model: 'm', projectId: 'p1' }]
    store.projects = [{ id: 'p1', name: '演示项目', path: 'C:/proj/a', created_at: '', running: false }]
    const w = await mountPanel('s1', resourcesPayload(1), mockKnowledge(kbConfig(true, [
      { code_root: 'C:/proj/a', info_root: 'C:/kb/a' },
    ])))
    expect(requestMock.mock.calls.some((c: any[]) => c[0] === 'knowledge' && c[1] === 'get')).toBe(true)
    const card = w.find('[data-test="srp-knowledge-card"]')
    expect(card.exists()).toBe(true)
    expect(card.find('.srp-badge').text()).toBe('开 · 1 配对')
    w.unmount()
  })

  it('位置契约（文档口径 v1 M4「检查点卡下方」）：检查点在场 → 知识库紧随其后', async () => {
    const p = resourcesPayload(1)
    p.categories.checkpoint = { label: '检查点', order: 110, transient: false, status: 'ok', total: 0, summary: {} }
    const w = await mountPanel('s1', p, mockKnowledge(kbConfig(false)))
    const cards = w.findAll('.srp-card').filter(c =>
      !c.classes().includes('srp-tools')
      && !c.classes().includes('srp-exec')
      && !c.classes().includes('srp-pending')
      && !c.text().includes('前往'))
    const titles = cards.map(c => c.find('.srp-card-title').text())
    // order：durable_loops(80) < file_changes(100) < 检查点(110) < 知识库(插队) < usage(130) < session_allow(140)
    expect(titles).toEqual(['常驻目标', '文件变更', '检查点', '知识库', '用量', '全部放行'])
    w.unmount()
  })
})

// BUG-20261204-012：项目 loop 无 spawn 槽（v1 边界），项目会话委派此前
// 可点 → roles.list 展示主 loop 角色面（跨 loop 错位）→ chat.spawn 落项目
// loop 必失败（诚实 Err），用户白填任务。按钮对项目会话诚实禁用。
describe('委派按钮项目会话禁用（BUG-20261204-012）', () => {
  function delegateBtn(w: { findAll: (s: string) => { text(): string; attributes(name?: string): any }[] }) {
    const btn = w.findAll('button').find((b: { text(): string }) => b.text().includes('委派'))
    expect(btn, '委派按钮必须渲染').toBeDefined()
    return btn!
  }

  it('项目会话 → disabled + title 诚实提示（projectId 精确匹配臂）', async () => {
    const store = useSessionStore()
    store.sessions = [{ id: 's1', channel: 'web', startTime: 't', lastTime: 't', messageCount: 0, firstMessage: '', model: 'm', projectId: 'p1' }]
    store.projects = [{ id: 'p1', name: '演示项目', path: 'C:/proj/a', created_at: '', running: false }]
    const w = await mountPanel('s1')
    const btn = delegateBtn(w)
    expect(btn.attributes('disabled')).toBeDefined()
    expect(btn.attributes('title')).toContain('项目会话不支持委派')
    w.unmount()
  })

  it('主对话组会话（无项目归属）→ 委派按钮可用（现状不变）', async () => {
    const w = await mountPanel('s1')
    const btn = delegateBtn(w)
    expect(btn.attributes('disabled')).toBeUndefined()
    expect(btn.attributes('title')).toContain('委派任务给子代理')
    w.unmount()
  })

  it('兜底臂：sessions 缺 projectId 但 identity project_path 与注册表相等 → 同样禁用', async () => {
    const store = useSessionStore()
    store.sessions = [{ id: 's1', channel: 'web', startTime: 't', lastTime: 't', messageCount: 0, firstMessage: '', model: 'm' }]
    store.projects = [{ id: 'p1', name: '演示项目', path: 'C:/proj/a', created_at: '', running: false }]
    // 默认 resourcesPayload 的 identity.summary.project_path = 'C:/proj/a'
    const w = await mountPanel('s1')
    const btn = delegateBtn(w)
    expect(btn.attributes('disabled')).toBeDefined()
    w.unmount()
  })
})
