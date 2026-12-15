<script setup lang="ts">
import { ref, computed, onMounted } from 'vue'
import { useRouter } from 'vue-router'
import { useWSAPI } from '../composables/useWSAPI'
import { useToast } from '../composables/useToast'
import { useBoardChanged } from '../composables/useBoardChanged'
import { usePlanning, fmtElapsed, ABNORMAL_SECS } from '../composables/usePlanning'
import IssueDetailModal from '../components/board/IssueDetailModal.vue'
import {
  PRIORITY_BADGE,
  PRIORITY_LABEL,
  STATUS_BADGE,
  STATUSES,
  fmtTime,
  needsUserBadge,
  statusLabel,
  statusTitle,
  touchpointLabel,
  type IssueRow,
} from '../components/board/boardMeta'

// 托管 Agent 看板 · 列表页（W2 P1 列表 + P3 改造）：issue 列表 + 过滤 + 创建。
// 详情弹窗抽为共享组件 IssueDetailModal（看板/列表共用；评论线程/@提及/
// 附件在里面）。数据源：board.* WSAPI（crates/nemesis-web/src/handlers/board.rs）。
// 后端状态机仍是唯一真相源，非法转移会被拒绝并回灌错误。

const { request } = useWSAPI()
const toast = useToast()
const router = useRouter()

/** 触点徽标直达工作台（与看板卡 workbenchPath 同款入口语义；route param
 *  形态 /workbench/touchpoint-{kind}/{id}）。行点击仍开详情弹窗。 */
function gotoWorkbench(tp: { kind: string; id: number }) {
  router.push(`/workbench/touchpoint-${tp.kind}/${tp.id}`)
}

// --- 状态 ---
const loading = ref(true)
const issues = ref<IssueRow[]>([])
const total = ref(0)
const stats = ref<Record<string, number>>({})
const projects = ref<any[]>([])

// 过滤条件
const filterStatus = ref('')
const filterQuery = ref('')
const filterProject = ref<number | ''>('')
const filterPriority = ref<number | ''>('')
// worker 指派过滤（assignee_type=worker + assignee_id；manager_self 走 'local'）。
const filterAssignee = ref('')

// A2/A2b（看板项目档案 goal P1）：已取消单默认排除（后端 issue.list 默认
// 语义），勾选「已取消」显式放行；放行后可一键清理（打 hidden 永久收起，
// 无放行口）。归档项目子单同为默认排除，本页不设放行口（管理走 CLI/详情）。
const showCancelled = ref(false)
const cancelledRows = computed(() => issues.value.filter((i) => i.status === 'cancelled'))

// 集群 worker 节点（创建表单指派下拉数据源；集群不可用时空列表 → 回退手输）。
interface ClusterNode {
  id: string
  name: string
  role: string
  online: boolean
}
const workerNodes = ref<ClusterNode[]>([])

// 拆解在途徽标（§1.2A，2026-10-11 Part 1 配套前端）：状态列「Backlog」被
// 「🧩 拆解中 m:ss」替换（在途期间用户最关心的信号）。live 条目（usePlanning
// 单例，SSE + 投影回填）优先自计时；静态行 planning 投影兜底（无心跳，分钟
// 粒度）。终态（done/cancelled）恒显示原状态徽章——在途标记不遮真实结局。
const { list: planningList, elapsed, reconcile } = usePlanning()
const planningById = computed(() => new Map(planningList.value.map((e) => [e.issueId, e])))

function planningSecs(issue: IssueRow): number {
  if (planningById.value.has(issue.id)) return elapsed(issue.id)
  return Number(issue.planning?.elapsed_secs ?? 0)
}

function planningAttempt(issue: IssueRow): number {
  const live = planningById.value.get(issue.id)
  if (live) return live.attempt
  return Number(issue.planning?.attempt ?? 1) || 1
}

function planningBadge(issue: IssueRow): string {
  if (issue.status === 'done' || issue.status === 'cancelled') return ''
  const secs = planningSecs(issue)
  if (!issue.planning && !planningById.value.has(issue.id)) return ''
  return fmtElapsed(secs)
}

function planningAbnormal(issue: IssueRow): boolean {
  return planningSecs(issue) > ABNORMAL_SECS
}

/** dispatching = 拆解完成、auto_confirm 发车派发在途（子单已可见），非异常。 */
function planningDispatching(issue: IssueRow): boolean {
  const live = planningById.value.get(issue.id)
  if (live) return live.phase === 'dispatching'
  return issue.planning?.phase === 'dispatching'
}

