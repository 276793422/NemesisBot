import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { useToast } from '../../../composables/useToast'

// W2 P3 前端（2026-08-31）：看板页签的 dispatch 级测试。
// - BoardKanban：列渲染 + 拖拽 → issue.move payload + 非法转移前端拦截 + 点击卡片开详情；
// - InboxPanel：列表/未读徽标/单条已读/全部已读 + dispatch_failed 徽标（P4）；
// - ProjectPanel：创建 payload + 归档走 project.update status=archived；
// - IssueDetailModal：评论线程（parent_id 一层）+ 回复自带 @作者 + 提交带 parent_id；
// - AutopilotPanel（P4）：创建/编辑/启停/立即运行/删除/run 历史。
// 后端行为由 crates/nemesis-web/src/handlers/board/tests.rs 钉住（后端唯一真相源）。

const requestMock = vi.fn()
vi.mock('../../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
  initWSAPI: vi.fn(),
}))

// useSSE 打桩（连接层不在本测试范围）：记录订阅，测试内手动触发
// board-changed 验证 DiscussionPanel 的增量拉取链路。
const sseHandlers = new Map<string, (data?: unknown) => void>()
vi.mock('../../../composables/useSSE', () => ({
  on: vi.fn((type: string, handler: (data?: unknown) => void) => {
    sseHandlers.set(type, handler)
  }),
  off: vi.fn((type: string) => {
    sseHandlers.delete(type)
  }),
}))

import BoardKanban from '../BoardKanban.vue'
import InboxPanel from '../InboxPanel.vue'
import ProjectPanel from '../ProjectPanel.vue'
import IssueDetailModal from '../IssueDetailModal.vue'
import AutopilotPanel from '../AutopilotPanel.vue'
import BoardTabs from '../BoardTabs.vue'
import DiscussionPanel from '../DiscussionPanel.vue'
import BoardConfigPanel from '../BoardConfigPanel.vue'
import AuditPanel from '../AuditPanel.vue'
import IssueListView from '../../../views/IssueListView.vue'

function issue(over: Record<string, unknown> = {}) {
  return {
    id: 1,
    number: 'NB-1',
    title: '任务一',
    description: '',
    status: 'backlog',
    priority: 1,
    assignee: null,
    assignee_id: null,
    creator: { kind: 'admin', id: 'admin' },
    project_id: null,
    due_date: null,
    position: 1,
    acceptance_criteria: null,
    origin: null,
    created_at: 1700000000,
    updated_at: 1700000000,
    ...over,
  }
}

const emptyIssueR = { issue: issue() }

beforeEach(() => {
  requestMock.mockReset()
  useToast().toasts.splice(0)
  requestMock.mockImplementation((_m: string, cmd: string) => {
    if (cmd === 'issue.list') return Promise.resolve({ issues: [], total: 0 })
    if (cmd === 'project.list') return Promise.resolve({ projects: [] })
    if (cmd === 'nodes.list') return Promise.resolve({ nodes: [] })
    if (cmd === 'inbox.list') return Promise.resolve({ notifications: [], unread: 0 })
    if (cmd === 'issue.get') return Promise.resolve(emptyIssueR)
    if (cmd === 'attachment.list') return Promise.resolve({ attachments: [] })
    return Promise.resolve({})
  })
})

describe('BoardKanban（看板）', () => {
  async function mountKanban(issues: any[]) {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'issue.list') return Promise.resolve({ issues, total: issues.length })
      if (cmd === 'project.list') return Promise.resolve({ projects: [] })
      if (cmd === 'nodes.list') return Promise.resolve({ nodes: [] })
      if (cmd === 'issue.get') return Promise.resolve({ issue: issues[0] })
      if (cmd === 'attachment.list') return Promise.resolve({ attachments: [] })
      return Promise.resolve({})
    })
    const w = mount(BoardKanban)
    await flushPromises()
    return w
  }

  it('渲染 7 列，issue 落在正确列', async () => {
    const w = await mountKanban([
      issue({ status: 'backlog' }),
      issue({ id: 2, number: 'NB-2', title: '任务二', status: 'in_progress' }),
    ])
    const cols = w.findAll('.kanban-col')
    expect(cols.length).toBe(7)
    expect(cols[0].text()).toContain('NB-1')
    expect(cols[2].text()).toContain('NB-2')
    expect(cols[0].text()).not.toContain('NB-2')
  })

  it('拖拽到目标列 → issue.move（追加末尾 position）', async () => {
    const w = await mountKanban([
      issue({ status: 'backlog', position: 1 }),
      issue({ id: 2, number: 'NB-2', title: '任务二', status: 'todo', position: 1 }),
    ])
    // 拖 backlog 的 NB-1 → 丢到 Todo 列空白处（列内 maxPos=1 → 追加 position=2）。
    const card = w.findAll('.kanban-card').find((c) => c.text().includes('NB-1'))!
    await card.trigger('dragstart')
    const todoCol = w.findAll('.kanban-col')[1]
    await todoCol.trigger('drop')
    await flushPromises()
    const call = requestMock.mock.calls.find((c) => c[1] === 'issue.move')!
    expect(call[2]).toEqual({ id: 1, status: 'todo', position: 2 })
  })

  it('非法转移前端拦截（done 卡片拖去 backlog → warn，不发 issue.move）', async () => {
    const w = await mountKanban([issue({ status: 'done' })])
    const card = w.findAll('.kanban-card')[0]
    await card.trigger('dragstart')
    const backlogCol = w.findAll('.kanban-col')[0]
    await backlogCol.trigger('drop')
    await flushPromises()
    expect(requestMock.mock.calls.some((c) => c[1] === 'issue.move')).toBe(false)
    expect(useToast().toasts.some((t) => t.type === 'warn')).toBe(true)
  })

  it('点击卡片 → 打开共享详情弹窗（issue.get 被调）', async () => {
    const w = await mountKanban([issue()])
    await w.findAll('.kanban-card')[0].trigger('click')
    await flushPromises()
    expect(w.find('.modal-backdrop').exists()).toBe(true)
    expect(requestMock.mock.calls.some((c) => c[1] === 'issue.get')).toBe(true)
  })
})

describe('InboxPanel（收件箱）', () => {
  it('渲染通知 + 未读数；点击未读条目 → inbox.mark_read {id}', async () => {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'inbox.list')
        return Promise.resolve({
          notifications: [
            { id: 1, recipient: { kind: 'admin', id: 'admin' }, kind: 'commented', title: 'NB-1 新评论', content: '正文', issue_id: 1, read: false, created_at: 1700000000 },
            { id: 2, recipient: { kind: 'admin', id: 'admin' }, kind: 'assigned', title: 'NB-2 指派', content: '', issue_id: 2, read: true, created_at: 1700000001 },
          ],
          unread: 1,
        })
      return Promise.resolve({ marked: 1, unread: 0 })
    })
    const w = mount(InboxPanel)
    await flushPromises()
    expect(w.text()).toContain('NB-1 新评论')
    expect(w.text()).toContain('未读 1')

    await w.findAll('.inbox-item')[0].trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.find((c) => c[1] === 'inbox.mark_read')!
    expect(call[2]).toEqual({ id: 1 })
  })

  it('全部已读 → inbox.mark_read {all:true}', async () => {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'inbox.list')
        return Promise.resolve({
          notifications: [
            { id: 1, recipient: { kind: 'admin', id: 'admin' }, kind: 'mentioned', title: 't', content: 'c', issue_id: null, read: false, created_at: 1700000000 },
          ],
          unread: 1,
        })
      return Promise.resolve({ marked: 1, unread: 0 })
    })
    const w = mount(InboxPanel)
    await flushPromises()
    await w.findAll('button').find((b) => b.text().includes('全部已读'))!.trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.find((c) => c[1] === 'inbox.mark_read')!
    expect(call[2]).toEqual({ all: true })
  })

  it('P4 dispatch_failed 通知 → 「派发失败」徽标（badge-error）', async () => {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'inbox.list')
        return Promise.resolve({
          notifications: [
            { id: 1, recipient: { kind: 'admin', id: 'admin' }, kind: 'dispatch_failed', title: 'NB-3 派发失败', content: '派发超时（3600s 无回报）', issue_id: 3, read: false, created_at: 1700000000 },
          ],
          unread: 1,
        })
      return Promise.resolve({})
    })
    const w = mount(InboxPanel)
    await flushPromises()
    expect(w.text()).toContain('派发失败')
    expect(w.find('.badge-error').exists()).toBe(true)
    expect(w.text()).toContain('NB-3 派发失败')
  })
})

