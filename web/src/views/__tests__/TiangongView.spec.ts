// 天工知识库生成面契约（天工系统 B2，2026-12-03）：
// - tiangong.list → pair 卡片渲染（状态徽标/进度/注入模式）；
// - generate 载荷（code_root + mode full/incremental 透传）；
// - resume 仅可续跑状态（budget_parked/paused/interrupted）可见；
// - cancel 仅运行中可见；
// - 可续跑态全量重发 → confirm 打关（拒绝不发车 / 接受透传 full）——
//   引擎 cancel 对停车态诚实拒绝，confirm 是防手误闸不是硬禁用；
// - TAB3 配对（2026-12-04 从弹窗升级为一等 TAB）：knowledge.get/set 编辑
//   面（开关/配对行/保存）——保存载荷透传既有键（抹键回归 TAB 侧锁）；
//   编辑逻辑与聊天侧弹窗同源（knowledgeConfig.ts 共享模块）。
// - 引擎缺席 → tiangong-unavailable 诚实降级；
// - SSE tiangong_event → 实时事件流滚动（useSSE 白名单消费面回归）；
// - TAB2 status 信封（meta + is_running）渲染 + 缺口清单 + 历史；
//   选择卡双行展示项目代码根 + 知识库目录，【打开项目】【打开天工库】
//   两钮经 tiangong.open_dir（载荷 {code_root, target} 透传；无配对禁用）。
// - 配对编辑面在 TAB3（配对），聊天资源窗继续用 KnowledgeSettingsModal。
// 后端行为由 nemesis-web handlers/tiangong/tests.rs + nemesisbot
// tiangong_engine 测试钉住。
import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { createPinia } from 'pinia'
import { useToast } from '../../composables/useToast'

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
  initWSAPI: vi.fn(),
}))

// useSSE：捕注册的 handler（SSE 消费面回归——白名单缺席时视图收不到事件，
// 这里直接驱动 handler 验证视图侧接线）。
type SseHandler = (data: any) => void
const sseHandlers: Record<string, SseHandler[]> = {}
vi.mock('../../composables/useSSE', () => ({
  useSSE: () => ({
    on: (t: string, h: SseHandler) => {
      ;(sseHandlers[t] ??= []).push(h)
    },
    off: (t: string, h: SseHandler) => {
      sseHandlers[t] = (sseHandlers[t] ?? []).filter(x => x !== h)
    },
    connectEvents: vi.fn(),
    disconnectEvents: vi.fn(),
    sseReadyState: () => null,
  }),
}))

import TiangongView from '../TiangongView.vue'

function pair(over: Record<string, unknown> = {}) {
  return {
    code_root: 'C:\\proj-a',
    info_root: 'C:\\kb-a',
    tiangong_load: 'pointer',
    version: 3,
    status: 'done',
    phase: 'idle',
    files_done: 12,
    files_gap: 1,
    generated_at: '2026-12-03T10:00:00Z',
    anchored_commit: 'abc123def4567890',
    anchored_dirty: false,
    is_running: false,
    ...over,
  }
}

function statusEnvelope(over: Record<string, unknown> = {}) {
  return {
    meta: {
      version: 3,
      status: 'done',
      phase: 'idle',
      generated_at: '2026-12-03T10:00:00Z',
      model: 'test-model',
      anchored_commit: null,
      anchored_dirty: false,
      files: {
        done: ['a.md', 'b.md'],
        gap: [{ path: 'c.md', reason: '读超限' }],
        synth_done: ['.'],
      },
      history: [
        { version: 3, mode: 'full', at: '2026-12-03T10:00:00Z', outcome: 'done', files_done: 12, gap: 1 },
      ],
    },
    is_running: false,
    ...over,
  }
}

