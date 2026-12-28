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
// - TAB2 历史备份（2026-12-04 第二轮自查 P4/P5）：tiangong.backups 清单
//   渲染（版本/时间/大小/归属）+ 孤儿徽标（matched=null）+ 孤儿恢复禁用；
//   恢复/删除 confirm 打关 + 载荷透传（{code_root, archive} / {archive}）；
//   SSE task_started → 备份清单重拉（引擎备份先于事件落盘）。
// - 配对编辑面在 TAB3（配对），聊天资源窗继续用 KnowledgeSettingsModal。
// - TAB3 作用域路由 + 乱序响应守卫（2026-12-07 发现① / 2026-12-08 三轮）：
//   下拉切到项目作用域 → knowledge.get 走 project_id 臂、保存走 project_id 臂
//   （session_id 置空）；快速连切时晚到的旧作用域响应（成功/失败两臂）不得
//   覆写当前作用域编辑态；保存在途期间切作用域，旧作用域合并结果不得盖掉
//   新作用域水合基座（kbLoadSeq 加载代次守卫的回归锁）。e2e home 无注册
//   项目、下拉恒只有主工作区一项——作用域切换只有这里钉。
// - TAB3 切作用域的未保存修改守卫（2026-12-08 三轮第六项发现）：切换 =
//   编辑态被目标作用域盘上配置整体替换——水合/保存即基线（savedPairRows
//   与保存载荷同构），脏态切换 confirm 打关、拒绝拨回且修改保留；保存
//   成功重锚基线（切换不再打关）、保存在途期间的新编辑仍是未保存修改。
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

/** 作用域夹具（TAB3 作用域路由回归锁共用，2026-12-08 三轮）：注册项目 p1；
 *  knowledge.get 按臂分派——`{ session_id: '' }` = main、`{ project_id }` = 项目。
 *  `gates.holdNextMainGet` / `gates.holdNextSet` 置 true = 恰好下一次对应请求
 *  挂起（消费即复位），由 releaseMain / rejectMain / releaseSet 放行；
 *  `gates.failNextSet` 置 true = 恰好下一次 set 抛错（保存失败臂）。 */
const SCOPE_MAIN = { code: 'C:\\proj-main', kb: 'C:\\kb-main', maxFiles: 2000 }
const SCOPE_P1 = { code: 'C:\\proj-p1', kb: 'C:\\kb-p1', maxFiles: 777 }

function kbInfoOf(s: { code: string; kb: string; maxFiles: number }, scope: string) {
  return {
    scope,
    config_path: `C:\\ws\\${scope}\\config\\config.knowledge.json`,
    config: {
      enabled: true,
      pairs: [{ code_root: s.code, info_root: s.kb, tiangong_load: 'pointer' }],
      tiangong: {
        max_files_per_run: s.maxFiles,
        concurrency: 4,
        file_retry: 2,
        single_file_read_cap_bytes: 524288,
      },
    },
  }
}