describe('ProjectPanel（项目）', () => {
  function proj(over: Record<string, unknown> = {}) {
    return { id: 1, name: '主项目', description: 'd', status: 'active', icon: '🚀', created_at: 1700000000, ...over }
  }

  it('创建项目 → project.create payload', async () => {
    const w = mount(ProjectPanel)
    await flushPromises()
    await w.findAll('button').find((b) => b.text().includes('新建项目'))!.trigger('click')
    const input = w.findAll('input.form-input').find((i) => i.attributes('placeholder')?.includes('项目名'))!
    await input.setValue('新项目')
    await w.findAll('button').find((b) => b.text() === '创建')!.trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.find((c) => c[1] === 'project.create')!
    expect(call[2].name).toBe('新项目')
  })

  it('项目类型下拉：创建弹窗两档（项目开发/需求开发），payload 带 project_type', async () => {
    const w = mount(ProjectPanel)
    await flushPromises()
    await w.findAll('button').find((b) => b.text().includes('新建项目'))!.trigger('click')
    // 下拉在图标右侧同一行；两档（requirement-dev 定制编排流程接入）。
    const sel = w.find('[data-test="project-type-select"]')
    expect(sel.exists()).toBe(true)
    const opts = sel.findAll('option')
    expect(opts.length).toBe(2)
    expect(opts[0].text()).toContain('项目开发')
    expect(opts[1].text()).toContain('需求开发')
    // 默认值 + 提交 payload 显式带所选类型（创建后不可修改）。
    expect((sel.element as HTMLSelectElement).value).toBe('project-dev')
    await w.findAll('input.form-input').find((i) => i.attributes('placeholder')?.includes('项目名'))!.setValue('类型项目')
    await w.findAll('button').find((b) => b.text() === '创建')!.trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.find((c) => c[1] === 'project.create')!
    expect(call[2].project_type).toBe('project-dev')

    // 选需求开发 → payload 带该类型（requirement-dev 流程入口）。
    const w3 = mount(ProjectPanel)
    await flushPromises()
    await w3.findAll('button').find((b) => b.text().includes('新建项目'))!.trigger('click')
    const sel3 = w3.find('[data-test="project-type-select"]')
    await sel3.setValue('requirement-dev')
    await w3.findAll('input.form-input').find((i) => i.attributes('placeholder')?.includes('项目名'))!.setValue('需求项目')
    await w3.findAll('button').find((b) => b.text() === '创建')!.trigger('click')
    await flushPromises()
    const call3 = requestMock.mock.calls.find((c) => c[1] === 'project.create' && c[2].name === '需求项目')!
    expect(call3[2].project_type).toBe('requirement-dev')

    // 防误改：编辑弹窗不得提供项目类型修改入口（带项目列表的独立挂载）。
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'project.list')
        return Promise.resolve({ projects: [proj({ id: 1, name: '主项目' })] })
      return Promise.resolve({})
    })
    const w2 = mount(ProjectPanel)
    await flushPromises()
    await w2.findAll('button').find((b) => b.text() === '编辑')!.trigger('click')
    expect(w2.find('[data-test="project-type-select"]').exists()).toBe(false)
  })

  it('requirement-dev 批2：创建时支持可选需求文档、行内展示 phase 徽章与独立方案里程碑点', async () => {
    const w = mount(ProjectPanel)
    await flushPromises()
    await w.findAll('button').find((b) => b.text().includes('新建项目'))!.trigger('click')
    // project-dev 时不显示需求文档输入框。
    expect(w.find('[data-test="requirement-doc-input"]').exists()).toBe(false)
    await w.find('[data-test="project-type-select"]').setValue('requirement-dev')
    expect(w.find('[data-test="requirement-doc-input"]').exists()).toBe(true)
    await w.findAll('input.form-input').find((i) => i.attributes('placeholder')?.includes('项目名'))!.setValue('需求新项目')
    await w.find('[data-test="requirement-doc-input"]').setValue('# 需求正文\n支持登录')
    await w.findAll('button').find((b) => b.text() === '创建')!.trigger('click')
    await flushPromises()
    const createCall = requestMock.mock.calls.find((c) => c[1] === 'project.create' && c[2].name === '需求新项目')!
    expect(createCall[2].project_type).toBe('requirement-dev')
    expect(createCall[2].requirement_doc).toBe('# 需求正文\n支持登录')

    // 列表展示 phase 徽章 + plan_confirm 独立里程碑点（不折叠进 spec）。
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'project.list')
        return Promise.resolve({
          projects: [
            proj({
              id: 7,
              name: '需求开发项目',
              status: 'pending_confirm',
              project_type: 'requirement-dev',
              phase: 'pending_confirm',
            } as any),
          ],
        })
      if (cmd === 'touchpoint.list')
        return Promise.resolve({
          touchpoints: [
            {
              touchpoint: { id: 11, issue_id: 21, project_id: 7, kind: 'plan_confirm', status: 'pending', deadline_ms: 0, payload: '{}', human_input: null, veto_rounds: 0 },
              issue_number: 'NB-1',
              issue_title: '需求开发项目',
              issue_status: 'backlog',
              overdue: false,
            },
            {
              touchpoint: { id: 12, issue_id: 21, project_id: 7, kind: 'spec', status: 'confirmed', deadline_ms: 0, payload: '{}', human_input: null, veto_rounds: 0 },
              issue_number: 'NB-1',
              issue_title: '需求开发项目',
              issue_status: 'backlog',
              overdue: false,
            },
            {
              // BUG-20261220-009：delivery_accept 独立里程碑点（不再落 spec
              // slot 折叠成第二个「规格」）。
              touchpoint: { id: 13, issue_id: 21, project_id: 7, kind: 'delivery_accept', status: 'pending', deadline_ms: 0, payload: '{}', human_input: null, veto_rounds: 0 },
              issue_number: 'NB-1',
              issue_title: '需求开发项目',
              issue_status: 'backlog',
              overdue: false,
            },
          ],
        })
      return Promise.resolve({})
    })
    const w2 = mount(ProjectPanel)
    await flushPromises()
    // phase 徽章 = 拍板八步表逐字镜像（ProjectPhase::display_zh）。
    expect(w2.find('[data-test="project-phase-badge"]').text()).toBe('步骤 2/8 方案设计+方案确认（待确认）')
    const dots = w2.findAll('[data-test="milestone-strip"] .ms-dot').map((b) => b.text())
    expect(dots.some((t) => t.includes('方案'))).toBe(true)
    expect(dots.some((t) => t.includes('规格'))).toBe(true)
    // BUG-20261220-009：delivery_accept 独立「验收」点；规格点仍恰好一个
    //（此前 delivery_accept 折进 spec slot：验收点缺席 + 规格点被覆盖）。
    expect(dots.some((t) => t.includes('验收'))).toBe(true)
    expect(dots.filter((t) => t.includes('规格'))).toHaveLength(1)
    // 拍板八步步骤条：8 个环节逐个可见（瞬时环节也占位）；当前环节高亮、
    // 已过环节 ✓、未到环节灰。phase=pending_confirm（步骤 2 中）→ 1 过 2 现 3-8 未到。
    const chips = w2.findAll('[data-test="reqdev-steps"] .rs-chip').map((c) => ({
      text: c.text(),
      cls: c.classes(),
    }))
    expect(chips).toHaveLength(8)
    expect(chips[0].cls).toContain('rs-passed')
    expect(chips[1].cls).toContain('rs-current')
    expect(chips[1].text).toContain('2. 方案设计+方案确认')
    for (let i = 2; i < 8; i++) expect(chips[i].cls).toContain('rs-pending')
    // 瞬时环节名称逐字对齐拍板表（步骤 1 需求识别 / 步骤 3 验收设计）。
    expect(chips[0].text).toContain('1. 需求识别')
    expect(chips[2].text).toContain('3. 验收设计')
    expect(chips[7].text).toContain('8. 验收交付+报告回写')
  })

  it('requirement-dev 八步步骤条：人工中途收口如实标跳过；全部走完全绿', async () => {
    // 场景 A：status=completed 但 phase=implementing（人工收口于步骤 5）——
    // 步骤 1-4 ✓、5 高亮、6-8 虚线「人工收口跳过」（不假装走完）。
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'project.list')
        return Promise.resolve({
          projects: [
            proj({
              id: 8,
              name: '人工收口项目',
              status: 'completed',
              project_type: 'requirement-dev',
              phase: 'implementing',
            } as any),
          ],
        })
      return Promise.resolve({})
    })
    const w = mount(ProjectPanel)
    await flushPromises()
    // BUG-20261220-009：人工收口态主徽标如实「已完成」，不按半途 phase
    // 假亮「推进中」（跳过细节由步骤条承担）。
    expect(w.find('[data-test="project-status-badge"]').text()).toBe('已完成')
    const chips = w.findAll('[data-test="reqdev-steps"] .rs-chip').map((c) => c.classes())
    for (let i = 0; i < 4; i++) expect(chips[i]).toContain('rs-passed')
    expect(chips[4]).toContain('rs-current')
    for (let i = 5; i < 8; i++) expect(chips[i]).toContain('rs-skipped')
    // skipped chip 悬浮说明带「人工收口跳过」（如实呈现，不是错误态）。
    const skippedTitle = w
      .findAll('[data-test="reqdev-steps"] .rs-chip')
      .find((c) => c.classes().includes('rs-skipped'))!
      .attributes('title')
    expect(skippedTitle).toContain('人工收口跳过')

    // 场景 B：status=completed + phase=completed（流程全走完）→ 8 环节全 ✓。
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'project.list')
        return Promise.resolve({
          projects: [
            proj({
              id: 9,
              name: '全走完项目',
              status: 'completed',
              project_type: 'requirement-dev',
              phase: 'completed',
            } as any),
          ],
        })
      return Promise.resolve({})
    })
    const w2 = mount(ProjectPanel)
    await flushPromises()
    const chips2 = w2.findAll('[data-test="reqdev-steps"] .rs-chip').map((c) => c.classes())
    expect(chips2).toHaveLength(8)
    for (let i = 0; i < 8; i++) expect(chips2[i]).toContain('rs-passed')
  })

  it('requirement-dev 步骤条四段式（2026-12-14 批 3）：段标/竖分隔/人工闸标/循环轮次投影', async () => {
    // 场景 A：步骤 5 进行中 + 2 张修复单（origin_type=req_fix）→ 步骤 5 chip ⟳×2。
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'project.list')
        return Promise.resolve({
          projects: [
            proj({
              id: 10,
              name: '分段项目',
              status: 'in_progress',
              project_type: 'requirement-dev',
              phase: 'implementing',
            } as any),
          ],
        })
      if (cmd === 'issue.list')
        return Promise.resolve({
          issues: [
            issue({ id: 101, number: 'NB-11', title: '修复单A', project_id: 10, origin: { origin_type: 'req_fix', origin_id: '9', origin_meta: {} } }),
            issue({ id: 102, number: 'NB-12', title: '修复单B', project_id: 10, origin: { origin_type: 'req_fix', origin_id: '9', origin_meta: {} } }),
          ],
          total: 2,
        })
      return Promise.resolve({})
    })
    const w = mount(ProjectPanel)
    await flushPromises()
    const strip = w.find('[data-test="reqdev-steps"]')
    // 四段段标逐字（拍板表：立项/实现/验证/交付）。
    const segLabels = strip.findAll('.rs-seg-label').map((s) => s.text())
    expect(segLabels).toEqual(['立项', '实现', '验证', '交付'])
    // 段间竖分隔 3 道。
    expect(strip.findAll('.rs-seg-divider')).toHaveLength(3)
    // chip DOM 顺序保持 1→8（分段不改变扁平顺序——既有索引断言的兼容前提）。
    const chips = strip.findAll('.rs-chip')
    expect(chips).toHaveLength(8)
    // 人工闸 🔒 只在步骤 2/8 chip 尾。
    expect(chips[1].text()).toContain('🔒')
    expect(chips[7].text()).toContain('🔒')
    expect(chips[0].text()).not.toContain('🔒')
    expect(chips[4].text()).not.toContain('🔒')
    // 步骤 5 循环轮次 ⟳×2（与后端 count_project_fix_rounds 同口径：不排状态）。
    expect(chips[4].text()).toContain('⟳×2')

    // 场景 B：无修复单 → 步骤 5 chip 无轮次计数（⟳ 标只在 s.loop 数据层，
    // chip 文本不显示）。
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'project.list')
        return Promise.resolve({
          projects: [
            proj({
              id: 11,
              name: '零轮项目',
              status: 'in_progress',
              project_type: 'requirement-dev',
              phase: 'implementing',
            } as any),
          ],
        })
      return Promise.resolve({})
    })
    const w2 = mount(ProjectPanel)
    await flushPromises()
    const chip5 = w2.findAll('[data-test="reqdev-steps"] .rs-chip')[4]
    expect(chip5.text()).not.toContain('⟳×')
  })

  it('requirement-dev 完整依赖图弹窗（拍板②）：8 节点串联 + 循环注记带实测轮次', async () => {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'project.list')
        return Promise.resolve({
          projects: [
            proj({
              id: 12,
              name: '依赖图项目',
              status: 'in_progress',
              project_type: 'requirement-dev',
              phase: 'implementing',
            } as any),
          ],
        })
      if (cmd === 'issue.list')
        return Promise.resolve({
          issues: [
            issue({ id: 103, number: 'NB-13', title: '修复单C', project_id: 12, origin: { origin_type: 'req_fix', origin_id: '9', origin_meta: {} } }),
          ],
          total: 1,
        })
      return Promise.resolve({})
    })
    const w = mount(ProjectPanel)
    await flushPromises()
    // 初始模态不存在。
    expect(w.find('[data-test="reqdev-flow-graph"]').exists()).toBe(false)
    await w.find('[data-test="reqdev-flow-btn"]').trigger('click')
    const graph = w.find('[data-test="reqdev-flow-graph"]')
    expect(graph.exists()).toBe(true)
    // 8 节点串联（步骤号逐个可见；四段段标在场）。
    for (let no = 1; no <= 8; no++) {
      expect(graph.find(`[data-test="reqdev-flow-step-${no}"]`).exists()).toBe(true)
    }
    const segLabels = graph.findAll('.fg-seg-label').map((s) => s.text())
    expect(segLabels).toEqual(['立项', '实现', '验证', '交付'])
    // 步骤 2 机器初评循环注记；步骤 5 修复循环注记带实测轮次（1 轮）。
    const loopNotes = graph.findAll('[data-test="reqdev-flow-loopnote"]').map((n) => n.text())
    expect(loopNotes.some((t) => t.includes('机器初评循环'))).toBe(true)
    expect(loopNotes.some((t) => t.includes('已循环 1 轮'))).toBe(true)
    // 步骤 8 节点带人工闸徽。
    expect(graph.find('[data-test="reqdev-flow-step-8"]').text()).toContain('人工闸')
    // 依赖文案逐节点在场（步骤 7 回流 步骤5 的关键注记）。
    expect(graph.find('[data-test="reqdev-flow-step-7"]').text()).toContain('回流 步骤5')
    // 关闭模态。
    await w.findAll('.modal-footer button').find((b) => b.text() === '关闭')!.trigger('click')
    expect(w.find('[data-test="reqdev-flow-graph"]').exists()).toBe(false)
  })

  it('P2/B1：档案目录填写 → payload 带 directory；留空 → 不带该键（自动分配）', async () => {
    const w = mount(ProjectPanel)
    await flushPromises()
    await w.findAll('button').find((b) => b.text().includes('新建项目'))!.trigger('click')
    const inputs = w.findAll('input.form-input')
    await inputs.find((i) => i.attributes('placeholder')?.includes('项目名'))!.setValue('档案项目')
    // 显式目录路径 → payload 带 directory
    await inputs.find((i) => i.attributes('placeholder')?.includes('board-projects'))!.setValue('X:/archives/demo')
    await w.findAll('button').find((b) => b.text() === '创建')!.trigger('click')
    await flushPromises()
    const withDir = requestMock.mock.calls.find((c) => c[1] === 'project.create')!
    expect(withDir[2].directory).toBe('X:/archives/demo')

    // 留空 → payload 不含 directory 键（后端自动分配）
    const w2 = mount(ProjectPanel)
    await flushPromises()
    await w2.findAll('button').find((b) => b.text().includes('新建项目'))!.trigger('click')
    await w2.findAll('input.form-input').find((i) => i.attributes('placeholder')?.includes('项目名'))!.setValue('自动项目')
    await w2.findAll('button').find((b) => b.text() === '创建')!.trigger('click')
    await flushPromises()
    const withoutDir = requestMock.mock.calls.find((c) => c[1] === 'project.create' && c[2].name === '自动项目')!
    expect('directory' in withoutDir[2]).toBe(false)
  })

  it('P2/B1：创建成功 toast 显示后端解析出的档案目录；表单清空', async () => {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'project.create')
        return Promise.resolve({ created: true, project: { id: 9 }, directory: 'C:/ws/board-projects/demo' })
      return Promise.resolve({})
    })
    const w = mount(ProjectPanel)
    await flushPromises()
    await w.findAll('button').find((b) => b.text().includes('新建项目'))!.trigger('click')
    await w.findAll('input.form-input').find((i) => i.attributes('placeholder')?.includes('项目名'))!.setValue('demo')
    await w.findAll('button').find((b) => b.text() === '创建')!.trigger('click')
    await flushPromises()
    const toasts = useToast().toasts.map((t) => t.message).join('\n')
    expect(toasts).toContain('C:/ws/board-projects/demo')
    // 弹窗关闭 + 表单重置（再开时目录输入为空）
    expect(w.find('.modal-backdrop').exists()).toBe(false)
  })

  it('P2/B1：项目行显示档案目录（📁 前缀）', async () => {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'project.list')
        return Promise.resolve({
          projects: [
            proj({ id: 1, name: '带目录', directory: 'C:/archives/one' }),
            proj({ id: 2, name: '无目录', directory: null }),
          ],
        })
      return Promise.resolve({})
    })
    const w = mount(ProjectPanel)
    await flushPromises()
    expect(w.text()).toContain('C:/archives/one')
  })

  it('P6/F10：绑定目录项目显示「📂 档案」入口 → project.open_dir 只传 project_id', async () => {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'project.list')
        return Promise.resolve({
          projects: [
            proj({ id: 1, name: '带目录', directory: 'C:/archives/one' }),
            proj({ id: 2, name: '无目录', directory: null }),
          ],
        })
      return Promise.resolve({})
    })
    const w = mount(ProjectPanel)
    await flushPromises()
    // 只在绑定目录的行出现（无目录项目不显示入口）
    const archiveBtns = w.findAll('button').filter((b) => b.text().includes('📂 档案'))
    expect(archiveBtns.length).toBe(1)
    await archiveBtns[0].trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.find((c) => c[1] === 'project.open_dir')!
    expect(call[2]).toEqual({ project_id: 1 })
  })

  it('P6/F11：进度行显示档案完整性 ⚠（missing_blocks → 缺 N 块 + hover 明细）', async () => {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'project.list') return Promise.resolve({ projects: [proj({ id: 1, name: '缺块项目' })] })
      if (cmd === 'project.progress')
        return Promise.resolve({
          projects: [
            {
              project_id: 1, name: '缺块项目', status: 'in_progress',
              total: 2, counts: { done: 2 }, stage: '已完成',
              archive_integrity: 'ok',
              archive_missing_blocks: ['NB-3:manifest', 'NB-4:landed'],
            },
          ],
        })
      return Promise.resolve({})
    })
    const w = mount(ProjectPanel)
    await flushPromises()
    const warn = w.findAll('.badge').find((b) => b.text().includes('⚠ 缺 2 块'))
    expect(warn).toBeTruthy()
    expect(warn!.attributes('title')).toContain('NB-3:manifest')

    // 无缺失块 → 不显示 ⚠ 徽章
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'project.list') return Promise.resolve({ projects: [proj({ id: 1, name: '干净项目' })] })
      if (cmd === 'project.progress')
        return Promise.resolve({
          projects: [
            { project_id: 1, name: '干净项目', status: 'active', total: 0, counts: {}, stage: '未拆解', archive_integrity: 'ok', archive_missing_blocks: [] },
          ],
        })
      return Promise.resolve({})
    })
    const w2 = mount(ProjectPanel)
    await flushPromises()
    expect(w2.findAll('.badge').some((b) => b.text().includes('⚠ 缺'))).toBe(false)
  })

  it('归档 → project.update status=archived；已归档分组展开后显示恢复按钮', async () => {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'project.list') return Promise.resolve({ projects: [proj()] })
      return Promise.resolve({})
    })
    const w = mount(ProjectPanel)
    await flushPromises()
    await w.findAll('button').find((b) => b.text() === '归档')!.trigger('click')
    await flushPromises()
    expect(requestMock.mock.calls.find((c) => c[1] === 'project.update')![2]).toEqual({ id: 1, status: 'archived' })

    // 已归档项目 → 默认折叠；展开「已归档」分组后可见恢复按钮（C4）
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'project.list') return Promise.resolve({ projects: [proj({ status: 'archived' })] })
      return Promise.resolve({})
    })
    const w2 = mount(ProjectPanel)
    await flushPromises()
    expect(w2.text()).toContain('已归档（1）')
    // 折叠态：恢复按钮不在 DOM
    expect(w2.findAll('button').some((b) => b.text() === '恢复')).toBe(false)
    // 展开 → 恢复按钮出现
    await w2.findAll('button').find((b) => b.text().includes('已归档（'))!.trigger('click')
    await flushPromises()
    expect(w2.findAll('button').some((b) => b.text() === '恢复')).toBe(true)
  })

  it('删除归档项目：确认弹窗 → project.remove payload；取消不发请求', async () => {
    // 归档项目在场（带绑定目录），展开已归档分组。
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'project.list')
        return Promise.resolve({ projects: [proj({ name: '废弃项目', status: 'archived', directory: 'C:/data/board-projects/废弃项目' })] })
      return Promise.resolve({})
    })
    const confirmSpy = vi.spyOn(window, 'confirm').mockReturnValue(false)
    const w = mount(ProjectPanel)
    await flushPromises()
    await w.findAll('button').find((b) => b.text().includes('已归档（'))!.trigger('click')
    await flushPromises()
    // 取消 → 不发 project.remove。
    await w.findAll('[data-test="project-remove-btn"]')![0]!.trigger('click')
    await flushPromises()
    expect(requestMock.mock.calls.some((c) => c[1] === 'project.remove')).toBe(false)
    // 弹窗文案带项目名与「文件不会被删除」承诺。
    expect(confirmSpy.mock.calls[0]?.[0]).toContain('废弃项目')
    expect(confirmSpy.mock.calls[0]?.[0]).toContain('文件不会被删除')

    // 确认 → project.remove { project_id } + 成功后刷新列表。
    confirmSpy.mockReturnValue(true)
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'project.list')
        return Promise.resolve({ projects: [proj({ name: '废弃项目', status: 'archived', directory: 'C:/data/board-projects/废弃项目' })] })
      if (cmd === 'project.remove')
        return Promise.resolve({
          removed: true,
          stats: { project_id: 1, project_name: '废弃项目', issues: 3, comments: 5, touchpoints: 1, autopilots: 2 },
        })
      return Promise.resolve({})
    })
    const w2 = mount(ProjectPanel)
    await flushPromises()
    await w2.findAll('button').find((b) => b.text().includes('已归档（'))!.trigger('click')
    await flushPromises()
    await w2.findAll('[data-test="project-remove-btn"]')[0]!.trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.find((c) => c[1] === 'project.remove')!
    expect(call[2]).toEqual({ project_id: 1 })
  })

  it('对称恢复：方案确认环节归档的 requirement-dev 恢复回 pending_confirm，其余回 active', async () => {
    // requirement-dev + phase=pending_confirm 归档 → 恢复目标 pending_confirm。
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'project.list')
        return Promise.resolve({
          projects: [proj({ name: '确认期归档', status: 'archived', project_type: 'requirement-dev', phase: 'pending_confirm' })],
        })
      return Promise.resolve({})
    })
    const w = mount(ProjectPanel)
    await flushPromises()
    await w.findAll('button').find((b) => b.text().includes('已归档（'))!.trigger('click')
    await flushPromises()
    await w.findAll('button').find((b) => b.text() === '恢复')!.trigger('click')
    await flushPromises()
    expect(requestMock.mock.calls.find((c) => c[1] === 'project.update')![2]).toEqual({ id: 1, status: 'pending_confirm' })

    // 普通项目（project-dev，无流程相位）→ 恢复目标 active。
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'project.list')
        return Promise.resolve({
          projects: [proj({ name: '普通归档', status: 'archived', project_type: 'project-dev' })],
        })
      return Promise.resolve({})
    })
    const w2 = mount(ProjectPanel)
    await flushPromises()
    await w2.findAll('button').find((b) => b.text().includes('已归档（'))!.trigger('click')
    await flushPromises()
    await w2.findAll('button').find((b) => b.text() === '恢复')!.trigger('click')
    await flushPromises()
    // 同测试多次 mount，mock.calls 累计——取最后一次 project.update 调用。
    expect(requestMock.mock.calls.filter((c) => c[1] === 'project.update').at(-1)![2]).toEqual({ id: 1, status: 'active' })

    // requirement-dev 但已到实施相位 → 恢复目标也是 active（只有确认环节相位回 pending_confirm）。
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'project.list')
        return Promise.resolve({
          projects: [proj({ name: '实施期归档', status: 'archived', project_type: 'requirement-dev', phase: 'implementing' })],
        })
      return Promise.resolve({})
    })
    const w3 = mount(ProjectPanel)
    await flushPromises()
    await w3.findAll('button').find((b) => b.text().includes('已归档（'))!.trigger('click')
    await flushPromises()
    await w3.findAll('button').find((b) => b.text() === '恢复')!.trigger('click')
    await flushPromises()
    expect(requestMock.mock.calls.filter((c) => c[1] === 'project.update').at(-1)![2]).toEqual({ id: 1, status: 'active' })
  })

  it('C0：状态徽章映射 ProjectStatus 五态（completed 不再显示「进行中」；pending_confirm 待确认）', async () => {
    const cases = [
      { status: 'active', label: '未启动', cls: 'badge-info' },
      { status: 'pending_confirm', label: '待确认', cls: 'badge-warning' },
      { status: 'in_progress', label: '进行中', cls: 'badge-warning' },
      { status: 'completed', label: '已完成', cls: 'badge-success' },
      { status: 'archived', label: '已归档', cls: 'badge-neutral' },
    ]
    for (const c of cases) {
      requestMock.mockImplementation((_m: string, cmd: string) => {
        if (cmd === 'project.list') return Promise.resolve({ projects: [proj({ status: c.status })] })
        return Promise.resolve({})
      })
      const w = mount(ProjectPanel)
      await flushPromises()
      // 归档态在折叠组里：展开后断言（其余态在主表直接断言）
      if (c.status === 'archived') {
        await w.findAll('button').find((b) => b.text().includes('已归档（'))!.trigger('click')
        await flushPromises()
      }
      const badge = w.find(`.badge.${c.cls}`)
      expect(badge.exists()).toBe(true)
      expect(badge.text()).toBe(c.label)
      w.unmount()
    }
  })

  it('C0：未知状态回退中性徽章原文（不炸渲染）', async () => {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'project.list') return Promise.resolve({ projects: [proj({ status: 'legacy_state' })] })
      return Promise.resolve({})
    })
    const w = mount(ProjectPanel)
    await flushPromises()
    const badge = w.find('.badge.badge-neutral')
    expect(badge.exists()).toBe(true)
    expect(badge.text()).toBe('legacy_state')
  })

  it('C4：进行中与已归档分组——归档项目默认不在主表', async () => {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'project.list')
        return Promise.resolve({ projects: [proj({ id: 1, name: '活跃' }), proj({ id: 2, name: '旧项目', status: 'archived' })] })
      return Promise.resolve({})
    })
    const w = mount(ProjectPanel)
    await flushPromises()
    expect(w.text()).toContain('活跃')
    expect(w.text()).not.toContain('旧项目') // 折叠态隐藏
    await w.findAll('button').find((b) => b.text().includes('已归档（'))!.trigger('click')
    await flushPromises()
    expect(w.text()).toContain('旧项目') // 展开可见
  })

  it('C1：项目行显示进度摘要（done/total · stage）', async () => {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'project.list') return Promise.resolve({ projects: [proj()] })
      if (cmd === 'project.progress')
        return Promise.resolve({
          projects: [
            { project_id: 1, name: '主项目', status: 'in_progress', total: 8, counts: { done: 2 }, stage: '执行中' },
          ],
        })
      return Promise.resolve({})
    })
    const w = mount(ProjectPanel)
    await flushPromises()
    expect(w.text()).toContain('2/8 · 执行中')
  })
})