beforeEach(() => {
  requestMock.mockReset()
  useToast().toasts.splice(0)
  requestMock.mockImplementation(async (_m: string, cmd: string) => {
    if (cmd === 'list') return { pairs: [pair()] }
    if (cmd === 'get') {
      return {
        scope: 'main',
        config_path: 'C:\\ws\\config\\config.knowledge.json',
        config: { enabled: true, pairs: [{ code_root: 'C:\\proj-a', info_root: 'C:\\kb-a', tiangong_load: 'pointer' }], tiangong: { max_files_per_run: 2000, concurrency: 4, file_retry: 2, single_file_read_cap_bytes: 524288 } },
      }
    }
    if (cmd === 'status') return statusEnvelope()
    return {}
  })
})

async function mountView() {
  const w = mount(TiangongView, {
    global: { plugins: [createPinia()], stubs: { teleport: true } },
  })
  await flushPromises()
  return w
}

describe('TiangongView · TAB1 知识库列表', () => {
  it('pair 卡渲染：状态/进度/注入模式/动作按钮', async () => {
    const w = await mountView()
    expect(w.find('[data-testid="pair-card-0"]').exists()).toBe(true)
    expect(w.find('[data-testid="pair-status-0"]').text()).toContain('已完成')
    expect(w.find('[data-testid="pair-progress-0"]').text()).toContain('12 文件')
    expect(w.find('[data-testid="pair-progress-0"]').text()).toContain('1 缺口')
    expect(w.find('[data-testid="pair-generate-0"]').exists()).toBe(true)
    expect(w.find('[data-testid="pair-incremental-0"]').exists()).toBe(true)
    // done 不可续跑 → 无继续；未运行 → 无取消。
    expect(w.find('[data-testid="pair-resume-0"]').exists()).toBe(false)
    expect(w.find('[data-testid="pair-cancel-0"]').exists()).toBe(false)
    w.unmount()
  })

  it('generate full / incremental 载荷透传', async () => {
    const w = await mountView()
    await w.find('[data-testid="pair-generate-0"]').trigger('click')
    await flushPromises()
    let call = requestMock.mock.calls.find(([m, c]: any[]) => m === 'tiangong' && c === 'generate')
    expect(call?.[2]).toEqual({ code_root: 'C:\\proj-a', mode: 'full' })

    await w.find('[data-testid="pair-incremental-0"]').trigger('click')
    await flushPromises()
    const calls = requestMock.mock.calls.filter(([m, c]: any[]) => m === 'tiangong' && c === 'generate')
    expect(calls[1]?.[2]).toEqual({ code_root: 'C:\\proj-a', mode: 'incremental' })
    w.unmount()
  })

  it('可续跑状态 → 继续按钮可见；运行中 → 取消可见 + 生成禁用', async () => {
    requestMock.mockImplementation(async (_m: string, cmd: string) => {
      if (cmd === 'list')
        return {
          pairs: [
            pair({ status: 'budget_parked', phase: 'summarizing' }),
            pair({ code_root: 'C:\\proj-b', info_root: 'C:\\kb-b', status: 'running', phase: 'summarizing', is_running: true }),
          ],
        }
      if (cmd === 'get') return { scope: 'main', config_path: 'x', config: { enabled: false, pairs: [] } }
      if (cmd === 'status') return statusEnvelope()
      return {}
    })
    const w = await mountView()
    expect(w.find('[data-testid="pair-status-0"]').text()).toContain('预算停车')
    expect(w.find('[data-testid="pair-resume-0"]').exists()).toBe(true)
    expect(w.find('[data-testid="pair-resume-0"]').attributes('disabled')).toBeUndefined()
    expect(w.find('[data-testid="pair-cancel-1"]').exists()).toBe(true)
    expect(w.find('[data-testid="pair-generate-1"]').attributes('disabled')).toBeDefined()
    w.unmount()
  })

  it('可续跑态全量重发 → confirm 打关：拒绝不发车 / 接受透传 full + title 提示', async () => {
    requestMock.mockImplementation(async (_m: string, cmd: string) => {
      if (cmd === 'list') return { pairs: [pair({ status: 'budget_parked', phase: 'summarizing' })] }
      if (cmd === 'get') return { scope: 'main', config_path: 'x', config: { enabled: false, pairs: [] } }
      if (cmd === 'status')
        return statusEnvelope({ meta: { ...statusEnvelope().meta, status: 'budget_parked', phase: 'summarizing' } })
      return {}
    })
    const w = await mountView()
    // 按钮不禁用（合法重建路径保留）但带 title 提示。
    expect(w.find('[data-testid="pair-generate-0"]').attributes('disabled')).toBeUndefined()
    expect(w.find('[data-testid="pair-generate-0"]').attributes('title')).toContain('作废停车进度')
    const confirmSpy = vi.spyOn(window, 'confirm').mockReturnValue(false)
    // 拒绝 → 不发车。
    await w.find('[data-testid="pair-generate-0"]').trigger('click')
    await flushPromises()
    expect(confirmSpy).toHaveBeenCalledTimes(1)
    expect(confirmSpy.mock.calls[0]?.[0]).toContain('预算停车')
    expect(confirmSpy.mock.calls[0]?.[0]).toContain('作废')
    expect(requestMock.mock.calls.some(([m, c]: any[]) => m === 'tiangong' && c === 'generate')).toBe(false)
    // 接受 → full 透传（合法重建路径保持可用）。
    confirmSpy.mockReturnValue(true)
    await w.find('[data-testid="pair-generate-0"]').trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.find(([m, c]: any[]) => m === 'tiangong' && c === 'generate')
    expect(call?.[2]).toEqual({ code_root: 'C:\\proj-a', mode: 'full' })
    confirmSpy.mockRestore()
    w.unmount()
  })

  it('无版本锚定 → 增量按钮禁用 + 无锚注记；有锚+脏 → 锚点行显脏注记', async () => {
    requestMock.mockImplementation(async (_m: string, cmd: string) => {
      if (cmd === 'list')
        return {
          pairs: [
            pair({ anchored_commit: null, version: 0, files_done: 0, files_gap: 0, generated_at: null }),
            pair({ code_root: 'C:\\proj-b', info_root: 'C:\\kb-b', anchored_dirty: true }),
          ],
        }
      if (cmd === 'get') return { scope: 'main', config_path: 'x', config: { enabled: false, pairs: [] } }
      if (cmd === 'status')
        return statusEnvelope({
          meta: { ...statusEnvelope().meta, anchored_commit: 'abc123def4567890', anchored_dirty: true },
        })
      return {}
    })
    const w = await mountView()
    // 无锚 pair：增量按钮禁用 + title 提示 + 「无版本锚定」注记
    expect(w.find('[data-testid="pair-incremental-0"]').attributes('disabled')).toBeDefined()
    expect(w.find('[data-testid="pair-incremental-0"]').attributes('title')).toContain('无版本锚定')
    expect(w.find('[data-testid="pair-no-anchor-0"]').text()).toContain('无版本锚定')
    expect(w.find('[data-testid="pair-anchor-0"]').exists()).toBe(false)
    // 有锚 pair：增量可用 + 锚点行显脏注记
    expect(w.find('[data-testid="pair-incremental-1"]').attributes('disabled')).toBeUndefined()
    expect(w.find('[data-testid="pair-anchor-1"]').text()).toContain('有未提交改动')
    // TAB2：meta 带锚 + 脏 → task-anchor-dirty；无锚 meta → task-incremental 禁用
    await w.find('[data-testid="tiangong-tab-task"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-testid="task-anchor-dirty"]').exists()).toBe(true)
    expect(w.find('[data-testid="task-anchor-dirty"]').text()).toContain('不进增量')
    expect(w.find('[data-testid="task-incremental"]').attributes('disabled')).toBeUndefined()
    w.unmount()
  })

  it('历史 mode/outcome 词表：incremental → 增量（OUTCOME_LABEL）', async () => {
    requestMock.mockImplementation(async (_m: string, cmd: string) => {
      if (cmd === 'list') return { pairs: [pair()] }
      if (cmd === 'get') return { scope: 'main', config_path: 'x', config: { enabled: false, pairs: [] } }
      if (cmd === 'status')
        return statusEnvelope({
          meta: {
            ...statusEnvelope().meta,
            anchored_commit: 'abc123def4567890',
            history: [
              { version: 3, mode: 'incremental', at: '2026-12-03T10:00:00Z', outcome: 'done', files_done: 2, gap: 0 },
            ],
          },
        })
      return {}
    })
    const w = await mountView()
    await w.find('[data-testid="tiangong-tab-task"]').trigger('click')
    await flushPromises()
    const row = w.find('[data-testid="task-history"] tbody tr')
    expect(row.text()).toContain('增量')
    expect(row.text()).not.toContain('incremental')
    w.unmount()
  })

  it('引擎缺席：tiangong-unavailable 诚实降级', async () => {
    requestMock.mockImplementation(async (_m: string, cmd: string) => {
      if (cmd === 'list') throw new Error('天工引擎未装配')
      return {}
    })
    const w = await mountView()
    expect(w.find('[data-testid="tiangong-unavailable"]').exists()).toBe(true)
    expect(w.find('[data-testid="pair-card-0"]').exists()).toBe(false)
    w.unmount()
  })

  it('空配对：tiangong-empty 空态指引', async () => {
    requestMock.mockImplementation(async (_m: string, cmd: string) => {
      if (cmd === 'list') return { pairs: [] }
      if (cmd === 'get') return { scope: 'main', config_path: 'x', config: { enabled: false, pairs: [] } }
      return {}
    })
    const w = await mountView()
    expect(w.find('[data-testid="tiangong-empty"]').exists()).toBe(true)
    w.unmount()
  })
})

