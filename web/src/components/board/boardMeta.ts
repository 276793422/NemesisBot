// 看板领域常量（W2 P3）：IssueListView / IssueDetailModal / BoardKanban 共享。
// 后端仍是唯一真相源——状态机镜像 crates/nemesis-board/src/state_machine.rs，
// 徽标/标签镜像 crates/nemesis-board/src/models.rs（IssueStatus/Priority）。

export const STATUSES = [
  { key: 'backlog', label: 'Backlog' },
  { key: 'todo', label: 'Todo' },
  { key: 'in_progress', label: '进行中' },
  { key: 'in_review', label: '评审中' },
  { key: 'done', label: '已完成' },
  { key: 'blocked', label: '受阻' },
  { key: 'cancelled', label: '已取消' },
] as const

export const STATUS_LABEL: Record<string, string> = Object.fromEntries(
  STATUSES.map((s) => [s.key, s.label]),
)

export const STATUS_BADGE: Record<string, string> = {
  backlog: 'badge-neutral',
  todo: 'badge-info',
  in_progress: 'badge-info',
  in_review: 'badge-warning',
  done: 'badge-success',
  blocked: 'badge-error',
  cancelled: 'badge-neutral',
}

// DAG 全景图节点配色（2026-10-15 需求③）：badge 语义的图形化投影——
// 色相沿用 STATUS_BADGE 同族 CSS 变量（双主题自动适配），同色相内用
// 空心/实心与图标消歧（todo 空心 vs in_progress 实心；backlog 灰空心
// vs cancelled 灰+✕）。图标冗余兼顾色觉障碍（compact 模式色是唯一编码，
// 图标必须保留）。
export interface StatusNodeStyle {
  fill: string
  fillOpacity: number
  stroke: string
  strokeWidth: number
  /** 节点内图标（色觉冗余编码）。 */
  icon: string
}

export const STATUS_NODE: Record<string, StatusNodeStyle> = {
  backlog: { fill: 'var(--surface)', fillOpacity: 0.45, stroke: 'var(--text-muted)', strokeWidth: 1, icon: '' },
  todo: { fill: 'var(--info)', fillOpacity: 0.12, stroke: 'var(--info)', strokeWidth: 1.2, icon: '' },
  in_progress: { fill: 'var(--info)', fillOpacity: 0.4, stroke: 'var(--info)', strokeWidth: 2.2, icon: '▶' },
  in_review: { fill: 'var(--warning)', fillOpacity: 0.32, stroke: 'var(--warning)', strokeWidth: 1.8, icon: '👁' },
  done: { fill: 'var(--success)', fillOpacity: 0.35, stroke: 'var(--success)', strokeWidth: 1.8, icon: '✓' },
  blocked: { fill: 'var(--error)', fillOpacity: 0.35, stroke: 'var(--error)', strokeWidth: 2.2, icon: '⛔' },
  cancelled: { fill: 'var(--surface)', fillOpacity: 0.6, stroke: 'var(--text-muted)', strokeWidth: 1, icon: '✕' },
}

/** 未知状态兜底（后端新增状态先于前端发布时不炸渲染）。 */
export const STATUS_NODE_FALLBACK: StatusNodeStyle = {
  fill: 'var(--surface)',
  fillOpacity: 0.5,
  stroke: 'var(--text-muted)',
  strokeWidth: 1,
  icon: '?',
}

export function statusNodeStyle(s: string): StatusNodeStyle {
  return STATUS_NODE[s] || STATUS_NODE_FALLBACK
}

export const PRIORITY_LABEL: Record<number, string> = {
  0: '低',
  1: '中',
  2: '高',
  3: '紧急',
}

export const PRIORITY_BADGE: Record<number, string> = {
  0: 'badge-neutral',
  1: 'badge-info',
  2: 'badge-warning',
  3: 'badge-error',
}

// ---- 执行团队档（看板执行团队双档）----
// 只有两档（用户拍板）：本地（默认）/ 集群。label 徽标两表供看板卡/
// 详情页共用；receiver 形态随档切换（集群 = 节点，本地 = self/expert:slug）。