describe('IssueDetailModal（详情弹窗 P3 增强）', () => {
  function detailIssue(comments: any[]) {
    return { ...issue(), comments, activity: [], subscribers: [{ subscriber: { kind: 'admin', id: 'alice' } }] }
  }

  async function mountModal(comments: any[]) {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'issue.get') return Promise.resolve({ issue: detailIssue(comments) })
      if (cmd === 'attachment.list') return Promise.resolve({ attachments: [] })
      if (cmd === 'nodes.list') return Promise.resolve({ nodes: [] })
      return Promise.resolve({})
    })
    const w = mount(IssueDetailModal, { props: { issueId: 1 } })
    await flushPromises()
    return w
  }

  it('评论线程：回复（parent_id）嵌套在父评论下', async () => {
    const w = await mountModal([
      { id: 10, author: { kind: 'admin', id: 'alice' }, content: '顶层', parent_id: null, ctype: 'comment', created_at: 1700000000 },
      { id: 11, author: { kind: 'worker', id: 'node-b' }, content: '这是回复', parent_id: 10, ctype: 'comment', created_at: 1700000001 },
    ])
    const parent = w.findAll('.comment-item').find((c) => c.text().includes('顶层'))!
    expect(parent.text()).toContain('这是回复')
    // 顶层计数不含回复
    expect(w.text()).toContain('评论（1）')
  })

  it('回复评论：textarea 预填 @作者，提交带 parent_id', async () => {
    const w = await mountModal([
      { id: 10, author: { kind: 'admin', id: 'alice' }, content: '顶层', parent_id: null, ctype: 'comment', created_at: 1700000000 },
    ])
    await w.findAll('button').find((b) => b.text() === '回复')!.trigger('click')
    const textarea = w.find('textarea.form-textarea')
    expect((textarea.element as HTMLTextAreaElement).value.startsWith('@alice ')).toBe(true)
    await textarea.setValue('@alice 收到')
    await w.findAll('button').find((b) => b.text() === '发表评论')!.trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.find((c) => c[1] === 'comment.add')!
    expect(call[2]).toEqual({ issue_id: 1, content: '@alice 收到', parent_id: 10 })
  })

  it('@提及辅助：点击候选 → textarea 插入 @id', async () => {
    const w = await mountModal([])
    const btn = w.findAll('.mention-row button').find((b) => b.text() === '@alice')!
    await btn.trigger('click')
    const textarea = w.find('textarea.form-textarea')
    expect((textarea.element as HTMLTextAreaElement).value).toBe('@alice ')
  })

  it('附件：列表渲染 + 上传按钮存在', async () => {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'issue.get') return Promise.resolve({ issue: detailIssue([]) })
      if (cmd === 'attachment.list')
        return Promise.resolve({
          attachments: [
            { id: 5, issue_id: 1, filename: 'log.txt', storage_path: 'board/files/issue_1/1_log.txt', size: 2048, uploaded_by: { kind: 'admin', id: 'admin' }, created_at: 1700000000 },
          ],
        })
      if (cmd === 'nodes.list') return Promise.resolve({ nodes: [] })
      return Promise.resolve({})
    })
    const w = mount(IssueDetailModal, { props: { issueId: 1 } })
    await flushPromises()
    expect(w.text()).toContain('log.txt')
    expect(w.text()).toContain('2.0 KB')
    expect(w.findAll('button').some((b) => b.text() === '下载')).toBe(true)
    expect(w.text()).toContain('上传附件')
  })

  it('评审重触发：in_review 显示按钮，点击调 review.retrigger（number）', async () => {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'issue.get')
        return Promise.resolve({ issue: issue({ status: 'in_review', comments: [] }) })
      if (cmd === 'attachment.list') return Promise.resolve({ attachments: [] })
      if (cmd === 'nodes.list') return Promise.resolve({ nodes: [] })
      return Promise.resolve({ retriggered: true })
    })
    const w = mount(IssueDetailModal, { props: { issueId: 1 } })
    await flushPromises()
    const btn = w.findAll('button').find((b) => b.text().includes('重触发评审'))
    expect(btn).toBeTruthy()
    await btn!.trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.find((c) => c[1] === 'review.retrigger')!
    expect(call[0]).toBe('board')
    expect(call[2]).toEqual({ number: 'NB-1' })
  })

  it('评审重触发：非 in_review 不渲染入口', async () => {
    const w = await mountModal([])
    expect(w.findAll('button').some((b) => b.text().includes('重触发评审'))).toBe(false)
  })
})

