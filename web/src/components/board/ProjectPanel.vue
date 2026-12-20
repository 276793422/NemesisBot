<script setup lang="ts">
import { ref, computed, onMounted } from 'vue'
import { useRouter } from 'vue-router'
import { useWSAPI } from '../../composables/useWSAPI'
import { useToast } from '../../composables/useToast'
import { useBoardChanged } from '../../composables/useBoardChanged'
import { usePlanning, fmtElapsed, ABNORMAL_SECS } from '../../composables/usePlanning'
import { fmtTime, milestoneDot, projectPhaseLabel, reqDevStatusBadge, touchpointKindLabel, workbenchPath, reqDevStepRows, reqDevSegments, type ReqDevStepMeta, type TouchpointRow } from './boardMeta'
import ReqDevFlowGraph from './ReqDevFlowGraph.vue'

// 项目面板（W2 P3）：项目列表 + 创建 + 编辑（字段级 patch）+ 归档/恢复/删除。
// 归档 = project.update status="archived"（软删除；后端 project.update）。
// C0（goal 2026-09-13）：状态徽章映射 ProjectStatus 完整四态（此前二元硬
// 编码把 completed 也显示成「进行中」）；C4：列表分「进行中 / 已归档（折叠）」
// 两组——已完结项目不碍眼、可恢复；删除 = project.remove（硬删，仅归档
// 项目放行——归档是可恢复缓冲，删除是终局；绑定目录只释放占用，盘上文件
// 零触碰，同名同目录可再建）。
// 里程碑条（人工触点体系 P1）：进度格里按项目投影规格/原型触点最新状态点
// （纯展示——数据全部来自 touchpoint.list {all:true} 按项目分组取每 kind
// 最新一条；点击进统一工作台）。

const { request } = useWSAPI()
const toast = useToast()
const router = useRouter()

interface Project {
  id: number
  name: string
  description: string
  status: string
  icon: string
  created_at: number
  // 看板项目档案 P2/B1：项目档案目录绝对路径（存量项目可能为 null；
  // 绑定不可变——编辑弹窗刻意不提供修改入口）。
  directory?: string | null
  // P5/F2+F3：冲突冻结标志 + 待补合并队列（project.list 全量序列化带上；
  // 系统管理字段，前端只读展示——解冻唯一入口是 project.resume）。
  conflict_frozen?: boolean
  pending_merges?: { task_id: string; issue_id: number; reason: string; parked_at_ms: number }[]
  // 项目类型（v30 列）：决定后台编排流程的身份属性，**创建后不可修改**
  // （前端/后端均无修改入口）；存量项目由后端宽容读落默认。
  project_type?: string
  // 项目编排子阶段（v34 列）：requirement-dev 专用阶段展示（空串=不展示）。
  phase?: string
}

// ProjectStatus 五态 → 徽章（与后端 models.rs ProjectStatus 枚举同词表；
// pending_confirm = requirement-dev 项目初始环节「待确认」）。
const STATUS_BADGE: Record<string, { label: string; cls: string }> = {
  active: { label: '未启动', cls: 'badge-info' },
  pending_confirm: { label: '待确认', cls: 'badge-warning' },
  in_progress: { label: '进行中', cls: 'badge-warning' },
  completed: { label: '已完成', cls: 'badge-success' },
  archived: { label: '已归档', cls: 'badge-neutral' },
}

function statusBadge(status: string): { label: string; cls: string } {
  // 未知状态（旧数据/后端新增）→ 原文中性徽章，不炸渲染。
  return STATUS_BADGE[status] ?? { label: status || '未知', cls: 'badge-neutral' }
}

// BUG-C：requirement-dev 项目主徽标跟随 phase（方案设计中/待确认/推进中…）；
// 其余形态回落 statusBadge（reqDevStatusBadge 返回 undefined 时）。
function projectStatusBadge(p: Project): { label: string; cls: string } {
  return reqDevStatusBadge(p) ?? statusBadge(p.status)
}

const loading = ref(true)
const projects = ref<Project[]>([])
// C4：已归档分组默认折叠（活跃项目不被历史淹没；展开可恢复）。
const showArchived = ref(false)
// 里程碑条数据源：全状态触点（all:true = 7 状态并集），按项目分组投影。
const tpAll = ref<TouchpointRow[]>([])

/** 每项目每 kind 取最新一条（后端 deadline 升序 → 后写覆盖 = 最新机器周期）。 */
const milestonesByProject = computed(() => {
  const map: Record<
    number,
    {
      plan_confirm?: TouchpointRow
      spec?: TouchpointRow
      prototype?: TouchpointRow
      criteria?: TouchpointRow
      delivery_accept?: TouchpointRow
    }
  > = {}
  for (const row of tpAll.value) {
    const pid = row.touchpoint.project_id
    if (pid == null) continue
    const slot = (map[pid] ||= {})
    const k = row.touchpoint.kind
    if (k === 'plan_confirm') slot.plan_confirm = row
    else if (k === 'prototype') slot.prototype = row
    else if (k === 'criteria') slot.criteria = row
    else if (k === 'delivery_accept') slot.delivery_accept = row
    else slot.spec = row
  }
  return map
})

/** 里程碑点投影（方案/规格/原型/标准/验收五 slot；无触点项目返回空 = 不渲染条）。 */
function milestonesOf(pid: number): { kind: string; label: string; row: TouchpointRow }[] {
  const slot = milestonesByProject.value[pid]
  if (!slot) return []
  const out: { kind: string; label: string; row: TouchpointRow }[] = []
  if (slot.plan_confirm) out.push({ kind: 'plan_confirm', label: '方案', row: slot.plan_confirm })
  if (slot.spec) out.push({ kind: 'spec', label: '规格', row: slot.spec })
  if (slot.prototype) out.push({ kind: 'prototype', label: '原型', row: slot.prototype })
  if (slot.criteria) out.push({ kind: 'criteria', label: '标准', row: slot.criteria })
  if (slot.delivery_accept) out.push({ kind: 'delivery_accept', label: '验收', row: slot.delivery_accept })
  return out
}

function openMilestone(row: TouchpointRow) {
  router.push(workbenchPath(row))
}