/** 执行团队档 → 人话标签。 */
export const EXECUTION_LABEL: Record<'local' | 'cluster', string> = {
  local: '本地执行',
  cluster: '集群执行',
}

/** 执行团队档 → 徽标样式（本地 neutral / 集群 info）。 */
export const EXECUTION_BADGE: Record<'local' | 'cluster', string> = {
  local: 'badge-neutral',
  cluster: 'badge-info',
}

/** 改档状态窗口（用户拍板决议 #2）：只有待办类（backlog/todo）可改档；
 *  in_progress/in_review 在途必拦，done/cancelled 终态不可改。 */
export function executionEditable(status: string): boolean {
  return status === 'backlog' || status === 'todo'
}

// 镜像 state_machine::can_transition（终态无出边；自转移不允许）。
export const TRANSITIONS: Record<string, string[]> = {
  backlog: ['todo', 'in_progress', 'done', 'blocked', 'cancelled'],
  todo: ['in_progress', 'done', 'blocked', 'cancelled'],
  in_progress: ['in_review', 'done', 'blocked', 'cancelled'],
  in_review: ['in_progress', 'done', 'blocked', 'cancelled'],
  blocked: ['todo', 'in_progress', 'cancelled'],
  done: [],
  cancelled: [],
}

export function statusLabel(s: string): string {
  return STATUS_LABEL[s] || s
}

/** P1 外循环（2026-10-25）：内置来源族（不显示外部来源徽标）；集外类型
 *  = flow 模板声明 origin_type 的外部 connector 来源，看板卡片亮 🔗 徽标。
 *  值域锚点 = 后端 origin_type **生产写入面**（BUG-20261126-134 复核）：
 *  plan.rs Swarm 拆解写 "planner"、autopilot 建单写 "autopilot"、项目建单
 *  写 "project"、flow_engine 写模板声明值（外部，亮徽标即设计意图）、其余
 *  建单路径 origin=None（徽标条件本就含 origin 存在性）。旧注释「与后端
 *  回写订阅面同口径」是误导性声明——后端订阅过滤无宿主端清单（模板精确
 *  匹配 origin_type 字符串），与本集合要对齐的「写入面值域」是两回事；
 *  planner/project 因此缺席导致内置单误亮外部徽标。cron/channel/cli/board/
 *  manual 为预留值（当前后端无写入点，保留防未来写入被误标）。 */
const INTERNAL_ORIGINS = new Set([
  'autopilot',
  'planner',
  'project',
  'cron',
  'channel',
  'cli',
  'board',
  'manual',
  // 挑战回路系统建单（challenge.rs AMENDMENT_ORIGIN_TYPE /
  // RIPPLE_ORIGIN_TYPE）：修订单与涟漪对账单是系统内部单据，不亮外部
  // 🔗 徽标（challenge_amendment 另驱动派发闸挂起识别，此处仅管徽标）。
  'challenge_amendment',
  'ripple_reconcile',
  // requirement-dev 流程系统建单（隐藏起草单 / 集成验证单 / 失败修复单）。
  'req_draft',
  'req_verify',
  'req_fix',
])

export function isInternalOrigin(t: string): boolean {
  return INTERNAL_ORIGINS.has(t)
}

/** 压测⑥（2026-09-30 三设备）语义消歧：in_progress =「已派发至 worker」，
 *  worker 内部串行队列排队中的单子同样显示 in_progress（非 CPU 执行中）——
 *  徽标悬浮提示说明真实语义，空串 = 无提示。 */
export function statusTitle(s: string): string {
  return s === 'in_progress' ? '已派发至 worker；worker 串行队列排队中的任务同样显示此状态（非立即执行）' : ''
}

export function fmtTime(sec: number | null | undefined): string {
  if (!sec) return '—'
  try {
    return new Date(sec * 1000).toLocaleString()
  } catch {
    return '—'
  }
}