describe('AutopilotPanel（自动化 P4）', () => {
  function ap(over: Record<string, unknown> = {}) {
    return {
      id: 1,
      name: '每日站会',
      title: '每日站会 {date}',
      cron: '0 9 * * *',
      description: '',
      priority: 1,
      project_id: null,
      target: '',
      enabled: true,
      cron_job_id: 'job-1',
      last_run_at: null,
      created_at: 1700000000,
      updated_at: 1700000000,
      ...over,
    }
  }

  async function mountPanel(aps: any[]) {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'autopilot.list') return Promise.resolve({ autopilots: aps })
      return Promise.resolve({})
    })
    const w = mount(AutopilotPanel)
    await flushPromises()
    return w
  }

  it('渲染规则列表（cron/目标/状态/从未运行）', async () => {
    const w = await mountPanel([ap()])
    expect(w.text()).toContain('每日站会')
    expect(w.text()).toContain('0 9 * * *')
    expect(w.text()).toContain('仅建单')
    expect(w.text()).toContain('从未运行')
  })

  it('创建 → autopilot.create payload（含 cron/title/target）', async () => {
    const w = await mountPanel([])
    await w.findAll('button').find((b) => b.text().includes('新建规则'))!.trigger('click')
    const inputs = w.findAll('input.form-input')
    await inputs[0].setValue('周报整理') // 规则名
    await inputs[1].setValue('0 18 * * 5') // cron
    await inputs[2].setValue('周报整理 {date}') // 标题模板
    await inputs[3].setValue('node-b') // 派发目标
    const areas = w.findAll('textarea.form-textarea')
    await areas[1].setValue('报告含时间与磁盘两项') // 验收标准（F-U5-1）
    await w.findAll('button').find((b) => b.text() === '创建')!.trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.find((c) => c[1] === 'autopilot.create')!
    expect(call[2].name).toBe('周报整理')
    expect(call[2].cron).toBe('0 18 * * 5')
    expect(call[2].title).toBe('周报整理 {date}')
    expect(call[2].target).toBe('node-b')
    expect(call[2].acceptance_criteria).toBe('报告含时间与磁盘两项')
    expect(call[2].enabled).toBe(true)
  })

  it('编辑 → 预填 + autopilot.update 带 id', async () => {
    const w = await mountPanel([ap()])
    await w.findAll('button').find((b) => b.text() === '编辑')!.trigger('click')
    const inputs = w.findAll('input.form-input')
    expect((inputs[0].element as HTMLInputElement).value).toBe('每日站会')
    await inputs[0].setValue('每日站会 v2')
    await w.findAll('button').find((b) => b.text() === '保存')!.trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.find((c) => c[1] === 'autopilot.update')!
    expect(call[2].id).toBe(1)
    expect(call[2].name).toBe('每日站会 v2')
  })

  it('启停 → autopilot.update {id, enabled:false}', async () => {
    const w = await mountPanel([ap()])
    await w.findAll('button').find((b) => b.text() === '停用')!.trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.find((c) => c[1] === 'autopilot.update')!
    expect(call[2]).toEqual({ id: 1, enabled: false })
  })

  it('立即运行 → autopilot.run；无派发目标 toast「未配置派发目标」', async () => {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'autopilot.list') return Promise.resolve({ autopilots: [ap()] })
      if (cmd === 'autopilot.run')
        return Promise.resolve({ ran: true, issue_id: 9, issue_number: 'NB-9', dispatch: null })
      return Promise.resolve({})
    })
    const w = mount(AutopilotPanel)
    await flushPromises()
    await w.findAll('button').find((b) => b.text() === '立即运行')!.trigger('click')
    await flushPromises()
    expect(requestMock.mock.calls.find((c) => c[1] === 'autopilot.run')![2]).toEqual({ id: 1 })
    expect(useToast().toasts.some((t) => t.type === 'success' && t.message.includes('NB-9'))).toBe(true)
    expect(useToast().toasts.some((t) => t.message.includes('未配置派发目标'))).toBe(true)
  })

  it('立即运行（有派发）→ toast「已建单并派发」', async () => {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'autopilot.list') return Promise.resolve({ autopilots: [ap({ target: 'node-b' })] })
      if (cmd === 'autopilot.run')
        return Promise.resolve({ ran: true, issue_id: 9, issue_number: 'NB-9', dispatch: { dispatched: true, task_id: 't1' } })
      return Promise.resolve({})
    })
    const w = mount(AutopilotPanel)
    await flushPromises()
    await w.findAll('button').find((b) => b.text() === '立即运行')!.trigger('click')
    await flushPromises()
    expect(useToast().toasts.some((t) => t.type === 'success' && t.message.includes('并派发'))).toBe(true)
  })

  it('删除（confirm）→ autopilot.remove {id}', async () => {
    const confirmSpy = vi.spyOn(window, 'confirm').mockReturnValue(true)
    const w = await mountPanel([ap()])
    await w.findAll('button').find((b) => b.text() === '删除')!.trigger('click')
    await flushPromises()
    expect(confirmSpy).toHaveBeenCalled()
    expect(requestMock.mock.calls.find((c) => c[1] === 'autopilot.remove')![2]).toEqual({ id: 1 })
    confirmSpy.mockRestore()
  })

  it('删除（confirm 取消）→ 不发请求', async () => {
    const confirmSpy = vi.spyOn(window, 'confirm').mockReturnValue(false)
    const w = await mountPanel([ap()])
    await w.findAll('button').find((b) => b.text() === '删除')!.trigger('click')
    await flushPromises()
    expect(requestMock.mock.calls.some((c) => c[1] === 'autopilot.remove')).toBe(false)
    confirmSpy.mockRestore()
  })

  it('run 历史 → autopilot.runs {id}，渲染 issue 号 + 状态徽标', async () => {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'autopilot.list') return Promise.resolve({ autopilots: [ap()] })
      if (cmd === 'autopilot.runs')
        return Promise.resolve({
          issues: [
            { id: 9, number: 'NB-9', title: '每日站会 2026-08-31', status: 'in_progress', created_at: 1700000000 },
            { id: 8, number: 'NB-8', title: '每日站会 2026-08-30', status: 'done', created_at: 1699913600 },
          ],
        })
      return Promise.resolve({})
    })
    const w = mount(AutopilotPanel)
    await flushPromises()
    await w.findAll('button').find((b) => b.text() === '历史')!.trigger('click')
    await flushPromises()
    expect(requestMock.mock.calls.find((c) => c[1] === 'autopilot.runs')![2]).toEqual({ id: 1 })
    expect(w.text()).toContain('NB-9')
    expect(w.text()).toContain('每日站会 2026-08-31')
    expect(w.text()).toContain('进行中')
  })
})

describe('DiscussionPanel（讨论 M3 批次 E）', () => {
  function chan(over: Record<string, unknown> = {}) {
    return { id: 1, name: '#dev', description: '开发协作', created_at: 1700000000, ...over }
  }
  function msg(over: Record<string, unknown> = {}) {
    return {
      id: 1,
      channel_id: 1,
      sender: { kind: 'agent', id: 'node-b' },
      content: '大家好',
      parent_id: null,
      mtype: 'text',
      created_at: 1700000000,
      ...over,
    }
  }

  it('频道列表 + 默认选第一个 + 初始拉取（after_id=0）+ sender 三色徽标 + 回复缩进', async () => {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'channel.list')
        return Promise.resolve({ channels: [chan(), chan({ id: 2, name: '#general' })] })
      if (cmd === 'channel.messages')
        return Promise.resolve({
          messages: [
            msg(),
            msg({ id: 2, sender: { kind: 'admin', id: 'zoo' }, content: '收到' }),
            msg({ id: 3, sender: { kind: 'system', id: 'board' }, content: 'NB-1 已派发', mtype: 'system' }),
            msg({ id: 4, content: '跟进', parent_id: 1 }),
          ],
        })
      return Promise.resolve({})
    })
    const w = mount(DiscussionPanel)
    await flushPromises()
    expect(
      requestMock.mock.calls.find((c) => c[1] === 'channel.messages')![2],
    ).toEqual({ channel_id: 1, after_id: 0, limit: 500 })
    expect(w.text()).toContain('agent/node-b')
    expect(w.text()).toContain('admin/zoo')
    // 三色徽标：admin=info / agent=success / system=neutral
    expect(w.find('.badge-info').exists()).toBe(true)
    expect(w.find('.badge-success').exists()).toBe(true)
    expect(w.find('.message-item.system').exists()).toBe(true)
    // parent_id 非空 → 缩进线程行
    expect(w.find('.message-item.reply').text()).toContain('跟进')
  })

  it('发言 → channel.post 后立即增量拉取并清空输入框', async () => {
    let server: any[] = [msg()]
    requestMock.mockImplementation((_m: string, cmd: string, data: any) => {
      if (cmd === 'channel.list') return Promise.resolve({ channels: [chan()] })
      if (cmd === 'channel.messages')
        return Promise.resolve({ messages: server.filter((m) => m.id > data.after_id) })
      if (cmd === 'channel.post') {
        server = [...server, msg({ id: 4, sender: { kind: 'admin', id: 'zoo' }, content: data.content })]
        return Promise.resolve({ posted: { message_id: 4, seq: 9 } })
      }
      return Promise.resolve({})
    })
    const w = mount(DiscussionPanel)
    await flushPromises()
    const ta = w.find('textarea.composer-input')
    await ta.setValue('帮忙看下 NB-1')
    await ta.trigger('keydown.enter')
    await flushPromises()
    expect(
      requestMock.mock.calls.find((c) => c[1] === 'channel.post')![2],
    ).toEqual({ channel_id: 1, content: '帮忙看下 NB-1' })
    // 不等 SSE 推送：发言后立即按游标补拉（最后一次拉取 after_id=首条 id）。
    const pulls = requestMock.mock.calls.filter((c) => c[1] === 'channel.messages')
    expect(pulls[pulls.length - 1]![2].after_id).toBe(1)
    expect(w.text()).toContain('帮忙看下 NB-1')
    expect((w.find('textarea.composer-input').element as HTMLTextAreaElement).value).toBe('')
  })

  it('board-changed 推送（200ms 防抖）→ 按 lastId 游标拉增量并追加', async () => {
    vi.useFakeTimers()
    try {
      let server: any[] = [msg()]
      requestMock.mockImplementation((_m: string, cmd: string, data: any) => {
        if (cmd === 'channel.list') return Promise.resolve({ channels: [chan()] })
        if (cmd === 'channel.messages')
          return Promise.resolve({ messages: server.filter((m) => m.id > data.after_id) })
        return Promise.resolve({})
      })
      const w = mount(DiscussionPanel)
      await flushPromises()
      // worker 上行新消息落库 → SSE 广播 → 防抖 200ms 后增量拉取。
      server = [...server, msg({ id: 2, content: '@zoo 收到，马上看' })]
      sseHandlers.get('board-changed')!()
      await vi.advanceTimersByTimeAsync(200)
      const pulls = requestMock.mock.calls.filter((c) => c[1] === 'channel.messages')
      expect(pulls).toHaveLength(2)
      expect(pulls[1]![2].after_id).toBe(1)
      expect(w.text()).toContain('@zoo 收到，马上看')
    } finally {
      vi.useRealTimers()
    }
  })

  it('channel.post 被拒（额度）→ toast 原样透出且输入保留', async () => {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'channel.list') return Promise.resolve({ channels: [chan()] })
      if (cmd === 'channel.messages') return Promise.resolve({ messages: [] })
      if (cmd === 'channel.post')
        return Promise.reject('[quota_exhausted] 本线程发言额度已用尽')
      return Promise.resolve({})
    })
    const w = mount(DiscussionPanel)
    await flushPromises()
    const ta = w.find('textarea.composer-input')
    await ta.setValue('第二条')
    await w.find('button.composer-send').trigger('click')
    await flushPromises()
    expect(useToast().toasts.some((t) => t.message.includes('quota_exhausted'))).toBe(true)
    expect((w.find('textarea.composer-input').element as HTMLTextAreaElement).value).toBe('第二条')
  })
})

describe('IssueDetailModal ctype 徽标（M3 批次 E）', () => {
  function detailIssue(comments: any[]) {
    return { ...issue(), comments, activity: [], subscribers: [] }
  }

  it('delivery=交付(badge-info+底色)、question=提问(badge-warning)、回复行 discussion 徽标', async () => {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'issue.get')
        return Promise.resolve({
          issue: detailIssue([
            { id: 10, author: { kind: 'worker', id: 'node-b' }, content: '## 结论\n完成', parent_id: null, ctype: 'delivery', created_at: 1700000000 },
            { id: 11, author: { kind: 'admin', id: 'alice' }, content: '为什么选方案 X？', parent_id: null, ctype: 'question', created_at: 1700000001 },
            { id: 12, author: { kind: 'worker', id: 'node-b' }, content: '跟进说明', parent_id: 10, ctype: 'discussion', created_at: 1700000002 },
          ]),
        })
      if (cmd === 'attachment.list') return Promise.resolve({ attachments: [] })
      if (cmd === 'nodes.list') return Promise.resolve({ nodes: [] })
      return Promise.resolve({})
    })
    const w = mount(IssueDetailModal, { props: { issueId: 1 } })
    await flushPromises()
    expect(w.text()).toContain('交付')
    expect(w.text()).toContain('提问')
    const delivery = w.findAll('.comment-item').find((c) => c.text().includes('## 结论'))!
    expect(delivery.find('.badge-info').exists()).toBe(true)
    expect(delivery.find('.comment-body-report').exists()).toBe(true)
    const reply = w.find('.reply-item')
    expect(reply.text()).toContain('讨论')
    expect(reply.find('.badge-info').exists()).toBe(true)
  })
})