// 需求①（2026-10-15）：未完成上游依赖徽标——「🔒 等 NB-x」。done 上游不显示
// （已满足）；已取消上游单独示警（永远无法完成 = 本单死等，级联阻塞的正常
// 情况下本单也已 Blocked、列表默认不可见，能看到即异常残留）。
function pendingDeps(issue: IssueRow): Array<{ id: number; number: string; status: string }> {
  return (issue.depends_on ?? []).filter((d) => d.status !== 'done')
}

// 委托链可见性（2026-12-15）：编排器把当前环节交给子 agent（如 2/8 委托
// 方案起草单）只落 parent_issue_id，不落 depends_on——列表页此前零展示，
// 「2/8 交出去 → 子单返回 → 评审」链条不可读。前端按全集自算两向徽标：
// 行有父单 → 「↳ 承 NB-x」；行有在途子单 → 「↱ NB-x 状态」（终局子单不
// 占行）。数据零后端改动（issue.list 全量序列化自带 parent_issue_id）。
const issueById = computed(() => new Map(issues.value.map((i) => [i.id, i])))
const childrenOf = computed(() => {
  const m = new Map<number, IssueRow[]>()
  for (const i of issues.value) {
    const pid = i.parent_issue_id
    if (pid == null) continue
    const arr = m.get(pid)
    if (arr) arr.push(i)
    else m.set(pid, [i])
  }
  return m
})

/** 委托方（父单）。父不在视图内（已归档/跨项目）= null 不显徽标。 */
function parentOf(issue: IssueRow): IssueRow | null {
  const pid = issue.parent_issue_id
  return pid != null ? (issueById.value.get(pid) ?? null) : null
}

/** 在途委托子单（done/cancelled = 委托已成历史，不占行）。 */
function delegatedChildren(issue: IssueRow): IssueRow[] {
  return (childrenOf.value.get(issue.id) ?? []).filter(
    (c) => c.status !== 'done' && c.status !== 'cancelled',
  )
}

/** 子单徽标溢出上限：伞单下挂 8 步全画是噪音，前 2 个 + 溢出计数。 */
const DELEGATE_CHILD_CAP = 2

/** 一触点一信号不变量（与看板 BoardKanban tpIssueIds 同款）：pending 触点
 *  是等人单的最强唯一信号——needs_user 投影的触点臂（stop_kind=touchpoint）
 *  与 🔔 徽标同源，此时 ✋ 徽标与行 is-decision 高亮让位，防同单双黄徽标
 *  （用户实录：NB-23 列表页 🔔+✋ 同屏两牌）。 */
function isTouchpointArm(issue: IssueRow): boolean {
  return !!issue.touchpoint && issue.needs_user?.stop_kind === 'touchpoint'
}

// 决策可见性（2026-10-15 批）：「✋ 待决策」快速过滤（客户端过滤，数据源
// 是 issue.list 已附带的 needs_user 投影，零额外请求）。过滤开着时叠 amber
// 行底色，一眼圈出等裁决的单。
const filterDecision = ref(false)
const decisionCount = computed(() => issues.value.filter((i) => !!i.needs_user).length)
const visibleIssues = computed(() =>
  filterDecision.value ? issues.value.filter((i) => !!i.needs_user) : issues.value,
)

async function loadWorkerNodes() {
  try {
    const r = await request('cluster', 'nodes.list', {})
    workerNodes.value = (r?.nodes || []).filter((n: any) => n.role === 'worker')
  } catch {
    workerNodes.value = [] // 集群未启用/未注入 → 手动输入回退
  }
}

function workerLabel(n: ClusterNode): string {
  return `${n.name} (${n.id})${n.online ? '' : ' · 离线'}`
}

// 详情弹窗（共享组件按 id 自加载；@changed 回调刷新列表）。
const detailIssueId = ref<number | null>(null)

function openDetail(issue: IssueRow) {
  detailIssueId.value = issue.id
}

// 创建弹窗
const showCreate = ref(false)
const busy = ref(false)
const createForm = ref({
  title: '',
  description: '',
  priority: 1,
  assigneeType: '',
  assigneeId: '',
  projectId: '' as number | '',
  acceptance: '',
  // 人工触点体系 P3a（2026-11-07）：体验档位（'' = 标准缺省不传；
  // 'experience' = 体验型——后端 build_new_issue 落 quality 字段，规格+
  // 原型两触点只在体验型挂卡）+ 无人值守三态（'' = 继承项目/全局不传）。
  quality: '' as '' | 'experience',
  unattended: '' as '' | 'true' | 'false',
  // 执行团队档（看板执行团队双档）：'' = 跟随项目档（单据不表态 =
  // 后端 NULL 继承；项目也默认本地）；显式 local/cluster 覆盖项目档。
  execution: '' as '' | 'local' | 'cluster',
})