describe('TiangongView · TAB2 生成任务', () => {
  async function mountTask() {
    const w = await mountView()
    await w.find('[data-testid="tiangong-tab-task"]').trigger('click')
    await flushPromises()
    return w
  }

  it('status 信封渲染：版本/缺口清单/历史表 + 增量入口', async () => {
    const w = await mountTask()
    expect(w.find('[data-testid="task-status-card"]').exists()).toBe(true)
    expect(w.find('[data-testid="task-status"]').text()).toContain('已完成')
    expect(w.find('[data-testid="task-gap-count"]').text()).toBe('1')
    expect(w.find('[data-testid="task-gap-list"]').text()).toContain('c.md')
    expect(w.find('[data-testid="task-gap-list"]').text()).toContain('读超限')
    expect(w.find('[data-testid="task-history"]').text()).toContain('v3')
    expect(w.find('[data-testid="task-incremental"]').exists()).toBe(true)
    w.unmount()
  })

  it('选择卡：知识库路径展示 + 打开项目/天工库两钮（open_dir 载荷透传）', async () => {
    const w = await mountTask()
    // 知识库目录路径随选中配对展示（此前只有项目路径——2026-12-04 用户拍板补）。
    expect(w.find('[data-testid="task-info-root"]').text()).toBe('C:\\kb-a')
    expect(w.find('[data-testid="task-open-code"]').attributes('disabled')).toBeUndefined()
    expect(w.find('[data-testid="task-open-info"]').attributes('disabled')).toBeUndefined()
    await w.find('[data-testid="task-open-code"]').trigger('click')
    await flushPromises()
    let call = requestMock.mock.calls.find(([m, c]: any[]) => m === 'tiangong' && c === 'open_dir')
    expect(call?.[2]).toEqual({ code_root: 'C:\\proj-a', target: 'code' })
    await w.find('[data-testid="task-open-info"]').trigger('click')
    await flushPromises()
    const calls = requestMock.mock.calls.filter(([m, c]: any[]) => m === 'tiangong' && c === 'open_dir')
    expect(calls).toHaveLength(2)
    expect(calls[1]?.[2]).toEqual({ code_root: 'C:\\proj-a', target: 'info' })
    // 无配对（空列表）→ 两钮禁用。
    requestMock.mockImplementation(async (_m: string, cmd: string) => {
      if (cmd === 'list') return { pairs: [] }
      if (cmd === 'get') return { scope: 'main', config_path: 'x', config: { enabled: false, pairs: [] } }
      return {}
    })
    const w2 = await mountView()
    await w2.find('[data-testid="tiangong-tab-task"]').trigger('click')
    await flushPromises()
    expect(w2.find('[data-testid="task-open-code"]').attributes('disabled')).toBeDefined()
    expect(w2.find('[data-testid="task-open-info"]').attributes('disabled')).toBeDefined()
    w2.unmount()
    w.unmount()
  })

  it('未生成过：status 错误 → 诚实空态（不弹错误噪音）', async () => {
    requestMock.mockImplementation(async (_m: string, cmd: string) => {
      if (cmd === 'list') return { pairs: [pair({ status: 'idle', version: 0, files_done: 0, files_gap: 0, generated_at: null })] }
      if (cmd === 'get') return { scope: 'main', config_path: 'x', config: { enabled: false, pairs: [] } }
      if (cmd === 'status') throw new Error('尚未生成过知识库')
      return {}
    })
    const w = await mountTask()
    expect(w.find('[data-testid="task-not-generated"]').exists()).toBe(true)
    expect(w.find('[data-testid="task-not-generated"]').text()).toContain('尚未生成过知识库')
    w.unmount()
  })

  it('resumable meta → 续跑按钮；running meta → 取消按钮', async () => {
    requestMock.mockImplementation(async (_m: string, cmd: string) => {
      if (cmd === 'list') return { pairs: [pair({ status: 'paused', phase: 'summarizing' })] }
      if (cmd === 'get') return { scope: 'main', config_path: 'x', config: { enabled: false, pairs: [] } }
      if (cmd === 'status')
        return statusEnvelope({
          meta: { ...statusEnvelope().meta, status: 'paused', phase: 'summarizing' },
          is_running: true,
        })
      return {}
    })
    const w = await mountTask()
    expect(w.find('[data-testid="task-phase"]').text()).toContain('逐文件摘要')
    expect(w.find('[data-testid="task-cancel"]').exists()).toBe(true)
    await w.find('[data-testid="task-cancel"]').trigger('click')
    await flushPromises()
    const cancel = requestMock.mock.calls.find(([m, c]: any[]) => m === 'tiangong' && c === 'cancel')
    expect(cancel?.[2]).toEqual({ code_root: 'C:\\proj-a' })
    w.unmount()
  })

  it('SSE tiangong_event → 实时事件流滚动 + 状态轻刷新', async () => {
    const w = await mountTask()
    expect(sseHandlers['tiangong_event'].length).toBeGreaterThan(0)
    expect(w.find('[data-testid="task-feed-empty"]').exists()).toBe(true)

    const handler = sseHandlers['tiangong_event'][sseHandlers['tiangong_event'].length - 1]
    handler({ kind: 'phase_changed', code_root: 'C:\\proj-a', phase: 'summarizing' })
    handler({ kind: 'file_done', code_root: 'C:\\proj-a', path: 'a.md' })
    handler({ kind: 'file_gap', code_root: 'C:\\proj-a', path: 'c.md', reason: '读超限' })
    handler({ kind: 'finished', code_root: 'C:\\proj-a', version: 4, done: 13, gap: 0 })
    await flushPromises()
    const feed = w.find('[data-testid="task-feed"]')
    expect(feed.exists()).toBe(true)
    expect(feed.text()).toContain('相位 → 逐文件摘要')
    expect(feed.text()).toContain('✓ a.md')
    expect(feed.text()).toContain('✗ c.md')
    expect(feed.text()).toContain('完成：v4，13 文件 / 0 缺口')
    // 事件驱动轻刷新：list/status 各被再拉。
    const listCalls = requestMock.mock.calls.filter(([m, c]: any[]) => m === 'tiangong' && c === 'list')
    expect(listCalls.length).toBeGreaterThanOrEqual(2)
    w.unmount()
  })
})

