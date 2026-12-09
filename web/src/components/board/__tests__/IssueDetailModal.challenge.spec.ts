import { describe, it, expect, vi, beforeEach } from 'vitest'
import { mount, flushPromises } from '@vue/test-utils'
import { useToast } from '../../../composables/useToast'

// 挑战回路批 6 人工通道（IssueDetailModal）专属 spec：
// - 挑战横幅派生（blocked 源单 + 活跃修订单在前端派生，与后端
//   workflow-core gates::active_amendment_child 同构：origin=challenge_amendment
//   且未达终态）；
// - 驳回回灌（challenge.reject：理由必填守卫——拍板 #3 无纯否决通道；
//   target 仅显式选择时上送，留空 = 后端回落 worker 原指派）；
// - 编辑并重派（issue.edit_and_dispatch：编辑先落盘后过意图闸）；
// - C 线意图确认卡（issue.dispatch / issue.edit_and_dispatch 返回
//   confirmation_required = 后端零副作用拦截 → 卡片接管；确认 =
//   confirm_intent:true 重发（后端落 🧭 审计评论）；取消按通道语义诚实提示——
//   派发零副作用原样 / 编辑通道编辑已保存仅派发未发生）。
// 后端 wire 契约真相源：crates/nemesis-web/src/handlers/board/dispatch.rs。

const requestMock = vi.fn()

vi.mock('../../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
  initWSAPI: vi.fn(),
}))

// useBoardActors 是模块级单例（loaded 标志跨测试持久）——直接 mock 掉。
vi.mock('../../../composables/useBoardActors', () => ({
  useBoardActors: () => ({
    ensureNodes: vi.fn().mockResolvedValue(undefined),
    displayActor: (kind: string, id: string) => `${kind}/${id}`,
    actorName: () => null,
  }),
}))

vi.mock('../../../composables/useSSE', () => {
  const handlers: Record<string, Array<(d: any) => void>> = {}
  return {
    on: (ev: string, h: (d: any) => void) => {
      ;(handlers[ev] = handlers[ev] || []).push(h)
    },
    off: (ev: string, h?: (d: any) => void) => {
      if (!h) {
        delete handlers[ev]
        return
      }
      handlers[ev] = (handlers[ev] || []).filter((x) => x !== h)
    },
  }
})

import IssueDetailModal from '../IssueDetailModal.vue'

function makeIssue(over: Record<string, unknown> = {}) {
  return {
    id: 1,
    number: 'NB-1',
    title: '标题',
    description: '',
    status: 'todo',
    priority: 1,
    assignee: null,
    assignee_id: null,
    creator: { kind: 'manager', id: 'board' },
    due_date: null,
    position: 0,
    acceptance_criteria: null,
    origin: null,
    created_at: 1700000000,
    updated_at: 1700000001,
    comments: [],
    activity: [],
    subscribers: [],
    ...over,
  }
}

function decision(over: Record<string, unknown> = {}) {
  return {
    issue: 'NB-1',
    issue_id: 1,
    status: 'todo',
    needs_user: null,
    plan_ready: null,
    attention: false,
    handoff: null,
    online_nodes: [],
    ...over,
  }
}

// 挑战回路夹具：活跃修订单（origin=challenge_amendment + 未终态）/
// 终态修订单（done，被谓词排除）/ 普通子单（origin 无关，不参与判定）。
const AMENDMENT_ACTIVE = {
  id: 2,
  number: 'NB-2',
  title: '修订：补验收',
  status: 'todo',
  priority: 1,
  parent_issue_id: 1,
  origin: { origin_type: 'challenge_amendment', origin_id: 'ch1' },
}
const AMENDMENT_DONE = {
  id: 3,
  number: 'NB-3',
  title: '修订：旧链',
  status: 'done',
  priority: 1,
  parent_issue_id: 1,
  origin: { origin_type: 'challenge_amendment', origin_id: 'ch0' },
}
const PLAIN_CHILD = {
  id: 4,
  number: 'NB-4',
  title: '普通子单',
  status: 'todo',
  priority: 1,
  parent_issue_id: 1,
  origin: null,
}

// 后端意图闸两种拦截形态（dispatch.rs）。
const INTENT_CHANGED = {
  confirmation_required: true,
  require: 'confirm_intent',
  reason: 'intent_changed',
  message: '需求已变化（意图哈希不一致）',
  parked_intent_hash: 'aabbccdd11223344',
  current_intent_hash: 'eeff001122334455',
  issue: {},
}
const TERMINAL_CHAIN = {
  confirmation_required: true,
  require: 'confirm_intent',
  reason: 'unchanged_with_terminal_chain',
  message: '需求未变但已有终结挑战链',
  terminal_chain_count: 2,
  issue: {},
}