describe('BoardConfigPanel（配置 全自动流转 P1/A4）', () => {
  const fullFlags = {
    auto_review: true,
    auto_accept: false,
    auto_close_parent: false,
    conflict_auto_resolve: false,
    unlimited_mode: false,
    max_redispatch: 2,
    dispatch_timeout_secs: 3600,
    plan: { auto_confirm: false, model: null, allow_out_of_env_criteria: false },
    review: { max_turns: 1, max_unsure_streak: 2, selfcheck: false, auto_close_project: false },
    budget: { max_subissues_per_parent: 20, max_total_redispatch: 0, wall_clock_budget_secs: 0 },
    relay: { enabled: false, self_relay_max: 2 },
    challenge: { enabled: true, max_amendment_rounds: 2, max_chains_per_project: 5 },
    discussion: {
      retention_days: 30,
      max_agent_turns_per_thread: 12,
      hourly_budget_per_node: 20,
      rate_limit_per_min: 6,
    },
  }

  async function mountPanel(flags: Record<string, unknown>) {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'config.get') return Promise.resolve({ ...fullFlags, ...flags })
      return Promise.resolve({ updated: true })
    })
    const w = mount(BoardConfigPanel)
    await flushPromises()
    return w
  }

  it('渲染 14 个自动化开关 + 兜底档位下拉 + 参数默认值', async () => {
    const w = await mountPanel({})
    expect(w.text()).toContain('拆解自动发车')
    expect(w.text()).toContain('使用本地专家')
    expect(w.text()).toContain('自动验收')
    expect(w.text()).toContain('PASS 自动收货')
    expect(w.text()).toContain('父单自动收口')
    expect(w.text()).toContain('验收取证')
    expect(w.text()).toContain('exec 锚点验收')
    expect(w.text()).toContain('项目自动收口')
    expect(w.text()).toContain('合并冲突 AI 自动解决')
    expect(w.text()).toContain('接力确认（评审无法定案时换人核验）')
    expect(w.text()).toContain('无限模式')
    expect(w.text()).toContain('收口自动导出任务档案')
    expect(w.text()).toContain('允许超宿主环境验收标准')
    expect(w.text()).toContain('无人匹配兜底派发')
    expect(w.text()).toContain('验收 FAIL 重派上限')
    expect(w.text()).toContain('预算护栏')
    expect(w.text()).toContain('任务墙钟时限')
    // 2026-09-29 兜底档位三档化：dispatch_fallback 从 checkbox 列表移出为
    // 独立 select；2026-09-29 任务档案：新增 dossier.auto_on_complete；
    // 2026-12-01 接力确认：新增 relay.enabled；
    // 2026-12-02 锚点执行总闸进配置页（exec_anchors_enabled）+
    // 专家自动阶梯（expert_auto，拆解后派发匹配位）；
    // 2026-12-03 挑战回路（challenge.enabled，无限模式之前）；
    // 2026-12-09 标准有效性闸：plan.allow_out_of_env_criteria（toggles 末尾）；
    // 2026-12-17 集群档混源池闸：allow_local_dispatch（拆解发车之后、本地专家之前）。
    const checked = w.findAll('input[type="checkbox"]')
    expect(checked.length).toBe(15)
    // fullFlags：auto_review=true 开，其余关（toggles 顺序：[0]=plan.auto_confirm、
    // [1]=allow_local_dispatch、[2]=expert_auto、[3]=auto_review、[4]=auto_accept、
    // [5]=auto_close_parent、[6]=review.selfcheck、[7]=review.exec_anchors_enabled、
    // [8]=review.auto_close_project、[9]=conflict_auto_resolve、[10]=relay.enabled、
    // [11]=challenge.enabled、[12]=unlimited_mode、[13]=dossier.auto_on_complete、
    // [14]=plan.allow_out_of_env_criteria）。
    expect((checked[0].element as HTMLInputElement).checked).toBe(false)
    expect((checked[3].element as HTMLInputElement).checked).toBe(true)
    expect((checked[9].element as HTMLInputElement).checked).toBe(false)
    expect((checked[10].element as HTMLInputElement).checked).toBe(false)
    expect((checked[12].element as HTMLInputElement).checked).toBe(false)
    // dossier 缺省 = 开（config 未下发该键时前端默认 true，与服务端默认一致）。
    expect((checked[13].element as HTMLInputElement).checked).toBe(true)
    // expert_auto 缺省 = 开（`!== false` 归一，与服务端 BoardFlagConfig::default 同源）。
    expect((checked[2].element as HTMLInputElement).checked).toBe(true)
    // exec_anchors_enabled 缺省 = 开（同源 `!== false` 归一）。
    expect((checked[7].element as HTMLInputElement).checked).toBe(true)
    // challenge.enabled 缺省 = 开（同源 `!== false` 归一）。
    expect((checked[11].element as HTMLInputElement).checked).toBe(true)
    // allow_out_of_env_criteria 缺省 = 关（`!!` 归一，与服务端 BoardPlanConfig
    // ::default false 同源）。
    expect((checked[14].element as HTMLInputElement).checked).toBe(false)
    // allow_local_dispatch 缺省 = 关（`!!` 归一，与服务端 BoardFlagConfig
    // ::default false 同源——本机不进集群档匹配池是保守缺省）。
    expect((checked[1].element as HTMLInputElement).checked).toBe(false)
  })

  it('兜底档位下拉：默认 off、切档保存字符串、off 隐藏钉住输入框', async () => {
    // config.set 模拟服务端持久化（setFlag 成功后 load() 回读拿到已存档位）。
    const saved: Record<string, unknown> = {}
    requestMock.mockImplementation((_m: string, cmd: string, data?: any) => {
      if (cmd === 'config.get') return Promise.resolve({ ...fullFlags, ...saved })
      if (cmd === 'config.set') {
        Object.assign(saved, { [data.key]: data.value })
        return Promise.resolve({ updated: true })
      }
      return Promise.resolve({ updated: true })
    })
    const w = mount(BoardConfigPanel)
    await flushPromises()
    // select 顺序（2026-11-04 AOR 5.1）：[0]=自治模式、[1]=兜底档位。
    const sel = w.findAll('select')[1]
    expect((sel.element as HTMLSelectElement).value).toBe('off')
    // off → 兜底客户端输入框不渲染。
    expect(w.find('input[placeholder="留空 = 自动选在线节点"]').exists()).toBe(false)
    // 切到 role → 保存字符串档位 + 输入框出现。
    await sel.setValue('role')
    await sel.trigger('change')
    await flushPromises()
    const call = requestMock.mock.calls.find((c) => c[2]?.key === 'dispatch_fallback')!
    expect(call[2]).toEqual({ key: 'dispatch_fallback', value: 'role' })
    expect(w.find('input[placeholder="留空 = 自动选在线节点"]').exists()).toBe(true)
  })

  it('兜底客户端输入框：钉住保存 + 清空解除', async () => {
    const w2 = await mountPanel({ dispatch_fallback: 'role' })
    const target = w2.find('input[placeholder="留空 = 自动选在线节点"]')
    expect(target.exists()).toBe(true)
    await target.setValue('Alex')
    await target.trigger('change')
    await flushPromises()
    const call = requestMock.mock.calls.find((c) => c[2]?.key === 'dispatch_fallback_target')!
    expect(call[2]).toEqual({ key: 'dispatch_fallback_target', value: 'Alex' })

    // 清空 → 保存 null（解除钉住）。
    await target.setValue('')
    await target.trigger('change')
    await flushPromises()
    const clear = requestMock.mock.calls.filter((c) => c[2]?.key === 'dispatch_fallback_target').pop()!
    expect(clear[2]).toEqual({ key: 'dispatch_fallback_target', value: null })
  })

  it('开关切换 → config.set {key, value} 即时保存 + 成功 toast', async () => {
    const w = await mountPanel({})
    await w.findAll('input[type="checkbox"]')[4].setValue(true) // auto_accept
    await flushPromises()
    const call = requestMock.mock.calls.find((c) => c[1] === 'config.set')!
    expect(call[2]).toEqual({ key: 'auto_accept', value: true })
    expect(useToast().toasts.some((t) => t.type === 'success')).toBe(true)
  })

  it('保存失败 → error toast + 重新 config.get 回滚显示', async () => {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'config.get') return Promise.resolve({ ...fullFlags })
      if (cmd === 'config.set') return Promise.reject('未知或不允许的 board 配置键')
      return Promise.resolve({})
    })
    const w = mount(BoardConfigPanel)
    await flushPromises()
    await w.findAll('input[type="checkbox"]')[3].setValue(false) // auto_review → false 被拒
    await flushPromises()
    expect(useToast().toasts.some((t) => t.type === 'error')).toBe(true)
    // 失败后重拉，开关回滚为服务端真实值 true。
    const gets = requestMock.mock.calls.filter((c) => c[1] === 'config.get')
    expect(gets.length).toBe(2)
    expect((w.findAll('input[type="checkbox"]')[3].element as HTMLInputElement).checked).toBe(true)
  })

  it('无限模式开 → 警示条出现；auto_accept 关附 PASS 仍等人工提示', async () => {
    const w = await mountPanel({ unlimited_mode: true })
    expect(w.text()).toContain('无限模式已开启')
    expect(w.text()).toContain('PASS 自动收货未开启')
  })

  it('无限模式开且 auto_accept 开 → 警示条无「未开启」提示', async () => {
    const w = await mountPanel({ unlimited_mode: true, auto_accept: true })
    expect(w.text()).toContain('无限模式已开启')
    expect(w.text()).not.toContain('PASS 自动收货未开启')
  })

  // 自治模式总开关（AOR 批三 5.1）：select 控件 + 矛盾态前端拦截
  // （autonomous 前置要求 unlimited_mode=true；两个方向都拦）。
  it('自治模式下拉：默认 assisted、矛盾态拦截不发 config.set', async () => {
    const w = await mountPanel({ unlimited_mode: false })
    const sel = w.findAll('select')[0]
    expect((sel.element as HTMLSelectElement).value).toBe('assisted')
    // 未开 unlimited → 切 autonomous 被前端拦下：warn toast + 回读，不发 config.set。
    await sel.setValue('autonomous')
    await sel.trigger('change')
    await flushPromises()
    expect(useToast().toasts.some((t) => t.type === 'warn')).toBe(true)
    expect(requestMock.mock.calls.some((c) => c[1] === 'config.set')).toBe(false)
    // 回读后仍显示 assisted（服务端从未收到写入）。
    expect((w.findAll('select')[0].element as HTMLSelectElement).value).toBe('assisted')
  })

  it('自治模式：已开 unlimited → 切 autonomous 发 config.set + 回读显示 autonomous', async () => {
    const saved: Record<string, unknown> = { unlimited_mode: true }
    requestMock.mockImplementation((_m: string, cmd: string, data?: any) => {
      if (cmd === 'config.get') return Promise.resolve({ ...fullFlags, ...saved })
      if (cmd === 'config.set') {
        Object.assign(saved, { [data.key]: data.value })
        return Promise.resolve({ updated: true })
      }
      return Promise.resolve({ updated: true })
    })
    const w = mount(BoardConfigPanel)
    await flushPromises()
    const sel = w.findAll('select')[0]
    await sel.setValue('autonomous')
    await sel.trigger('change')
    await flushPromises()
    const call = requestMock.mock.calls.find((c) => c[1] === 'config.set')!
    expect(call[2]).toEqual({ key: 'autonomy', value: 'autonomous' })
    expect((w.findAll('select')[0].element as HTMLSelectElement).value).toBe('autonomous')
  })

  it('自治模式开着时关 unlimited → 前端拦截不发 config.set', async () => {
    const w = await mountPanel({ unlimited_mode: true, autonomy: 'autonomous' })
    // toggles 顺序：[12]=unlimited_mode（[10]=relay.enabled、[11]=challenge.enabled
    // 2026-12-03 插入；[1]=allow_local_dispatch 2026-12-17 插入、[2]=expert_auto
    // 2026-12-02 插入）。
    await w.findAll('input[type="checkbox"]')[12].setValue(false)
    await flushPromises()
    expect(useToast().toasts.some((t) => t.type === 'warn')).toBe(true)
    expect(requestMock.mock.calls.some((c) => c[1] === 'config.set')).toBe(false)
    // 回读后开关回滚为 true（服务端真实值）。
    expect((w.findAll('input[type="checkbox"]')[12].element as HTMLInputElement).checked).toBe(true)
  })

  it('数字参数修改 → config.set 提交数值', async () => {
    const w = await mountPanel({})
    const numInput = w.findAll('input[type="number"]')[0] // max_redispatch
    await numInput.setValue('5')
    await numInput.trigger('change')
    await flushPromises()
    const call = requestMock.mock.calls.find((c) => c[1] === 'config.set')!
    expect(call[2]).toEqual({ key: 'max_redispatch', value: 5 })
  })

  it('数字参数非法（负数）→ warn toast 不发 config.set', async () => {
    const w = await mountPanel({})
    const numInput = w.findAll('input[type="number"]')[0]
    await numInput.setValue('-1')
    await numInput.trigger('change')
    await flushPromises()
    expect(requestMock.mock.calls.some((c) => c[1] === 'config.set')).toBe(false)
    expect(useToast().toasts.some((t) => t.type === 'warn')).toBe(true)
  })

  it('连续 UNSURE 停车阈值：渲染后端值 + 修改即存 review.max_unsure_streak（2026-10-15 补旋钮）', async () => {
    const w = await mountPanel({ review: { max_turns: 1, max_unsure_streak: 11, selfcheck: false, auto_close_project: false } })
    expect(w.text()).toContain('连续 UNSURE 停车阈值')
    // 按行定位（数字输入框顺序会随参数行增删漂移，不取索引）。
    const row = w.findAll('.param-row').find((r) => r.text().includes('连续 UNSURE 停车阈值'))!
    const input = row.find('input[type="number"]')
    expect((input.element as HTMLInputElement).value).toBe('11')
    await input.setValue('4')
    await input.trigger('change')
    await flushPromises()
    const call = requestMock.mock.calls.find((c) => c[2]?.key === 'review.max_unsure_streak')!
    expect(call[2]).toEqual({ key: 'review.max_unsure_streak', value: 4 })
  })

  // 接力确认（2026-12-01 relay-confirm 机制 D11 拍板：开关进配置页）。
  it('接力确认开关：默认关 → 开启发 config.set relay.enabled=true', async () => {
    const w = await mountPanel({})
    expect(w.text()).toContain('接力确认（评审无法定案时换人核验）')
    // toggles 顺序：[10]=relay.enabled（见「渲染 14 个自动化开关」注释）。
    const box = w.findAll('input[type="checkbox"]')[10]
    expect((box.element as HTMLInputElement).checked).toBe(false)
    await box.setValue(true)
    await flushPromises()
    const call = requestMock.mock.calls.find((c) => c[2]?.key === 'relay.enabled')!
    expect(call[2]).toEqual({ key: 'relay.enabled', value: true })
  })

  it('接力自继续轮数上限：开启时渲染后端值 + 修改即存 relay.self_relay_max；关闭时该行隐藏', async () => {
    const w = await mountPanel({ relay: { enabled: true, self_relay_max: 5 } })
    const row = w.findAll('.param-row').find((r) => r.text().includes('接力自继续轮数上限'))!
    const input = row.find('input[type="number"]')
    expect((input.element as HTMLInputElement).value).toBe('5')
    await input.setValue('3')
    await input.trigger('change')
    await flushPromises()
    const call = requestMock.mock.calls.find((c) => c[2]?.key === 'relay.self_relay_max')!
    expect(call[2]).toEqual({ key: 'relay.self_relay_max', value: 3 })
    // 关闭接力确认 → 旋钮行随 v-if 隐藏（无探测面）。
    const w2 = await mountPanel({ relay: { enabled: false, self_relay_max: 5 } })
    expect(w2.findAll('.param-row').some((r) => r.text().includes('接力自继续轮数上限'))).toBe(false)
  })

  // 专家自动阶梯（2026-12-02 expert_auto：开关进配置页，缺省开）。
  it('使用本地专家开关：默认开 → 关闭发 config.set expert_auto=false + 显式 false 回读', async () => {
    // 缺省（config 未下发键）= 开，与服务端 BoardFlagConfig::default 同源。
    const w = await mountPanel({})
    expect(w.text()).toContain('使用本地专家')
    const box = w.findAll('input[type="checkbox"]')[2]
    expect((box.element as HTMLInputElement).checked).toBe(true)
    await box.setValue(false)
    await flushPromises()
    const call = requestMock.mock.calls.find((c) => c[2]?.key === 'expert_auto')!
    expect(call[2]).toEqual({ key: 'expert_auto', value: false })
    // 服务端已显式下发 false → 回读显示关。
    const w2 = await mountPanel({ expert_auto: false })
    const box2 = w2.findAll('input[type="checkbox"]')[2]
    expect((box2.element as HTMLInputElement).checked).toBe(false)
  })

  // 标准有效性闸（2026-12-09 plan.allow_out_of_env_criteria：开关进配置页，
  // 缺省关；toggles 末位下标 14）。
  it('允许超宿主环境标准开关：默认关 → 开启发 config.set + 显式 true 回读', async () => {
    const w = await mountPanel({})
    expect(w.text()).toContain('允许超宿主环境验收标准')
    const box = w.findAll('input[type="checkbox"]')[14]
    expect((box.element as HTMLInputElement).checked).toBe(false)
    await box.setValue(true)
    await flushPromises()
    const call = requestMock.mock.calls.find((c) => c[2]?.key === 'plan.allow_out_of_env_criteria')!
    expect(call[2]).toEqual({ key: 'plan.allow_out_of_env_criteria', value: true })
    // 服务端已显式下发 true → 回读显示开。
    const w2 = await mountPanel({ plan: { auto_confirm: false, model: null, allow_out_of_env_criteria: true } })
    const box2 = w2.findAll('input[type="checkbox"]')[14]
    expect((box2.element as HTMLInputElement).checked).toBe(true)
  })

  // 集群档混源池闸（2026-12-17 allow_local_dispatch：开关进配置页，缺省关；
  // toggles 下标 1——拆解发车之后、本地专家之前）。
  it('允许本机执行任务开关：默认关 → 开启发 config.set + 显式 true 回读', async () => {
    const w = await mountPanel({})
    expect(w.text()).toContain('允许本机执行任务')
    // BUG-20261218-026：开关只管集群档——desc 必须带范围注记（本地档不经此开关），
    // 防文案回退成「关 = 本机不接活」的双档前倒置叙述。
    expect(w.text()).toContain('集群档')
    expect(w.text()).toContain('本地档单据不经此开关')
    const box = w.findAll('input[type="checkbox"]')[1]
    expect((box.element as HTMLInputElement).checked).toBe(false)
    await box.setValue(true)
    await flushPromises()
    const call = requestMock.mock.calls.find((c) => c[2]?.key === 'allow_local_dispatch')!
    expect(call[2]).toEqual({ key: 'allow_local_dispatch', value: true })
    // 服务端已显式下发 true → 回读显示开。
    const w2 = await mountPanel({ allow_local_dispatch: true })
    const box2 = w2.findAll('input[type="checkbox"]')[1]
    expect((box2.element as HTMLInputElement).checked).toBe(true)
  })

  it('模型别名清空 → config.set plan.model=null；填值 → 字符串', async () => {
    const w = await mountPanel({ plan: { auto_confirm: false, model: 'glm-4.7' } })
    const modelInput = w.findAll('input[type="text"]').find((i) =>
      (i.element as HTMLInputElement).value === 'glm-4.7',
    )!
    await modelInput.setValue('')
    await modelInput.trigger('change')
    await flushPromises()
    expect(requestMock.mock.calls.find((c) => c[1] === 'config.set')![2]).toEqual({
      key: 'plan.model',
      value: null,
    })
  })

  it('必需检查规则：已有规则按匹配键字典序渲染（空串键=全局兜底在首行）', async () => {
    const w = await mountPanel({
      review: {
        max_turns: 1,
        max_unsure_streak: 2,
        selfcheck: false,
        auto_close_project: false,
        required_checks: { dev: ['build.md', 'test.sh'], '': ['run.sh'] },
      },
    })
    expect(w.text()).toContain('必需检查规则')
    const rows = w.findAll('.required-rule-row')
    expect(rows.length).toBe(2)
    // 空串键排序在 'dev' 之前 → 首行 = 全局兜底。
    const keyInputs = w.findAll('input[placeholder="匹配标签（留空 = 全局兜底）"]')
    const idInputs = w.findAll('input[placeholder="必需锚点 id，逗号分隔"]')
    expect((keyInputs[0].element as HTMLInputElement).value).toBe('')
    expect((idInputs[0].element as HTMLInputElement).value).toBe('run.sh')
    expect((keyInputs[1].element as HTMLInputElement).value).toBe('dev')
    expect((idInputs[1].element as HTMLInputElement).value).toBe('build.md, test.sh')
  })

  it('必需检查规则：编辑 ids → 整 map 保存（逗号/分号/空白切分）', async () => {
    const w = await mountPanel({
      review: {
        max_turns: 1,
        max_unsure_streak: 2,
        selfcheck: false,
        auto_close_project: false,
        required_checks: { dev: ['build.md'] },
      },
    })
    const idsInput = w.findAll('input[placeholder="必需锚点 id，逗号分隔"]')[0]
    await idsInput.setValue('build.md, test.sh；lint.py')
    await idsInput.trigger('change')
    await flushPromises()
    const call = requestMock.mock.calls.find((c) => c[2]?.key === 'review.required_checks')!
    expect(call[2]).toEqual({
      key: 'review.required_checks',
      value: { dev: ['build.md', 'test.sh', 'lint.py'] },
    })
  })

  it('必需检查规则：添加规则 + 未填草稿行保存时跳过', async () => {
    const w = await mountPanel({ review: { max_turns: 1, max_unsure_streak: 2, selfcheck: false, auto_close_project: false } })
    await w.find('button.btn-secondary').trigger('click') // ＋ 添加规则 → 草稿行
    await flushPromises()
    expect(w.findAll('.required-rule-row').length).toBe(1)
    // 草稿行（key/ids 全空）不触发保存。
    expect(requestMock.mock.calls.some((c) => c[2]?.key === 'review.required_checks')).toBe(false)
    // 填写草稿行 → 保存含该规则；空串键 = 全局兜底合法。
    // （setValue 对文本框会连带触发 change → 草稿空行会先存一笔 {}，断言取最后一笔。）
    const keyInput = w.find('input[placeholder="匹配标签（留空 = 全局兜底）"]')
    const idsInput = w.find('input[placeholder="必需锚点 id，逗号分隔"]')
    await idsInput.setValue('always.md')
    await flushPromises()
    const call = requestMock.mock.calls
      .filter((c) => c[2]?.key === 'review.required_checks')
      .pop()!
    expect(call[2]).toEqual({ key: 'review.required_checks', value: { '': ['always.md'] } })
  })

  it('必需检查规则：删除规则 → 整 map 保存去掉该键', async () => {
    const w = await mountPanel({
      review: {
        max_turns: 1,
        max_unsure_streak: 2,
        selfcheck: false,
        auto_close_project: false,
        required_checks: { dev: ['build.md'], qa: ['report.md'] },
      },
    })
    const rows = w.findAll('.required-rule-row')
    expect(rows.length).toBe(2)
    // 删第一行（dev，字典序在前）。
    await rows[0].find('button').trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.find((c) => c[2]?.key === 'review.required_checks')!
    expect(call[2]).toEqual({ key: 'review.required_checks', value: { qa: ['report.md'] } })
  })

  it('必需检查规则：key 填了但 ids 空 → warn toast 不保存', async () => {
    const w = await mountPanel({ review: { max_turns: 1, max_unsure_streak: 2, selfcheck: false, auto_close_project: false } })
    await w.find('button.btn-secondary').trigger('click')
    await flushPromises()
    const keyInput = w.find('input[placeholder="匹配标签（留空 = 全局兜底）"]')
    const idsInput = w.find('input[placeholder="必需锚点 id，逗号分隔"]')
    await keyInput.setValue('dev')
    await keyInput.trigger('change')
    await flushPromises()
    expect(useToast().toasts.some((t) => t.type === 'warn')).toBe(true)
    expect(requestMock.mock.calls.some((c) => c[2]?.key === 'review.required_checks')).toBe(false)
    // 行态保留（不回滚清空）。
    expect((keyInput.element as HTMLInputElement).value).toBe('dev')
    expect((idsInput.element as HTMLInputElement).value).toBe('')
  })
})