// ---- 拍板八步步骤条（requirement-dev 专属）----
// 8 个环节逐个可见的静态进度徽章（拍板：每一步都是一个 issue——结果看
// 对应步骤单，不在项目面板堆展开详情）；瞬时环节（步骤 1/3）同样占位；
// 当前环节高亮、已过环节 ✓、人工中途收口的未走环节如实标「人工收口跳过」
// ——不假装走完。数据投影单一真相源 = boardMeta.reqDevStepRows（镜像后端
// crates/nemesis-board/src/project_steps.rs REQDEV_STEPS 拍板表）。

type ReqDevStepRow = ReqDevStepMeta & { state: 'passed' | 'current' | 'pending' | 'skipped' }

function stepGlyph(s: ReqDevStepRow): string {
  if (s.state === 'passed') return '✓'
  if (s.state === 'current') return '▶'
  if (s.state === 'skipped') return '⤼'
  return '○'
}

function stepTitle(s: ReqDevStepRow): string {
  const base = `步骤 ${s.no}/8 ${s.name}${s.instant ? '（瞬时环节：进入即完成）' : ''}${s.manualGate ? '（人工闸：永不超时的强人工确认）' : ''}${s.loop ? '（循环环节：失败/打回派修复单回到此步）' : ''}`
  if (s.state === 'passed') return base + ' — 已完成'
  if (s.state === 'current') return base + ' — 进行中'
  if (s.state === 'skipped') return base + ' — 人工收口跳过（项目被人工收口时流程未走完，如实呈现）'
  return base
}

// ---- 批 3（2026-12-14 拍板）：分段呈现 + 循环轮次 + 完整依赖图 ----
// 全量 issue 行镜像（load() 第三路），供修复单轮次计数。
const allIssueRows = ref<any[]>([])

// 修复单循环轮次（步骤 5「迭代实现」⟳×N）：按 project_id 数
// origin_type === 'req_fix' 的单——与后端 count_project_fix_rounds 同口径
// （只数来源种类，不排状态：取消/完成的修复单也计入历史轮次）。
const fixRoundsByProject = computed<Record<number, number>>(() => {
  const map: Record<number, number> = {}
  for (const row of allIssueRows.value) {
    if (row?.origin?.origin_type === 'req_fix' && typeof row.project_id === 'number') {
      map[row.project_id] = (map[row.project_id] || 0) + 1
    }
  }
  return map
})

// 完整依赖图模态目标项目（拍板②：要一张完整依赖图）。
const flowGraphTarget = ref<Project | null>(null)

// C1（goal P1）：项目进度聚合（board.project.progress 全项目摘要）。
interface ProjectProgress {
  project_id: number
  total: number
  counts: Record<string, number>
  stage: string
  // F11（档案 P6）：完整性投影（未绑定档案目录 = undefined，前端隐藏）。
  archive_integrity?: string | null
  archive_missing_blocks?: string[]
}
const progressMap = ref<Record<number, ProjectProgress>>({})

// 拆解可观测（§1.2B，2026-10-11 Part 1 配套前端）：项目卡片行「🧩 AI 拆解中」
// ——issue.list 的 planning 投影按 project_id 聚合。auto_start 建项目后用户
// 停在本页，不切列表页也能看到「拆解中」。usePlanning 单例同源：live 条目
// 自计时（分钟粒度足够），无 live 走静态投影。
const { list: planningList, elapsed, reconcile } = usePlanning()
const planningById = computed(() => new Map(planningList.value.map((e) => [e.issueId, e])))

interface ProjectPlanning {
  issueNumber: string
  elapsedSecs: number
  attempt: number
  abnormal: boolean
  dispatching: boolean
}
const planningByProject = ref<Record<number, ProjectPlanning[]>>({})

function planningRows(rows: any[]): Record<number, ProjectPlanning[]> {
  const map: Record<number, ProjectPlanning[]> = {}
  for (const row of rows || []) {
    if (!row?.planning || row.project_id == null) continue
    if (row.status === 'done' || row.status === 'cancelled') continue
    const secs = planningById.value.has(row.id)
      ? elapsed(row.id)
      : Number(row.planning.elapsed_secs ?? 0)
    // dispatching = 拆解完成、发车派发在途（子单已可见），非异常。
    const dispatching =
      (planningById.value.get(row.id)?.phase ?? row.planning.phase) === 'dispatching'
    ;(map[row.project_id] ||= []).push({
      issueNumber: String(row.number ?? ''),
      elapsedSecs: secs,
      attempt: Number(row.planning.attempt ?? 1) || 1,
      abnormal: !dispatching && secs > ABNORMAL_SECS,
      dispatching,
    })
  }
  return map
}

function progressLine(p: Project): string {
  const g = progressMap.value[p.id]
  if (!g) return ''
  return `${g.counts?.done ?? 0}/${g.total} · ${g.stage ?? ''}`
}

// F11（档案 P6）：完整性 ⚠ 徽章——缺失块非空才显示（hover 看明细）。
function missingBlocks(p: Project): string[] {
  return progressMap.value[p.id]?.archive_missing_blocks ?? []
}

// F10（档案 P6）：打开档案目录（board.project.open_dir；只放行注册表
// 已知项目路径——后端裁决，前端不传路径）。
async function openArchiveDir(p: Project) {
  try {
    await request('board', 'project.open_dir', { project_id: p.id })
    toast.success('已打开档案目录')
  } catch (e: any) {
    toast.error('打开档案目录失败: ' + e)
  }
}

// D（goal P2）：项目级「恢复发车」——入口项目上一键重试全部可派未派子单。
// 可见条件：卡点环节表明有活没派出去（停车/受阻/待重派/待派发）；
// P5/F2：冲突冻结中的项目恒可见——resume 是唯一解冻出口。
function canResume(p: Project): boolean {
  if (p.conflict_frozen) return true
  const g = progressMap.value[p.id]
  if (!g || !g.total) return false
  const stage = g.stage || ''
  return /停车|受阻|待重派|待派发/.test(stage)
}

const resumeTarget = ref<Project | null>(null)
const resumePreview = ref<{
  candidates?: { issue_id: number; number: string; title: string; target: string }[]
  frozen?: boolean
  note?: string
} | null>(null)
const resumeBusy = ref(false)

async function previewResume(p: Project) {
  resumeTarget.value = p
  try {
    const r = await request('board', 'project.resume', { project_id: p.id, dry_run: true })
    resumePreview.value = r || { candidates: [] }
  } catch (e: any) {
    toast.error('恢复预览失败: ' + e)
    resumeTarget.value = null
  }
}