export interface IssueRow {
  id: number
  number: string
  title: string
  description: string
  status: string
  priority: number
  assignee: string | null
  assignee_id: string | null
  creator: { kind: string; id: string }
  project_id: number | null
  due_date: number | null
  position: number
  acceptance_criteria: string | null
  /** origin_type/origin_id + origin_meta（编排器留痕元数据，如 requirement-dev
   *  步骤单 origin_meta.step_no='2'；issue.list 走 Issue 全量序列化自带）。 */
  origin: {
    origin_type: string
    origin_id: string
    origin_meta?: Record<string, unknown>
  } | null
  created_at: number
  updated_at: number
  /** 执行团队档（看板执行团队双档）：'local' | 'cluster' | null。
   *  null = 单据未表态 → 继承项目档（项目也默认 local）；解析优先级
   *  显式 > 项目档 > 默认本地（后端 ExecutionTier::resolve 单点）。 */
  execution?: 'local' | 'cluster' | null
  /** 生效档投影（issue_to_view 附带）+ 来源注记：徽标/接收者列表随档
   *  切换的数据源；旧后端无此键（可选，缺席不渲染徽标）。 */
  effective_execution?: 'local' | 'cluster'
  execution_source?: string
  /** C2（goal P1）：环节（待派发/执行中/待重派/验收中/已停车/已完成…）——
   *  后端 issue.list 附带（issue_stage 单一真相源推导）。 */
  stage?: string
  /** A2b（看板项目档案 goal P1）：取消单清理后的永久收起标记——
   *  issue.list 恒排除 hidden 单，此字段只在详情/CLI 全量面可见。 */
  hidden?: boolean
  /** 拆解运行期可观测（2026-10-11 Part 1）：planner 在途投影——
   *  issue.list 行附 {elapsed_secs, attempt, phase}（phase：
   *  planning=planner 运行中 / dispatching=auto_confirm 发车派发中），
   *  不在途无此键。旧后端无 phase 时视为 planning。 */
  planning?: { elapsed_secs: number; attempt: number; phase?: 'planning' | 'dispatching' }
  /** 依赖上游投影（2026-10-15）：每上游 {id, number, status}——列表行
   *  「🔒 等 NB-x」徽标 + DAG 全景图边数据源。旧后端无此键（可选）。 */
  depends_on?: Array<{ id: number; number: string; status: string }>
  /** 父单 id（拆解关系）：DAG 分层下界（子 ≥ 父层+1，根需求独占首行）+
   *  拆解边渲染。issue.list 走 Issue 全量序列化自带，无需后端投影。 */
  parent_issue_id?: number | null
  comments?: any[]
  activity?: any[]
  subscribers?: any[]
  /** 决策可见性投影（2026-10-15 批，issue.list 附带）：
   *  needs_user = 停车强信号（活档案 + in_review/in_progress 状态闸）——
   *  「✋ 待你决策」徽标与详情页决策面板数据源；
   *  plan_ready = 拆解完成等确认发车（PLAN_CACHE 快照）——「📋 计划待确认」；
   *  attention = 执行档案停滞弱信号（in_progress + 停摆哨兵评论）——只提示。 */
  needs_user?: {
    stop_kind: string
    stop_kind_label: string
    suggested_action: string
    hint: string
    stopped_at: string | null
    /** 触点臂扩展（requirement-dev 等人裁决）：stop_kind=touchpoint 时
     *  附带——详情面板「去工作台裁决」按钮与列表徽标直达工作台的数据源。 */
    touchpoint_id?: number
    touchpoint_kind?: string
  } | null
  plan_ready?: { plan_id: string; subs_count: number; created_age_secs: number } | null
  attention?: boolean
  /** 等人缺口（mixed 悬挂语义层，issue.list 附带）：黄字 in_review 且
   *  子树含终局缺口（cancelled 在场、非全 done）=「⛔ 等人」徽标数据源
   *  ——与普通「评审中」区分（缺口挂起形态；纯在途子树 sync 不推
   *  in_review，黄字必然伴随 cancelled）。 */
  waiting_gap?: boolean
  /** 活跃裁决触点（issue.list 附带，批量投影不 N+1）：pending 人工卡
   *  {id, kind, deadline_ms, veto_rounds}——「待你裁决」醒目高亮的
   *  数据源（kind=plan_confirm/delivery_accept/spec/prototype/criteria
   *  全是人工裁决卡）；旧后端无此键（可选，缺席不渲染）。 */
  touchpoint?: { id: number; kind: string; deadline_ms: number; veto_rounds: number } | null
}