describe('BoardTabs（页签顺序）', () => {
  it('从左到右 = 使用依赖链：项目 → 列表 → 看板 → 流程图 → 收件箱 → 需要人的事 → 自动化 → 讨论 → 决策流 → 配置', () => {
    const w = mount(BoardTabs, { props: { modelValue: 'projects' } })
    const labels = w.findAll('button').map((b) => b.text())
    expect(labels).toEqual(['项目', '列表', '看板', '流程图', '收件箱', '需要人的事', '自动化', '讨论', '决策流', '配置'])
  })

  it('B35：needs_human 徽标只在信号数 > 0 时显示', () => {
    const zero = mount(BoardTabs, { props: { modelValue: 'needs_human', needsHuman: 0 } })
    expect(zero.find('[data-test="needs-human-badge"]').exists()).toBe(false)
    const some = mount(BoardTabs, { props: { modelValue: 'needs_human', needsHuman: 3 } })
    expect(some.find('[data-test="needs-human-badge"]').exists()).toBe(true)
    expect(some.find('[data-test="needs-human-badge"]').text()).toBe('3')
  })

  it('点击页签 emit update:modelValue', async () => {
    const w = mount(BoardTabs, { props: { modelValue: 'projects' } })
    await w.findAll('button').find((b) => b.text() === '看板')!.trigger('click')
    expect(w.emitted('update:modelValue')![0]).toEqual(['kanban'])
  })
})