async function doResume() {
  const p = resumeTarget.value
  if (!p) return
  resumeBusy.value = true
  try {
    const r = await request('board', 'project.resume', { project_id: p.id, dry_run: false })
    if (r?.frozen && r?.resumed === false) {
      // 补合并再冲突 → 重新冻结（后端语义）；提示回人工。
      toast.warn('补合并再次冲突，项目已重新冻结回人工——请解决冲突后再次恢复发车')
    } else if (r?.conflict_replay) {
      const rp = r.conflict_replay
      toast.success(
        `解冻完成：补合并 ${rp.merged ?? 0} 单、跳过 ${rp.superseded ?? 0}、停车 ${rp.parked ?? 0}；恢复发车已派出 ${r?.dispatched ?? 0} 单`
      )
    } else {
      toast.success(`恢复发车：已派出 ${r?.dispatched ?? 0} 单`)
    }
    resumePreview.value = null
    resumeTarget.value = null
    await load()
  } catch (e: any) {
    toast.error('恢复发车失败: ' + e)
  } finally {
    resumeBusy.value = false
  }
}

const activeProjects = computed(() => projects.value.filter((p) => p.status !== 'archived'))
const archivedProjects = computed(() => projects.value.filter((p) => p.status === 'archived'))
// F5 件①：AC 含 [CHECK] re: 锚点的实时黄条（与后端 parse_anchors 同构：
// 行 trim 后 [CHECK] 前缀 + re: 形态）。
const RE_ANCHOR_LINE = /^\s*\[CHECK\]\s*re:/
const createFormAcHasRegexAnchor = computed(() =>
  (createForm.value.acceptance_criteria || '').split('\n').some((l) => RE_ANCHOR_LINE.test(l)),
)

// P5/F3：冻结原因卡里的待补合并单数（project.list 全量序列化带上队列）。
const frozenPendingCount = computed(() => resumeTarget.value?.pending_merges?.length ?? 0)

const showCreate = ref(false)
const busy = ref(false)
// BUG-A：需求文档本地文件选择（隐藏 input，按钮触发；读取后按文件名分节
// 追加进文本域）。WS 消息上限 4MB（后端 ws_first_auth 全局共享），提交前
// 校验拼接总内容 ≤3.5MB（保守留 JSON envelope 余量），超限诚实拒绝。
const reqDocFileInput = ref<HTMLInputElement | null>(null)
const REQ_DOC_SUBMIT_MAX_BYTES = 3.5 * 1024 * 1024

/** FileReader.readAsText 的 Promise 包装（不用 Blob.text()——jsdom 测试环境
 *  不实现，FileReader 各环境通用）。 */
function readFileAsText(f: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader()
    reader.onload = () => resolve(String(reader.result ?? ''))
    reader.onerror = () => reject(reader.error ?? new Error('读取失败'))
    reader.readAsText(f)
  })
}

async function onReqDocFilesChosen(ev: Event) {
  const input = ev.target as HTMLInputElement
  const files = Array.from(input.files || [])
  if (!files.length) return
  const sections: string[] = []
  for (const f of files) {
    try {
      const text = await readFileAsText(f)
      sections.push(`## 需求文档：${f.name}\n\n${text.trim()}\n`)
    } catch (e: any) {
      toast.warn(`读取文件「${f.name}」失败：${e?.message ?? e}`)
    }
  }
  input.value = '' // 清空允许重复选择同一文件
  if (!sections.length) return
  const addition = sections.join('\n')
  createForm.value.requirement_doc = createForm.value.requirement_doc
    ? `${createForm.value.requirement_doc.trimEnd()}\n\n${addition}`
    : addition
}

// 执行团队档（看板执行团队双档）：项目默认本地执行；两选项无第三档。
// 项目类型（值域单端对齐后端 nemesis-board PROJECT_TYPES）：决定后台编排
// 流程的**身份属性**——创建后不可修改（编辑弹窗无此入口，后端也无修改口）。
// 现仅「项目开发」一档（现有全流程即该类型的编排），未来扩展时同步后端值域。
const createForm = ref({
  name: '',
  description: '',
  icon: '',
  acceptance_criteria: '',
  requirement_doc: '',
  auto_start: false,
  directory: '',
  execution: 'local' as 'local' | 'cluster',
  project_type: 'project-dev',
})

// 编辑弹窗（改名/描述/图标）。
const editing = ref<Project | null>(null)
const editForm = ref({ name: '', description: '', icon: '' })

async function load(silent = false) {
  if (!silent) loading.value = true
  try {
    // C1/C3：项目列表 + 进度摘要并行拉取；board-changed 推送时静默刷新
    // 实现「进度实时跳变」（决策②=事件推送）。第三路 issue.list 供拆解
    // 在途聚合（失败不阻塞主加载）。第四路触点列表供里程碑条（旧后端
    // 无此命令 = 诚实降级为空，条不渲染）。
    const [r, pr, il, tps] = await Promise.all([
      request('board', 'project.list', {}),
      request('board', 'project.progress', {}).catch(() => null),
      request('board', 'issue.list', {}).catch(() => null),
      // include_archived_projects: 已归档折叠区的里程碑条历史只读展示靠它
      // （后端 touchpoint.list 缺省排除归档项目——归档冻结隐藏，看板侧生效）。
      request('board', 'touchpoint.list', { all: true, include_archived_projects: true }).catch(() => null),
    ])
    projects.value = r?.projects || []
    const map: Record<number, ProjectProgress> = {}
    for (const row of pr?.projects || []) map[row.project_id] = row
    progressMap.value = map
    const issueRows = il?.issues || []
    allIssueRows.value = issueRows
    reconcile(issueRows)
    planningByProject.value = planningRows(issueRows)
    tpAll.value = tps?.touchpoints || []
  } catch (e: any) {
    if (silent) console.warn('[ProjectPanel] silent refresh failed:', e)
    else toast.error('加载项目失败: ' + e)
  } finally {
    loading.value = false
  }
}

