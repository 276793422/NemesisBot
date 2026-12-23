// 交付验收触点（requirement-dev 批 3 双层验收强人工闸）boardMeta 投影回归：
// BUG-20261220-009 —— delivery_accept 此前缺席 kind 徽标表 / 卡面摘要臂
//（落 spec 形兜底恒空），五 kind 双胞胎面必须全对齐。
import { describe, expect, it } from 'vitest'
import {
  TOUCHPOINT_KIND_LABEL,
  touchpointCardSummary,
  touchpointKindLabel,
  workbenchPath,
  type TouchpointRow,
} from '../boardMeta'

function row(kind: string, payload: string): TouchpointRow {
  return {
    touchpoint: {
      id: 9,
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

describe('delivery_accept touchpoint projections', () => {
  it('kind label registered（不再落「🎯 触点」通用兜底）', () => {
    expect(TOUCHPOINT_KIND_LABEL.delivery_accept).toBe('🛡️ 人工验收')
    expect(touchpointKindLabel('delivery_accept')).toBe('🛡️ 人工验收')
    // 五 kind 全注册：未知 kind 才落兜底。
    for (const k of ['spec', 'prototype', 'criteria', 'plan_confirm', 'delivery_accept']) {
      expect(touchpointKindLabel(k), k).not.toBe('🎯 触点')
    }
    expect(touchpointKindLabel('future_kind')).toBe('🎯 触点')
  })

  it('card summary：恢复补挂告警优先，其次机器验收结论', () => {
    const withWarning = JSON.stringify({
      project_name: '计算器',
      warning: '重启后补挂验收卡',
      auto_review_note: '自动验收 PASS',
    })
    expect(touchpointCardSummary(row('delivery_accept', withWarning))).toBe('重启后补挂验收卡')
    const withNote = JSON.stringify({
      project_name: '计算器',
      auto_review_note: '自动验收 PASS：八项锚点全过',
    })
    expect(touchpointCardSummary(row('delivery_accept', withNote))).toBe(
      '自动验收 PASS：八项锚点全过',
    )
  })

  it('card summary：空载荷恒定状态行；坏 JSON 诚实空', () => {
    expect(touchpointCardSummary(row('delivery_accept', '{}'))).toBe('自动验收通过 · 待人工终审')
    expect(touchpointCardSummary(row('delivery_accept', 'not-json'))).toBe('')
  })

  it('workbench path follows kind', () => {
    expect(workbenchPath(row('delivery_accept', '{}'))).toBe('/workbench/touchpoint-delivery_accept/9')
  })
})