/** 默认 request 分发：overrides[cmd] 优先（Promise 或 () => Promise）；
 *  issue.decision 的 status 镜像 issueOver.status（blocked → loadChildren 触发）。 */
function baseImpl(
  overrides: Record<string, any> = {},
  issueOver: Record<string, unknown> = {},
  children: any[] = [],
) {
  requestMock.mockImplementation((_m: string, cmd: string) => {
    const o = overrides[cmd]
    if (o !== undefined) return typeof o === 'function' ? o() : Promise.resolve(o)
    switch (cmd) {
      case 'issue.get':
        return Promise.resolve({ issue: makeIssue(issueOver) })
      case 'issue.decision':
        return Promise.resolve(decision({ status: (issueOver.status as string) || 'todo' }))
      case 'issue.list':
        return Promise.resolve({ issues: children })
      default:
        return Promise.resolve({})
    }
  })
}

function callsFor(cmd: string) {
  return requestMock.mock.calls.filter((c) => c[1] === cmd)
}

beforeEach(() => {
  requestMock.mockReset()
  useToast().toasts.splice(0)
})

// ---------------------------------------------------------------------------
// 挑战横幅派生
// ---------------------------------------------------------------------------
describe('IssueDetailModal 挑战横幅派生', () => {
  it('blocked 源单 + 活跃修订单 → 横幅在列（带修订单号）；编辑并重派隐藏', async () => {
    baseImpl({}, { status: 'blocked' }, [AMENDMENT_ACTIVE, AMENDMENT_DONE, PLAIN_CHILD])
    const w = mount(IssueDetailModal, { props: { issueId: 1 } })
    await flushPromises()
    const banner = w.find('[data-test="challenge-active-block"]')
    expect(banner.exists()).toBe(true)
    expect(banner.text()).toContain('NB-2')
    expect(banner.text()).toContain('活跃修订单')
    // 终态修订单（NB-3 done）不触发横幅；普通子单不参与判定
    expect(banner.text()).not.toContain('NB-3')
    // 挑战挂起期间行内编辑不可用（后端本就在变更前拒绝——隐藏防必错 UI）
    expect(w.find('[data-test="edit-dispatch-toggle"]').exists()).toBe(false)
    w.unmount()
  })

  it('修订单全部终态（done）→ 无横幅（谓词排除终态）；编辑并重派在列', async () => {
    baseImpl({}, { status: 'blocked' }, [AMENDMENT_DONE, PLAIN_CHILD])
    const w = mount(IssueDetailModal, { props: { issueId: 1 } })
    await flushPromises()
    expect(w.find('[data-test="challenge-active-block"]').exists()).toBe(false)
    expect(w.find('[data-test="edit-dispatch-toggle"]').exists()).toBe(true)
    w.unmount()
  })

  it('无子单（childrenList 空）→ 无横幅；非 blocked 单不拉子单也不误判', async () => {
    baseImpl({}, {}, [])
    const w = mount(IssueDetailModal, { props: { issueId: 1 } })
    await flushPromises()
    expect(w.find('[data-test="challenge-active-block"]').exists()).toBe(false)
    expect(w.find('[data-test="edit-dispatch-toggle"]').exists()).toBe(true)
    w.unmount()
  })
})