describe('IssueListView（列表）', () => {
  it('回归：加载完成后 loading 必须置回 false 并渲染表格行（2026-08-31 永久 spinner 根因）', async () => {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'issue.list') return Promise.resolve({ issues: [issue()], total: 1 })
      if (cmd === 'stats') return Promise.resolve({ by_status: { backlog: 1 } })
      return Promise.resolve({})
    })
    const w = mount(IssueListView)
    await flushPromises()
    // 修复前：loading 永真 → 永远停在 spinner 分支，数据到位也不渲染。
    expect(w.find('.spinner').exists()).toBe(false)
    expect(w.find('.table-wrap').exists()).toBe(true)
    expect(w.findAll('tbody tr').length).toBe(1)
    expect(w.text()).toContain('NB-1')
    expect(w.text()).toContain('任务一')
  })

  it('创建成功 → issue.create payload 正确 + toast + 刷新后新行可见', async () => {
    let issues: any[] = []
    requestMock.mockImplementation((_m: string, cmd: string, data: any) => {
      if (cmd === 'issue.create') {
        issues = [issue({ title: data.title })]
        return Promise.resolve({ created: true, issue: issues[0] })
      }
      if (cmd === 'issue.list') return Promise.resolve({ issues, total: issues.length })
      return Promise.resolve({})
    })
    const w = mount(IssueListView)
    await flushPromises()
    await w.findAll('button').find((b) => b.text() === '+ 新建 Issue')!.trigger('click')
    await w.find('.modal input.form-input').setValue('网络自检任务')
    await w.findAll('button').find((b) => b.text() === '创建')!.trigger('click')
    await flushPromises()
    expect(requestMock.mock.calls.find((c) => c[1] === 'issue.create')![2]).toMatchObject({
      title: '网络自检任务',
      priority: 1,
    })
    expect(useToast().toasts.some((t) => t.type === 'success' && t.message.includes('NB-1'))).toBe(true)
    // 创建后 refresh() 已把新 issue 渲染进表格（不再受 loading 永真影响）。
    expect(w.text()).toContain('网络自检任务')
  })

  it('W2.5 一键派发：worker 指派 + 可派发状态 → 行内「派发」按钮 → issue.dispatch {id, target}', async () => {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'issue.list')
        return Promise.resolve({ issues: [issue({ assignee: 'worker', assignee_id: 'node-b' })], total: 1 })
      if (cmd === 'issue.dispatch')
        return Promise.resolve({ dispatched: true, task_id: 'task-abcdef12-3456' })
      return Promise.resolve({})
    })
    const w = mount(IssueListView)
    await flushPromises()
    const btn = w.findAll('tbody button').find((b) => b.text().includes('派发'))!
    expect(btn.exists()).toBe(true)

    await btn.trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.find((c) => c[1] === 'issue.dispatch')!
    expect(call[2]).toEqual({ id: 1, target: 'node-b' })
    expect(useToast().toasts.some((t) => t.type === 'success' && t.message.includes('node-b'))).toBe(true)
  })

  it('W2.5 一键派发：未指派行不显示按钮（—）；manager_self 行也不显示', async () => {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'issue.list')
        return Promise.resolve({
          issues: [
            issue({ id: 1, number: 'NB-1' }),
            issue({ id: 2, number: 'NB-2', assignee: 'manager_self', assignee_id: 'local' }),
            issue({ id: 3, number: 'NB-3', assignee: 'worker', assignee_id: 'node-b', status: 'done' }),
          ],
          total: 3,
        })
      return Promise.resolve({})
    })
    const w = mount(IssueListView)
    await flushPromises()
    expect(w.findAll('tbody button').filter((b) => b.text().includes('派发')).length).toBe(0)
  })

  it('W2.5 创建时指派 worker → 成功后 info toast 引导「派发」（指派 ≠ 派发）', async () => {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'issue.create') return Promise.resolve({ created: true, issue: issue() })
      if (cmd === 'issue.list') return Promise.resolve({ issues: [issue()], total: 1 })
      return Promise.resolve({})
    })
    const w = mount(IssueListView)
    await flushPromises()
    await w.findAll('button').find((b) => b.text() === '+ 新建 Issue')!.trigger('click')
    const modal = w.find('.modal')
    await modal.findAll('input.form-input').find((i) => i.attributes('placeholder') === '一句话描述任务')!.setValue('派发引导任务')
    // 指派下拉：暂不指派/manager（本机）/worker 节点。
    const assignSelect = modal.findAll('select.form-select').find((s) =>
      s.findAll('option').some((o) => o.element.value === 'worker'),
    )!
    await assignSelect.setValue('worker')
    // 无在线节点列表 → 回退手输节点 id。
    const idInput = modal.findAll('input.form-input').find((i) => i.attributes('placeholder') === '节点 id')!
    await idInput.setValue('node-b')
    await w.findAll('button').find((b) => b.text() === '创建')!.trigger('click')
    await flushPromises()
    expect(requestMock.mock.calls.some((c) => c[1] === 'issue.dispatch')).toBe(false) // 只指派，不自动派发
  })

  // A2/A2b（看板项目档案 goal P1）：已取消单默认排除 + 勾选放行 + 清理。
  it('A2 默认不发 include_cancelled；勾选「已取消」→ issue.list 带该参数', async () => {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'issue.list') return Promise.resolve({ issues: [], total: 0 })
      return Promise.resolve({})
    })
    const w = mount(IssueListView)
    await flushPromises()
    // 默认：不带 include_cancelled（后端默认排除语义生效）。
    let call = requestMock.mock.calls.find((c) => c[1] === 'issue.list')!
    expect(call[2]).toEqual({})
    // 勾选 → 重拉带 include_cancelled: true。
    await w.find('.cancelled-toggle input').setValue(true)
    await flushPromises()
    const calls = requestMock.mock.calls.filter((c) => c[1] === 'issue.list')
    expect(calls[calls.length - 1][2]).toEqual({ include_cancelled: true })
  })

  it('A2b 清理：勾选放行后出现清理按钮 → 确认弹窗 → issue.bulk_archive {ids} → toast + 刷新', async () => {
    requestMock.mockImplementation((_m: string, cmd: string, data: any) => {
      if (cmd === 'issue.list') {
        return Promise.resolve({
          issues: [
            issue({ id: 1, number: 'NB-1', status: 'cancelled' }),
            issue({ id: 2, number: 'NB-2', status: 'cancelled' }),
            issue({ id: 3, number: 'NB-3', status: 'in_progress' }),
          ],
          total: 3,
        })
      }
      if (cmd === 'issue.bulk_archive') {
        return Promise.resolve({ archived: data.ids.length, issues: [] })
      }
      return Promise.resolve({})
    })
    const w = mount(IssueListView)
    await flushPromises()
    // 未放行时不显示清理按钮（cancelled 行也默认不可见）。
    expect(w.text()).not.toContain('清理已取消')
    await w.find('.cancelled-toggle input').setValue(true)
    await flushPromises()
    const btn = w.findAll('button').find((b) => b.text().includes('清理已取消'))!
    expect(btn.text()).toContain('2')
    await btn.trigger('click')
    const modal = w.find('.modal-backdrop')
    expect(modal.exists()).toBe(true)
    expect(modal.text()).toContain('永久收起')
    await modal.findAll('button').find((b) => b.text() === '确认清理')!.trigger('click')
    await flushPromises()
    expect(requestMock.mock.calls.find((c) => c[1] === 'issue.bulk_archive')![2]).toEqual({
      ids: [1, 2],
    })
    expect(useToast().toasts.some((t) => t.type === 'success' && t.message.includes('永久收起'))).toBe(true)
  })

  it('A2b 清理失败：后端整体拒绝 → toast 报错，弹窗保留', async () => {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'issue.list')
        return Promise.resolve({ issues: [issue({ id: 1, number: 'NB-1', status: 'cancelled' })], total: 1 })
      if (cmd === 'issue.bulk_archive')
        return Promise.reject(new Error('issue NB-1 不是已取消单（status=cancelled），拒绝打 hidden 标记'))
      return Promise.resolve({})
    })
    const w = mount(IssueListView)
    await flushPromises()
    await w.find('.cancelled-toggle input').setValue(true)
    await flushPromises()
    await w.findAll('button').find((b) => b.text().includes('清理已取消'))!.trigger('click')
    await w.findAll('button').find((b) => b.text() === '确认清理')!.trigger('click')
    await flushPromises()
    expect(useToast().toasts.some((t) => t.type === 'error' && t.message.includes('清理失败'))).toBe(true)
    expect(w.find('.modal-backdrop').exists()).toBe(true)
  })
})

// ---------------------------------------------------------------------------
// 全自动流转 P3 前端：项目「验收标准 + 自动启动」/ autopilot「auto_plan」
// ---------------------------------------------------------------------------

describe('P3 全自动流转表单字段', () => {
  it('ProjectPanel：验收标准 + 自动启动 → project.create payload', async () => {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'project.list') return Promise.resolve({ projects: [] })
      if (cmd === 'project.create')
        return Promise.resolve({ project: { id: 1 }, auto_start: { issue_id: 9, issue_number: 'NB-9' } })
      return Promise.resolve({})
    })
    const w = mount(ProjectPanel)
    await flushPromises()
    await w.findAll('button').find((b) => b.text().includes('新建项目'))!.trigger('click')
    await w.findAll('input.form-input').find((i) => i.attributes('placeholder')?.includes('项目名'))!.setValue('自动启动项目')
    await w.findAll('textarea').find((t) => t.attributes('placeholder')?.includes('验收标准'))!.setValue('1. 父单自动建\n2. 拆解可发车')
    const autoStartBox = w.findAll('input[type="checkbox"]').find((c) => c.element.parentElement?.textContent?.includes('自动启动'))!
    expect(autoStartBox.attributes('disabled')).toBeUndefined()
    await autoStartBox.setValue(true)
    await w.findAll('button').find((b) => b.text() === '创建')!.trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.find((c) => c[1] === 'project.create')!
    expect(call[2].acceptance_criteria).toBe('1. 父单自动建\n2. 拆解可发车')
    expect(call[2].auto_start).toBe(true)
    // 后端返回 auto_start.issue_number → toast 明示父单号。
    const toasts = useToast().toasts.map((t) => t.message).join('\n')
    expect(toasts).toContain('NB-9')
  })

  it('ProjectPanel：默认不勾自动启动 → auto_start=false（保守默认）', async () => {
    const w = mount(ProjectPanel)
    await flushPromises()
    await w.findAll('button').find((b) => b.text().includes('新建项目'))!.trigger('click')
    await w.findAll('input.form-input').find((i) => i.attributes('placeholder')?.includes('项目名'))!.setValue('普通项目')
    await w.findAll('button').find((b) => b.text() === '创建')!.trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.find((c) => c[1] === 'project.create')!
    expect(call[2].auto_start).toBe(false)
    expect(call[2].acceptance_criteria).toBe('')
  })

  it('AutopilotPanel：勾选 auto_plan → autopilot.create payload 带字段；列表显示「建单 + 自动拆解」', async () => {
    function ap(over: Record<string, unknown> = {}) {
      return {
        id: 1, name: '每日站会', title: '每日站会 {date}', cron: '0 9 * * *',
        description: '', priority: 1, project_id: null, target: '',
        auto_plan: false, enabled: true, cron_job_id: 'job-1',
        last_run_at: null, created_at: 1700000000, updated_at: 1700000000,
        ...over,
      }
    }
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'autopilot.list') return Promise.resolve({ autopilots: [ap({ auto_plan: true })] })
      return Promise.resolve({})
    })
    const w = mount(AutopilotPanel)
    await flushPromises()
    // 列表徽标：auto_plan 规则的派发目标列。
    expect(w.text()).toContain('建单 + 自动拆解')

    // 创建表单：填必填项 + 勾选 auto_plan → payload。
    await w.findAll('button').find((b) => b.text().includes('新建规则'))!.trigger('click')
    const inputs = w.findAll('input.form-input')
    await inputs[0].setValue('拆解规则')
    await inputs[1].setValue('0 9 * * *')
    await inputs[2].setValue('拆解任务 {date}')
    const planBox = w.findAll('input[type="checkbox"]').find((c) => c.element.parentElement?.textContent?.includes('auto_plan'))!
    await planBox.setValue(true)
    // 配置派发目标后 auto_plan 应禁用（互斥：直接派发时拆解无意义）。
    await inputs[3].setValue('node-b')
    expect(planBox.attributes('disabled')).toBeDefined()
    await inputs[3].setValue('')
    await w.findAll('button').find((b) => b.text() === '创建')!.trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.find((c) => c[1] === 'autopilot.create')!
    expect(call[2].auto_plan).toBe(true)
  })
})