function installScopeMock() {
  let releaseMain: () => void = () => {}
  let rejectMain: (e: unknown) => void = () => {}
  let releaseSet: () => void = () => {}
  const mainGate = new Promise<void>((resolve, reject) => {
    releaseMain = resolve
    rejectMain = reject
  })
  const setGate = new Promise<void>(resolve => {
    releaseSet = resolve
  })
  const gates = { holdNextMainGet: false, holdNextSet: false, failNextSet: false }
  const calls: { module: string; cmd: string; data: any }[] = []
  requestMock.mockImplementation(async (m: string, cmd: string, data?: any) => {
    calls.push({ module: m, cmd, data })
    if (m === 'projects' && cmd === 'list') {
      return {
        projects: [{ id: 'p1', name: '项目P1', path: 'C:\\proj-p1', enabled: true }],
        count: 1,
      }
    }
    if (m === 'tiangong' && cmd === 'list') return { pairs: [pair()] }
    if (m === 'tiangong' && cmd === 'status') return statusEnvelope()
    if (m === 'knowledge' && cmd === 'get') {
      const isMain = data?.project_id === undefined
      if (isMain && gates.holdNextMainGet) {
        gates.holdNextMainGet = false
        await mainGate
      }
      return isMain ? kbInfoOf(SCOPE_MAIN, 'main') : kbInfoOf(SCOPE_P1, 'project')
    }
    if (m === 'knowledge' && cmd === 'set') {
      if (gates.failNextSet) {
        gates.failNextSet = false
        throw new Error('保存失败（模拟）')
      }
      if (gates.holdNextSet) {
        gates.holdNextSet = false
        await setGate
      }
      return data.config
    }
    return {}
  })
  return {
    gates,
    calls,
    releaseMain: () => releaseMain(),
    rejectMain: (e: unknown) => rejectMain(e),
    releaseSet: () => releaseSet(),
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
      // enabled:true（2026-12-07 作用域总开关门控后）：本例断言的是「可续跑态
      // 重发 confirm 打关」，须越过作用域未启用的按钮禁用闸才能触达。
      if (cmd === 'get') return { scope: 'main', config_path: 'x', config: { enabled: true, pairs: [] } }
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

  it('作用域总开关未启用 → 生成/增量禁用 + title 作用域文案（2026-12-07 发现⑤门控）', async () => {
    requestMock.mockImplementation(async (_m: string, cmd: string) => {
      if (cmd === 'list') return { pairs: [pair()] }
      if (cmd === 'get') return { scope: 'main', config_path: 'x', config: { enabled: false, pairs: [] } }
      if (cmd === 'status') return statusEnvelope()
      return {}
    })
    const w = await mountView()
    // 作用域徽标 title 提示未启用。
    expect(w.find('[data-testid="pair-scope-0"]').attributes('title')).toContain('知识库功能未启用')
    // 生成/增量双双禁用 + title 带作用域名（main 作用域展示「主工作区」）。
    expect(w.find('[data-testid="pair-generate-0"]').attributes('disabled')).toBeDefined()
    expect(w.find('[data-testid="pair-generate-0"]').attributes('title')).toContain('作用域「主工作区」知识库功能未启用')
    expect(w.find('[data-testid="pair-incremental-0"]').attributes('disabled')).toBeDefined()
    expect(w.find('[data-testid="pair-incremental-0"]').attributes('title')).toContain('作用域「主工作区」知识库功能未启用')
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
      // enabled:true（2026-12-07 作用域总开关门控后）：本例断言的是「无版本
      // 锚定」的增量禁用 title，须越过作用域未启用的闸（否则 title 被门控
      // 文案占据）。
      if (cmd === 'get') return { scope: 'main', config_path: 'x', config: { enabled: true, pairs: [] } }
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

  it('stall 停车：pause_reason 注记可见；无原因（done 态）不渲染', async () => {
    // ① 限流死局根修观察面（2026-12-04 边界批）：paused + pause_reason
    // 在场（status 投影整体序列化自动透出），指引点「继续」续跑。
    const w0 = await mountTask()
    expect(w0.find('[data-testid="task-pause-reason"]').exists()).toBe(false)
    w0.unmount()
    requestMock.mockImplementation(async (_m: string, cmd: string) => {
      if (cmd === 'list') return { pairs: [pair()] }
      if (cmd === 'status')
        return statusEnvelope({
          meta: {
            ...statusEnvelope().meta,
            status: 'paused',
            phase: 'synthesizing',
            pause_reason: 'LLM 调用重试耗尽（限流/上游故障），可续跑',
          },
        })
      return {}
    })
    const w = await mountTask()
    const note = w.find('[data-testid="task-pause-reason"]')
    expect(note.exists()).toBe(true)
    expect(note.text()).toContain('LLM 调用重试耗尽')
    expect(note.text()).toContain('继续')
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

describe('TiangongView · TAB2 历史备份（P4/P5 第二轮自查）', () => {
  function backupRows() {
    return [
      {
        archive: 'C__proj-a_v000001_20261204-153012.123.zip',
        matched_code_root: 'C:\\proj-a',
        version: 1,
        created_at: '20261204-153012.123',
        size_bytes: 2048,
      },
      {
        archive: 'orphan_v000001_2026.zip',
        matched_code_root: null,
        version: null,
        created_at: null,
        size_bytes: 8,
      },
    ]
  }

  async function mountWithBackups(confirmRetVal = false) {
    const confirmSpy = vi.spyOn(window, 'confirm').mockReturnValue(confirmRetVal)
    requestMock.mockImplementation(async (_m: string, cmd: string) => {
      if (cmd === 'list') return { pairs: [pair()] }
      if (cmd === 'get') return { scope: 'main', config_path: 'x', config: { enabled: false, pairs: [] } }
      if (cmd === 'status') return statusEnvelope()
      if (cmd === 'backups') return { backups: backupRows() }
      return {}
    })
    const w = await mountView()
    await w.find('[data-testid="tiangong-tab-task"]').trigger('click')
    await flushPromises()
    return { w, confirmSpy }
  }

  it('备份表渲染：版本/大小/归属 + 孤儿徽标 + 孤儿恢复禁用', async () => {
    const { w, confirmSpy } = await mountWithBackups()
    expect(w.find('[data-testid="task-backups-card"]').exists()).toBe(true)
    const rows = w.findAll('[data-testid^="backup-row-"]')
    expect(rows).toHaveLength(2)
    // 实配对行：版本 + 归属（取尾段名）。
    expect(rows[0].text()).toContain('v1')
    expect(rows[0].text()).toContain('proj-a')
    expect(rows[0].text()).not.toContain('归属待确认')
    expect(rows[0].find('button').attributes('disabled')).toBeUndefined()
    // 孤儿行：徽标 + 恢复禁用 + title 说明；删除钮仍可用。
    expect(rows[1].find('[data-testid="backup-orphan"]').exists()).toBe(true)
    expect(rows[1].text()).toContain('归属待确认')
    const orphanBtns = rows[1].findAll('button')
    expect(orphanBtns[0].attributes('disabled')).toBeDefined()
    expect(orphanBtns[0].attributes('title')).toContain('无法确认备份归属')
    expect(orphanBtns[1].attributes('disabled')).toBeUndefined()
    w.unmount()
    confirmSpy.mockRestore()
  })

  it('备份空态与错误态（诚实降级）', async () => {
    // 空清单 → 空态指引（首次全量重建时自动创建）。
    requestMock.mockImplementation(async (_m: string, cmd: string) => {
      if (cmd === 'list') return { pairs: [pair()] }
      if (cmd === 'get') return { scope: 'main', config_path: 'x', config: { enabled: false, pairs: [] } }
      if (cmd === 'status') return statusEnvelope()
      return {}
    })
    const w = await mountView()
    await w.find('[data-testid="tiangong-tab-task"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-testid="task-backups-empty"]').exists()).toBe(true)
    w.unmount()
    // 清单失败 → 错误文案落 backupsError（不弹 toast 噪音）。
    requestMock.mockImplementation(async (_m: string, cmd: string) => {
      if (cmd === 'list') return { pairs: [pair()] }
      if (cmd === 'get') return { scope: 'main', config_path: 'x', config: { enabled: false, pairs: [] } }
      if (cmd === 'status') return statusEnvelope()
      if (cmd === 'backups') throw new Error('引擎未装配')
      return {}
    })
    const w2 = await mountView()
    await w2.find('[data-testid="tiangong-tab-task"]').trigger('click')
    await flushPromises()
    expect(w2.find('[data-testid="task-backups-error"]').exists()).toBe(true)
    expect(w2.find('[data-testid="task-backups-error"]').text()).toContain('引擎未装配')
    w2.unmount()
  })

  it('恢复 confirm 打关：拒绝不发 / 接受透传 {code_root, archive}', async () => {
    const { w, confirmSpy } = await mountWithBackups(false)
    const rows = w.findAll('[data-testid^="backup-row-"]')
    const restoreBtn = rows[0].findAll('button')[0]
    // 拒绝 → 不发。
    await restoreBtn.trigger('click')
    await flushPromises()
    expect(confirmSpy).toHaveBeenCalledTimes(1)
    expect(confirmSpy.mock.calls[0]?.[0]).toContain('覆盖知识库目录')
    expect(confirmSpy.mock.calls[0]?.[0]).toContain('自动 zip 备份')
    expect(requestMock.mock.calls.some(([m, c]: any[]) => m === 'tiangong' && c === 'backup_restore')).toBe(false)
    // 接受 → 载荷透传。
    confirmSpy.mockReturnValue(true)
    await restoreBtn.trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.find(([m, c]: any[]) => m === 'tiangong' && c === 'backup_restore')
    expect(call?.[2]).toEqual({ code_root: 'C:\\proj-a', archive: 'C__proj-a_v000001_20261204-153012.123.zip' })
    // 孤儿恢复：disabled 挡住（点击不发请求、confirm 不弹）。
    confirmSpy.mockClear()
    const orphanRestore = w.findAll('[data-testid^="backup-row-"]')[1].findAll('button')[0]
    await orphanRestore.trigger('click')
    await flushPromises()
    expect(confirmSpy).not.toHaveBeenCalled()
    expect(requestMock.mock.calls.filter(([m, c]: any[]) => m === 'tiangong' && c === 'backup_restore')).toHaveLength(1)
    w.unmount()
    confirmSpy.mockRestore()
  })

  it('删除 confirm 打关：拒绝不发 / 接受透传 {archive}（孤儿可删）', async () => {
    const { w, confirmSpy } = await mountWithBackups(false)
    const rows = w.findAll('[data-testid^="backup-row-"]')
    // 孤儿删除：confirm 拒绝 → 不发。
    const orphanDelete = rows[1].findAll('button')[1]
    await orphanDelete.trigger('click')
    await flushPromises()
    expect(confirmSpy).toHaveBeenCalledTimes(1)
    expect(confirmSpy.mock.calls[0]?.[0]).toContain('orphan_v000001_2026.zip')
    expect(requestMock.mock.calls.some(([m, c]: any[]) => m === 'tiangong' && c === 'backup_delete')).toBe(false)
    // 接受 → {archive} 透传。
    confirmSpy.mockReturnValue(true)
    await orphanDelete.trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.find(([m, c]: any[]) => m === 'tiangong' && c === 'backup_delete')
    expect(call?.[2]).toEqual({ archive: 'orphan_v000001_2026.zip' })
    w.unmount()
    confirmSpy.mockRestore()
  })

  it('SSE task_started → 备份清单重拉（引擎备份先于事件落盘）', async () => {
    const { w, confirmSpy } = await mountWithBackups()
    const before = requestMock.mock.calls.filter(([m, c]: any[]) => m === 'tiangong' && c === 'backups').length
    expect(before).toBeGreaterThanOrEqual(1)
    const handler = sseHandlers['tiangong_event'][sseHandlers['tiangong_event'].length - 1]
    handler({ kind: 'task_started', code_root: 'C:\\proj-a', mode: 'full' })
    await flushPromises()
    const after = requestMock.mock.calls.filter(([m, c]: any[]) => m === 'tiangong' && c === 'backups').length
    expect(after).toBeGreaterThan(before)
    // 非 task_started 事件不陪跑备份扫描（file_done 高频不刷备份）。
    const mid = after
    handler({ kind: 'file_done', code_root: 'C:\\proj-a', path: 'a.md' })
    await flushPromises()
    const end = requestMock.mock.calls.filter(([m, c]: any[]) => m === 'tiangong' && c === 'backups').length
    expect(end).toBe(mid)
    w.unmount()
    confirmSpy.mockRestore()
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
    // 删除行：非空行（填过内容的编辑行也算实配对）→ confirm 打关。
    const confirmSpy = vi.spyOn(window, 'confirm').mockReturnValue(false)
    await w.find('[data-testid="kbtab-remove-1"]').trigger('click')
    await flushPromises()
    expect(confirmSpy).toHaveBeenCalledTimes(1)
    expect(w.findAll('[data-testid="kbtab-pair"]').length).toBe(2)
    // 接受 → 行移除。
    confirmSpy.mockReturnValue(true)
    await w.find('[data-testid="kbtab-remove-1"]').trigger('click')
    await flushPromises()
    expect(w.findAll('[data-testid="kbtab-pair"]').length).toBe(1)
    // 实配对删除同样打关（P5 孤儿备份出口提示）：拒绝 → 行保留。
    confirmSpy.mockReturnValue(false)
    await w.find('[data-testid="kbtab-remove-0"]').trigger('click')
    await flushPromises()
    expect(confirmSpy).toHaveBeenCalledTimes(3)
    expect(confirmSpy.mock.calls[2]?.[0]).toContain('孤儿')
    expect(w.findAll('[data-testid="kbtab-pair"]').length).toBe(1)
    // 接受 → 行移除。
    confirmSpy.mockReturnValue(true)
    await w.find('[data-testid="kbtab-remove-0"]').trigger('click')
    await flushPromises()
    expect(w.findAll('[data-testid="kbtab-pair"]').length).toBe(0)
    confirmSpy.mockRestore()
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

  // ── 作用域路由 + 乱序响应守卫（三轮竞态修复的回归锁）──────────────────
  // 两份作用域配置的配对与 tiangong.max_files_per_run 都不同：配对行指认
  // 编辑态归属，透传段指认 kbInfo 基座归属——两类写穿各有断言面。

  it.each([
    ['成功', 'resolve'],
    ['失败', 'reject'],
  ] as const)(
    '作用域快速连切：晚到的旧作用域 knowledge.get %s 不得覆写当前作用域编辑态',
    async (_label, outcome) => {
      const fx = installScopeMock()
      const w = await mountView()
      await w.find('[data-testid="tiangong-tab-kb"]').trigger('click')
      await flushPromises()
      const select = w.find('[data-testid="kb-scope-select"]')
      const codeRoots = () =>
        w.findAll('[data-testid="kbtab-pair"]').map(r => (r.find('input').element as HTMLInputElement).value)
      // 下拉 = 主工作区 + 注册项目；切到 p1 → get 走 project_id 臂，编辑态水合项目配置。
      expect(select.findAll('option').map(o => o.attributes('value'))).toEqual(['main', 'p1'])
      await select.setValue('p1')
      await flushPromises()
      expect(codeRoots()).toEqual(['C:\\proj-p1'])
      const projGets = fx.calls.filter(c => c.module === 'knowledge' && c.cmd === 'get' && c.data?.project_id === 'p1')
      expect(projGets.length).toBe(1)

      // main → p1 快速连切：main 的 get 慢（挂起），p1 的 get 先回并水合。
      fx.gates.holdNextMainGet = true
      await select.setValue('main')
      await select.setValue('p1')
      await flushPromises()
      expect(codeRoots()).toEqual(['C:\\proj-p1'])
      // main 的响应此刻才晚到——过期代次必须被丢弃。
      if (outcome === 'resolve') fx.releaseMain()
      else fx.rejectMain(new Error('boom'))
      await flushPromises()
      // 成功晚到不得把 main 配对写进编辑态（下一次保存 = 跨作用域写穿）；
      // 失败晚到不得把编辑面打成「不可用」。
      expect(w.find('[data-testid="kbtab-unsupported"]').exists()).toBe(false)
      expect(codeRoots()).toEqual(['C:\\proj-p1'])

      // 保存 → 落 p1 作用域；配对与透传段都是 p1 自己的。
      await w.find('[data-testid="kbtab-save"]').trigger('click')
      await flushPromises()
      const setCalls = fx.calls.filter(c => c.module === 'knowledge' && c.cmd === 'set')
      expect(setCalls.length).toBe(1)
      expect(setCalls[0]?.data.session_id).toBe('')
      expect(setCalls[0]?.data.project_id).toBe('p1')
      expect(setCalls[0]?.data.config.pairs).toEqual([
        { code_root: 'C:\\proj-p1', info_root: 'C:\\kb-p1', tiangong_load: 'pointer' },
      ])
      expect(setCalls[0]?.data.config.tiangong.max_files_per_run).toBe(777)
      w.unmount()
    },
  )

  it('保存在途期间切作用域：旧作用域合并结果不得盖掉新作用域的水合基座', async () => {
    const fx = installScopeMock()
    fx.gates.holdNextSet = true
    const w = await mountView()
    await w.find('[data-testid="tiangong-tab-kb"]').trigger('click')
    await flushPromises()
    // main 作用域发起保存（set 在途挂起）。
    await w.find('[data-testid="kbtab-save"]').trigger('click')
    await flushPromises()
    const sets = () => fx.calls.filter(c => c.module === 'knowledge' && c.cmd === 'set')
    expect(sets().length).toBe(1)
    expect(sets()[0]?.data.session_id).toBe('')
    expect(sets()[0]?.data.project_id).toBeUndefined()
    // 在途期间切到 p1 → 编辑态与 kbInfo 基座都水合 p1 配置。
    await w.find('[data-testid="kb-scope-select"]').setValue('p1')
    await flushPromises()
    // 在途保存此刻才回——回灌必须因代次过期而跳过。
    fx.releaseSet()
    await flushPromises()
    expect((w.find('[data-testid="kbtab-save"]').element as HTMLButtonElement).disabled).toBe(false)
    // p1 作用域保存：载荷的透传段必须是 p1 自己的（无守卫 = main 的合并结果
    // 盖掉基座 → p1 的 config 被 spread 上 main 的 max_files_per_run=2000）。
    await w.find('[data-testid="kbtab-save"]').trigger('click')
    await flushPromises()
    expect(sets().length).toBe(2)
    expect(sets()[1]?.data.session_id).toBe('')
    expect(sets()[1]?.data.project_id).toBe('p1')
    expect(sets()[1]?.data.config.pairs).toEqual([
      { code_root: 'C:\\proj-p1', info_root: 'C:\\kb-p1', tiangong_load: 'pointer' },
    ])
    expect(sets()[1]?.data.config.tiangong.max_files_per_run).toBe(777)
    w.unmount()
  })

  // ── 切作用域的未保存修改守卫（2026-12-08 三轮第六项发现的回归锁）────
  // 缺陷：批一引入作用域下拉后，切换 = 编辑态被目标作用域盘上配置整体
  // 替换，未保存的行内修改被静默丢弃。修复 = 水合/保存即基线（与保存
  // 载荷同构的 savedPairRows 归一），脏态切换 confirm 打关。

  it('切作用域的未保存修改守卫：净态不打关；脏态 confirm 打关——拒绝拨回且修改保留 / 接受正常切换', async () => {
    const fx = installScopeMock()
    const confirmSpy = vi.spyOn(window, 'confirm').mockReturnValue(false)
    const w = await mountView()
    await w.find('[data-testid="tiangong-tab-kb"]').trigger('click')
    await flushPromises()
    const select = w.find('[data-testid="kb-scope-select"]')
    const sel = () => (select.element as HTMLSelectElement).value
    const codeRoots = () =>
      w.findAll('[data-testid="kbtab-pair"]').map(r => (r.find('input').element as HTMLInputElement).value)
    const getGets = () => fx.calls.filter(c => c.module === 'knowledge' && c.cmd === 'get').length
    // 净态（水合即基线）：往返切换都不打关。
    await select.setValue('p1')
    await flushPromises()
    expect(codeRoots()).toEqual(['C:\\proj-p1'])
    await select.setValue('main')
    await flushPromises()
    expect(confirmSpy).not.toHaveBeenCalled()
    expect(codeRoots()).toEqual(['C:\\proj-main'])
    // 行内修改（未保存）→ 切换打关；拒绝 → 下拉拨回 main、修改保留、无请求发出。
    await w.find('[data-testid="kbtab-pair"] input').setValue('C:\\proj-edited')
    const getsBefore = getGets()
    await select.setValue('p1')
    await flushPromises()
    expect(confirmSpy).toHaveBeenCalledTimes(1)
    expect(confirmSpy.mock.calls[0]?.[0]).toContain('未保存')
    expect(sel()).toBe('main')
    expect(codeRoots()).toEqual(['C:\\proj-edited'])
    expect(getGets()).toBe(getsBefore)
    // 接受 → 正常切换到目标作用域并水合项目配置。
    confirmSpy.mockReturnValue(true)
    await select.setValue('p1')
    await flushPromises()
    expect(confirmSpy).toHaveBeenCalledTimes(2)
    expect(sel()).toBe('p1')
    expect(codeRoots()).toEqual(['C:\\proj-p1'])
    confirmSpy.mockRestore()
    w.unmount()
  })

  it('保存成功 → 基线重锚（切换不打关）；保存失败 → 仍是未保存修改（切换照常打关）', async () => {
    const fx = installScopeMock()
    const confirmSpy = vi.spyOn(window, 'confirm').mockReturnValue(false)
    const w = await mountView()
    await w.find('[data-testid="tiangong-tab-kb"]').trigger('click')
    await flushPromises()
    // 编辑 → 保存成功 → 切换不打关（基线已重锚到落盘状态）。
    await w.find('[data-testid="kbtab-pair"] input').setValue('C:\\proj-edited')
    await w.find('[data-testid="kbtab-save"]').trigger('click')
    await flushPromises()
    expect(fx.calls.some(c => c.module === 'knowledge' && c.cmd === 'set')).toBe(true)
    await w.find('[data-testid="kb-scope-select"]').setValue('p1')
    await flushPromises()
    expect(confirmSpy).not.toHaveBeenCalled()
    expect((w.find('[data-testid="kb-scope-select"]').element as HTMLSelectElement).value).toBe('p1')
    // 项目作用域上再编辑 → 保存失败（模拟）→ 修改仍未保存 → 切换打关、拒绝拨回。
    fx.gates.failNextSet = true
    await w.find('[data-testid="kbtab-pair"] input').setValue('C:\\proj-edited-2')
    await w.find('[data-testid="kbtab-save"]').trigger('click')
    await flushPromises()
    await w.find('[data-testid="kb-scope-select"]').setValue('main')
    await flushPromises()
    expect(confirmSpy).toHaveBeenCalledTimes(1)
    expect(confirmSpy.mock.calls[0]?.[0]).toContain('未保存')
    expect((w.find('[data-testid="kb-scope-select"]').element as HTMLSelectElement).value).toBe('p1')
    confirmSpy.mockRestore()
    w.unmount()
  })

  it('保存在途期间的新编辑在保存成功后仍是未保存修改（基线重锚 = 落盘态，非保存后快照）', async () => {
    const fx = installScopeMock()
    fx.gates.holdNextSet = true
    const confirmSpy = vi.spyOn(window, 'confirm').mockReturnValue(false)
    const w = await mountView()
    await w.find('[data-testid="tiangong-tab-kb"]').trigger('click')
    await flushPromises()
    await w.find('[data-testid="kbtab-pair"] input').setValue('C:\\proj-edited')
    await w.find('[data-testid="kbtab-save"]').trigger('click')
    await flushPromises()
    // 保存仍在途：此时再改行 → 落盘的是 edited，编辑态是 edited-2。
    await w.find('[data-testid="kbtab-pair"] input').setValue('C:\\proj-edited-2')
    fx.releaseSet()
    await flushPromises()
    // 保存成功回灌与基线重锚不得吞掉在途期间的新编辑 → 切换打关、拒绝、编辑保留。
    await w.find('[data-testid="kb-scope-select"]').setValue('p1')
    await flushPromises()
    expect(confirmSpy).toHaveBeenCalledTimes(1)
    expect((w.find('[data-testid="kb-scope-select"]').element as HTMLSelectElement).value).toBe('main')
    expect((w.find('[data-testid="kbtab-pair"] input').element as HTMLInputElement).value).toBe(
      'C:\\proj-edited-2',
    )
    confirmSpy.mockRestore()
    w.unmount()
  })
})

// ── TAB2 任务态乱序响应守卫（BUG-20261228-105 回归锁）─────────────────
// loadStatus 与 loadKb 同族：root 在 await 前捕获，晚到的旧根 status 响应
// 不得覆写新根任务态（meta/taskRunning 与选择卡错位——取消按钮冒出、
// 缺口清单串根）。WSAPI 逐请求并发派发，响应到达顺序不保证。
describe('TiangongView · TAB2 任务态乱序响应守卫（BUG-20261228-105）', () => {
  it('任务根快速连切：旧根晚到 status 不得覆写新根任务态（成功臂）', async () => {
    let releaseB: () => void = () => {}
    const gateB = new Promise<void>(r => { releaseB = r })
    requestMock.mockImplementation(async (_m: string, cmd: string, data?: any) => {
      if (cmd === 'list') return { pairs: [pair(), pair({ code_root: 'C:\\proj-b', info_root: 'C:\\kb-b' })] }
      if (cmd === 'get') return { scope: 'main', config_path: 'x', config: { enabled: false, pairs: [] } }
      if (cmd === 'status') {
        if (data?.code_root === 'C:\\proj-b') {
          await gateB
          return statusEnvelope({
            is_running: true,
            meta: { ...statusEnvelope().meta, status: 'running', files: { done: ['x.md'], gap: [], synth_done: [] } },
          })
        }
        return statusEnvelope() // proj-a：done / 未运行 / 1 缺口
      }
      return {}
    })
    const w = await mountView()
    // load() 自动选首个配对 a，status(a) 立即就绪。
    await w.find('[data-testid="tiangong-tab-task"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-testid="task-status"]').text()).toContain('已完成')
    // 切到 b：status(b) 挂起（慢）；再切回 a：status(a) 立即回。
    await w.find('[data-testid="task-root-select"]').setValue('C:\\proj-b')
    await w.find('[data-testid="task-root-select"]').setValue('C:\\proj-a')
    await flushPromises()
    expect(w.find('[data-testid="task-status"]').text()).toContain('已完成')
    expect(w.find('[data-testid="task-cancel"]').exists()).toBe(false)
    // b 的响应此刻才晚到——过期 root 不得覆写（缺陷形态：a 的界面挂上 b 的
    // running 态 → 取消按钮冒出、缺口清单串根）。
    releaseB()
    await flushPromises()
    expect(w.find('[data-testid="task-cancel"]').exists()).toBe(false)
    expect(w.find('[data-testid="task-status"]').text()).toContain('已完成')
    expect(w.find('[data-testid="task-gap-count"]').text()).toBe('1')
    w.unmount()
  })

  it('任务根快速连切：旧根晚到 status 错误不得覆写新根任务态（失败臂）', async () => {
    let rejectB: (e: unknown) => void = () => {}
    const gateB = new Promise<void>((_r, rej) => { rejectB = rej })
    requestMock.mockImplementation(async (_m: string, cmd: string, data?: any) => {
      if (cmd === 'list') return { pairs: [pair(), pair({ code_root: 'C:\\proj-b', info_root: 'C:\\kb-b' })] }
      if (cmd === 'get') return { scope: 'main', config_path: 'x', config: { enabled: false, pairs: [] } }
      if (cmd === 'status') {
        if (data?.code_root === 'C:\\proj-b') {
          await gateB
          return statusEnvelope()
        }
        return statusEnvelope()
      }
      return {}
    })
    const w = await mountView()
    await w.find('[data-testid="tiangong-tab-task"]').trigger('click')
    await flushPromises()
    // 切到 b（挂起）再切回 a（就绪）→ b 的错误此刻才到——不得把 a 的任务态
    // 打成「未生成过」空态/错误文案。
    await w.find('[data-testid="task-root-select"]').setValue('C:\\proj-b')
    await w.find('[data-testid="task-root-select"]').setValue('C:\\proj-a')
    await flushPromises()
    expect(w.find('[data-testid="task-status"]').exists()).toBe(true)
    rejectB(new Error('b 根爆炸'))
    await flushPromises()
    expect(w.find('[data-testid="task-status"]').exists()).toBe(true)
    expect(w.find('[data-testid="task-not-generated"]').exists()).toBe(false)
    expect(w.text()).not.toContain('b 根爆炸')
    w.unmount()
  })
})
