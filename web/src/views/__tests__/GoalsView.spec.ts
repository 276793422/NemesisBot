// 目标管理面契约（目标系统 2026-11-17）：
// - goals.list → 列表行（状态徽标/进度/创建者/停车原因）；
// - goals.create 载荷（content/session_id/max_rounds/eval_model 可选裁剪）；
// - disable/enable/delete 动作；
// - 详情：get → content + evals 台账投影；
// - 编辑目标：update 载荷（content + max_rounds 预算，BUG-20261217-001
//   解锁二步形态的前端半边：预填当前值/调整透传/负数本地拒）；
// - 模块缺席 → goals-unavailable 诚实降级；
// - 空态 goals-empty。
// 绑定会话选择器（2026-12-15）：create-session 由手输 input 换成枚举
// 单选 picker（与 HookView 会话圈定同形态）——点击条目即选中关闭；
// sessions.list/projects.list 按 mockImplementation 模块名分流（sessionStore
// 真 pinia store 消费，fetchList 5s 缓存 per-pinia 实例隔离）。
import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { createPinia } from 'pinia'
import { useToast } from '../../composables/useToast'

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
  initWSAPI: vi.fn(),
}))
// 资源面板跳转定位（/goals?focus=<id>，2026-12-15）引入 useRoute——测试
// 环境无 router，mock 空 query（focus 定位用例可在此覆写）。
const routeQuery: Record<string, unknown> = {}
vi.mock('vue-router', () => ({
  useRoute: () => ({ query: routeQuery }),
}))

import GoalsView from '../GoalsView.vue'

const SESSION_ROWS = [
  { id: 'main', title: '主会话' },
  { id: 'fix-login', title: '修登录 bug', projectId: 'p1' },
]

function goal(over: Record<string, unknown> = {}) {
  return {
    id: 'G1',
    session_key: 'agent:main:session:main',
    status: 'active',
    created_by: 'human',
    max_rounds: 256,
    rounds_used: 3,
    eval_model: null,
    blocked_code: null,
    blocked_message: null,
    pending_done: null,
    idle_rounds: 0,
    pause_reason: null,
    created_at: 1700000000000,
    updated_at: 1700000100000,
    ...over,
  }
}

// teleport stub：绑定会话 picker Teleport 到 body 后，stub 让弹层内容
// 原地渲染仍可被 wrapper 查询（HookView.spec 同款）。
function mountView() {
  return mount(GoalsView, { global: { plugins: [createPinia()], stubs: { teleport: true } } })
}

beforeEach(() => {
  requestMock.mockReset()
  delete routeQuery.focus
  useToast().toasts.splice(0)
  requestMock.mockImplementation(async (m: string, cmd: string) => {
    if (m === 'sessions' && cmd === 'list') return { sessions: SESSION_ROWS, bindings: {} }
    if (m === 'projects' && cmd === 'list') return { projects: [{ id: 'p1', name: '前端项目', path: 'C:/work' }] }
    if (cmd === 'list') return { goals: [goal()], total: 1 }
    if (cmd === 'get') {
      return {
        ...goal(),
        content: '修复登录 bug\n验收：测试全绿',
        content_missing: false,
        evals: [
          { at: 1700000050000, round: 1, verdict: 'continue', gap: '缺回归测试', model: 'm', duration_ms: 120 },
        ],
      }
    }
    return {}
  })
})

/** 打开新建表单并经 picker 选中会话（替旧 setValue('main') 手输形态）。 */
async function pickSession(w: any, sid: string) {
  await w.find('[data-testid="create-session"]').trigger('click')
  await flushPromises()
  await w.find(`[data-testid="session-option-${sid}"]`).trigger('click')
  await flushPromises()
}