// ---- 活跃裁决触点（pending 人工卡）标签映射：requirement-dev 列表页
// 「🔔 待你裁决」徽标文案。五种 TouchpointKind 全是人工裁决卡。 ----
export const TOUCHPOINT_LABEL: Record<string, string> = {
  plan_confirm: '方案待你确认',
  delivery_accept: '交付待你验收',
  spec: '规格待你裁决',
  prototype: '原型待你裁决',
  criteria: '标准待你裁决',
}

/** 单行触点标签（未知 kind 兜底「待你裁决」）。 */
export function touchpointLabel(kind: string | undefined | null): string {
  if (!kind) return '待你裁决'
  return TOUCHPOINT_LABEL[kind] ?? '待你裁决'
}

// ---- 决策可见性 helper（镜像 crates/nemesis-board/src/handoff.rs
// stop_kind_label 兜底；正常路径后端已投影 label，此处只补旧后端缺字段）----

/** 停车类型 → 人话标签（与后端 stop_kind_label 同表；未知兜底「停车待处理」）。 */
export const STOP_KIND_LABEL: Record<string, string> = {
  unsure_streak: '连续不确定',
  fail_streak: '连续失败熔断',
  budget: '预算耗尽',
  retry_exhausted: '重试耗尽',
  worker_loop: 'worker 循环异常',
  capability_fail: '能力不足',
  infra: '基础设施故障',
  defect_gate: '缺陷闸拦截',
  parent_unresolved: '父单收口未决',
  project_unresolved: '项目收口未决',
  no_match: '无匹配节点',
  plan_exhausted: '拆解重试耗尽',
  llm_unavailable: 'LLM 不可用',
  // BUG-20261029-170 回填（与后端 stop_kind_label 同步——EscalateHuman
  // verdict 分型与必需检查契约闸的生产值，此前落兜底语义丢失）。
  unsure: '单轮评审不确定',
  redispatch_budget: '重派预算耗尽',
  required_checks: '必需检查未满足',
  // 挑战回路（与后端 handoff.rs stop_kind_label 同步——挑战受理挂起 /
  // 修订评审待裁决 / 修订生效失败 / 意图锚过粗保守拒 / 终局三分流）。
  challenge_accepted: '挑战受理待修订',
  amendment_unsure: '修订评审待裁决',
  amendment_apply_failed: '修订生效失败',
  intent_anchor_coarse: '意图锚过粗待确认',
  challenge_replan: '挑战触发重规划',
  challenge_budget_exhausted: '挑战修订预算耗尽',
  challenge_project_chain_limit: '项目挑战链超限',
  // 评审链其余停车分型（接力自继续 / 失败类别冻结 / 父单范围缺口 /
  // 原型闸熔断——后端同表既有值，前端补齐镜像防落兜底）。
  relay_exhausted: '自继续耗尽',
  fail_class_freeze: '失败类别冻结',
  range_gap: '范围缺口',
  prototype_gate_streak: '原型闸连续失败',
  // 技术总监链终态（流程恢复：内外全穷尽仍无法收口 → 停车转人工）。
  director_exhausted: '技术总监穷尽',
  // 人工触点活卡（needs_user_projection 触点臂，后端 plan.rs——标签正常
  // 路径后端已按 kind 投影，此处只补旧后端缺字段时的兜底镜像）。
  touchpoint: '人工裁决卡待处理',
}

export function stopKindLabel(stopKind: string | undefined | null): string {
  return (stopKind && STOP_KIND_LABEL[stopKind]) || '停车待处理'
}

/** suggested_action → 人话（决策面板按钮组预设依据）。 */
export const SUGGESTED_ACTION_LABEL: Record<string, string> = {
  manual_check: '人工核查后裁决',
  retry: '重试/复评',
  redispatch: '重新派发',
  // 挑战回路终局 replan 臂停车（amendment.rs）：重规划已异步触发，
  // 无人值守等新计划落地；人工接管走 issue.dispatch。
  await_replan: '等待重规划落地',
  // 触点臂（needs_user stop_kind=touchpoint）：裁决入口在工作台确认卡。
  open_workbench: '去工作台裁决',
}