// ---------------------------------------------------------------------------
// 驳回回灌（challenge.reject）
// ---------------------------------------------------------------------------
describe('IssueDetailModal 驳回挑战', () => {
  it('子卡开合 + 复位；理由必填守卫（无纯否决通道）', async () => {
    baseImpl({}, { status: 'blocked' }, [AMENDMENT_ACTIVE])
    const w = mount(IssueDetailModal, { props: { issueId: 1 } })
    await flushPromises()
    await w.find('[data-test="challenge-reject-toggle"]').trigger('click')
    expect(w.find('[data-test="challenge-reject-subcard"]').exists()).toBe(true)
    expect((w.find('[data-test="challenge-reject-reason"]').element as HTMLTextAreaElement).value).toBe('')

    // 空理由 → warn + 零请求
    await w.find('[data-test="challenge-reject-run"]').trigger('click')
    await flushPromises()
    expect(useToast().toasts.some((t) => t.type === 'warn' && t.message.includes('驳回反馈必填'))).toBe(true)
    expect(callsFor('challenge.reject').length).toBe(0)

    // 纯空白同理（trim 守卫）
    await w.find('[data-test="challenge-reject-reason"]').setValue('   ')
    await w.find('[data-test="challenge-reject-run"]').trigger('click')
    await flushPromises()
    expect(callsFor('challenge.reject').length).toBe(0)
    w.unmount()
  })

  it('成功链：payload {id, reason}（target 仅显式选择时带）；成功 toast + changed + 子卡收起', async () => {
    baseImpl({}, { status: 'blocked' }, [AMENDMENT_ACTIVE])
    const w = mount(IssueDetailModal, { props: { issueId: 1 } })
    await flushPromises()
    await w.find('[data-test="challenge-reject-toggle"]').trigger('click')
    await w.find('[data-test="challenge-reject-reason"]').setValue('  验收意见不成立  ')
    await w.find('[data-test="challenge-reject-run"]').trigger('click')
    await flushPromises()
    expect(requestMock).toHaveBeenCalledWith('board', 'challenge.reject', { id: 1, reason: '验收意见不成立' })
    expect(useToast().toasts.some((t) => t.type === 'success' && t.message.includes('挑战已驳回'))).toBe(true)
    expect(w.emitted('changed')).toBeTruthy()
    expect(w.find('[data-test="challenge-reject-subcard"]').exists()).toBe(false)

    // 带 target：重开（状态复位）→ 选本地接收者 self → payload 带 target
    await w.find('[data-test="challenge-reject-toggle"]').trigger('click')
    await w.find('[data-test="challenge-reject-target"]').setValue('self')
    await w.find('[data-test="challenge-reject-reason"]').setValue('重派到本地')
    await w.find('[data-test="challenge-reject-run"]').trigger('click')
    await flushPromises()
    const calls = callsFor('challenge.reject')
    expect(calls[calls.length - 1]).toEqual(['board', 'challenge.reject', { id: 1, reason: '重派到本地', target: 'self' }])
    w.unmount()
  })

  it('失败臂：error toast「驳回失败」', async () => {
    baseImpl(
      { 'challenge.reject': () => Promise.reject(new Error('net')) },
      { status: 'blocked' },
      [AMENDMENT_ACTIVE],
    )
    const w = mount(IssueDetailModal, { props: { issueId: 1 } })
    await flushPromises()
    await w.find('[data-test="challenge-reject-toggle"]').trigger('click')
    await w.find('[data-test="challenge-reject-reason"]').setValue('理由')
    await w.find('[data-test="challenge-reject-run"]').trigger('click')
    await flushPromises()
    expect(useToast().toasts.some((t) => t.type === 'error' && t.message.includes('驳回失败'))).toBe(true)
    w.unmount()
  })
})