describe('focus 定位（资源面板跳转，2026-12-15）', () => {
  it('?focus=G1 → 挂载即直开详情（goals.get）', async () => {
    routeQuery.focus = 'G1'
    const w = mountView()
    await flushPromises()
    const getCall = requestMock.mock.calls.find((c: any[]) => c[1] === 'get')
    expect(getCall, 'goals.get must be issued on focus').toBeTruthy()
    expect(getCall![2]).toEqual({ id: 'G1' })
    expect(w.text()).toContain('修复登录 bug')
    w.unmount()
  })

  it('无 focus query → 不发多余 get', async () => {
    const w = mountView()
    await flushPromises()
    expect(requestMock.mock.calls.find((c: any[]) => c[1] === 'get')).toBeUndefined()
    w.unmount()
  })
})

describe('GoalsView（目标管理面）', () => {
  it('列表渲染：状态徽标/进度/创建者/操作按钮', async () => {
    const w = mountView()
    await flushPromises()
    expect(w.find('[data-testid="goal-row-0"]').exists()).toBe(true)
    expect(w.find('[data-testid="goal-status-0"]').text()).toContain('运行中')
    expect(w.text()).toContain('3/256 轮')
    expect(w.find('[data-testid="disable-0"]').exists()).toBe(true)
    expect(w.find('[data-testid="delete-0"]').exists()).toBe(true)
    w.unmount()
  })

  it('blocked 行：停车原因可见 + 启用按钮', async () => {
    requestMock.mockImplementation(async (_m: string, cmd: string) => {
      if (cmd === 'list')
        return { goals: [goal({ status: 'blocked', blocked_code: 'round-limit', blocked_message: '轮数预算耗尽（256/256 轮）' })], total: 1 }
      return {}
    })
    const w = mountView()
    await flushPromises()
    expect(w.find('[data-testid="goal-status-0"]').text()).toContain('已停车')
    expect(w.text()).toContain('轮数预算耗尽')
    expect(w.find('[data-testid="enable-0"]').exists()).toBe(true)
    w.unmount()
  })

  it('create：载荷裁剪（eval_model 空串不带、max_rounds 0 不带）', async () => {
    const w = mountView()
    await flushPromises()
    await w.find('[data-testid="create-btn"]').trigger('click')
    await w.find('[data-testid="create-content"]').setValue('修复登录 bug')
    await pickSession(w, 'main')
    await w.find('[data-testid="create-max-rounds"]').setValue('256')
    await w.find('[data-testid="create-eval-model"]').setValue('')
    await w.find('[data-testid="create-submit"]').trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.find((c: any[]) => c[0] === 'goals' && c[1] === 'create')
    expect(call).toBeTruthy()
    expect(call![2]).toEqual({ content: '修复登录 bug', session_id: 'main', max_rounds: 256 })
    w.unmount()
  })

  it('create：eval_model=small 透传', async () => {
    const w = mountView()
    await flushPromises()
    await w.find('[data-testid="create-btn"]').trigger('click')
    await w.find('[data-testid="create-content"]').setValue('目标')
    await pickSession(w, 'main')
    await w.find('[data-testid="create-eval-model"]').setValue('small')
    await w.find('[data-testid="create-submit"]').trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.find((c: any[]) => c[0] === 'goals' && c[1] === 'create')
    expect(call![2].eval_model).toBe('small')
    w.unmount()
  })

  it('create：空内容/空会话本地拒（不发起请求）', async () => {
    const w = mountView()
    await flushPromises()
    await w.find('[data-testid="create-btn"]').trigger('click')
    await w.find('[data-testid="create-content"]').setValue('   ')
    await pickSession(w, 'main')
    await w.find('[data-testid="create-submit"]').trigger('click')
    await flushPromises()
    expect(requestMock.mock.calls.some((c: any[]) => c[1] === 'create')).toBe(false)
    w.unmount()
  })

  it('disable/enable/delete 各带 id', async () => {
    const w = mountView()
    await flushPromises()
    // active 行先 disable。
    await w.find('[data-testid="disable-0"]').trigger('click')
    await flushPromises()
    expect(requestMock.mock.calls.some((c: any[]) => c[1] === 'disable' && c[2]?.id === 'G1')).toBe(true)
    // 列表刷新为 paused 后出现 enable 按钮。
    requestMock.mockImplementation(async (_m: string, cmd: string) => {
      if (cmd === 'list') return { goals: [goal({ status: 'paused' })], total: 1 }
      return { disabled: true, enabled: true, removed: true }
    })
    await w.find('[data-testid="refresh-btn"]').trigger('click')
    await flushPromises()
    await w.find('[data-testid="enable-0"]').trigger('click')
    await flushPromises()
    expect(requestMock.mock.calls.some((c: any[]) => c[1] === 'enable' && c[2]?.id === 'G1')).toBe(true)
    await w.find('[data-testid="delete-0"]').trigger('click')
    await flushPromises()
    expect(requestMock.mock.calls.some((c: any[]) => c[1] === 'delete' && c[2]?.id === 'G1')).toBe(true)
    w.unmount()
  })

  it('详情：content + evals 台账投影', async () => {
    const w = mountView()
    await flushPromises()
    await w.find('[data-testid="goal-row-0"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-testid="detail-content"]').text()).toContain('修复登录 bug')
    expect(w.find('[data-testid="eval-record"]').exists()).toBe(true)
    expect(w.text()).toContain('缺回归测试')
    w.unmount()
  })

  it('编辑目标：update 带 content + max_rounds；保存后刷新详情', async () => {
    const w = mountView()
    await flushPromises()
    await w.find('[data-testid="goal-row-0"]').trigger('click')
    await flushPromises()
    await w.find('[data-testid="edit-btn"]').trigger('click')
    await w.find('[data-testid="edit-content"]').setValue('修正后的目标')
    await w.find('[data-testid="edit-save"]').trigger('click')
    await flushPromises()
    const upd = requestMock.mock.calls.find((c: any[]) => c[1] === 'update')
    expect(upd).toBeTruthy()
    expect(upd![2]).toEqual({ id: 'G1', content: '修正后的目标', max_rounds: 256 })
    w.unmount()
  })

  it('编辑表单：预算输入框预填当前值，调整后随载荷发出（BUG-20261217-001 解锁二步形态）', async () => {
    const w = mountView()
    await flushPromises()
    await w.find('[data-testid="goal-row-0"]').trigger('click')
    await flushPromises()
    await w.find('[data-testid="edit-btn"]').trigger('click')
    await flushPromises()
    // 预填当前预算（详情面 max_rounds=256）。
    const input = w.find('[data-testid="edit-max-rounds"]')
    expect((input.element as HTMLInputElement).value).toBe('256')
    await input.setValue('512')
    await w.find('[data-testid="edit-content"]').setValue('修正后的目标')
    await w.find('[data-testid="edit-save"]').trigger('click')
    await flushPromises()
    const upd = requestMock.mock.calls.find((c: any[]) => c[1] === 'update')
    expect(upd![2].max_rounds).toBe(512)
    w.unmount()
  })

  it('编辑表单：负数预算本地拒（不发起请求）', async () => {
    const w = mountView()
    await flushPromises()
    await w.find('[data-testid="goal-row-0"]').trigger('click')
    await flushPromises()
    await w.find('[data-testid="edit-btn"]').trigger('click')
    await flushPromises()
    await w.find('[data-testid="edit-content"]').setValue('修正后的目标')
    await w.find('[data-testid="edit-max-rounds"]').setValue('-1')
    await w.find('[data-testid="edit-save"]').trigger('click')
    await flushPromises()
    expect(requestMock.mock.calls.some((c: any[]) => c[1] === 'update')).toBe(false)
    w.unmount()
  })

  it('模块缺席：goals-unavailable 诚实降级', async () => {
    requestMock.mockRejectedValue(new Error('unknown module: goals'))
    const w = mountView()
    await flushPromises()
    expect(w.find('[data-testid="goals-unavailable"]').exists()).toBe(true)
    w.unmount()
  })

  it('空态：goals-empty', async () => {
    requestMock.mockImplementation(async (_m: string, cmd: string) => {
      if (cmd === 'list') return { goals: [], total: 0 }
      return {}
    })
    const w = mountView()
    await flushPromises()
    expect(w.find('[data-testid="goals-empty"]').exists()).toBe(true)
    w.unmount()
  })

  it('done 行：已完成徽标 + 操作列只剩删除（无暂停/启用）', async () => {
    requestMock.mockImplementation(async (_m: string, cmd: string) => {
      if (cmd === 'list') return { goals: [goal({ status: 'done' })], total: 1 }
      return {}
    })
    const w = mountView()
    await flushPromises()
    expect(w.find('[data-testid="goal-status-0"]').text()).toContain('已完成')
    expect(w.find('[data-testid="disable-0"]').exists()).toBe(false)
    expect(w.find('[data-testid="enable-0"]').exists()).toBe(false)
    expect(w.find('[data-testid="delete-0"]').exists()).toBe(true)
    w.unmount()
  })

  it('paused 行：启用按钮替代暂停按钮', async () => {
    requestMock.mockImplementation(async (_m: string, cmd: string) => {
      if (cmd === 'list') return { goals: [goal({ status: 'paused' })], total: 1 }
      return {}
    })
    const w = mountView()
    await flushPromises()
    expect(w.find('[data-testid="goal-status-0"]').text()).toContain('已暂停')
    expect(w.find('[data-testid="disable-0"]').exists()).toBe(false)
    expect(w.find('[data-testid="enable-0"]').exists()).toBe(true)
    expect(w.find('[data-testid="delete-0"]').exists()).toBe(true)
    w.unmount()
  })

  it('max_rounds=0：进度显示 ∞', async () => {
    requestMock.mockImplementation(async (_m: string, cmd: string) => {
      if (cmd === 'list') return { goals: [goal({ max_rounds: 0 })], total: 1 }
      return {}
    })
    const w = mountView()
    await flushPromises()
    expect(w.text()).toContain('3/∞ 轮')
    w.unmount()
  })

  it('详情：goal.md 被手删（content 空）→ 文件缺失警告替代内容块', async () => {
    requestMock.mockImplementation(async (_m: string, cmd: string) => {
      if (cmd === 'get') return { ...goal(), content: '', content_missing: true, evals: [] }
      if (cmd === 'list') return { goals: [goal()], total: 1 }
      return {}
    })
    const w = mountView()
    await flushPromises()
    await w.find('[data-testid="goal-row-0"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-testid="detail-content"]').exists()).toBe(false)
    expect(w.text()).toContain('目标文件缺失')
    w.unmount()
  })

  it('详情：blocked 红卡带 code + message', async () => {
    requestMock.mockImplementation(async (_m: string, cmd: string) => {
      if (cmd === 'get')
        return {
          ...goal({ status: 'blocked', blocked_code: 'round-limit', blocked_message: '轮数预算耗尽（256/256 轮）' }),
          content: '目标内容',
          evals: [],
        }
      if (cmd === 'list') return { goals: [goal()], total: 1 }
      return {}
    })
    const w = mountView()
    await flushPromises()
    await w.find('[data-testid="goal-row-0"]').trigger('click')
    await flushPromises()
    expect(w.text()).toContain('停车（round-limit）')
    expect(w.text()).toContain('轮数预算耗尽（256/256 轮）')
    w.unmount()
  })

  it('评估台账：error 判定带错误徽标，done 判定带 info 徽标', async () => {
    requestMock.mockImplementation(async (_m: string, cmd: string) => {
      if (cmd === 'get')
        return {
          ...goal(),
          content: '目标内容',
          evals: [
            { at: 1700000050000, round: 1, verdict: 'error', gap: null, model: 'm', duration_ms: 50 },
            { at: 1700000060000, round: 1, verdict: 'done', gap: null, model: 'm', duration_ms: 80 },
          ],
        }
      if (cmd === 'list') return { goals: [goal()], total: 1 }
      return {}
    })
    const w = mountView()
    await flushPromises()
    await w.find('[data-testid="goal-row-0"]').trigger('click')
    await flushPromises()
    const records = w.findAll('[data-testid="eval-record"]')
    expect(records.length).toBe(2)
    expect(records[0].find('.badge-error').exists()).toBe(true)
    expect(records[1].find('.badge-info').exists()).toBe(true)
    w.unmount()
  })

  it('创建成功：表单关闭 + 字段重置', async () => {
    const w = mountView()
    await flushPromises()
    await w.find('[data-testid="create-btn"]').trigger('click')
    await w.find('[data-testid="create-content"]').setValue('目标')
    await pickSession(w, 'main')
    await w.find('[data-testid="create-submit"]').trigger('click')
    await flushPromises()
    // 表单收起（creating=false）且重新加载列表。
    expect(w.find('[data-testid="create-submit"]').exists()).toBe(false)
    expect(requestMock.mock.calls.some((c: any[]) => c[1] === 'create')).toBe(true)
    w.unmount()
  })

  it('创建成功：会话字段随表单重置（按钮回「选择会话…」）', async () => {
    const w = mountView()
    await flushPromises()
    await w.find('[data-testid="create-btn"]').trigger('click')
    await flushPromises()
    await w.find('[data-testid="create-content"]').setValue('目标')
    await pickSession(w, 'main')
    await w.find('[data-testid="create-submit"]').trigger('click')
    await flushPromises()
    await w.find('[data-testid="create-btn"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-testid="create-session"]').text()).toContain('选择会话…')
    w.unmount()
  })
})