async function submitCreate() {
  // 函数内 busy 闸（BUG-20261127-014 同族横向排查补修）：输入框 @keyup.enter
  // 直调绕过按钮 :disabled——在飞时连按 Enter 并发双发请求。
  if (busy.value) return
  if (!createForm.value.name.trim()) {
    toast.warn('请填写项目名')
    return
  }
  // BUG-A：提交前总量校验（WS 消息上限 4MB → 3.5MB 保守预校验，留 JSON
  // envelope 余量；后端另有 4MB 硬闸双保险）。超限诚实拒绝并提示拆分。
  const reqDocBytes = new TextEncoder().encode(createForm.value.requirement_doc.trim()).length
  if (reqDocBytes > REQ_DOC_SUBMIT_MAX_BYTES) {
    toast.error(`需求文档超过 3.5MB 上限（当前 ${(reqDocBytes / (1024 * 1024)).toFixed(1)} MB）：请精简或拆分后再创建`)
    return
  }
  busy.value = true
  try {
    // 看板项目档案 P2/B1：目录留空 = 后端自动分配 <workspace>/board-projects/；
    // 前端不预校验（绝对路径/重叠/8.3 权威校验都在后端，错误诚实回报）。
    const dir = createForm.value.directory.trim()
    const reqDoc = createForm.value.requirement_doc.trim()
    const r = await request('board', 'project.create', {
      name: createForm.value.name.trim(),
      description: createForm.value.description,
      icon: createForm.value.icon.trim(),
      acceptance_criteria: createForm.value.acceptance_criteria,
      auto_start: createForm.value.auto_start,
      // 执行团队档：显式声明（缺省后端也落 local，前端显式传保持所见即所得）。
      execution: createForm.value.execution,
      // 项目类型：创建后不可修改，显式传所选值。
      project_type: createForm.value.project_type,
      ...(dir ? { directory: dir } : {}),
      ...(reqDoc ? { requirement_doc: reqDoc } : {}),
    })
    const started = r?.auto_start?.issue_number
    const dirNote = r?.directory ? `\n档案目录：${r.directory}` : ''
    toast.success(started ? `已创建项目并自动启动父单 ${started}${dirNote}` : `已创建项目${dirNote}`)
    // F5 件①：后端锚点警示（warning 字段）透传 toast。
    if (r?.warning) toast.warn(r.warning)
    showCreate.value = false
    createForm.value = { name: '', description: '', icon: '', acceptance_criteria: '', requirement_doc: '', auto_start: false, directory: '', execution: 'local', project_type: 'project-dev' }
    await load()
  } catch (e: any) {
    toast.error('创建失败: ' + e)
  } finally {
    busy.value = false
  }
}

function openEdit(p: Project) {
  editing.value = p
  editForm.value = { name: p.name, description: p.description || '', icon: p.icon || '' }
}

async function submitEdit() {
  if (!editing.value) return
  if (!editForm.value.name.trim()) {
    toast.warn('项目名不能为空')
    return
  }
  busy.value = true
  try {
    await request('board', 'project.update', {
      id: editing.value.id,
      name: editForm.value.name.trim(),
      description: editForm.value.description,
      icon: editForm.value.icon.trim(),
    })
    toast.success('已更新项目')
    editing.value = null
    await load()
  } catch (e: any) {
    toast.error('更新失败: ' + e)
  } finally {
    busy.value = false
  }
}

async function setStatus(p: Project, status: 'active' | 'archived' | 'pending_confirm') {
  try {
    await request('board', 'project.update', { id: p.id, status })
    toast.success(status === 'archived' ? '已归档' : status === 'pending_confirm' ? '已恢复（回到方案确认）' : '已恢复')
    await load()
  } catch (e: any) {
    toast.error('操作失败: ' + e)
  }
}

/** 恢复目标状态（对称恢复）：方案确认环节（步骤 1~2 相位）归档的
 *  requirement-dev 项目恢复回 pending_confirm——归档保留 phase，恢复按
 *  phase 回原位，卡片自动回看板【评审中】且确认/驳回闭环走通；其余恢复
 *  回 active。后端 store 守卫同闸（非法组合 loud 拒绝），前端推导只是
 *  明示意图。 */
function restoreTarget(p: Project): 'active' | 'pending_confirm' {
  if (
    p.project_type === 'requirement-dev' &&
    ['identifying', 'drafting', 'pending_confirm'].includes(p.phase || '')
  ) {
    return 'pending_confirm'
  }
  return 'active'
}

/** 删除已归档项目（硬删）：后端仅 archived 放行（活项目 loud 拒绝）；
 *  级联清全部从属数据（工单/评论/触点/autopilot 等）；**绑定目录只释放
 *  占用，目录里的文件零触碰**——同名同目录此后可再建。逐表统计回显。 */
async function removeProject(p: Project) {
  const dirNote = p.directory
    ? `\n绑定目录将释放占用（目录里的文件不会被删除）：${p.directory}`
    : ''
  if (
    !window.confirm(
      `确认删除已归档项目「${p.name}」？\n该项目的全部工单、评论、触点、定时规则等数据将一并删除，不可恢复。${dirNote}`
    )
  )
    return
  try {
    const out: any = await request('board', 'project.remove', { project_id: p.id })
    const s = out?.stats
    toast.success(
      `已删除「${p.name}」（工单 ${s?.issues ?? 0}、评论 ${s?.comments ?? 0}、触点 ${s?.touchpoints ?? 0}、定时 ${s?.autopilots ?? 0}）`
    )
    await load()
  } catch (e: any) {
    toast.error('删除失败: ' + e)
  }
}

onMounted(load)
// board-changed 推送：项目被其他入口（CLI/集群/autopilot）改动时静默换新。
useBoardChanged(() => load(true))
</script>

