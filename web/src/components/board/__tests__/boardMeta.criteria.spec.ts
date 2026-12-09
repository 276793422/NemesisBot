// 标准确认触点（批 3）boardMeta 投影回归：kind 徽标 / 默认动作两值 /
// 卡面摘要（缺口+扩展计数合成，空两面兜底）。
import { describe, expect, it } from 'vitest'
import {
  TOUCHPOINT_DEFAULT_ACTION_LABEL,
  TOUCHPOINT_KIND_LABEL,
  touchpointCardSummary,
  touchpointDefaultActionLabel,
  touchpointKindLabel,
  workbenchPath,
  type TouchpointRow,
} from '../boardMeta'

function row(kind: string, payload: string): TouchpointRow {
  return {
    touchpoint: {
      id: 7,
      issue_id: 42,
      project_id: 1,
      kind,
      status: 'pending',
      deadline_ms: 0,
      payload,
      human_input: null,
      veto_rounds: 0,
    },
    issue_number: 'NB-42',
    issue_title: '计算器',
    issue_status: 'in_review',
    overdue: false,
  }
}

describe('criteria touchpoint projections', () => {
  it('kind label registered', () => {
    expect(TOUCHPOINT_KIND_LABEL.criteria).toBe('📏 标准确认')
    expect(touchpointKindLabel('criteria')).toBe('📏 标准确认')
  })

  it('default action labels cover payload-derived values', () => {
    expect(TOUCHPOINT_DEFAULT_ACTION_LABEL.proceed_with_gaps).toBe('接受缺口继续')
    expect(TOUCHPOINT_DEFAULT_ACTION_LABEL.cut_expansions).toBe('砍掉扩展重拆')
    expect(touchpointDefaultActionLabel('cut_expansions')).toBe('砍掉扩展重拆')
  })

  it('card summary counts gaps and expansions', () => {
    const payload = JSON.stringify({
      origin: 'plan_confirm',
      gaps: ['管理员权限安装驱动'],
      expansions: [
        { feature: '主题切换', reason: '同族产品惯例' },
        { feature: '多语言', reason: '扩展国际化' },
      ],
    })
    expect(touchpointCardSummary(row('criteria', payload))).toBe('缺口 1 条 · 扩展 2 条')
  })

  it('card summary falls back honestly on empty faces', () => {
    const payload = JSON.stringify({ origin: 'prd_review', gaps: [], expansions: [] })
    expect(touchpointCardSummary(row('criteria', payload))).toBe('无缺口无扩展')
    expect(touchpointCardSummary(row('criteria', 'not-json'))).toBe('')
  })

  it('workbench path follows kind', () => {
    expect(workbenchPath(row('criteria', '{}'))).toBe('/workbench/touchpoint-criteria/7')
  })
})