describe('提案式评估闸 P3 观测面（2027-01-01）', () => {
  it('active + pending_done → 列表行「待验收」徽标；无申报不显示', async () => {
    requestMock.mockImplementation(async (_m: string, cmd: string) => {
      if (cmd === 'list')
        return {
          goals: [
            goal({ pending_done: { reason: '全部验收标准满足', at: 1700000060000, round: 5 } }),
            goal({ id: 'G2' }),
          ],
          total: 2,
        }
      return {}
    })
    const w = mountView()
    await flushPromises()
    expect(w.find('[data-testid="pending-badge-0"]').exists()).toBe(true)
    expect(w.find('[data-testid="pending-badge-0"]').text()).toContain('待验收')
    expect(w.find('[data-testid="pending-badge-1"]').exists()).toBe(false)
    w.unmount()
  })

  it('paused + pause_reason=idle → 空转停车行文案带连续轮数', async () => {
    requestMock.mockImplementation(async (_m: string, cmd: string) => {
      if (cmd === 'list')
        return { goals: [goal({ status: 'paused', pause_reason: 'idle', idle_rounds: 3 })], total: 1 }
      return {}
    })
    const w = mountView()
    await flushPromises()
    expect(w.text()).toContain('空转停车（连续 3 轮无产出）')
    w.unmount()
  })

  it('详情：申报卡显示主张/轮次/时间 + 待验收徽标', async () => {
    requestMock.mockImplementation(async (_m: string, cmd: string) => {
      if (cmd === 'get')
        return {
          ...goal({ pending_done: { reason: '测试 37/37 全绿、文档已归档', at: 1700000060000, round: 5 } }),
          content: '目标内容',
          evals: [],
        }
      if (cmd === 'list') return { goals: [goal()], total: 1 }
      return {}
    })
    const w = mountView()
    await flushPromises()
    await w.find('[data-testid="goal-row-0"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-testid="detail-pending-badge"]').exists()).toBe(true)
    expect(w.find('[data-testid="pending-card"]').exists()).toBe(true)
    expect(w.text()).toContain('完成申报')
    expect(w.text()).toContain('测试 37/37 全绿、文档已归档')
    expect(w.text()).toContain('第 5 轮申报')
    w.unmount()
  })

  it('评估台账：reject/idle-pause 徽标 + 中文标签（新 verdict 值域）', async () => {
    requestMock.mockImplementation(async (_m: string, cmd: string) => {
      if (cmd === 'get')
        return {
          ...goal(),
          content: '目标内容',
          evals: [
            { at: 1700000050000, round: 4, verdict: 'reject', gap: '回归测试未补', model: 'm', duration_ms: 60 },
            { at: 1700000060000, round: 5, verdict: 'idle-pause', gap: null, model: 'm', duration_ms: 40 },
          ],
        }
      if (cmd === 'list') return { goals: [goal()], total: 1 }
      return {}
    })
    const w = mountView()
    await flushPromises()
    await w.find('[data-testid="goal-row-0"]').trigger('click')
    await flushPromises()
    const records = w.findAll('[data-testid="eval-record"]')
    expect(records.length).toBe(2)
    expect(records[0].find('.badge-warning').exists()).toBe(true)
    expect(records[0].text()).toContain('申报驳回')
    expect(records[0].text()).toContain('缺口：回归测试未补')
    expect(records[1].find('.badge-warning').exists()).toBe(true)
    expect(records[1].text()).toContain('空转停车')
    w.unmount()
  })
})