// ---------------------------------------------------------------------------
// 编辑并重派（issue.edit_and_dispatch）
// ---------------------------------------------------------------------------
describe('IssueDetailModal 编辑并重派', () => {
  it('子卡开合 + 三键预填现状；空标题守卫', async () => {
    baseImpl({}, { title: '原标题', description: '原描述', acceptance_criteria: '原AC' }, [])
    const w = mount(IssueDetailModal, { props: { issueId: 1 } })
    await flushPromises()
    await w.find('[data-test="edit-dispatch-toggle"]').trigger('click')
    expect(w.find('[data-test="edit-dispatch-subcard"]').exists()).toBe(true)
    expect((w.find('[data-test="edit-dispatch-title"]').element as HTMLInputElement).value).toBe('原标题')
    expect((w.find('[data-test="edit-dispatch-desc"]').element as HTMLTextAreaElement).value).toBe('原描述')
    expect((w.find('[data-test="edit-dispatch-ac"]').element as HTMLTextAreaElement).value).toBe('原AC')

    // 清空标题 → warn + 零请求
    await w.find('[data-test="edit-dispatch-title"]').setValue('  ')
    await w.find('[data-test="edit-dispatch-run"]').trigger('click')
    await flushPromises()
    expect(useToast().toasts.some((t) => t.type === 'warn' && t.message.includes('标题不能为空'))).toBe(true)
    expect(callsFor('issue.edit_and_dispatch').length).toBe(0)
    w.unmount()
  })

  it('成功链：payload 三键（AC 留空 = 清除语义上送空串）；成功 toast + changed + 收起', async () => {
    baseImpl({}, { title: '原标题', description: '原描述', acceptance_criteria: '原AC' }, [])
    const w = mount(IssueDetailModal, { props: { issueId: 1 } })
    await flushPromises()
    await w.find('[data-test="edit-dispatch-toggle"]').trigger('click')
    await w.find('[data-test="edit-dispatch-title"]').setValue('新标题')
    await w.find('[data-test="edit-dispatch-desc"]').setValue('新描述')
    // AC 清空（留空 = 清除）
    await w.find('[data-test="edit-dispatch-ac"]').setValue('')
    await w.find('[data-test="edit-dispatch-run"]').trigger('click')
    await flushPromises()
    expect(requestMock).toHaveBeenCalledWith('board', 'issue.edit_and_dispatch', {
      id: 1,
      title: '新标题',
      description: '新描述',
      acceptance_criteria: '',
    })
    expect(useToast().toasts.some((t) => t.type === 'success' && t.message.includes('已保存并重派'))).toBe(true)
    expect(w.emitted('changed')).toBeTruthy()
    expect(w.find('[data-test="edit-dispatch-subcard"]').exists()).toBe(false)

    // 带 target：重开 → 选节点 → payload 带 target
    await w.find('[data-test="edit-dispatch-toggle"]').trigger('click')
    await w.find('[data-test="edit-dispatch-target"]').setValue('self')
    await w.find('[data-test="edit-dispatch-run"]').trigger('click')
    await flushPromises()
    const calls = callsFor('issue.edit_and_dispatch')
    expect(calls[calls.length - 1][2].target).toBe('self')
    w.unmount()
  })

  it('失败臂：error toast「保存并重派失败」', async () => {
    baseImpl({ 'issue.edit_and_dispatch': () => Promise.reject(new Error('net')) }, {}, [])
    const w = mount(IssueDetailModal, { props: { issueId: 1 } })
    await flushPromises()
    await w.find('[data-test="edit-dispatch-toggle"]').trigger('click')
    await w.find('[data-test="edit-dispatch-title"]').setValue('标题')
    await w.find('[data-test="edit-dispatch-run"]').trigger('click')
    await flushPromises()
    expect(useToast().toasts.some((t) => t.type === 'error' && t.message.includes('保存并重派失败'))).toBe(true)
    // 失败不收起子卡（内容保留）
    expect(w.find('[data-test="edit-dispatch-subcard"]').exists()).toBe(true)
    w.unmount()
  })
})

