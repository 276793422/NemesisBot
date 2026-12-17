import { describe, expect, it } from 'vitest'
import {
  isInternalOrigin,
  reqDevStatusBadge,
  STOP_KIND_LABEL,
  stopKindLabel,
  SUGGESTED_ACTION_LABEL,
  suggestedActionLabel,
} from '../boardMeta'

// BUG-20261126-134 回归锁：内置 origin_type 值域与后端生产写入面对齐。
// 后端写入点：plan.rs "planner"（Swarm 拆解）/ "autopilot"（autopilot 建单）/
// "project"（项目建单）；flow_engine 写模板声明值（外部 → 亮徽标是设计意图）。
describe('isInternalOrigin', () => {
  it('后端生产写入的三个内置值都不亮外部徽标', () => {
    expect(isInternalOrigin('autopilot')).toBe(true)
    expect(isInternalOrigin('planner')).toBe(true)
    expect(isInternalOrigin('project')).toBe(true)
  })

  it('预留值仍判定为内置', () => {
    for (const t of ['cron', 'channel', 'cli', 'board', 'manual']) {
      expect(isInternalOrigin(t)).toBe(true)
    }
  })

  it('flow 模板声明的外部 connector 类型亮徽标', () => {
    expect(isInternalOrigin('github_issue')).toBe(false)
    expect(isInternalOrigin('rss')).toBe(false)
    expect(isInternalOrigin('')).toBe(false)
  })
})

// 挑战回路批 6 镜像表（与后端 handoff.rs stop_kind_label / amendment.rs
// 终局 suggested_action / challenge.rs AMENDMENT_ORIGIN_TYPE +
// ripple RIPPLE_ORIGIN_TYPE 同步；后端唯一真相源，此处钉前端镜像不落兜底）。
describe('挑战回路镜像表', () => {
  it('挑战族 stop_kind 七项有专属标签，不落「停车待处理」兜底', () => {
    const keys = [
      'challenge_accepted',
      'amendment_unsure',
      'amendment_apply_failed',
      'intent_anchor_coarse',
      'challenge_replan',
      'challenge_budget_exhausted',
      'challenge_project_chain_limit',
    ]
    for (const k of keys) {
      expect(stopKindLabel(k), k).not.toBe('停车待处理')
    }
    expect(STOP_KIND_LABEL.challenge_accepted).toBe('挑战受理待修订')
    expect(STOP_KIND_LABEL.amendment_unsure).toBe('修订评审待裁决')
    expect(STOP_KIND_LABEL.amendment_apply_failed).toBe('修订生效失败')
    expect(STOP_KIND_LABEL.intent_anchor_coarse).toBe('意图锚过粗待确认')
    expect(STOP_KIND_LABEL.challenge_replan).toBe('挑战触发重规划')
    expect(STOP_KIND_LABEL.challenge_budget_exhausted).toBe('挑战修订预算耗尽')
    expect(STOP_KIND_LABEL.challenge_project_chain_limit).toBe('项目挑战链超限')
  })

  it('评审链其余停车分型四项镜像（relay/fail_class/range_gap/prototype）', () => {
    for (const [k, label] of [
      ['relay_exhausted', '自继续耗尽'],
      ['fail_class_freeze', '失败类别冻结'],
      ['range_gap', '范围缺口'],
      ['prototype_gate_streak', '原型闸连续失败'],
    ] as const) {
      expect(stopKindLabel(k), k).toBe(label)
    }
  })

  it('技术总监穷尽停车有专属标签（流程恢复：总监链终态=停车转人工）', () => {
    expect(STOP_KIND_LABEL.director_exhausted).toBe('技术总监穷尽')
  })

  it('await_replan 建议处置有专属文案', () => {
    expect(SUGGESTED_ACTION_LABEL.await_replan).toBe('等待重规划落地')
    expect(suggestedActionLabel('await_replan')).toBe('等待重规划落地')
    // 未知值仍落兜底
    expect(suggestedActionLabel('nonexistent')).toBe('人工核查后裁决')
  })

  it('挑战系统建单 origin（challenge_amendment / ripple_reconcile）不亮外部徽标', () => {
    expect(isInternalOrigin('challenge_amendment')).toBe(true)
    expect(isInternalOrigin('ripple_reconcile')).toBe(true)
  })
})

// BUG-C（2026-12-17 首单四缺陷）：requirement-dev 项目主徽标跟随 phase。
// 项目 status 粗粒度（步骤 2 全程 pending_confirm），起草期间不再整段显示
// 「待确认」，只有真到方案确认人工闸（phase=pending_confirm）才亮黄。
describe('reqDevStatusBadge（requirement-dev 主徽标跟随 phase）', () => {
  const reqdev = (over: Record<string, unknown>) => ({
    project_type: 'requirement-dev',
    status: 'pending_confirm',
    phase: '',
    ...over,
  })

  it('步骤 2 起草中显示「方案设计中」（蓝），不再冒充「待确认」', () => {
    expect(reqDevStatusBadge(reqdev({ phase: 'drafting' }))).toEqual({
      label: '方案设计中',
      cls: 'badge-info',
    })
  })

  it('phase=pending_confirm（人工确认闸在等）→「待确认」（黄）', () => {
    expect(reqDevStatusBadge(reqdev({ phase: 'pending_confirm' }))).toEqual({
      label: '待确认',
      cls: 'badge-warning',
    })
  })

  it('瞬时环节 identifying / acceptance_designing 各有专属徽标', () => {
    expect(reqDevStatusBadge(reqdev({ phase: 'identifying' }))).toEqual({
      label: '需求识别中',
      cls: 'badge-info',
    })
    expect(reqDevStatusBadge(reqdev({ phase: 'acceptance_designing' }))).toEqual({
      label: '验收设计中',
      cls: 'badge-info',
    })
  })

  it('步骤 4-8 执行推进段统一「推进中」（蓝）', () => {
    for (const phase of ['planning', 'implementing', 'packaging', 'integrating', 'delivering']) {
      expect(reqDevStatusBadge(reqdev({ phase })), phase).toEqual({
        label: '推进中',
        cls: 'badge-info',
      })
    }
  })

  it('phase=completed →「已完成」（绿）', () => {
    expect(reqDevStatusBadge(reqdev({ phase: 'completed', status: 'completed' }))).toEqual({
      label: '已完成',
      cls: 'badge-success',
    })
  })

  it('已归档旁路 → undefined（调用方回落「已归档」，不按 phase 演出进行中假象）', () => {
    expect(
      reqDevStatusBadge(reqdev({ phase: 'implementing', status: 'archived' })),
    ).toBeUndefined()
  })

  it('非 requirement-dev / 无 phase / 未知 phase → undefined（回落现行 statusBadge）', () => {
    // 默认类型项目不受影响
    expect(reqDevStatusBadge({ project_type: 'default', status: 'active', phase: '' })).toBeUndefined()
    // project_type 缺席（旧数据投影）
    expect(reqDevStatusBadge({ status: 'active' })).toBeUndefined()
    // v34 之前存量 requirement-dev 项目无 phase
    expect(reqDevStatusBadge(reqdev({ phase: '' }))).toBeUndefined()
    expect(reqDevStatusBadge(reqdev({ phase: null }))).toBeUndefined()
    // 后端新增未知 phase → 原文兜底由调用方处理
    expect(reqDevStatusBadge(reqdev({ phase: 'future_phase' }))).toBeUndefined()
  })
})