export function suggestedActionLabel(a: string | undefined | null): string {
  return (a && SUGGESTED_ACTION_LABEL[a]) || '人工核查后裁决'
}

/** needs_user 行内徽标文案：「✋ 待你决策」+ 停车类型（title 悬浮用）。 */
export function needsUserBadge(nu: IssueRow['needs_user']): { text: string; title: string } {
  const label = nu?.stop_kind_label || stopKindLabel(nu?.stop_kind)
  return {
    text: '✋ 待你决策',
    title: `停车待裁决：${label}${nu?.hint ? ' — ' + nu.hint : ''}`,
  }
}

// ---------------------------------------------------------------------------
// 人工触点（看板人工触点体系 P1-P4；镜像 crates/nemesis-board/src/models.rs
// TouchpointKind/TouchpointStatus serde 序列化 + touchpoint.rs
// default_action_for）。列表归看板（轻卡/过滤片），页面归工作台
// （WorkbenchView /workbench/:kind/:id——后端 workbench.get/respond）。
// ---------------------------------------------------------------------------

/** 触点承载行（board.touchpoint.list 行形态：touchpoint 全量 serde + 承载单投影）。 */
export interface TouchpointRow {
  touchpoint: {
    id: number
    issue_id: number
    project_id: number | null
    kind: 'spec' | 'prototype' | string
    status:
      | 'pending'
      | 'confirmed'
      | 'timeout_defaulted'
      | 'vetoed_local'
      | 'vetoed_spec'
      | 'cancelled'
      | 'parked_sync'
      | string
    deadline_ms: number
    payload: string
    human_input: string | null
    veto_rounds: number
  }
  issue_number: string
  issue_title: string
  issue_status: string
  overdue: boolean
}

/** kind → 人话徽标（与后端 kind_label 同表）。 */
export const TOUCHPOINT_KIND_LABEL: Record<string, string> = {
  spec: '🎯 规格确认',
  prototype: '🧪 原型评审',
  criteria: '📏 标准确认',
  plan_confirm: '📋 方案确认',
  // BUG-20261220-009：requirement-dev 批 3 双层验收强人工闸（registry 同款
  // 🛡️ 人工验收）；缺席时落「🎯 触点」通用兜底，工作台头徽标与里程碑
  // 悬浮题都失名。
  delivery_accept: '🛡️ 人工验收',
}

/** requirement-dev 项目编排步骤（拍板八步表）→ 人话标签（镜像
 *  ProjectPhase::display_zh）。identifying/acceptance_designing 是被此前
 *  实现折掉的拍板环节（步骤 1/3），同样必须可见。 */
export const PROJECT_PHASE_LABEL: Record<string, string> = {
  identifying: '步骤 1/8 需求识别',
  drafting: '步骤 2/8 方案设计+方案确认（起草中）',
  pending_confirm: '步骤 2/8 方案设计+方案确认（待确认）',
  acceptance_designing: '步骤 3/8 验收设计',
  planning: '步骤 4/8 规格冻结',
  implementing: '步骤 5/8 迭代实现',
  packaging: '步骤 6/8 验证构建',
  integrating: '步骤 7/8 集成验证',
  delivering: '步骤 8/8 验收交付+报告回写',
  completed: '八步已完成',
}

export function projectPhaseLabel(phase: string | undefined | null): string {
  if (!phase) return ''
  return PROJECT_PHASE_LABEL[phase] || phase
}