describe('AuditPanel（决策流 全自动流转 P5/E2）', () => {
  function auditRow(over: Record<string, unknown> = {}) {
    return {
      id: 1,
      issue_id: 11,
      actor: { kind: 'agent', id: 'node-review' },
      action: 'auto_decide',
      details: JSON.stringify({ decision: 'auto_accept', verdict: 'PASS', note: '锚点全过' }),
      created_at: 1700000000,
      issue_number: 'NB-11',
      issue_title: '任务十一',
      ...over,
    }
  }

  async function mountAudit(rows: any[], extra: Record<string, any> = {}) {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'audit.list') return Promise.resolve({ decisions: rows })
      return Promise.resolve(extra[cmd] ?? {})
    })
    const w = mount(AuditPanel)
    await flushPromises()
    return w
  }

  it('列表渲染：决策词人话标签 + 单号标题 + actor + 时间（新→旧流水）', async () => {
    const w = await mountAudit([
      auditRow(),
      auditRow({
        id: 2,
        issue_number: 'NB-12',
        issue_title: '任务十二',
        details: JSON.stringify({ decision: 'redispatch', verdict: 'FAIL', round: 1 }),
      }),
    ])
    // A1（看板项目档案 P1）：「只看可回滚」默认开——本测看全量渲染，先关掉。
    await w.find('.rollback-toggle input').setValue(false)
    await flushPromises()
    const items = w.findAll('.audit-item')
    expect(items.length).toBe(2)
    expect(items[0].text()).toContain('验收 PASS · 自动收货')
    expect(items[0].text()).toContain('NB-11')
    expect(items[0].text()).toContain('任务十一')
    // H1（goal P1）：actor 显示可读名（未知短 id 原样保留，不再带 @ 前缀）。
    expect(items[0].text()).toContain('node-review')
    expect(items[1].text()).toContain('验收 FAIL · 自动重派')
    // 回滚按钮只出现在可回滚决策上（store 校验：auto_accept + 单据 done）；
    // 重派/发车类不显示按钮（点了也只会吃后端报错）。
    expect(w.findAll('.rollback-btn').length).toBe(1)
    // details 请求带 limit + 无过滤。
    const call = requestMock.mock.calls.find((c) => c[1] === 'audit.list')!
    expect(call[2]).toEqual({ limit: 200, action: undefined })
  })

  it('未知决策词回退原文 + details 解析失败不炸渲染', async () => {
    const w = await mountAudit([
      auditRow({ details: JSON.stringify({ decision: 'future_word' }) }),
      auditRow({ id: 2, details: 'not-json{{{' }),
    ])
    // A1：两行都不可回滚，默认「只看可回滚」下被过滤——先关掉看渲染本身。
    await w.find('.rollback-toggle input').setValue(false)
    await flushPromises()
    const items = w.findAll('.audit-item')
    expect(items[0].text()).toContain('future_word')
    // 非 JSON details：无详情按钮、无标签崩溃，行仍渲染。
    expect(items[1].text()).toContain('NB-11')
    expect(items[1].findAll('.expand-btn').length).toBe(0)
  })

  it('BUG-20261029-172 回填：缺陷闸/自动修复决策词与档案活动词渲染人话标签（不落英文原词兜底）', async () => {
    const w = await mountAudit([
      auditRow({
        details: JSON.stringify({
          decision: 'parent_defect_gate',
          verdict: 'escalate',
          unclosed_defects: 3,
        }),
      }),
      auditRow({
        id: 2,
        details: JSON.stringify({
          decision: 'parent_auto_remediate',
          verdict: 'PASS',
          remediation_issue: 'NB-12',
        }),
      }),
      auditRow({
        id: 3,
        details: JSON.stringify({
          decision: 'project_defect_gate',
          verdict: 'escalate',
          unclosed_defects: 1,
        }),
      }),
      auditRow({ id: 4, action: 'changeset_merged', details: null }),
      auditRow({ id: 5, action: 'merge_deferred', details: null }),
      auditRow({ id: 6, action: 'archive_write_failed', details: null }),
    ])
    await w.find('.rollback-toggle input').setValue(false)
    await flushPromises()
    const items = w.findAll('.audit-item')
    // 决策词 3 回填（board_review.rs 缺陷闸父/项目两级 + 自动修复臂）。
    expect(items[0].text()).toContain('父单缺陷闸 · 转人工收口')
    expect(items[1].text()).toContain('父单自动修复 · 建单派发')
    expect(items[2].text()).toContain('项目缺陷闸 · 转人工收口')
    // 活动 kind 3 回填（board_archive_ingest / archive_writer 生产在写）。
    expect(items[3].text()).toContain('变更集入库')
    expect(items[4].text()).toContain('合并延后')
    expect(items[5].text()).toContain('档案写失败')
  })

  it('详情展开：点击切换显示格式化 JSON', async () => {
    const w = await mountAudit([auditRow()])
    expect(w.find('.audit-details').exists()).toBe(false)
    await w.find('.expand-btn').trigger('click')
    const pre = w.find('.audit-details')
    expect(pre.exists()).toBe(true)
    expect(pre.text()).toContain('"decision": "auto_accept"')
    await w.find('.expand-btn').trigger('click')
    expect(w.find('.audit-details').exists()).toBe(false)
  })

  it('回滚确认流：点回滚 → 弹窗确认 → audit.rollback（带 activity_id）→ 重拉列表', async () => {
    let rollbackPayload: any = null
    const w = await mountAudit([auditRow()], {
      'audit.rollback': Promise.resolve({ rolled_back: true }),
    })
    // 拦截 rollback 调用记录 payload。
    requestMock.mockImplementation((_m: string, cmd: string, data: any) => {
      if (cmd === 'audit.list') return Promise.resolve({ decisions: [auditRow()] })
      if (cmd === 'audit.rollback') {
        rollbackPayload = data
        return Promise.resolve({ rolled_back: true })
      }
      return Promise.resolve({})
    })
    await w.find('.rollback-btn').trigger('click')
    const modal = w.find('.modal-backdrop')
    expect(modal.exists()).toBe(true)
    expect(modal.text()).toContain('NB-11')
    expect(modal.text()).toContain('验收 PASS · 自动收货')
    // 取消不调后端。
    await modal.findAll('button').find((b) => b.text() === '取消')!.trigger('click')
    expect(w.find('.modal-backdrop').exists()).toBe(false)
    expect(rollbackPayload).toBeNull()

    // 再开 → 确认 → rollback 调用带 activity_id。
    await w.find('.rollback-btn').trigger('click')
    await w.findAll('button').find((b) => b.text() === '确认回滚')!.trigger('click')
    await flushPromises()
    expect(rollbackPayload).toEqual({ activity_id: 1 })
    expect(w.find('.modal-backdrop').exists()).toBe(false)
    // 确认后重拉了列表（audit.list 第二次调用）。
    const listCalls = requestMock.mock.calls.filter((c) => c[1] === 'audit.list')
    expect(listCalls.length).toBeGreaterThanOrEqual(2)
  })

  it('回滚失败：后端拒绝（非 done/已回滚）→ toast 报错，弹窗保留', async () => {
    const w = await mountAudit([auditRow()])
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'audit.list') return Promise.resolve({ decisions: [auditRow()] })
      if (cmd === 'audit.rollback') return Promise.reject(new Error('仅支持回滚已自动收货（done）的决策'))
      return Promise.resolve({})
    })
    await w.find('.rollback-btn').trigger('click')
    await w.findAll('button').find((b) => b.text() === '确认回滚')!.trigger('click')
    await flushPromises()
    const toasts = useToast().toasts
    expect(toasts.some((t: any) => t.type === 'error' && t.message.includes('回滚失败'))).toBe(true)
    expect(w.find('.modal-backdrop').exists()).toBe(true)
  })

  it('空态 + action 过滤参数透传', async () => {
    const w = await mountAudit([])
    expect(w.text()).toContain('暂无自动决策记录')
    // 换过滤选项 → audit.list 带 action。
    await w.find('select.filter-select').setValue('auto_confirm_dispatch')
    await flushPromises()
    const calls = requestMock.mock.calls.filter((c) => c[1] === 'audit.list')
    expect(calls[calls.length - 1][2]).toEqual({
      limit: 200,
      action: 'auto_confirm_dispatch',
    })
  })

  // A1（看板项目档案 goal P1）：只看可回滚——默认开，纯客户端筛选。
  it('只看可回滚默认开：非收货决策被过滤 + 计数 n/m', async () => {
    const w = await mountAudit([
      auditRow(),
      auditRow({
        id: 2,
        details: JSON.stringify({ decision: 'redispatch', verdict: 'FAIL' }),
      }),
      auditRow({
        id: 3,
        details: JSON.stringify({ decision: 'escalate_human' }),
      }),
    ])
    // 默认过滤：只剩 auto_accept 一行；计数 1/3。
    expect(w.findAll('.audit-item').length).toBe(1)
    expect(w.find('.panel-toolbar .muted').text()).toContain('1/3')
    // 过滤后的行是可回滚那行（有回滚按钮）。
    expect(w.findAll('.rollback-btn').length).toBe(1)
  })

  it('只看可回滚：零可回滚 → 提示分支；取消勾选 → 全量回归', async () => {
    const w = await mountAudit([
      auditRow({ details: JSON.stringify({ decision: 'redispatch', verdict: 'FAIL' }) }),
    ])
    // 默认开 + 无可回滚 → 专用提示（不是「暂无记录」）。
    expect(w.text()).toContain('没有可回滚的决策')
    expect(w.text()).not.toContain('暂无自动决策记录')
    // 取消勾选 → 行回归 + 计数 1/1。
    await w.find('.rollback-toggle input').setValue(false)
    await flushPromises()
    expect(w.findAll('.audit-item').length).toBe(1)
    expect(w.find('.panel-toolbar .muted').text()).toContain('1/1')
    expect(w.text()).not.toContain('没有可回滚的决策')
  })
})

// --- U-C（2026-10-12 §9.3）：详情弹窗「时间线」页签 ---
describe('IssueDetailModal 时间线页签（U-C）', () => {
  function timelineIssue() {
    return { ...issue(), comments: [], activity: [], subscribers: [] }
  }

  function mountWithTimeline(events: any[]) {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'issue.get') return Promise.resolve({ issue: timelineIssue() })
      if (cmd === 'attachment.list') return Promise.resolve({ attachments: [] })
      if (cmd === 'nodes.list') return Promise.resolve({ nodes: [] })
      if (cmd === 'issue.timeline') return Promise.resolve({ issue: 'NB-1', events })
      return Promise.resolve({})
    })
    return mount(IssueDetailModal, { props: { issueId: 1 } })
  }

  it('默认详情页（原布局不破）；点时间线 → 请求 issue.timeline 并渲染统一投影', async () => {
    const w = mountWithTimeline([
      { ts: 1700000000, source: 'activity', kind: 'auto_decide', actor: 'agent/master', summary: 'auto_decide', detail: '{"verdict":"PASS"}' },
      { ts: 1700000060, source: 'comment', kind: 'delivery', actor: 'worker/node-b', summary: '交付首行', detail: '交付首行\n全文' },
      { ts: 1700000120, source: 'dispatch', kind: 'dispatched', actor: 'node-b', summary: '派发 → node-b（task abc，状态 dispatched）', detail: 'abc' },
      { ts: 1700000180, source: 'cluster_task', kind: 'success', actor: 'node-b', summary: '任务结果（peer_chat）：成功' },
    ])
    await flushPromises()
    // 默认详情页：时间线未请求、列表不存在。
    expect(w.text()).toContain('详情')
    expect(requestMock.mock.calls.some((c) => c[1] === 'issue.timeline')).toBe(false)
    // 切时间线页签 → 请求 + 渲染。
    await w.findAll('button').find((b) => b.text().includes('时间线'))!.trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.find((c) => c[1] === 'issue.timeline')!
    expect(call[2]).toEqual({ id: 1 })
    // 活动行正文优先 details（action 词只在徽标后缀缺席时兜底，此处 detail 在场）。
    expect(w.text()).toContain('verdict')
    expect(w.text()).toContain('交付首行')
    expect(w.text()).toContain('派发 → node-b')
    expect(w.text()).toContain('任务结果（peer_chat）：成功')
    // 源徽标齐备。
    const badges = w.findAll('.timeline-row .badge').map((b) => b.text())
    expect(badges.some((t) => t.includes('活动'))).toBe(true)
    expect(badges.some((t) => t.includes('评论·delivery'))).toBe(true)
    expect(badges.some((t) => t.includes('派发·dispatched'))).toBe(true)
    expect(badges.some((t) => t.includes('任务'))).toBe(true)
  })

  it('活动行正文展示 details 而非重复 action 词；空时间线 → 暂无记录', async () => {
    const w = mountWithTimeline([
      { ts: 1700000000, source: 'activity', kind: 'status_changed', actor: 'admin/alice', summary: 'status_changed', detail: 'todo→in_review' },
    ])
    await flushPromises()
    await w.findAll('button').find((b) => b.text().includes('时间线'))!.trigger('click')
    await flushPromises()
    expect(w.text()).toContain('todo→in_review')
    // 详情不重复出现在 detail 尾注（正文已含）。
    const rows = w.findAll('.timeline-row')
    expect(rows.length).toBe(1)
    expect(rows[0].text()).not.toContain('status_changed status_changed')

    const w2 = mountWithTimeline([])
    await flushPromises()
    await w2.findAll('button').find((b) => b.text().includes('时间线'))!.trigger('click')
    await flushPromises()
    expect(w2.text()).toContain('暂无记录')
  })

  it('换单回落详情页并清空旧时间线数据', async () => {
    const w = mountWithTimeline([
      { ts: 1700000000, source: 'activity', kind: 'created', actor: 'admin/alice', summary: 'created' },
    ])
    await flushPromises()
    await w.findAll('button').find((b) => b.text().includes('时间线'))!.trigger('click')
    await flushPromises()
    expect(w.findAll('.timeline-row').length).toBe(1)
    // issueId 置空再赋值（换单）→ 回详情页，时间线数据清空。
    await w.setProps({ issueId: null })
    await w.setProps({ issueId: 2 })
    await flushPromises()
    expect(w.findAll('.timeline-row').length).toBe(0)
    expect(requestMock.mock.calls.some((c) => c[1] === 'issue.timeline' && c[2].id === 2)).toBe(false)
  })
})

describe('乱序响应守卫第二批（BUG-20261228-107）', () => {
  function auditRowLocal(over: Record<string, unknown> = {}) {
    return {
      id: 1,
      issue_id: 11,
      actor: { kind: 'agent', id: 'node-review' },
      action: 'auto_decide',
      details: JSON.stringify({ decision: 'auto_accept', verdict: 'PASS', note: '锚点全过' }),
      created_at: 1700000000,
      issue_number: 'NB-11',
      issue_title: '任务十一',
      ...over,
    }
  }
  function notif(over: Record<string, unknown> = {}) {
    return {
      id: 9,
      recipient: { kind: 'admin', id: 'admin' },
      kind: 'commented',
      title: 'NB-9 未读视图',
      content: '',
      issue_id: 9,
      read: false,
      created_at: 1700000002,
      ...over,
    }
  }

  it('AuditPanel 旧过滤的 audit.list 晚到 → 不得覆写当前过滤视图', async () => {
    let resolveAll!: (v: any) => void
    const allDeferred = new Promise<any>((r) => { resolveAll = r })
    requestMock.mockReset()
    requestMock.mockImplementation((_m: string, cmd: string, d: any) => {
      if (cmd === 'audit.list') {
        if (d?.action === undefined) return allDeferred
        return Promise.resolve({
          decisions: [auditRowLocal({ issue_number: 'NB-20', action: 'auto_decide' })],
        })
      }
      return Promise.resolve({})
    })
    const w = mount(AuditPanel)
    await flushPromises()
    // 首屏（全部决策）挂起 → 切过滤「自动处置决策」立即回。
    await w.find('.filter-select').setValue('auto_decide')
    await flushPromises()
    expect(w.text()).toContain('NB-20')
    // 「全部决策」的响应晚到 → 只丢弃，不得覆写。
    resolveAll({ decisions: [auditRowLocal({ issue_number: 'NB-10', action: 'merge_parked' })] })
    await flushPromises()
    expect(w.text()).toContain('NB-20')
    expect(w.text()).not.toContain('NB-10')
    w.unmount()
  })

  it('InboxPanel 旧筛选的 inbox.list 晚到 → 不得覆写当前筛选视图', async () => {
    let resolveAll!: (v: any) => void
    const allDeferred = new Promise<any>((r) => { resolveAll = r })
    requestMock.mockReset()
    requestMock.mockImplementation((_m: string, cmd: string, d: any) => {
      if (cmd === 'inbox.list') {
        if (!d?.unread_only) return allDeferred
        return Promise.resolve({ notifications: [notif()], unread: 1 })
      }
      return Promise.resolve({})
    })
    const w = mount(InboxPanel)
    await flushPromises()
    // 首屏（全部）挂起 → 勾「仅看未读」立即回。
    await w.find('input[type="checkbox"]').setValue(true)
    await flushPromises()
    expect(w.text()).toContain('NB-9 未读视图')
    // 「全部」的响应晚到 → 只丢弃，不得覆写。
    resolveAll({
      notifications: [notif({ id: 1, title: 'NB-1 全部视图', read: true })],
      unread: 5,
    })
    await flushPromises()
    expect(w.text()).toContain('NB-9 未读视图')
    expect(w.text()).not.toContain('NB-1 全部视图')
    expect(w.text()).not.toContain('未读 5')
    w.unmount()
  })
})