// --- 数据加载 ---
// 列表请求代际计数（BUG-20261120-032）：过滤输入框 Enter 直调 loadIssues，
// 与 board-changed 推送驱动的 silentRefresh 并发时无任何闸——慢的旧回包
// 后到会把新列表覆盖成旧过滤条件的结果（本地 SQLite 窗口窄但后端繁忙时
// 真实存在）。每次请求取自增代际，回包只在自己仍是最新代际时落盘。
let loadIssuesSeq = 0

async function loadIssues(silent = false) {
  const seq = ++loadIssuesSeq
  const data: any = {}
  if (filterStatus.value) data.status = filterStatus.value
  if (filterQuery.value.trim()) data.query = filterQuery.value.trim()
  if (filterProject.value !== '') data.project_id = filterProject.value
  if (filterPriority.value !== '') data.priority = filterPriority.value
  if (showCancelled.value) data.include_cancelled = true
  if (filterAssignee.value) {
    if (filterAssignee.value === 'manager_self') {
      data.assignee_type = 'manager_self'
      data.assignee_id = 'local'
    } else {
      data.assignee_type = 'worker'
      data.assignee_id = filterAssignee.value
    }
  }
  try {
    const r = await request('board', 'issue.list', data)
    if (seq !== loadIssuesSeq) return
    issues.value = r?.issues || []
    total.value = r?.total || 0
    // 拆解在途表校正（回填/撤下兜底；只触碰本页出现的行——过滤视图安全）。
    reconcile(issues.value)
  } catch (e: any) {
    if (seq !== loadIssuesSeq) return
    if (silent) console.warn('[IssueList] silent refresh failed:', e)
    else toast.error('加载 issue 失败: ' + e)
  }
}

async function loadStats() {
  try {
    const r = await request('board', 'stats', {})
    stats.value = r?.by_status || {}
  } catch {
    /* stats 失败不阻塞列表 */
  }
}

async function loadProjects() {
  try {
    const r = await request('board', 'project.list', {})
    projects.value = r?.projects || []
  } catch {
    projects.value = []
  }
}

async function refresh() {
  // loading 必须在 finally 置回 false（对齐 BoardKanban/ProjectPanel 惯例）。
  // 曾因漏写导致列表页永久停在 spinner 分支（v-if="loading"），创建成功后
  // 表格也永不渲染——「添加成功但 dashboard 不显示」的根因（2026-08-31）。
  loading.value = true
  try {
    await Promise.all([loadIssues(), loadStats(), loadProjects(), loadWorkerNodes()])
  } finally {
    loading.value = false
  }
}

// board-changed 推送（W2.5）：不闪 loading 的静默换新（refresh 保持零参
// 给 @click/@changed 用；本函数只给推送用）。stats/项目/节点加载器本就
// 静默吞错，仅 issue 列表需要显式 silent 分支。
function silentRefresh() {
  void Promise.all([loadIssues(true), loadStats(), loadProjects(), loadWorkerNodes()])
}
useBoardChanged(silentRefresh)

// --- 一键派发（W2.5：指派 ≠ 派发，列表行内直达）---
// 与 IssueDetailModal.dispatchIssue 同语义（显式 target = worker 指派）；
// 后端 dispatch_issue_core 仍是单一派发入口（状态/重复派发闸在那边）。
const DISPATCHABLE_STATUSES = ['backlog', 'todo', 'in_progress', 'in_review']

function canQuickDispatch(issue: IssueRow): boolean {
  return (
    issue.assignee === 'worker' &&
    !!issue.assignee_id &&
    DISPATCHABLE_STATUSES.includes(issue.status)
  )
}

const dispatchingId = ref<number | null>(null)

async function quickDispatch(issue: IssueRow) {
  if (dispatchingId.value !== null) return // 串行：一次只发一单
  dispatchingId.value = issue.id
  try {
    const r = await request('board', 'issue.dispatch', {
      id: issue.id,
      target: issue.assignee_id,
    })
    toast.success(`已派发 ${issue.number} → ${issue.assignee_id}（task ${(r?.task_id || '').slice(0, 8)}…），等 worker 回报后自动写回`)
    await refresh()
  } catch (e: any) {
    toast.error(`派发 ${issue.number} 失败: ` + e)
  } finally {
    dispatchingId.value = null
  }
}