// ---- BUG-C（2026-12-17 首单四缺陷）：requirement-dev 主状态徽标跟随 phase ----
// 项目 status 是粗粒度（步骤 2 全程 pending_confirm），细粒度演出靠 phase。
// requirement-dev 项目（phase 非空且非归档）主徽标按 phase 推导：
// 起草中不再整段显示「待确认」，只有真到方案确认人工闸（pending_confirm）
// 才亮「待确认」。返回 undefined = 非 requirement-dev / 无 phase / 已归档 /
// 未知 phase，由调用方回落现行 statusBadge。旁路终态（已归档 / 已完成）主
// 徽标如实反映终态，不按 phase 演出进行中假象——人工收口（BUG-20261220-009：
// project.update status=completed 合法转移，phase 停在半途）此前落 default
// 臂假亮「推进中」；未走环节的如实标注由步骤条「人工收口跳过」承担。
export interface ReqDevStatusBadgeInput {
  project_type?: string
  phase?: string | null
  status: string
}

export function reqDevStatusBadge(
  p: ReqDevStatusBadgeInput,
): { label: string; cls: string } | undefined {
  if (p.project_type !== 'requirement-dev') return undefined
  const phase = p.phase || ''
  if (!phase) return undefined
  // 旁路终态：已归档/已完成主徽标如实反映，不按 phase 演出进行中假象
  // （人工收口态 status=completed + phase 半途是合法转移，步骤条标「人工
  // 收口跳过」，徽标不能再亮「推进中」）。
  if (p.status === 'archived') return undefined
  if (p.status === 'completed') return { label: '已完成', cls: 'badge-success' }
  switch (phase) {
    case 'identifying': return { label: '需求识别中', cls: 'badge-info' }
    case 'drafting': return { label: '方案设计中', cls: 'badge-info' }
    case 'pending_confirm': return { label: '待确认', cls: 'badge-warning' }
    case 'acceptance_designing': return { label: '验收设计中', cls: 'badge-info' }
    default:
      // planning~delivering（步骤 4-8 执行推进段）统一「推进中」。
      if (phase in PROJECT_PHASE_LABEL) return { label: '推进中', cls: 'badge-info' }
      return undefined
  }
}

// ---- 拍板八步步骤条元数据（requirement-dev 专属；名称逐字对齐拍板表，
//  后端单一真相源 = crates/nemesis-board/src/project_steps.rs REQDEV_STEPS）----
export interface ReqDevStepMeta {
  no: number
  name: string
  /** 瞬时环节（进入即完成，无在途停留形态）。 */
  instant?: boolean
  /** 人工确认闸（步骤 2 方案确认 / 步骤 8 验收交付——永不超时的强人工闸）。 */
  manualGate?: boolean
  /** 循环环节（步骤 5 迭代实现：失败/打回派生修复单循环）。 */
  loop?: boolean
}

export const REQDEV_STEPS: ReqDevStepMeta[] = [
  { no: 1, name: '需求识别', instant: true },
  { no: 2, name: '方案设计+方案确认', manualGate: true },
  { no: 3, name: '验收设计', instant: true },
  { no: 4, name: '规格冻结' },
  { no: 5, name: '迭代实现', loop: true },
  { no: 6, name: '验证构建' },
  { no: 7, name: '集成验证' },
  { no: 8, name: '验收交付+报告回写', manualGate: true },
]

// ---- 四段式分组（2026-12-14 批 3 用户拍板：立项/实现/验证/交付）----
// 段内串行、段间串行，整条链无一并行——紧凑步骤条按段分组呈现依赖。
export const REQDEV_SEGMENTS: Array<{ label: string; nos: number[] }> = [
  { label: '立项', nos: [1, 2, 3, 4] },
  { label: '实现', nos: [5] },
  { label: '验证', nos: [6, 7] },
  { label: '交付', nos: [8] },
]

export type ReqDevStepState = 'passed' | 'current' | 'pending' | 'skipped'

/** 四段分组投影：把 reqDevStepRows 的扁平行按段重新分组（顺序保持 1→8）。 */
export function reqDevSegments(
  rows: Array<ReqDevStepMeta & { state: ReqDevStepState }>,
): Array<{ label: string; steps: Array<ReqDevStepMeta & { state: ReqDevStepState }> }> {
  return REQDEV_SEGMENTS.map((seg) => ({
    label: seg.label,
    steps: seg.nos
      .map((no) => rows.find((r) => r.no === no))
      .filter((s): s is ReqDevStepMeta & { state: ReqDevStepState } => s != null),
  }))
}