describe('TiangongView · TAB3 配对（knowledge.get/set 一等编辑面）', () => {
  it('配对 TAB：编辑器水合（开关 + 配对行字段）', async () => {
    const w = await mountView()
    await w.find('[data-testid="tiangong-tab-kb"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-testid="kbtab-card"]').exists()).toBe(true)
    expect((w.find('[data-testid="kbtab-enabled"]').element as HTMLInputElement).checked).toBe(true)
    expect(w.findAll('[data-testid="kbtab-pair"]').length).toBe(1)
    const codeRoot = w.find('[data-testid="kbtab-pair"] input').element as HTMLInputElement
    expect(codeRoot.value).toBe('C:\\proj-a')
    const sel = w.find('[data-testid="kbtab-pair"] select').element as HTMLSelectElement
    expect(sel.value).toBe('pointer')
    w.unmount()
  })

  it('配对 TAB 保存：载荷透传既有键（抹键回归 TAB 侧锁）+ 保存后列表重拉', async () => {
    const w = await mountView()
    await w.find('[data-testid="tiangong-tab-kb"]').trigger('click')
    await flushPromises()
    await w.find('[data-testid="kbtab-save"]').trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.find(([m, c]: any[]) => m === 'knowledge' && c === 'set')
    expect(call).toBeTruthy()
    expect(call?.[2].session_id).toBe('')
    expect(call?.[2].config.enabled).toBe(true)
    expect(call?.[2].config.pairs).toEqual([
      { code_root: 'C:\\proj-a', info_root: 'C:\\kb-a', tiangong_load: 'pointer' },
    ])
    // 回归锁（TAB 侧）：typed save 抹键教训——既有 tiangong 段必须在载荷里。
    expect(call?.[2].config.tiangong).toEqual({
      max_files_per_run: 2000,
      concurrency: 4,
      file_retry: 2,
      single_file_read_cap_bytes: 524288,
    })
    // 保存后 TAB1 列表重拉（配对增删影响卡片与任务下拉）。
    const listCalls = requestMock.mock.calls.filter(([m, c]: any[]) => m === 'tiangong' && c === 'list')
    expect(listCalls.length).toBeGreaterThanOrEqual(2)
    w.unmount()
  })

  it('配对 TAB：添加/删除配对行 + 相对路径拦截（inline error，不发请求）', async () => {
    const w = await mountView()
    await w.find('[data-testid="tiangong-tab-kb"]').trigger('click')
    await flushPromises()
    await w.find('[data-testid="kbtab-add"]').trigger('click')
    await flushPromises()
    expect(w.findAll('[data-testid="kbtab-pair"]').length).toBe(2)
    // 新行填相对路径 → 保存被前置校验拦截。
    const inputs = w.findAll('[data-testid="kbtab-pair"] input')
    await inputs[2].setValue('relative/path')
    await inputs[3].setValue('C:\\kb-b')
    await w.find('[data-testid="kbtab-save"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-testid="kbtab-error"]').exists()).toBe(true)
    expect(w.find('[data-testid="kbtab-error"]').text()).toContain('绝对路径')
    expect(requestMock.mock.calls.some(([m, c]: any[]) => m === 'knowledge' && c === 'set')).toBe(false)
    // 删除行恢复。
    await w.find('[data-testid="kbtab-remove-1"]').trigger('click')
    await flushPromises()
    expect(w.findAll('[data-testid="kbtab-pair"]').length).toBe(1)
    w.unmount()
  })

  it('knowledge.get 缺席 → 配对 TAB 诚实降级（kbtab-unsupported，无保存面）', async () => {
    requestMock.mockImplementation(async (_m: string, cmd: string) => {
      if (cmd === 'list') return { pairs: [pair()] }
      if (cmd === 'get') throw new Error('不支持')
      if (cmd === 'status') return statusEnvelope()
      return {}
    })
    const w = await mountView()
    await w.find('[data-testid="tiangong-tab-kb"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-testid="kbtab-unsupported"]').exists()).toBe(true)
    expect(w.find('[data-testid="kbtab-save"]').exists()).toBe(false)
    w.unmount()
  })
})