// --- 创建 ---
function openCreate() {
  createForm.value = {
    title: '',
    description: '',
    priority: 1,
    assigneeType: '',
    assigneeId: '',
    projectId: '',
    acceptance: '',
    quality: '',
    unattended: '',
    execution: '',
  }
  showCreate.value = true
}

async function submitCreate() {
  // 函数内 busy 闸（BUG-20261127-014 同族横向排查补修）：输入框 @keyup.enter
  // 直调绕过按钮 :disabled——在飞时连按 Enter 并发双发请求。
  if (busy.value) return
  if (!createForm.value.title.trim()) {
    toast.warn('请填写标题')
    return
  }
  if (createForm.value.assigneeType === 'worker' && !createForm.value.assigneeId.trim()) {
    toast.warn('worker 指派需要填节点 id')
    return
  }
  busy.value = true
  try {
    const payload: any = {
      title: createForm.value.title.trim(),
      description: createForm.value.description,
      priority: createForm.value.priority,
    }
    if (createForm.value.acceptance.trim()) payload.acceptance_criteria = createForm.value.acceptance.trim()
    if (createForm.value.projectId !== '') payload.project_id = createForm.value.projectId
    // 人工触点体系 P3a：缺键即缺省（后端 build_new_issue 只在有值时落
    // quality/unattended——存量前端零感）。
    if (createForm.value.quality) payload.quality = createForm.value.quality
    if (createForm.value.unattended !== '') payload.unattended = createForm.value.unattended === 'true'
    // 执行团队档：'' = 不传（单据不表态 → 继承项目档，项目也默认本地）；
    // 显式 local/cluster = 单据级覆盖。
    if (createForm.value.execution) payload.execution = createForm.value.execution
    if (createForm.value.assigneeType) {
      payload.assignee_type = createForm.value.assigneeType
      payload.assignee_id =
        createForm.value.assigneeType === 'manager_self'
          ? 'local'
          : createForm.value.assigneeId.trim()
    }
    const r = await request('board', 'issue.create', payload)
    toast.success(`已创建 ${r?.issue?.number || ''}`)
    // F5 件①：后端锚点警示（AC 含 [CHECK] re: 锚点时拆解须下放）透传 toast。
    if (r?.warning) toast.warn(r.warning)
    // 指派 ≠ 派发（W2.5）：指派给 worker 只是元数据，任务要到 worker 手里
    // 还需一步派发——创建成功即引导，别让单子静默躺在 backlog。
    if (createForm.value.assigneeType === 'worker') {
      toast.info(`已指派给 ${createForm.value.assigneeId.trim()}：点列表行的「派发」下发任务`)
    }
    showCreate.value = false
    await refresh()
  } catch (e: any) {
    toast.error('创建失败: ' + e)
  } finally {
    busy.value = false
  }
}

// --- 取消单清理（A2b）：批量打 hidden 永久收起（二次确认；后端对混入
// 非取消单整体拒绝）---
const confirmCleanup = ref(false)
const cleanupBusy = ref(false)

async function doCleanup() {
  const ids = cancelledRows.value.map((i) => i.id)
  if (!ids.length) {
    confirmCleanup.value = false
    return
  }
  cleanupBusy.value = true
  try {
    const r = await request('board', 'issue.bulk_archive', { ids })
    toast.success(`已清理 ${r?.archived ?? ids.length} 条已取消单（永久收起）`)
    confirmCleanup.value = false
    await refresh()
  } catch (e: any) {
    toast.error('清理失败: ' + e)
  } finally {
    cleanupBusy.value = false
  }
}

onMounted(refresh)
</script>