/** phase → 当前步骤号（瞬时环节同样有编号；'' / completed / 未知 = null）。 */
export function reqDevStepOfPhase(phase: string | undefined | null): number | null {
  switch (phase) {
    case 'identifying':
      return 1
    case 'drafting':
    case 'pending_confirm':
      return 2
    case 'acceptance_designing':
      return 3
    case 'planning':
      return 4
    case 'implementing':
      return 5
    case 'packaging':
      return 6
    case 'integrating':
      return 7
    case 'delivering':
      return 8
    default:
      return null
  }
}

/**
 * 八步步骤条行投影（ProjectPanel 步骤条数据源）：
 * - passed：进入留痕已发生（简化模型：步骤号 < 当前步骤号，或项目已
 *   completed = 全部走完）；current：当前 phase 对应步骤；pending：未到。
 * - manualCut：人工中途收口（status=completed 但 phase 未到 completed）
 *   ——当前步骤之后的步骤如实标「人工收口跳过」，不假装走完。
 */
export function reqDevStepRows(
  phase: string | undefined | null,
  status: string | undefined | null,
): Array<ReqDevStepMeta & { state: 'passed' | 'current' | 'pending' | 'skipped' }> {
  const done = status === 'completed'
  const manualCut = done && phase !== 'completed'
  const cur = reqDevStepOfPhase(phase)
  return REQDEV_STEPS.map((s) => {
    let state: 'passed' | 'current' | 'pending' | 'skipped'
    if (done && !manualCut) state = 'passed'
    else if (cur != null && s.no < cur) state = 'passed'
    else if (cur != null && s.no === cur) state = 'current'
    else if (manualCut && cur != null && s.no > cur) state = 'skipped'
    else state = 'pending'
    return { ...s, state }
  })
}

export function touchpointKindLabel(kind: string): string {
  return TOUCHPOINT_KIND_LABEL[kind] || '🎯 触点'
}

/** 触点状态 → 人话（未知兜底原文——后端新增状态先于前端发布时不炸渲染）。 */
export const TOUCHPOINT_STATUS_LABEL: Record<string, string> = {
  pending: '待处理',
  confirmed: '已确认',
  timeout_defaulted: '已按默认继续',
  vetoed_local: '否决 · 返工中',
  vetoed_spec: '否决 · 待改规格',
  cancelled: '已取消',
  parked_sync: '挂起',
}

export function touchpointStatusLabel(s: string): string {
  return TOUCHPOINT_STATUS_LABEL[s] || s
}

/** 超时默认动作 → 人话（镜像 touchpoint.rs default_action_for 值域 +
 * criteria 载荷派生两值）。 */
export const TOUCHPOINT_DEFAULT_ACTION_LABEL: Record<string, string> = {
  proceed_with_draft: '按草案继续',
  proceed_current_version: '按当前版继续',
  proceed_with_gaps: '接受缺口继续',
  cut_expansions: '砍掉扩展重拆',
  await_human: '强人工闸（永不超时自动跳过）',
}

export function touchpointDefaultActionLabel(a: string): string {
  return TOUCHPOINT_DEFAULT_ACTION_LABEL[a] || a
}

/**
 * 截止倒计时（触点卡/工作台头部共用）：deadline_ms 相对 now 的剩余。
 * 返回 {text, urgent, overdue}：>1h 显「Xh Ym」，≤1h 显「Ym」并 urgent
 * （橙），过期显「已超时」。deadline_ms<=0 = 永不超时（无人值守直通卡
 * 等无倒计时形态），显示「—」。
 */
export function touchpointCountdown(
  deadlineMs: number,
  nowMs: number = Date.now(),
): { text: string; urgent: boolean; overdue: boolean } {
  if (!deadlineMs || deadlineMs <= 0) return { text: '—', urgent: false, overdue: false }
  const remain = deadlineMs - nowMs
  if (remain <= 0) return { text: '已超时', urgent: true, overdue: true }
  const mins = Math.floor(remain / 60000)
  if (mins < 60) return { text: `⏱${mins}m`, urgent: true, overdue: false }
  const h = Math.floor(mins / 60)
  const m = mins % 60
  return { text: `⏱${h}h${m ? m + 'm' : ''}`, urgent: false, overdue: false }
}