// ---------------------------------------------------------------------------
// C 线意图确认卡（issue.dispatch / issue.edit_and_dispatch 双通道）
// ---------------------------------------------------------------------------
describe('IssueDetailModal 意图确认卡', () => {
  it('dispatch 通道：confirmation_required → 卡片接管（hash 截 8 位展示）；取消 = 零副作用提示', async () => {
    baseImpl({ 'issue.dispatch': INTENT_CHANGED }, {}, [])
    const w = mount(IssueDetailModal, { props: { issueId: 1 } })
    await flushPromises()
    const vm = w.vm as any
    vm.dispatchTarget = 'self'
    await vm.dispatchIssue()
    await flushPromises()

    const card = w.find('[data-test="intent-confirm-card"]')
    expect(card.exists()).toBe(true)
    expect(card.text()).toContain('意图确认')
    expect(card.text()).toContain('需求已变化')
    expect(card.text()).toContain('需求已变化（意图哈希不一致）')
    // hash 截 8 位：前缀在、全量不在
    expect(card.text()).toContain('aabbccdd')
    expect(card.text()).not.toContain('aabbccdd11223344')
    // 取消语义行：派发通道 = 零副作用
    expect(card.text()).toContain('单据保持原样（未产生任何改动）')
    // 拦截时无成功 toast，只有一次请求（零副作用 = 后端未派发）
    expect(useToast().toasts.some((t) => t.type === 'success')).toBe(false)
    expect(callsFor('issue.dispatch').length).toBe(1)

    // 取消 → info toast + 卡片消失 + 无第二次请求
    await w.find('[data-test="intent-confirm-no"]').trigger('click')
    expect(w.find('[data-test="intent-confirm-card"]').exists()).toBe(false)
    expect(useToast().toasts.some((t) => t.type === 'info' && t.message.includes('单据保持原样'))).toBe(true)
    expect(callsFor('issue.dispatch').length).toBe(1)
    w.unmount()
  })

  it('dispatch 通道：确认 = confirm_intent:true 重发 + 成功 toast + 卡片消失', async () => {
    let dispatchCalls = 0
    baseImpl(
      {
        'issue.dispatch': () => {
          dispatchCalls++
          return Promise.resolve(dispatchCalls === 1 ? INTENT_CHANGED : { task_id: 'task11112233445566' })
        },
      },
      {},
      [],
    )
    const w = mount(IssueDetailModal, { props: { issueId: 1 } })
    await flushPromises()
    const vm = w.vm as any
    vm.dispatchTarget = 'self'
    await vm.dispatchIssue()
    await flushPromises()
    expect(w.find('[data-test="intent-confirm-card"]').exists()).toBe(true)

    await w.find('[data-test="intent-confirm-yes"]').trigger('click')
    await flushPromises()
    const calls = callsFor('issue.dispatch')
    expect(calls.length).toBe(2)
    expect(calls[1]).toEqual(['board', 'issue.dispatch', { id: 1, target: 'self', confirm_intent: true }])
    expect(useToast().toasts.some((t) => t.type === 'success' && t.message.includes('已确认重派'))).toBe(true)
    expect(w.find('[data-test="intent-confirm-card"]').exists()).toBe(false)
    expect(w.emitted('changed')).toBeTruthy()
    w.unmount()
  })

  it('edit_and_dispatch 通道：终结链计数展示；取消 = 编辑已保存提示 + 重拉详情 + changed', async () => {
    baseImpl({ 'issue.edit_and_dispatch': TERMINAL_CHAIN }, { title: '原标题', description: '', acceptance_criteria: null }, [])
    const w = mount(IssueDetailModal, { props: { issueId: 1 } })
    await flushPromises()
    const getsBefore = callsFor('issue.get').length
    await w.find('[data-test="edit-dispatch-toggle"]').trigger('click')
    await w.find('[data-test="edit-dispatch-title"]').setValue('改标题')
    await w.find('[data-test="edit-dispatch-run"]').trigger('click')
    await flushPromises()

    const card = w.find('[data-test="intent-confirm-card"]')
    expect(card.exists()).toBe(true)
    expect(card.text()).toContain('需求未变 + 已有终结挑战链')
    expect(card.text()).toContain('2 条')
    // 取消语义行：编辑通道 = 编辑已保存
    expect(card.text()).toContain('单据不重派（注意：编辑内容已保存）')

    await w.find('[data-test="intent-confirm-no"]').trigger('click')
    expect(w.find('[data-test="intent-confirm-card"]').exists()).toBe(false)
    expect(useToast().toasts.some((t) => t.type === 'info' && t.message.includes('编辑内容已保存，单据未重派'))).toBe(true)
    // 取消后重拉详情（编辑先落盘——视图须回读后端真态）
    expect(callsFor('issue.get').length).toBe(getsBefore + 1)
    expect(w.emitted('changed')).toBeTruthy()
    w.unmount()
  })

  it('确认卡确认失败：error toast「确认重派失败」+ 卡片保留', async () => {
    let dispatchCalls = 0
    baseImpl(
      {
        'issue.dispatch': () => {
          dispatchCalls++
          // 拦截臂返回卡片数据；确认臂返回失败
          return Promise.resolve(dispatchCalls === 1 ? INTENT_CHANGED : Promise.reject(new Error('net')))
        },
      },
      {},
      [],
    )
    const w = mount(IssueDetailModal, { props: { issueId: 1 } })
    await flushPromises()
    const vm = w.vm as any
    vm.dispatchTarget = 'self'
    await vm.dispatchIssue()
    await flushPromises()
    expect(w.find('[data-test="intent-confirm-card"]').exists()).toBe(true)

    await w.find('[data-test="intent-confirm-yes"]').trigger('click')
    await flushPromises()
    expect(useToast().toasts.some((t) => t.type === 'error' && t.message.includes('确认重派失败'))).toBe(true)
    w.unmount()
  })

  it('决策面板重派（actRedispatch）同走意图闸：confirmation_required → 卡片接管', async () => {
    baseImpl({ 'issue.dispatch': INTENT_CHANGED }, {}, [])
    const w = mount(IssueDetailModal, { props: { issueId: 1 } })
    await flushPromises()
    const vm = w.vm as any
    vm.decisionTarget = 'self'
    await vm.actRedispatch()
    await flushPromises()
    expect(w.find('[data-test="intent-confirm-card"]').exists()).toBe(true)
    expect(callsFor('issue.dispatch').length).toBe(1)
    // 取消收场
    await w.find('[data-test="intent-confirm-no"]').trigger('click')
    expect(useToast().toasts.some((t) => t.type === 'info' && t.message.includes('单据保持原样'))).toBe(true)
    w.unmount()
  })
})