<template>
  <div>
    <!-- 统计条 -->
    <div v-if="Object.keys(stats).length" class="stats-row">
      <span v-for="s in STATUSES" :key="s.key" class="badge" :class="STATUS_BADGE[s.key]">
        {{ s.label }} {{ stats[s.key] || 0 }}
      </span>
    </div>

    <!-- 过滤条 -->
    <div class="filter-bar">
      <select class="form-select" v-model="filterStatus" style="max-width: 160px;" @change="loadIssues()">
        <option value="">全部状态</option>
        <option v-for="s in STATUSES" :key="s.key" :value="s.key">{{ s.label }}</option>
      </select>
      <select class="form-select" v-model="filterProject" style="max-width: 180px;" @change="loadIssues()">
        <option value="">全部项目</option>
        <option v-for="p in projects" :key="p.id" :value="p.id">{{ p.name }}</option>
      </select>
      <select class="form-select" v-model.number="filterPriority" style="max-width: 140px;" @change="loadIssues()">
        <option :value="''">全部优先级</option>
        <option :value="0">P0 低</option>
        <option :value="1">P1 中</option>
        <option :value="2">P2 高</option>
        <option :value="3">P3 紧急</option>
      </select>
      <select class="form-select" v-model="filterAssignee" style="max-width: 180px;" @change="loadIssues()">
        <option value="">全部指派</option>
        <option value="manager_self">manager（本机）</option>
        <option v-for="n in workerNodes" :key="n.id" :value="n.id">{{ n.name }}</option>
      </select>
      <input
        class="form-input"
        v-model="filterQuery"
        placeholder="搜索编号/标题…"
        style="max-width: 240px;"
        @keyup.enter="loadIssues()"
      />
      <label class="cancelled-toggle">
        <input type="checkbox" v-model="showCancelled" @change="loadIssues()" />
        已取消
      </label>
      <button
        v-if="showCancelled && cancelledRows.length"
        class="btn btn-sm btn-danger"
        @click="confirmCleanup = true"
      >
        清理已取消（{{ cancelledRows.length }}）
      </button>
      <button
        class="btn btn-sm filter-decision"
        :class="{ active: filterDecision, 'has-signal': decisionCount > 0 }"
        :disabled="decisionCount === 0 && !filterDecision"
        :title="decisionCount > 0 ? '只显示停车等你裁决的单' : '当前没有待决策的单'"
        data-test="filter-decision"
        @click="filterDecision = !filterDecision"
      >
        ✋ 待决策 {{ decisionCount }}
      </button>
      <button class="btn btn-sm" @click="loadIssues()">搜索</button>
      <button class="btn btn-sm" @click="refresh" title="刷新">↻</button>
      <button class="btn btn-sm btn-primary" style="margin-left: auto;" @click="openCreate">+ 新建 Issue</button>
      <span class="muted">共 {{ total }} 条</span>
    </div>

    <div v-if="loading" style="text-align: center; padding: var(--space-8);">
      <div class="spinner spinner-lg" style="margin: 0 auto;"></div>
    </div>

    <div v-else-if="issues.length === 0" class="empty-state">
      <h3>暂无 Issue</h3>
      <p>点击「新建 Issue」创建任务，或通过 `nemesisbot issue create` 从 CLI 创建</p>
    </div>

    <div v-else class="table-wrap">
      <table>        <thead>
          <tr>
            <th>编号</th><th>标题</th><th>状态</th><th>优先级</th>
            <th>指派</th><th>项目</th><th>更新时间</th><th>操作</th>
          </tr>
        </thead>
        <tbody>
          <tr
            v-for="issue in visibleIssues"
            :key="issue.id"
            class="issue-row"
            :class="{ 'is-decision': !!issue.needs_user && !isTouchpointArm(issue), 'awaiting-user': !!issue.touchpoint }"
            @click="openDetail(issue)"
          >
            <td><code>{{ issue.number }}</code></td>
            <td style="font-weight: 500;">
              {{ issue.title }}
              <!-- 活跃裁决触点（最强信号）：pending 人工卡在单上 = 等你裁决
                ——脉冲徽标 + 行高亮，用户不用翻停车面板就能看见。 -->
              <span
                v-if="issue.touchpoint"
                class="badge badge-touchpoint tp-pulse"
                :title="`人工裁决卡待处理：${touchpointLabel(issue.touchpoint.kind)}——点击直达工作台裁决`"
                data-test="touchpoint-badge"
                @click.stop="gotoWorkbench(issue.touchpoint)"
              >🔔 {{ touchpointLabel(issue.touchpoint.kind) }}</span>
              <!-- ✋ 让位闸：needs_user 触点臂（stop_kind=touchpoint）与上方
                🔔 徽标同源同单——一触点一信号，此处不重复亮牌。 -->
              <span
                v-if="issue.needs_user && !isTouchpointArm(issue)"
                class="badge badge-decision decision-badge"
                :title="needsUserBadge(issue.needs_user).title"
                data-test="needs-user-badge"
              >{{ needsUserBadge(issue.needs_user).text }}</span>
              <span
                v-if="issue.plan_ready"
                class="badge badge-plan decision-badge"
                :title="`拆解完成待确认：${issue.plan_ready.subs_count} 个子单（${Math.round(issue.plan_ready.created_age_secs / 60)} 分钟前），点开确认发车`"
                data-test="plan-ready-badge"
              >📋 计划待确认</span>
              <span
                v-if="issue.attention"
                class="badge badge-attention decision-badge"
                title="执行档案迟迟未落地（停滞哨兵）：交付已收但变更集一直没合入——单还在跑，先观察，持续停滞再人工介入"
                data-test="attention-badge"
              >⚠ 停滞</span>
              <span
                v-for="d in pendingDeps(issue)"
                :key="d.id"
                class="badge dep-badge"
                :class="d.status === 'cancelled' ? 'badge-error' : 'badge-warning'"
                :title="d.status === 'cancelled'
                  ? `上游 ${d.number} 已取消：本单将永远无法开工（正常应已被级联阻塞，能看到即异常残留）`
                  : `上游 ${d.number} 未完成（${statusLabel(d.status)}），完成后本单才可派发`"
              >{{ d.status === 'cancelled' ? `⚠ ${d.number} 已取消` : `🔒 等 ${d.number}` }}</span>
              <span
                v-for="c in delegatedChildren(issue).slice(0, DELEGATE_CHILD_CAP)"
                :key="c.id"
                class="badge dep-badge badge-info"
                :title="`委托子单 ${c.number}「${c.title}」当前 ${statusLabel(c.status)}——子 agent 完成后回到本单检查，通过才进评审`"
                data-test="delegate-child-badge"
              >↱ {{ c.number }} {{ statusLabel(c.status) }}</span>
              <span
                v-if="delegatedChildren(issue).length > DELEGATE_CHILD_CAP"
                class="badge dep-badge badge-neutral"
                :title="`共 ${delegatedChildren(issue).length} 个在途子单：${delegatedChildren(issue).map((c) => c.number).join('、')}`"
              >↱ +{{ delegatedChildren(issue).length - DELEGATE_CHILD_CAP }}</span>
              <span
                v-if="parentOf(issue)"
                class="badge dep-badge badge-neutral"
                :title="`本单由 ${parentOf(issue)!.number}「${parentOf(issue)!.title}」委托产生（子 agent 执行中），完成后回到委托方检查`"
                data-test="delegate-parent-badge"
              >↳ 承 {{ parentOf(issue)!.number }}</span>
            </td>
            <td>
              <span
                v-if="planningBadge(issue)"
                class="badge planning-badge"
                :class="!planningDispatching(issue) && planningAbnormal(issue) ? 'badge-warning' : 'badge-info'"
                :title="planningDispatching(issue)
                  ? '拆解完成，自动发车派发中（子单已在看板可见，逐个送达 worker）'
                  : 'AI 正在拆解该单为子任务（通常 3~8 分钟，完成后自动发车）；结束或失败会自动恢复原状态徽章'"
              ><template v-if="planningDispatching(issue)">🚗 发车中 {{ planningBadge(issue) }}</template><template v-else>🧩 拆解中 {{ planningBadge(issue) }}<template v-if="planningAttempt(issue) > 1"> · 重试 {{ planningAttempt(issue) }}</template></template></span>
              <span v-else class="badge" :class="STATUS_BADGE[issue.status]" :title="statusTitle(issue.status)">{{ statusLabel(issue.status) }}</span>
            </td>
            <td><span class="badge" :class="PRIORITY_BADGE[issue.priority] || 'badge-neutral'">P{{ issue.priority }} {{ PRIORITY_LABEL[issue.priority] || '' }}</span></td>
            <td style="font-size: var(--text-sm);">
              {{ !issue.assignee ? '未指派' : issue.assignee === 'manager_self' ? 'manager（本机）' : `worker: ${issue.assignee_id}` }}
            </td>
            <td style="font-size: var(--text-sm); color: var(--text-muted);">
              {{ projects.find((p) => p.id === issue.project_id)?.name || '—' }}
            </td>
            <td style="font-size: var(--text-sm); color: var(--text-muted);">{{ fmtTime(issue.updated_at) }}</td>
            <td>
              <button
                v-if="canQuickDispatch(issue)"
                class="btn btn-sm btn-primary"
                :disabled="dispatchingId !== null"
                title="把任务下发给已指派的 worker（即 issue.dispatch）"
                @click.stop="quickDispatch(issue)"
              >
                {{ dispatchingId === issue.id ? '派发中…' : '派发' }}
              </button>
              <span v-else class="muted">—</span>
            </td>
          </tr>
        </tbody>
      </table>
      <div v-if="filterDecision && visibleIssues.length === 0" class="empty-state" style="padding: var(--space-6);">
        <p>没有待决策的单——所有停车单都已处理完。</p>
      </div>
    </div>

    <!-- 详情弹窗（共享组件；v-if 门控：issueId 置空必须收起弹层） -->
    <IssueDetailModal
      v-if="detailIssueId !== null"
      :issue-id="detailIssueId"
      @close="detailIssueId = null"
      @changed="refresh"
    />

    <!-- 新建 Issue 弹窗 -->
    <div v-if="showCreate" class="modal-backdrop" @click.self="showCreate = false">
      <div class="modal" style="max-width: 560px;">
        <div class="modal-header"><h3>新建 Issue</h3></div>
        <div class="modal-body">
          <div class="form-group">
            <label class="form-label">标题 *</label>
            <input class="form-input" v-model="createForm.title" placeholder="一句话描述任务" @keyup.enter="submitCreate" />
          </div>
          <div class="form-group">
            <label class="form-label">描述</label>
            <textarea class="form-textarea" v-model="createForm.description" style="min-height: 80px;" placeholder="背景、约束、参考资料…"></textarea>
          </div>
          <div class="form-group">
            <label class="form-label">优先级</label>
            <select class="form-select" v-model.number="createForm.priority" style="max-width: 160px;">
              <option :value="0">低</option>
              <option :value="1">中</option>
              <option :value="2">高</option>
              <option :value="3">紧急</option>
            </select>
          </div>
          <!-- 人工触点体系 P3a：质量档 + 无人值守三态（缺键 = 继承项目/全局） -->
          <div class="form-group">
            <label class="form-label">质量档</label>
            <select class="form-select" v-model="createForm.quality" style="max-width: 160px;">
              <option value="">标准</option>
              <option value="experience">体验型</option>
            </select>
            <p class="form-hint">体验型单子会额外挂「规格确认 + 原型评审」两个人工触点（看板评审中列出现轻卡，可进统一工作台裁决）。</p>
          </div>
          <div class="form-group">
            <label class="form-label">无人值守</label>
            <select class="form-select" v-model="createForm.unattended" style="max-width: 200px;">
              <option value="">继承项目/全局</option>
              <option value="true">开启</option>
              <option value="false">关闭</option>
            </select>
            <p class="form-hint">开启后触点不等人，倒计时到点按默认动作继续（可随时在工作台提前介入）。</p>
          </div>
          <div class="form-group">
            <label class="form-label">指派（可选）</label>
            <div class="assign-row">
              <select class="form-select" v-model="createForm.assigneeType" style="max-width: 180px;">
                <option value="">暂不指派</option>
                <option value="manager_self">manager（本机）</option>
                <option value="worker">worker 节点</option>
              </select>
              <!-- 有在线节点列表 → 下拉选；集群不可用 → 回退手输 -->
              <select
                v-if="createForm.assigneeType === 'worker' && workerNodes.length"
                class="form-select"
                v-model="createForm.assigneeId"
                style="max-width: 260px;"
              >
                <option value="">选择 worker…</option>
                <option v-for="n in workerNodes" :key="n.id" :value="n.id">{{ workerLabel(n) }}</option>
              </select>
              <input
                v-else-if="createForm.assigneeType === 'worker'"
                class="form-input"
                v-model="createForm.assigneeId"
                placeholder="节点 id"
                style="max-width: 200px;"
              />
            </div>
          </div>
          <div class="form-group">
            <label class="form-label">项目（可选）</label>
            <select class="form-select" v-model="createForm.projectId" style="max-width: 240px;">
              <option value="">无</option>
              <option v-for="p in projects" :key="p.id" :value="p.id">{{ p.name }}</option>
            </select>
          </div>
          <!-- 执行团队档（看板执行团队双档）：'' = 跟随项目档（默认本地）；
               显式选择 = 单据级覆盖（解析优先级 显式 > 项目档 > 默认本地）。 -->
          <div class="form-group">
            <label class="form-label">执行团队</label>
            <select class="form-select" v-model="createForm.execution" style="max-width: 200px;" data-test="execution-select">
              <option value="">跟随项目（默认本地）</option>
              <option value="local">本地执行</option>
              <option value="cluster">集群执行</option>
            </select>
            <p class="form-hint">本地执行 = 本机任务级独立 agent 执行（不占集群节点）；集群执行 = 按集群节点匹配派发。归属项目且不表态时继承项目档。</p>
          </div>
          <div class="form-group">
            <label class="form-label">验收标准（可选）</label>
            <textarea class="form-textarea" v-model="createForm.acceptance" style="min-height: 60px;" placeholder="怎样算完成（自由文本）"></textarea>
          </div>
        </div>
        <div class="modal-footer">
          <button class="btn" @click="showCreate = false">取消</button>
          <button class="btn btn-primary" :disabled="busy" @click="submitCreate">创建</button>
        </div>
      </div>
    </div>

    <!-- 取消单清理确认弹窗（A2b：hidden 无放行口，操作不可逆） -->
    <div v-if="confirmCleanup" class="modal-backdrop" @click.self="confirmCleanup = false">
      <div class="modal" style="max-width: 480px;">
        <div class="modal-header"><h3>清理已取消单</h3></div>
        <div class="modal-body">
          <p>将把当前列表中的 <strong>{{ cancelledRows.length }}</strong> 条已取消单永久收起：</p>
          <ul>
            <li>收起后从列表页和看板页消失（<strong>没有取消收起的入口</strong>）</li>
            <li>单据数据保留在库中，CLI（管理面）仍可见</li>
            <li>操作会逐单记录审计（决策流之外的动作日志）</li>
          </ul>
        </div>
        <div class="modal-footer">
          <button class="btn" @click="confirmCleanup = false">取消</button>
          <button class="btn btn-danger" :disabled="cleanupBusy" @click="doCleanup">确认清理</button>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.muted {
  color: var(--text-muted);
  font-size: var(--text-sm);
}
.stats-row {
  display: flex;
  flex-wrap: wrap;
  gap: var(--space-2);
  margin-bottom: var(--space-4);
}
.filter-bar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2);
  margin-bottom: var(--space-4);
}
.filter-bar > .muted {
  margin-left: var(--space-2);
}
.issue-row {
  cursor: pointer;
}
/* 决策可见性（2026-10-15 批）：待决策行 amber 左缘 + 浅底；过滤 chip
 * 高亮态；三徽标与标题留隙。 */