describe('绑定会话选择器（2026-12-15，与 HookView 会话圈定同形态的单选版）', () => {
  it('打开即枚举全部会话（sessions.list），点击条目即选中关闭', async () => {
    const w = mountView()
    await flushPromises()
    await w.find('[data-testid="create-btn"]').trigger('click')
    await flushPromises()
    // 初始按钮为占位文案。
    expect(w.find('[data-testid="create-session"]').text()).toContain('选择会话…')
    await w.find('[data-testid="create-session"]').trigger('click')
    await flushPromises()
    // sessions.list 被拉取（openSessionPicker 现拉，非侧栏缓存）。
    expect(requestMock.mock.calls.some((c: any[]) => c[0] === 'sessions' && c[1] === 'list')).toBe(true)
    expect(w.find('[data-testid="session-picker"]').exists()).toBe(true)
    expect(w.find('[data-testid="session-option-main"]').exists()).toBe(true)
    expect(w.find('[data-testid="session-option-fix-login"]').exists()).toBe(true)
    // 单选：点击即选中关闭。
    await w.find('[data-testid="session-option-fix-login"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-testid="session-picker"]').exists()).toBe(false)
    // 按钮显示会话标题 + 裸 sid 徽标。
    expect(w.find('[data-testid="create-session"]').text()).toContain('修登录 bug')
    expect(w.text()).toContain('fix-login')
    w.unmount()
  })

  it('已选项目会话带项目名徽标', async () => {
    const w = mountView()
    await flushPromises()
    await w.find('[data-testid="create-btn"]').trigger('click')
    await flushPromises()
    await w.find('[data-testid="create-session"]').trigger('click')
    await flushPromises()
    // fix-login 挂 projectId p1 → 徽标显示注册表项目名。
    const opt = w.find('[data-testid="session-option-fix-login"]')
    expect(opt.text()).toContain('前端项目')
    // main 无项目 → 无徽标。
    expect(w.find('[data-testid="session-option-main"]').text()).not.toContain('前端项目')
    w.unmount()
  })

  it('搜索过滤：按标题/sid 收窄候选', async () => {
    const w = mountView()
    await flushPromises()
    await w.find('[data-testid="create-btn"]').trigger('click')
    await flushPromises()
    await w.find('[data-testid="create-session"]').trigger('click')
    await flushPromises()
    await w.find('[data-testid="session-picker"] input').setValue('登录')
    await flushPromises()
    expect(w.find('[data-testid="session-option-fix-login"]').exists()).toBe(true)
    expect(w.find('[data-testid="session-option-main"]').exists()).toBe(false)
    w.unmount()
  })

  it('会话列表为空 → 空态「无匹配会话——先在对话页建会话」', async () => {
    requestMock.mockImplementation(async (m: string, cmd: string) => {
      if (m === 'sessions' && cmd === 'list') return { sessions: [], bindings: {} }
      if (cmd === 'list') return { goals: [], total: 0 }
      return {}
    })
    const w = mountView()
    await flushPromises()
    await w.find('[data-testid="create-btn"]').trigger('click')
    await flushPromises()
    await w.find('[data-testid="create-session"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-testid="session-picker"]').text()).toContain('无匹配会话')
    w.unmount()
  })

  it('再点选择按钮 = 收起（toggle 开合）', async () => {
    const w = mountView()
    await flushPromises()
    await w.find('[data-testid="create-btn"]').trigger('click')
    await flushPromises()
    await w.find('[data-testid="create-session"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-testid="session-picker"]').exists()).toBe(true)
    await w.find('[data-testid="create-session"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-testid="session-picker"]').exists()).toBe(false)
    w.unmount()
  })
})
