import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach } from 'vitest'

// IssueListView 委托链徽标（2026-12-15）：编排器把当前环节交给子 agent
// （如 2/8 委托方案起草单）只落 parent_issue_id，不落 depends_on——此前
// 列表页零展示，「2/8 交出去 → 子单返回 → 评审」链条不可读。前端按全集
// 自算两向：行有父单 → 「↳ 承 NB-x」；行有在途子单 → 「↱ NB-x 状态」。

const handlers = new Map<string, ((data?: unknown) => void)[]>()

vi.mock('../../composables/useSSE', () => ({
  on: vi.fn((type: string, handler: (data?: unknown) => void) => {
    const arr = handlers.get(type) || []
    arr.push(handler)
    handlers.set(type, arr)
  }),
  off: vi.fn(),
}))

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
}))

import IssueListView from '../IssueListView.vue'
import { _resetPlanningForTest } from '../../composables/usePlanning'

function row(over: Record<string, unknown>) {
  return {
    id: 1,
    number: 'NB-1',
    title: '任务',
    status: 'backlog',
    priority: 1,
    assignee: null,
    assignee_id: null,
    project_id: null,
    updated_at: 0,
    ...over,
  }
}

beforeEach(() => {
  handlers.clear()
  _resetPlanningForTest()
  requestMock.mockReset()
  requestMock.mockImplementation((_m: string, cmd: string, _d: any) => {
    if (cmd === 'issue.list') return Promise.resolve({ issues: [], total: 0 })
    return Promise.resolve({})
  })
})

async function mountWith(issues: any[]) {
  requestMock.mockImplementation((_m: string, cmd: string, _d: any) => {
    if (cmd === 'issue.list') return Promise.resolve({ issues, total: issues.length })
    return Promise.resolve({})
  })
  const w = mount(IssueListView)
  await flushPromises()
  return w
}

function titleCell(w: { findAll: (s: string) => any }, idx: number) {
  return w.findAll('tbody tr')[idx].findAll('td')[1]
}

describe('IssueListView 委托链徽标', () => {
  it('双向可见：委托方行「↱ NB-20 评审中」、被委托行「↳ 承 NB-13」（真机 NB-13/NB-20 形态）', async () => {
    const w = await mountWith([
      row({
        id: 13,
        number: 'NB-13',
        title: '步骤 2/8',
        status: 'in_progress',
        origin: { origin_type: 'req_step', origin_id: 'project:4:step:2', origin_meta: { step_no: '2' } },
      }),
      row({
        id: 20,
        number: 'NB-20',
        title: '方案起草（第 1 轮）',
        status: 'in_review',
        parent_issue_id: 13,
        origin: { origin_type: 'req_draft', origin_id: 'project:4:step:2:draft' },
      }),
    ])
    // 行序 = 传入序：0 = NB-13（委托方），1 = NB-20（被委托）。
    const stepCell = titleCell(w, 0)
    const childBadge = stepCell.find('[data-test="delegate-child-badge"]')
    expect(childBadge.exists()).toBe(true)
    expect(childBadge.text()).toContain('↱ NB-20')
    expect(childBadge.text()).toContain('评审中')
    expect(childBadge.attributes('title')).toContain('方案起草')

    const draftCell = titleCell(w, 1)
    const parentBadge = draftCell.find('[data-test="delegate-parent-badge"]')
    expect(parentBadge.exists()).toBe(true)
    expect(parentBadge.text()).toContain('↳ 承 NB-13')
    expect(parentBadge.attributes('title')).toContain('步骤 2/8')
    w.unmount()
  })

  it('终局子单（done/cancelled）不占行——委托已成历史', async () => {
    const w = await mountWith([
      row({ id: 1, number: 'NB-1', status: 'done' }),
      row({ id: 2, number: 'NB-2', status: 'done', parent_issue_id: 1 }),
      row({ id: 3, number: 'NB-3', status: 'cancelled', parent_issue_id: 1 }),
    ])
    expect(titleCell(w, 0).find('[data-test="delegate-child-badge"]').exists()).toBe(false)
    w.unmount()
  })

  it('溢出封顶：3 个在途子单 → 前 2 个徽标 + 「↱ +1」汇总（tooltip 列全量）', async () => {
    const w = await mountWith([
      row({ id: 1, number: 'NB-1' }),
      row({ id: 2, number: 'NB-2', status: 'todo', parent_issue_id: 1 }),
      row({ id: 3, number: 'NB-3', status: 'todo', parent_issue_id: 1 }),
      row({ id: 4, number: 'NB-4', status: 'todo', parent_issue_id: 1 }),
    ])
    const cell = titleCell(w, 0)
    expect(cell.findAll('[data-test="delegate-child-badge"]')).toHaveLength(2)
    const overflow = cell.findAll('.dep-badge').find((b: any) => b.text().includes('+1'))
    expect(overflow).toBeDefined()
    expect(overflow!.attributes('title')).toContain('NB-4')
    w.unmount()
  })

  it('父单不在视图（已归档/跨项目）→ 不显「承」徽标，不报错', async () => {
    const w = await mountWith([
      row({ id: 7, number: 'NB-7', parent_issue_id: 999 }),
    ])
    expect(titleCell(w, 0).find('[data-test="delegate-parent-badge"]').exists()).toBe(false)
    w.unmount()
  })
})