.issue-row.is-decision td {
  background: var(--warning-bg, rgba(245, 158, 11, 0.08));
  box-shadow: inset 3px 0 0 var(--warning);
}
.issue-row.is-decision:hover td {
  background: var(--warning-bg, rgba(245, 158, 11, 0.14));
}
.filter-decision.has-signal {
  color: var(--warning);
  box-shadow: inset 0 0 0 1px var(--warning);
}
.filter-decision.active {
  background: var(--warning);
  color: #1a1206;
  font-weight: 600;
  box-shadow: none;
}
.decision-badge {
  margin-left: var(--space-1);
}
/* 等你裁决醒目高亮（2026-12-15）：行上挂 pending 人工触点卡（touchpoint
 * 投影）= 用户此刻必须处理的单——整行琥珀底 + 左缘 + 呼吸脉冲；不翻
 * 停车面板也能一眼看到。区别于 is-decision（停车强信号、静态底色）：
 * 触点卡是「流程正等你」，脉冲表达「现在就该你」。 */
.issue-row.awaiting-user td {
  background: var(--warning-bg, rgba(245, 158, 11, 0.1));
  box-shadow: inset 3px 0 0 var(--warning);
  animation: row-wait-pulse 2.4s ease-in-out infinite;
}
.issue-row.awaiting-user:hover td {
  background: var(--warning-bg, rgba(245, 158, 11, 0.18));
}
@keyframes row-wait-pulse {
  0%, 100% {
    background: var(--warning-bg, rgba(245, 158, 11, 0.06));
  }
  50% {
    background: var(--warning-bg, rgba(245, 158, 11, 0.16));
  }
}
.badge-touchpoint {
  margin-left: var(--space-1);
  font-weight: 600;
  color: var(--warning, #f59e0b);
  background: var(--warning-bg, rgba(245, 158, 11, 0.14));
  box-shadow: inset 0 0 0 1px var(--warning, #f59e0b);
}
.tp-pulse {
  animation: tp-glow 2.4s ease-in-out infinite;
}
@keyframes tp-glow {
  0%, 100% {
    box-shadow: inset 0 0 0 1px var(--warning, #f59e0b);
  }
  50% {
    box-shadow:
      inset 0 0 0 1px var(--warning, #f59e0b),
      0 0 8px 0 rgba(245, 158, 11, 0.55);
  }
}
@media (prefers-reduced-motion: reduce) {
  .issue-row.awaiting-user td,
  .tp-pulse {
    animation: none;
  }
}
/* 拆解在途徽标（§1.2A）：自计时动态徽标。 */
.planning-badge {
  font-variant-numeric: tabular-nums;
}
/* 上游依赖徽标（2026-10-15 需求①）：「🔒 等 NB-x」。 */
.dep-badge {
  margin-left: var(--space-1);
  font-size: var(--text-xs, 11px);
}
.assign-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2);
}
.cancelled-toggle {
  display: flex;
  align-items: center;
  gap: var(--space-1);
  font-size: var(--text-sm);
  cursor: pointer;
  user-select: none;
}
</style>