/**
 * 触点卡一句话摘要（卡面**限死**：徽标+标题+倒计时+摘要+父单号，绝不渲染
 * 规格正文）。prototype 有显式 summary 字段直接用；spec 从载荷元数据合成
 * （假设/验收条数——是计数不是内容，不泄正文）。
 */
export function touchpointCardSummary(row: TouchpointRow): string {
  let p: any = null
  try {
    p = JSON.parse(row.touchpoint.payload || '{}')
  } catch {
    return ''
  }
  if (row.touchpoint.kind === 'plan_confirm') {
    if (typeof p?.summary === 'string' && p.summary.trim()) return p.summary.trim()
    const nac = Array.isArray(p?.acceptance_criteria) ? p.acceptance_criteria.length : 0
    const round = Number(p?.round || 1)
    return `第 ${round} 轮方案 · 验收标准 ${nac} 条`
  }
  if (row.touchpoint.kind === 'delivery_accept') {
    // BUG-20261220-009：此前无臂落 spec 形兜底（读 assumptions/acceptance_checks
    // ——DeliveryAccept 载荷没有这两个键 → 恒空摘要）。恢复补挂告警优先展示，
    // 其次机器验收结论（对齐 plan_confirm/prototype 的 summary 先例），空载荷
    // 给恒定状态行。
    if (typeof p?.warning === 'string' && p.warning.trim()) return p.warning.trim()
    if (typeof p?.auto_review_note === 'string' && p.auto_review_note.trim())
      return p.auto_review_note.trim()
    return '自动验收通过 · 待人工终审'
  }
  if (row.touchpoint.kind === 'prototype') {
    return typeof p?.summary === 'string' && p.summary ? p.summary : ''
  }
  if (row.touchpoint.kind === 'criteria') {
    // 缺口/扩展条数合成（计数不是内容，不泄正文；对齐 spec 面先例）。
    const ng = Array.isArray(p?.gaps) ? p.gaps.length : null
    const ne = Array.isArray(p?.expansions) ? p.expansions.length : null
    if (ng == null && ne == null) return ''
    const parts: string[] = []
    if (ng != null && ng > 0) parts.push(`缺口 ${ng} 条`)
    if (ne != null && ne > 0) parts.push(`扩展 ${ne} 条`)
    return parts.join(' · ') || '无缺口无扩展'
  }
  const na = Array.isArray(p?.assumptions) ? p.assumptions.length : null
  const nc = Array.isArray(p?.acceptance_checks) ? p.acceptance_checks.length : null
  if (na == null && nc == null) return ''
  const parts: string[] = []
  if (na != null) parts.push(`假设 ${na} 条`)
  if (nc != null) parts.push(`验收 ${nc} 条`)
  return parts.join(' · ')
}

/** 触点卡/工作台统一跳转路径（route param kind 与后端 kind_of strip_prefix 对齐）。 */
export function workbenchPath(row: TouchpointRow): string {
  return `/workbench/touchpoint-${row.touchpoint.kind}/${row.touchpoint.id}`
}

/** 里程碑状态点（ProjectPanel 纯投影：latest 触点状态 → 状态点语义）。 */
export function milestoneDot(status: string): { glyph: string; label: string; cls: string } {
  switch (status) {
    case 'pending':
      return { glyph: '●', label: '进行中', cls: 'ms-active' }
    case 'confirmed':
      return { glyph: '✓', label: '通过', cls: 'ms-pass' }
    case 'timeout_defaulted':
      return { glyph: '↷', label: '超时默认', cls: 'ms-timeout' }
    case 'vetoed_local':
    case 'vetoed_spec':
      return { glyph: '✗', label: '否决返工中', cls: 'ms-veto' }
    case 'parked_sync':
      return { glyph: '⏸', label: '挂起', cls: 'ms-parked' }
    case 'cancelled':
      return { glyph: '✕', label: '已取消', cls: 'ms-cancelled' }
    default:
      return { glyph: '○', label: status || '未知', cls: 'ms-unknown' }
  }
}