<template>
  <div>
    <div class="panel-toolbar">
      <button class="btn btn-primary" @click="showCreate = true">+ 新建项目</button>
      <span class="muted">共 {{ projects.length }} 个项目（归档 {{ projects.filter((p) => p.status === 'archived').length }}）</span>
    </div>

    <div v-if="loading" style="text-align: center; padding: var(--space-8);">
      <div class="spinner spinner-lg" style="margin: 0 auto;"></div>
    </div>

    <div v-else-if="projects.length === 0" class="empty-state">
      <h3>暂无项目</h3>
      <p>项目用于给 Issue 分组；创建后可在新建 Issue 时选择归属</p>
    </div>

    <div v-else>
      <!-- 进行中（非归档） -->
      <div v-if="activeProjects.length" class="table-wrap">
        <table>
          <thead>
            <tr><th>项目</th><th>进度</th><th>描述</th><th>状态</th><th>创建时间</th><th style="width: 200px;">操作</th></tr>
          </thead>
          <tbody>
            <tr v-for="p in activeProjects" :key="p.id">
              <td style="font-weight: 500;">
                {{ p.icon }} {{ p.name }}
                <div v-if="p.directory" class="muted" :title="p.directory" style="font-weight: 400; font-size: var(--text-xs); max-width: 260px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;">📁 {{ p.directory }}</div>
              </td>
              <td style="font-size: var(--text-sm);" :class="{ muted: !progressLine(p) }">
                {{ progressLine(p) || '—' }}
                <span
                  v-if="missingBlocks(p).length"
                  class="badge badge-error"
                  style="margin-left: var(--space-1);"
                  :title="'档案缺失块：\n' + missingBlocks(p).join('\n')"
                >⚠ 缺 {{ missingBlocks(p).length }} 块</span>
                <!-- 拆解在途行（§1.2B）：每条在途计划一行；异常超时黄字
                     （仅 planning 阶段；dispatching=发车派发，非异常）。 -->
                <div
                  v-for="pp in planningByProject[p.id] || []"
                  :key="pp.issueNumber"
                  class="planning-row"
                  :class="{ abnormal: pp.abnormal }"
                  data-test="project-planning-row"
                ><template v-if="pp.dispatching">🚗 {{ pp.issueNumber }} 拆解完成，发车派发中（已 {{ fmtElapsed(pp.elapsedSecs) }}）</template><template v-else>🧩 {{ pp.issueNumber }} AI 拆解中（已 {{ fmtElapsed(pp.elapsedSecs) }}<template v-if="pp.attempt > 1">，第 {{ pp.attempt }} 次尝试</template>）<template v-if="pp.abnormal">— 异常超时</template></template></div>
                <!-- 里程碑条（人工触点体系 P1）：规格/原型触点最新状态点纯投影；
                     点击进统一工作台。 -->
                <div v-if="milestonesOf(p.id).length" class="milestone-strip" data-test="milestone-strip">
                  <button
                    v-for="m in milestonesOf(p.id)"
                    :key="m.kind"
                    class="ms-dot"
                    :class="milestoneDot(m.row.touchpoint.status).cls"
                    :title="`${touchpointKindLabel(m.kind)}：${milestoneDot(m.row.touchpoint.status).label} · 点击进工作台`"
                    @click="openMilestone(m.row)"
                  >{{ milestoneDot(m.row.touchpoint.status).glyph }} {{ m.label }}</button>
                </div>
                <!-- 拍板八步步骤条（requirement-dev 专属；2026-12-14 批 3 四段式
                     改版）：8 环节按「立项/实现/验证/交付」四段分组呈现（段内
                     串行、段间串行，无一并行）；chip DOM 顺序保持 1→8 不变。
                     🔒=人工闸（2/8）、⟳×N=步骤 5 修复循环实测轮次；右端入口
                     按钮打开完整依赖图。 -->
                <div v-if="p.project_type === 'requirement-dev'" class="reqdev-steps" data-test="reqdev-steps">
                  <template v-for="(seg, si) in reqDevSegments(reqDevStepRows(p.phase, p.status))" :key="seg.label">
                    <span v-if="si > 0" class="rs-seg-divider" aria-hidden="true"></span>
                    <span class="rs-seg-label">{{ seg.label }}</span>
                    <span
                      v-for="s in seg.steps"
                      :key="s.no"
                      class="rs-chip"
                      :class="'rs-' + s.state"
                      :title="stepTitle(s)"
                      :data-test="'reqdev-step-' + s.no"
                    >{{ stepGlyph(s) }} {{ s.no }}. {{ s.name }}<template v-if="s.loop && (fixRoundsByProject[p.id] || 0) > 0"> ⟳×{{ fixRoundsByProject[p.id] }}</template><template v-if="s.manualGate"> 🔒</template></span>
                  </template>
                  <button
                    class="btn btn-sm rs-flow-btn"
                    data-test="reqdev-flow-btn"
                    title="查看完整依赖图（层级串联关系与循环回流）"
                    @click="flowGraphTarget = p"
                  >⎘ 依赖图</button>
                </div>
              </td>
              <td style="font-size: var(--text-sm); color: var(--text-muted);">{{ p.description || '—' }}</td>
              <td>
                <span class="badge" :class="projectStatusBadge(p).cls" data-test="project-status-badge">{{ projectStatusBadge(p).label }}</span>
                <span v-if="p.phase" class="badge badge-neutral" style="margin-left: var(--space-1);" data-test="project-phase-badge">{{ projectPhaseLabel(p.phase) }}</span>
                <span v-if="p.conflict_frozen" class="badge badge-error" style="margin-left: var(--space-1);" title="项目冲突冻结中：派发被闸、交付只登记不合入；恢复发车 = 唯一解冻出口">⛔ 冲突冻结</span>
              </td>
              <td style="font-size: var(--text-sm); color: var(--text-muted);">{{ fmtTime(p.created_at) }}</td>
              <td>
                <button class="btn btn-sm" @click="openEdit(p)">编辑</button>
                <button v-if="p.directory" class="btn btn-sm" style="margin-left: var(--space-2);" title="在系统文件管理器中打开项目档案目录" @click="openArchiveDir(p)">📂 档案</button>
                <button class="btn btn-sm" style="margin-left: var(--space-2);" @click="setStatus(p, 'archived')">归档</button>
                <button v-if="canResume(p)" class="btn btn-sm btn-primary" style="margin-left: var(--space-2);" @click="previewResume(p)">
                  {{ p.conflict_frozen ? '解冻/恢复发车' : '恢复发车' }}
                </button>
              </td>
            </tr>
          </tbody>
        </table>
      </div>
      <div v-else class="empty-state">
        <h3>暂无进行中的项目</h3>
        <p>已归档项目在下方「已归档」分组中，可展开恢复</p>
      </div>

      <!-- C4：已归档分组（默认折叠；软删除数据保留可恢复） -->
      <div v-if="archivedProjects.length" style="margin-top: var(--space-4);">
        <button class="btn btn-sm archived-toggle" @click="showArchived = !showArchived">
          {{ showArchived ? '▾' : '▸' }} 已归档（{{ archivedProjects.length }}）
        </button>
        <div v-if="showArchived" class="table-wrap" style="margin-top: var(--space-2);">
          <table>
            <thead>
              <tr><th>项目</th><th>进度</th><th>描述</th><th>状态</th><th>创建时间</th><th style="width: 200px;">操作</th></tr>
            </thead>
            <tbody>
              <tr v-for="p in archivedProjects" :key="p.id" style="opacity: 0.75;">
                <td style="font-weight: 500;">
                  {{ p.icon }} {{ p.name }}
                  <div v-if="p.directory" class="muted" :title="p.directory" style="font-weight: 400; font-size: var(--text-xs); max-width: 260px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;">📁 {{ p.directory }}</div>
                </td>
                <td style="font-size: var(--text-sm);" :class="{ muted: !progressLine(p) }">
                  {{ progressLine(p) || '—' }}
                  <span
                    v-if="missingBlocks(p).length"
                    class="badge badge-error"
                    style="margin-left: var(--space-1);"
                    :title="'档案缺失块：\n' + missingBlocks(p).join('\n')"
                  >⚠ 缺 {{ missingBlocks(p).length }} 块</span>
                  <div v-if="milestonesOf(p.id).length" class="milestone-strip" data-test="milestone-strip-archived">
                    <button
                      v-for="m in milestonesOf(p.id)"
                      :key="m.kind"
                      class="ms-dot"
                      :class="milestoneDot(m.row.touchpoint.status).cls"
                      :title="`${touchpointKindLabel(m.kind)}：${milestoneDot(m.row.touchpoint.status).label} · 点击进工作台`"
                      @click="openMilestone(m.row)"
                    >{{ milestoneDot(m.row.touchpoint.status).glyph }} {{ m.label }}</button>
                  </div>
                  <div v-if="p.project_type === 'requirement-dev'" class="reqdev-steps" data-test="reqdev-steps-archived">
                    <template v-for="(seg, si) in reqDevSegments(reqDevStepRows(p.phase, p.status))" :key="seg.label">
                      <span v-if="si > 0" class="rs-seg-divider" aria-hidden="true"></span>
                      <span class="rs-seg-label">{{ seg.label }}</span>
                      <span
                        v-for="s in seg.steps"
                        :key="s.no"
                        class="rs-chip"
                        :class="'rs-' + s.state"
                        :title="stepTitle(s)"
                        :data-test="'reqdev-step-' + s.no"
                      >{{ stepGlyph(s) }} {{ s.no }}. {{ s.name }}<template v-if="s.loop && (fixRoundsByProject[p.id] || 0) > 0"> ⟳×{{ fixRoundsByProject[p.id] }}</template><template v-if="s.manualGate"> 🔒</template></span>
                    </template>
                    <button
                      class="btn btn-sm rs-flow-btn"
                      data-test="reqdev-flow-btn-archived"
                      title="查看完整依赖图（层级串联关系与循环回流）"
                      @click="flowGraphTarget = p"
                    >⎘ 依赖图</button>
                  </div>
                </td>
                <td style="font-size: var(--text-sm); color: var(--text-muted);">{{ p.description || '—' }}</td>
                <td>
                  <span class="badge" :class="projectStatusBadge(p).cls" data-test="project-status-badge-archived">{{ projectStatusBadge(p).label }}</span>
                </td>
                <td style="font-size: var(--text-sm); color: var(--text-muted);">{{ fmtTime(p.created_at) }}</td>
                <td>
                  <button class="btn btn-sm" @click="openEdit(p)">编辑</button>
                  <button v-if="p.directory" class="btn btn-sm" style="margin-left: var(--space-2);" title="在系统文件管理器中打开项目档案目录" @click="openArchiveDir(p)">📂 档案</button>
                  <button class="btn btn-sm" style="margin-left: var(--space-2);" :title="restoreTarget(p) === 'pending_confirm' ? '恢复到方案确认环节（卡片回到看板待确认）' : '恢复项目'" @click="setStatus(p, restoreTarget(p))">恢复</button>
                  <button
                    class="btn btn-sm btn-danger"
                    style="margin-left: var(--space-2);"
                    data-test="project-remove-btn"
                    title="硬删项目及其全部从属数据（绑定目录只释放占用，目录里的文件不动；同名同目录此后可再建）"
                    @click="removeProject(p)"
                  >🗑 删除</button>
                </td>
              </tr>
            </tbody>
          </table>
        </div>
      </div>
    </div>

    <!-- 创建弹窗 -->
    <div v-if="showCreate" class="modal-backdrop" @click.self="showCreate = false">
      <div class="modal" style="max-width: 480px;">
        <div class="modal-header"><h3>新建项目</h3></div>
        <div class="modal-body">
          <div class="form-group">
            <label class="form-label">名称 *</label>
            <input class="form-input" v-model="createForm.name" placeholder="项目名（唯一）" @keyup.enter="submitCreate" />
          </div>
          <div class="form-group">
            <label class="form-label">描述</label>
            <textarea class="form-textarea" v-model="createForm.description" style="min-height: 60px;"></textarea>
          </div>
          <!-- 项目类型下拉放图标右侧空位（图标输入 120px + 下拉同一行）：
               类型决定后台编排流程，创建后不可修改——只读展示未来扩展。 -->
          <div class="form-group">
            <label class="form-label">图标 / 项目类型</label>
            <div style="display: flex; align-items: center; gap: var(--space-2);">
              <input class="form-input" v-model="createForm.icon" placeholder="🚀" style="max-width: 120px; flex: none;" />
              <select class="form-select" v-model="createForm.project_type" style="flex: 1;" data-test="project-type-select">
                <option value="project-dev">项目开发</option>
                <option value="requirement-dev">需求开发</option>
              </select>
            </div>
            <div class="muted" style="margin-top: var(--space-1); font-size: var(--text-xs);">
              项目类型决定后台编排流程；<strong>创建后不可修改</strong>。
            </div>
          </div>
          <div v-if="createForm.project_type === 'requirement-dev'" class="form-group">
            <label class="form-label">需求文档（可选，Markdown）</label>
            <!-- BUG-A（2026-12-17 首单四缺陷）：本地文件选择入口——真实需求
                 常是多文件（PRD+原型说明+约束清单），逐文件按「## 需求文档：
                 <文件名>」分节追加进文本域（不覆盖已粘贴内容，可混合编辑）。
                 提交仍走单一 requirement_doc 字段，落盘单文件 docs/requirement.md。 -->
            <div style="display: flex; align-items: center; gap: var(--space-2); margin-bottom: var(--space-1);">
              <button class="btn btn-sm" type="button" data-test="requirement-doc-pick" @click="reqDocFileInput?.click()">📎 选择文件（可多选）</button>
              <span class="muted" style="font-size: var(--text-xs);">支持 .md / .txt / .markdown，按文件名分节追加到下方文本域</span>
              <input
                ref="reqDocFileInput"
                type="file"
                multiple
                accept=".md,.txt,.markdown"
                style="display: none;"
                data-test="requirement-doc-file"
                @change="onReqDocFilesChosen"
              />
            </div>
            <textarea
              class="form-textarea"
              v-model="createForm.requirement_doc"
              style="min-height: 80px;"
              placeholder="粘贴或选择需求文档，创建后将自动写入项目目录 docs/requirement.md 供架构师起草方案"
              data-test="requirement-doc-input"
            ></textarea>
          </div>
          <div class="form-group">
            <label class="form-label">验收标准（可选）</label>
            <!-- F5 件①：项目层没有交付文本，AC 写 [CHECK] re: 锚点在项目
                 收口时无法核验——填写时实时黄条提醒下放到任务单。 -->
            <div v-if="createFormAcHasRegexAnchor" class="anchor-warn-bar">
              ⚠ [CHECK] re: 锚点依赖交付文本核验，项目层没有交付文本——请把锚点要求写到具体任务单的验收标准里。
            </div>
            <textarea class="form-textarea" v-model="createForm.acceptance_criteria" style="min-height: 60px;" placeholder="验收标准（一行一条；AI 拆解与完成判定会参考）"></textarea>
          </div>
          <div class="form-group">
            <label class="form-label">档案目录（可选）</label>
            <input class="form-input" v-model="createForm.directory" placeholder="留空自动分配到工作区 board-projects/ 下" />
            <div class="muted" style="margin-top: var(--space-1); font-size: var(--text-xs);">
              项目档案落盘目录（docs/ 计划与评审、records/ 派发交付、timeline 时间线）。须为绝对路径，不能与工作区或其他项目目录重叠；创建后不可修改。
            </div>
          </div>
          <!-- 执行团队档（看板执行团队双档）：辖下全部子单继承项目档
               （显式表态的单据可覆盖）；默认本地。 -->
          <div class="form-group">
            <label class="form-label">执行团队</label>
            <select class="form-select" v-model="createForm.execution" style="max-width: 200px;" data-test="execution-select">
              <option value="local">本地执行</option>
              <option value="cluster">集群执行</option>
            </select>
            <div class="muted" style="margin-top: var(--space-1); font-size: var(--text-xs);">
              辖下全部子单默认继承此档：本地执行 = 任务由本机任务级独立 agent 执行（不占集群节点）；集群执行 = 按集群节点匹配派发。单据可显式改档覆盖。
            </div>
          </div>
          <label class="muted" style="display: flex; align-items: center; gap: var(--space-1); cursor: pointer; margin-bottom: var(--space-2);">
            <input type="checkbox" v-model="createForm.auto_start" />
            {{ createForm.project_type === 'requirement-dev' ? '创建后自动推进（先起草方案并等待人工确认，确认后自动拆解）' : '创建后自动启动（建父单 + AI 拆解）' }}
          </label>
        </div>
        <div class="modal-footer">
          <button class="btn" @click="showCreate = false">取消</button>
          <button class="btn btn-primary" :disabled="busy" @click="submitCreate">创建</button>
        </div>
      </div>
    </div>

    <!-- D：恢复发车预览确认弹窗（先看将派哪些，再确认执行；P5 冻结项目
         显示冻结原因卡 + 解除指引） -->
    <div v-if="resumeTarget" class="modal-backdrop" @click.self="resumeTarget = null">
      <div class="modal" style="max-width: 560px;">
        <div class="modal-header"><h3>恢复发车 — {{ resumeTarget.name }}</h3></div>
        <div class="modal-body">
          <!-- P5/F2：冻结原因卡（解除指引） -->
          <div v-if="resumePreview?.frozen" class="frozen-card">
            <strong>⛔ 项目冲突冻结中</strong>
            <p style="margin: var(--space-1) 0 0;">
              确认后将依次执行：<br />
              ① 请先在档案目录解决合并冲突并确认工作副本内容正确（<code>board-projects/…</code>，冲突文件见决策流/系统评论）；<br />
              ② 后端自动 commit 人工落定结果；<br />
              ③ 串行补合并冻结期收到的交付（{{ frozenPendingCount }} 单待补）；<br />
              ④ 补合并成功即恢复派发；如补合并再冲突会重新冻结回人工。
            </p>
          </div>
          <template v-else>
            <p class="muted">将对以下可派子单重新发起派发（派发顺序由依赖闸/AI 决定）：</p>
            <ul style="margin: var(--space-2) 0;">
              <li v-for="c in resumePreview?.candidates || []" :key="c.issue_id">
                <strong>{{ c.number }}</strong> {{ c.title }}
                <span class="badge badge-info">{{ c.target }}</span>
              </li>
            </ul>
            <p v-if="!resumePreview?.candidates?.length" class="muted">没有可派发的子单。</p>
            <p v-if="resumePreview?.candidates?.length" class="muted" style="font-size: var(--text-xs);">
              确认后立即执行；无匹配节点时将按兜底策略派发（若已开启）。
            </p>
          </template>
        </div>
        <div class="modal-footer">
          <button class="btn" @click="resumeTarget = null">取消</button>
          <button
            class="btn btn-primary"
            :disabled="resumeBusy || (!resumePreview?.frozen && !resumePreview?.candidates?.length)"
            @click="doResume"
          >{{ resumePreview?.frozen ? '确认解冻并补合并' : '确认恢复发车' }}</button>
        </div>
      </div>
    </div>

    <!-- 编辑弹窗 -->
    <div v-if="editing" class="modal-backdrop" @click.self="editing = null">
      <div class="modal" style="max-width: 480px;">
        <div class="modal-header"><h3>编辑项目</h3></div>
        <div class="modal-body">
          <div class="form-group">
            <label class="form-label">名称 *</label>
            <input class="form-input" v-model="editForm.name" @keyup.enter="submitEdit" />
          </div>
          <div class="form-group">
            <label class="form-label">描述</label>
            <textarea class="form-textarea" v-model="editForm.description" style="min-height: 60px;"></textarea>
          </div>
          <div class="form-group">
            <label class="form-label">图标（emoji）</label>
            <input class="form-input" v-model="editForm.icon" style="max-width: 120px;" />
          </div>
        </div>
        <div class="modal-footer">
          <button class="btn" @click="editing = null">取消</button>
          <button class="btn btn-primary" :disabled="busy" @click="submitEdit">保存</button>
        </div>
      </div>
    </div>

    <!-- 八步完整依赖图弹窗（2026-12-14 批 3 拍板②）：竖排层级串联 +
         循环回流注记，替代扁平步骤条的误读（八步无一并行）。 -->
    <div v-if="flowGraphTarget" class="modal-backdrop" @click.self="flowGraphTarget = null">
      <div class="modal" style="max-width: 560px;">
        <div class="modal-header"><h3>八步依赖图 — {{ flowGraphTarget.name }}</h3></div>
        <div class="modal-body">
          <ReqDevFlowGraph
            :phase="flowGraphTarget.phase || ''"
            :status="flowGraphTarget.status"
            :fix-rounds="fixRoundsByProject[flowGraphTarget.id] || 0"
          />
        </div>
        <div class="modal-footer">
          <button class="btn" @click="flowGraphTarget = null">关闭</button>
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
/* F5 件①：锚点下放警示黄条（创建表单 AC 实时提示；与 IssueDetailModal 同名同款） */
.anchor-warn-bar {
  background: var(--warning-bg, rgba(255, 193, 7, 0.12));
  border: 1px solid var(--warning-border, rgba(255, 193, 7, 0.45));
  border-radius: var(--radius-sm, 6px);
  color: var(--warning-text, #8a6d00);
  font-size: var(--text-sm);
  padding: var(--space-2) var(--space-3);
  margin-bottom: var(--space-2);
}
.panel-toolbar {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  margin-bottom: var(--space-4);
}
/* 拆解在途行（§1.2B）：进度列下方小字行，异常超时黄字。 */
.planning-row {
  margin-top: var(--space-1);
  color: var(--info-color, #3b82f6);
  font-variant-numeric: tabular-nums;
}
.planning-row.abnormal {
  color: var(--warning-text, #8a6d00);
}
/* 里程碑条（人工触点体系 P1）：状态点语义色映射（ms-active=进行中蓝、
   ms-pass=通过绿、ms-timeout=超时默认橙、ms-veto=否决返工红、挂起/取消灰）。
   与 boardMeta milestoneDot() 的 cls 同名同表。 */
.milestone-strip {
  display: flex;
  gap: var(--space-1);
  margin-top: var(--space-1);
  flex-wrap: wrap;
}
.ms-dot {
  border: 1px solid var(--border);
  background: transparent;
  border-radius: 999px;
  padding: 0 var(--space-2);
  font-size: var(--text-xs);
  cursor: pointer;
  color: var(--text-muted);
  white-space: nowrap;
}
.ms-dot.ms-active {
  color: var(--info);
  border-color: var(--info);
}
.ms-dot.ms-pass {
  color: var(--success);
  border-color: var(--success);
}
.ms-dot.ms-timeout {
  color: var(--warning);
  border-color: var(--warning);
}
.ms-dot.ms-veto {
  color: var(--error);
  border-color: var(--error);
}
.ms-dot.ms-parked,
.ms-dot.ms-cancelled,
.ms-dot.ms-unknown {
  color: var(--text-muted);
}
/* 拍板八步步骤条（requirement-dev）：chip 语义色——passed 绿 / current 蓝
   （高亮 + 浅底）/ pending 灰 / skipped 灰虚线（人工收口跳过=如实呈现，
   非错误态不加红）。 */
.reqdev-steps {
  display: flex;
  gap: var(--space-1);
  margin-top: var(--space-1);
  flex-wrap: wrap;
}
.rs-chip {
  border: 1px solid var(--border);
  border-radius: 999px;
  padding: 0 var(--space-2);
  font-size: var(--text-xs);
  color: var(--text-muted);
  white-space: nowrap;
  font-variant-numeric: tabular-nums;
}
.rs-chip.rs-passed {
  color: var(--success);
  border-color: var(--success);
}
.rs-chip.rs-current {
  color: var(--info);
  border-color: var(--info);
  background: var(--info-bg, rgba(59, 130, 246, 0.12));
}
.rs-chip.rs-skipped {
  color: var(--text-muted);
  border-style: dashed;
  opacity: 0.75;
}
/* 批 3（2026-12-14 拍板③画线）：段内相邻 chip 之间的横连线——依赖串联
   可视化（线画在 flex gap 区域，right:100% 恰好填满）。 */
.rs-chip {
  position: relative;
}
.rs-chip + .rs-chip::before {
  content: '';
  position: absolute;
  right: 100%;
  top: 50%;
  width: var(--space-1);
  height: 1px;
  background: var(--border);
}
/* 段间竖分隔（四段式：立项|实现|验证|交付）。 */
.rs-seg-divider {
  flex: none;
  width: 1px;
  align-self: stretch;
  background: var(--border);
  margin: 0 var(--space-1);
}
.rs-seg-label {
  font-size: var(--text-xs);
  font-weight: 600;
  color: var(--text-muted);
  padding: 0 var(--space-1);
  letter-spacing: 0.05em;
  white-space: nowrap;
}
.rs-flow-btn {
  margin-left: var(--space-1);
  font-size: var(--text-xs);
  color: var(--text-muted);
  white-space: nowrap;
}
.archived-toggle {
  color: var(--text-muted);
}
/* P5/F2：冻结原因卡（警示条——冻结语义 + 解除四步指引）。 */
.frozen-card {
  background: var(--bg-secondary, rgba(255, 100, 100, 0.08));
  border: 1px solid var(--error-color, #e5484d);
  border-radius: var(--radius-md, 6px);
  padding: var(--space-3);
  margin-bottom: var(--space-3);
  color: var(--text-primary);
  font-size: var(--text-sm);
}
</style>
