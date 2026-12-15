import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach } from 'vitest'

// IssueListView 等你裁决高亮（2026-12-15）：行上挂 pending 人工触点卡
// （issue.list 附带 touchpoint 投影）= 用户此刻必须处理的单——「🔔 待你
// 确认/验收」脉冲徽标 + awaiting-user 行高亮。requirement-dev 新形态
// （子单交付即完成）下 NB-23 委托方步骤单 in_review + plan_confirm 卡
// 在场就是主用例形态：不翻停车面板，列表页一眼看到「轮到你了」。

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

function tr(w: { findAll: (s: string) => any }, idx: number) {
  return w.findAll('tbody tr')[idx]
}

describe('IssueListView 等你裁决高亮', () => {
  it('pending 卡行：🔔 徽标 + awaiting-user 高亮（NB-23 真机形态）', async () => {
    const w = await mountWith([
      row({
        id: 23,
        number: 'NB-23',
        title: '步骤 2/8 方案设计',
        status: 'in_review',
        touchpoint: { id: 3, kind: 'plan_confirm', deadline_ms: 0, veto_rounds: 0 },
      }),
    ])
    const r = tr(w, 0)
    expect(r.classes()).toContain('awaiting-user')
    const badge = r.find('[data-test="touchpoint-badge"]')
    expect(badge.exists()).toBe(true)
    expect(badge.text()).toContain('🔔')
    expect(badge.text()).toContain('方案待你确认')
    expect(badge.attributes('title')).toContain('人工裁决卡待处理')
    w.unmount()
  })

  it('五种触点 kind 文案映射 + 未知 kind 兜底', async () => {
    const kinds: Array<[string, string]> = [
      ['delivery_accept', '交付待你验收'],
      ['spec', '规格待你裁决'],
      ['prototype', '原型待你裁决'],
      ['criteria', '标准待你裁决'],
      ['mystery_kind', '待你裁决'],
    ]
    const rows = kinds.map(([kind], i) =>
      row({
        id: i + 1,
        number: `NB-${i + 1}`,
        status: 'in_review',
        touchpoint: { id: i + 1, kind, deadline_ms: 0, veto_rounds: 0 },
      }),
    )
    const w = await mountWith(rows)
    for (let i = 0; i < kinds.length; i++) {
      const badge = tr(w, i).find('[data-test="touchpoint-badge"]')
      expect(badge.text()).toContain(kinds[i][1])
    }
    w.unmount()
  })

  it('无卡行零感：touchpoint 键缺席不高亮不出徽标', async () => {
    const w = await mountWith([
      row({ id: 30, number: 'NB-30', status: 'done' }),
      row({ id: 24, number: 'NB-24', status: 'backlog' }),
    ])
    for (const i of [0, 1]) {
      const r = tr(w, i)
      expect(r.classes()).not.toContain('awaiting-user')
      expect(r.find('[data-test="touchpoint-badge"]').exists()).toBe(false)
    }
    w.unmount()
  })
})
