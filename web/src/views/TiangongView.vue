<script setup lang="ts">
// 天工知识库生成面（天工系统 B2，2026-12-03；tiangong feature /
// VITE_FEATURE_TIANGONG 门控，router + navModel 同闸）。
//
// 三 TAB（EventsView 同款）：
// 【知识库列表】= tiangong.list pair 卡片（版本/状态/相位/进度）+
//   行内动作（生成/增量更新/继续/取消）。
// 【生成任务】= tiangong.status 信封（meta + is_running）+ 缺口清单 +
//   生成历史 + tiangong_event SSE 实时刷新（useSSE 白名单已收录；
//   白名单缺席 = 页面永不更新的第四例坑，勿删）。选择卡双行展示项目
//   代码根 + 知识库目录，附【打开项目】【打开天工库】两钮（2026-12-04
//   用户拍板）——tiangong.open_dir 后端放行集合收在已知配对根，不 spawn
//   explorer 对任意路径。历史备份区（2026-12-04 第二轮自查 P4/P5）：
//   tiangong.backups 清单 + 恢复（confirm + 孤儿禁用）/删除（confirm）；
//   matched_code_root 为 null 表示当前无法确认归属。
// 【配对】= knowledge.get/set 一等编辑面（2026-12-04 用户拍板从弹窗
//   升级为 TAB——配对管理是主用面不该藏在弹窗里）。2026-12-07 起
//   按作用域分档维护：顶部下拉选作用域（主工作区 / 各注册项目），
//   加载与保存走各自 config.knowledge.json（project_id 显式臂）；TAB1
//   卡片带作用域徽标，生成按钮按所在作用域总开关门控。编辑逻辑与聊天
//   资源窗的 KnowledgeSettingsModal 同源（knowledgeConfig.ts 共享模块，
//   抹键回归 B2 的逻辑面单一真相源）；弹窗仍保留给聊天侧（会话作用域）。
//
// 状态词表（tiangong_engine.rs 单一真相源的前端镜像）：
//   idle/running/done/budget_parked/paused/cancelled/failed/interrupted；
//   可续跑 = budget_parked/paused/interrupted（TaskStatus::resumable）。
// 相位词表：idle/inventorying/summarizing/bottom_round/synthesizing/done。
import { ref, computed, onMounted, onUnmounted, watch } from 'vue'
import { useWSAPI } from '../composables/useWSAPI'
import { useToast } from '../composables/useToast'
import { useSSE } from '../composables/useSSE'
import { useSessionStore } from '../stores/session'
import {
  normalizePairRows,
  saveKnowledgeConfig,
  savedPairRows,
  validatePairRows,
} from '../components/chat/knowledgeConfig'
import type { KnowledgeConfigFront, KnowledgePair } from '../components/chat/knowledgeConfig'

const { request } = useWSAPI()
const toast = useToast()
const { on, off } = useSSE()
const sessionStore = useSessionStore()

const loading = ref(true)
/** tiangong.list 失败 = 引擎未装配（feature 裁剪/旧网关）→ 整页诚实降级。 */
const available = ref(true)
const activeTab = ref<'pairs' | 'task' | 'kb'>('pairs')

// ── TAB1 知识库列表 ──────────────────────────────────────────────────────

interface PairOverview {
  code_root: string
  info_root: string
  tiangong_load: string
  /** 所属作用域 id（'main' = 主工作区；否则项目 id——跨作用域 2026-12-07）。
   *  旧网关缺省 → 按 main 处理。 */
  scope?: string
  /** 作用域显示名（项目名；main 同 id）。 */
  scope_name?: string
  version: number
  status: string
  phase: string
  files_done: number
  files_gap: number
  generated_at: string | null
  /** 版本锚（B3：None = 无锚/未生成 → 增量按钮禁用）。 */
  anchored_commit: string | null
  /** 锚定时工作区脏注记（增量只看 commit 差异）。 */
  anchored_dirty: boolean
  is_running: boolean
}
const pairs = ref<PairOverview[]>([])

/** 行内动作互斥（单飞：一次只允许一个动作在飞行，防双击双发）。 */
const actionBusy = ref(false)

// ── TAB3 配对（knowledge.get/set 一等编辑面；逻辑与弹窗同源）───────────

interface KbInfo {
  scope: string
  config_path: string
  config: KnowledgeConfigFront
}
const kbInfo = ref<KbInfo | null>(null)
const kbSupported = ref(true)
/** 编辑态（loadKb 每次拉到最新配置后水合；保存成功后回灌同值无害）。 */
const kbEnabled = ref(false)
const kbPairs = ref<KnowledgePair[]>([])
const kbError = ref('')
const kbBusy = ref(false)

// ── 作用域（2026-12-07 发现①作用域错配修复）：知识库配置按作用域分档
// ── 存放（main = 主 workspace config；每个注册项目 = 镜像 home config）。
// ── TAB3 顶部下拉选作用域，加载/保存都按选中项路由（project_id 显式臂）。

/** 作用域选项（main 恒在首位 + 注册项目）。 */
const kbScopes = computed(() => [
  { id: 'main', name: '主工作区' },
  ...sessionStore.projects.map(p => ({ id: p.id, name: p.name || p.id })),
])
/** 当前编辑的作用域 id。 */
const kbActiveScope = ref('main')

/** TAB1 生成门控：scope id → 该作用域知识库总开关 enabled（未拉到 = true
 *  宽松放行，引擎 resolve_pair 是权威闸——前端只是提前提示）。 */
const scopeEnabled = ref<Record<string, boolean>>({})

function pairScopeId(p: PairOverview): string {
  return p.scope || 'main'
}
function pairScopeName(p: PairOverview): string {
  if (pairScopeId(p) === 'main') return '主工作区'
  return p.scope_name || sessionStore.projects.find(x => x.id === p.scope)?.name || p.scope!
}
function pairScopeDisabled(p: PairOverview): boolean {
  return scopeEnabled.value[pairScopeId(p)] === false
}

/** code_root 下拉候选：已注册项目目录（SessionResourcesPanel 同款盘点；
 *  主 workspace 由 store 自带，此处只补项目目录）。 */
const kbDirOptions = computed(() =>
  sessionStore.projects.map(p => p.path).filter((p): p is string => !!p),
)

function kbAddPair(): void {
  kbPairs.value.push({ code_root: '', info_root: '', tiangong_load: 'pointer' })
}
function kbRemovePair(i: number): void {
  // 实配对删除 → confirm 提示孤儿备份出口（P5：配对删除不动历史备份，
  // 备份归属匹配失效成孤儿——清理出口在「生成任务」TAB 备份区）。
  const p = kbPairs.value[i]
  if (p?.code_root && p?.info_root) {
    if (
      !window.confirm(
        '删除该配对后，此项目的历史知识库备份将成为孤儿（配对已删，无法恢复，可在「生成任务」TAB 的历史备份区删除）。\n' +
          '确定移除该配对吗？（仍需点「保存」生效）',
      )
    ) {
      return
    }
  }
  kbPairs.value.splice(i, 1)
}

async function kbSave(): Promise<void> {
  kbError.value = ''
  const preErr = validatePairRows(kbPairs.value)
  if (preErr) {
    kbError.value = preErr
    return
  }
  if (!kbInfo.value || kbBusy.value) return
  kbBusy.value = true
  // 作用域/开关/基座代次在 await 前捕获（2026-12-08 三轮）：
  // - 保存目标 = 编辑态所属作用域（kbLoadedScope），不是下拉当前值——
  //   加载在途期间编辑行仍是旧作用域的，保存必须跟着行走（在途窗口里
  //   保存钮已禁用，这里是正确性兜底）；服务端保存照落发起时的意志。
  // - 本地回灌仅在基座未被再水合时落（kbHydratedSeq 同代），防旧作用域
  //   合并结果盖掉已切到的新作用域水合基座；基线同步重锚到已落盘状态
  //  （保存在途期间的新编辑与基线仍不同 = 仍算未保存修改）。
  const sid = kbLoadedScope
  const enabledAt = kbEnabled.value
  const baseSeq = kbHydratedSeq
  try {
    const projectId = sid === 'main' ? undefined : sid
    const merged = await saveKnowledgeConfig(
      request,
      '',
      kbInfo.value.config,
      enabledAt,
      kbPairs.value,
      projectId,
    )
    // 本地同步合并结果（含透传键），避免再拉一次 get。
    if (baseSeq === kbHydratedSeq) {
      kbInfo.value = { ...kbInfo.value, config: merged }
      kbBase = JSON.stringify({ enabled: enabledAt, pairs: merged.pairs })
    }
    scopeEnabled.value = { ...scopeEnabled.value, [sid]: enabledAt }
    toast.success(
      `知识库配置已保存（${sid === 'main' ? '主工作区' : '项目'}作用域；声明与重定向热生效；项目与知识库目录围栏放行重启网关后生效）`,
    )
    // 配对增删影响 TAB1 卡片与 TAB2 下拉——轻刷新列表（不转全页 loading）。
    await loadList()
  } catch (e: unknown) {
    toast.error(typeof e === 'string' ? e : (e as Error)?.message || '保存失败')
  } finally {
    kbBusy.value = false
  }
}

// ── TAB2 生成任务 ────────────────────────────────────────────────────────

/** meta.files.gap 条目（engine GapEntry 前端镜像）。 */
interface GapEntry {
  path: string
  reason: string
}
interface HistoryEntry {
  version: number
  mode: string
  at: string
  outcome: string
  files_done: number
  gap: number
}
interface TiangongMeta {
  version: number
  status: string
  phase: string
  generated_at: string | null
  model: string | null
  anchored_commit: string | null
  /** 锚定时工作区脏注记（增量只看 commit 差异，未提交改动不进增量）。 */
  anchored_dirty: boolean
  files: { done: string[]; gap: GapEntry[]; synth_done: string[] }
  history: HistoryEntry[]
  /** 可续跑停车原因（stall：LLM 调用重试耗尽——限流/上游故障）；停着时有值。 */
  pause_reason?: string | null
}
const taskRoot = ref('')
const meta = ref<TiangongMeta | null>(null)
const taskRunning = ref(false)
const statusError = ref('')
/** SSE 实时事件流（页面在场证据 + 调试面；cap 30 倒序展示）。 */
interface FeedEntry {
  at: number
  kind: string
  text: string
}
const feed = ref<FeedEntry[]>([])

const taskPair = computed(() => pairs.value.find(p => p.code_root === taskRoot.value))

/** 可续跑状态词表（TaskStatus::resumable 前端镜像）。 */
const RESUMABLE = ['budget_parked', 'paused', 'interrupted']

// ── TAB2 历史备份（P4/P5 2026-12-04 第二轮自查）─────────────────────────

/** 备份清单行，matched_code_root 为 null 表示当前无法确认归属。 */
interface BackupEntry {
  archive: string
  matched_code_root: string | null
  version: number | null
  created_at: string | null
  size_bytes: number | null
}
const backups = ref<BackupEntry[]>([])
const backupsError = ref('')
const backupBusy = ref(false)

async function loadBackups(): Promise<void> {
  try {
    const data = await request('tiangong', 'backups')
    backups.value = (data?.backups ?? []) as BackupEntry[]
    backupsError.value = ''
  } catch (e: unknown) {
    backupsError.value = typeof e === 'string' ? e : (e as Error)?.message || '备份清单加载失败'
  }
}

function fmtSize(bytes: number | null): string {
  if (bytes == null) return '—'
  if (bytes < 1024) return `${bytes} B`
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`
}

/** 备份时间戳 = 文件名内嵌 ts（引擎本地时间 `%Y%m%d-%H%MSS.3f`），
 * Date() 解析不了该形态 → 定向拆解；解析失败原样展示（诚实不猜）。 */
function fmtBackupTime(s: string | null): string {
  if (!s) return '—'
  const m = /^(\d{4})(\d{2})(\d{2})-(\d{2})(\d{2})(\d{2})/.exec(s)
  if (!m) return s
  const d = new Date(+m[1], +m[2] - 1, +m[3], +m[4], +m[5], +m[6])
  return Number.isNaN(d.getTime()) ? s : d.toLocaleString()
}

/** 归属不明的备份仍可手动删除。 */
function isOrphan(b: BackupEntry): boolean {
  return !b.matched_code_root
}

async function doBackupRestore(b: BackupEntry): Promise<void> {
  if (backupBusy.value || isOrphan(b)) return
  const infoRoot =
    pairs.value.find(p => p.code_root === b.matched_code_root)?.info_root ?? b.matched_code_root
  if (
    !window.confirm(
      `恢复将用备份「${b.archive}」整体覆盖知识库目录：\n${infoRoot}\n` +
        '恢复前当前库会先自动 zip 备份一份（防手误）。\n确定恢复吗？',
    )
  ) {
    return
  }
  backupBusy.value = true
  try {
    await request('tiangong', 'backup_restore', { code_root: b.matched_code_root, archive: b.archive })
    toast.success(`已恢复备份（v${b.version ?? '?'} → ${infoRoot}）`)
    await Promise.all([loadBackups(), refreshTask()])
  } catch (e: unknown) {
    toast.error(typeof e === 'string' ? e : (e as Error)?.message || '恢复失败')
  } finally {
    backupBusy.value = false
  }
}

async function doBackupDelete(b: BackupEntry): Promise<void> {
  if (backupBusy.value) return
  if (!window.confirm(`确定删除备份「${b.archive}」吗？删除后不可恢复。`)) return
  backupBusy.value = true
  try {
    await request('tiangong', 'backup_delete', { archive: b.archive })
    toast.success('备份已删除')
    await loadBackups()
  } catch (e: unknown) {
    toast.error(typeof e === 'string' ? e : (e as Error)?.message || '删除失败')
  } finally {
    backupBusy.value = false
  }
}

// ── 文案映射 ─────────────────────────────────────────────────────────────

const STATUS_LABEL: Record<string, string> = {
  idle: '未生成',
  running: '生成中',
  done: '已完成',
  budget_parked: '预算停车',
  paused: '已暂停',
  cancelled: '已取消',
  failed: '失败',
  interrupted: '中断（可续跑）',
}
const PHASE_LABEL: Record<string, string> = {
  idle: '空闲',
  inventorying: '清单盘点',
  summarizing: '逐文件摘要',
  bottom_round: '兜底轮',
  synthesizing: '综合装配',
  done: '完成',
}
const OUTCOME_LABEL: Record<string, string> = {
  done: '完成',
  cancelled: '取消',
  failed: '失败',
  budget_parked: '预算停车',
  paused: '暂停',
  resume: '续跑',
  full: '全量',
  incremental: '增量',
}
function statusLabel(s: string): string {
  return STATUS_LABEL[s] ?? s
}
function statusCls(s: string): string {
  if (s === 'running') return 'st-running'
  if (s === 'done') return 'st-done'
  if (RESUMABLE.includes(s)) return 'st-warn'
  if (s === 'failed') return 'st-bad'
  return 'st-muted'
}
function phaseLabel(p: string): string {
  return PHASE_LABEL[p] ?? p
}
function fmtTime(v: string | number | null): string {
  if (!v) return '—'
  const d = typeof v === 'number' ? new Date(v) : new Date(v)
  if (Number.isNaN(d.getTime())) return String(v)
  return d.toLocaleString()
}

// ── 数据加载 ─────────────────────────────────────────────────────────────

async function loadList(): Promise<void> {
  try {
    const data = await request('tiangong', 'list')
    pairs.value = (data?.pairs ?? []) as PairOverview[]
    available.value = true
    // 作用域总开关盘点（TAB1 生成门控 2026-12-07 发现⑤）：对列表里出现的
    // 每个 distinct 作用域拉一次 knowledge.get（main=主域 / 项目=project_id）。
    // 拉失败（旧网关无 project_id 臂等）= 该作用域保持宽松放行。
    const scopeIds = [...new Set(pairs.value.map(pairScopeId))]
    await Promise.all(
      scopeIds.map(async sid => {
        try {
          const req = sid === 'main' ? { session_id: '' } : { project_id: sid }
          const info = (await request('knowledge', 'get', req)) as KbInfo
          scopeEnabled.value = { ...scopeEnabled.value, [sid]: info.config?.enabled ?? false }
        } catch {
          /* 宽松放行——引擎侧权威闸兜底 */
        }
      }),
    )
  } catch {
    available.value = false
  }
}

// ── 编辑态一致性（2026-12-08 三轮）：编辑态（kbEnabled/kbPairs/kbInfo）
// ── 只属于「最后一次水合它的那次加载」——下拉当前值在加载在途期间可能
// ── 已经领先于编辑态，保存与「未保存修改」判定一律以水合作用域为准。

/** 知识库配置加载代次（作用域快速连切的无序响应守卫，2026-12-08 三轮）。 */
let kbLoadSeq = 0
/** 当前编辑态来自哪一代加载（水合/诚实降级时烙上自己的代次；-1 = 尚未
 *  水合）。保存回灌以它为闸：保存发起后只要编辑态被再水合过，合并结果
 *  就不得落回（防旧作用域合并结果盖掉新作用域水合基座）。 */
let kbHydratedSeq = -1
/** 编辑态所属作用域（= kbHydratedSeq 那次加载选中的作用域）。 */
let kbLoadedScope = 'main'
/** 已水合/已保存编辑态的快照基线（'' = 尚未水合，无可丢失的编辑）。 */
let kbBase = ''
/** 配置加载在途（水合期间禁用保存——下拉已显示新作用域而编辑行还是
 *  旧作用域的，这个窗口里发起保存只会制造困惑；正确性由 kbLoadedScope
 *  兜底，这里是体验闸）。 */
const kbLoading = ref(false)

/** 编辑态快照：{ 开关, 行归一后的配对 }——与保存载荷同构（savedPairRows
 *  共享归一：判定与落盘不会漂移成「明明没改却打关」或「改了却不拦」）。 */
function kbSnapshot(): string {
  return JSON.stringify({ enabled: kbEnabled.value, pairs: savedPairRows(kbPairs.value) })
}
/** 当前作用域是否有未保存修改（编辑态 ≠ 最近一次水合/保存的基线）。 */
function kbDirty(): boolean {
  return kbBase !== '' && kbSnapshot() !== kbBase
}

async function loadKb(): Promise<void> {
  const seq = ++kbLoadSeq
  // 作用域在 await 前捕获：请求臂与水合归属同源——晚到的旧作用域响应
  // 不得覆写编辑态，否则下一次保存会把 A 作用域 pairs 写进 B 作用域
  // 配置（跨作用域写穿）。
  const sid = kbActiveScope.value
  kbLoading.value = true
  try {
    const req = sid === 'main' ? { session_id: '' } : { project_id: sid }
    const info = (await request('knowledge', 'get', req)) as KbInfo
    if (seq !== kbLoadSeq) return
    kbInfo.value = info
    kbSupported.value = true
    // 编辑态水合（刷新 = 以盘上真相为准；保存成功后回灌同值无害）。
    kbEnabled.value = kbInfo.value.config?.enabled ?? false
    kbPairs.value = normalizePairRows(kbInfo.value.config?.pairs)
    kbError.value = ''
  } catch {
    if (seq !== kbLoadSeq) return
    kbSupported.value = false
  } finally {
    if (seq === kbLoadSeq) {
      // 水合（成功臂 = 盘上真相；失败臂 = 诚实降级态）即基线：此后与基线
      // 不同才算未保存修改。失败臂下编辑行不可见，锚定当前（旧）快照 =
      // 净态，切走时不会误打「未保存修改」关。
      kbLoadedScope = sid
      kbHydratedSeq = seq
      kbBase = kbSnapshot()
      kbLoading.value = false
    }
  }
}

/** 切换作用域 → 重拉该作用域配置（下拉 @change 驱动；v-model 的 change
 *  监听先于本处理器注册，进入时 kbActiveScope 已是下拉新值）。 */
async function onKbScopeChange(e: Event): Promise<void> {
  // 未保存修改守卫（2026-12-08 三轮）：切换 = 编辑态被目标作用域的盘上
  // 配置整体替换，当前作用域未保存的修改会静默丢失。拒绝 = 模型与下拉
  // DOM 一并拨回编辑态所属作用域（change 已把两者推到新值）。
  const sel = e.target as HTMLSelectElement | null
  if (kbActiveScope.value !== kbLoadedScope && kbDirty()) {
    const back = kbLoadedScope
    if (!window.confirm('当前作用域有未保存的配对修改，切换作用域将丢弃这些修改。\n确定切换吗？')) {
      kbActiveScope.value = back
      if (sel) sel.value = back
      return
    }
  }
  await loadKb()
}

async function loadStatus(): Promise<void> {
  statusError.value = ''
  if (!taskRoot.value) {
    meta.value = null
    taskRunning.value = false
    return
  }
  // BUG-20261228-105：root 在 await 前捕获——WSAPI 逐请求并发派发，快速
  // 连切任务根时旧根响应晚到不得覆写新根的任务态（meta/taskRunning 与
  // 选择卡错位；loadKb 的 kbLoadSeq 同族 per-target 闸）。
  const root = taskRoot.value
  try {
    const env = await request('tiangong', 'status', { code_root: root })
    if (taskRoot.value !== root) return
    meta.value = (env?.meta ?? null) as TiangongMeta | null
    taskRunning.value = !!env?.is_running
  } catch (e: unknown) {
    // 未生成过 = 正常空态（不是错误噪音）；其余错误落 statusError 展示。
    if (taskRoot.value !== root) return
    const msg = typeof e === 'string' ? e : (e as Error)?.message || String(e)
    meta.value = null
    taskRunning.value = false
    statusError.value = msg
  }
}

async function load(): Promise<void> {
  loading.value = true
  // 作用域下拉需要项目注册表（kbScopes / TAB1 徽标映射；5s 缓存幂等）。
  if (sessionStore.projects.length === 0) await sessionStore.fetchProjects()
  await Promise.all([loadList(), loadKb(), loadBackups()])
  // 自动选中：既有选择保留；否则选生成中的，再否则第一个。
  if (!taskRoot.value) {
    const running = pairs.value.find(p => p.is_running)
    taskRoot.value = (running ?? pairs.value[0])?.code_root ?? ''
  }
  await loadStatus()
  loading.value = false
}

/** 任务页轻刷新（SSE 事件驱动；不转全页 loading）。 */
async function refreshTask(): Promise<void> {
  await Promise.all([loadList(), loadStatus()])
}

// ── 动作 ─────────────────────────────────────────────────────────────────

async function doGenerate(p: PairOverview, mode: 'full' | 'incremental'): Promise<void> {
  if (actionBusy.value) return
  // 作用域总开关闸（2026-12-07 发现⑤）：所在作用域知识库功能未启用 =
  // 生成按钮本已禁用；这里兜底拦一次（引擎 resolve_pair 同款语义）。
  if (pairScopeDisabled(p)) {
    toast.error(
      `该配对所在作用域（${pairScopeName(p)}）的知识库功能未启用——请先到「配对」TAB 切换到该作用域并打开总开关。`,
    )
    return
  }
  // 可续跑态（预算停车/暂停/中断）的全量重发 = 作废停车进度从零重跑——
  // confirm 打关防手误。引擎侧语义保留（停车态新全量是合法重建路径，且
  // 引擎 cancel 对停车态诚实拒绝「没有在跑任务」——硬禁用会堵死「弃进度
  // 重开」的唯一入口）；增量模式不受此闸（引擎对非 done 诚实拒绝）。
  if (
    mode === 'full' &&
    RESUMABLE.includes(p.status) &&
    !window.confirm(
      `「${p.code_root}」存在可续跑任务（${statusLabel(p.status)}）。\n` +
        '重新生成将从零重跑，当前停车进度作废（老知识库已自动 zip 备份）。\n' +
        '接着跑请用「继续」；确定要重新生成吗？',
    )
  ) {
    return
  }
  actionBusy.value = true
  try {
    await request('tiangong', 'generate', { code_root: p.code_root, mode })
    toast.success(`已发起生成（${p.code_root}）`)
    await refreshTask()
  } catch (e: unknown) {
    toast.error(typeof e === 'string' ? e : (e as Error)?.message || '生成失败')
  } finally {
    actionBusy.value = false
  }
}

async function doResume(p: PairOverview): Promise<void> {
  if (actionBusy.value) return
  actionBusy.value = true
  try {
    await request('tiangong', 'resume', { code_root: p.code_root })
    toast.success(`已发起续跑（${p.code_root}）`)
    await refreshTask()
  } catch (e: unknown) {
    toast.error(typeof e === 'string' ? e : (e as Error)?.message || '续跑失败')
  } finally {
    actionBusy.value = false
  }
}

async function doCancel(p: PairOverview): Promise<void> {
  if (actionBusy.value) return
  actionBusy.value = true
  try {
    await request('tiangong', 'cancel', { code_root: p.code_root })
    toast.success(`已请求取消（${p.code_root}）`)
    await refreshTask()
  } catch (e: unknown) {
    toast.error(typeof e === 'string' ? e : (e as Error)?.message || '取消失败')
  } finally {
    actionBusy.value = false
  }
}

/** 打开目录（TAB2 选择卡两钮；2026-12-04）：后端放行集合收在已知配对根
 * （tiangong.open_dir resolve 纪律）——越界/不存在诚实报错，不 spawn 任意路径。 */
async function openPairDir(target: 'code' | 'info'): Promise<void> {
  if (!taskRoot.value) return
  try {
    await request('tiangong', 'open_dir', { code_root: taskRoot.value, target })
    toast.success(target === 'code' ? '已在文件管理器打开项目目录' : '已在文件管理器打开天工库目录')
  } catch (e: unknown) {
    toast.error(typeof e === 'string' ? e : (e as Error)?.message || '打开目录失败')
  }
}

// ── SSE 实时（tiangong_event）─────────────────────────────────────────────

function onTiangongEvent(data: any): void {
  const kind = String(data?.kind ?? '')
  const root = String(data?.code_root ?? '')
  let text = ''
  switch (kind) {
    case 'task_started':
      text = `${root} 开始生成（${data.mode === 'incremental' ? '增量' : '全量'}）`
      break
    case 'phase_changed':
      text = `${root} 相位 → ${phaseLabel(String(data.phase ?? ''))}`
      break
    case 'status_changed':
      text = `${root} 状态 → ${statusLabel(String(data.status ?? ''))}`
      break
    case 'file_done':
      text = `${root} ✓ ${data.path ?? ''}`
      break
    case 'file_gap':
      text = `${root} ✗ ${data.path ?? ''}（${data.reason ?? ''}）`
      break
    case 'finished':
      text = `${root} 完成：v${data.version}，${data.done ?? 0} 文件 / ${data.gap ?? 0} 缺口`
      break
    case 'failed':
      text = `${root} 失败：${data.reason ?? ''}`
      break
    default:
      text = `${root} ${kind}`
  }
  feed.value.unshift({ at: Date.now(), kind, text })
  if (feed.value.length > 30) feed.value.length = 30
  // 任务发车时新备份已落盘（引擎 zip 备份先于 TaskStarted emit）→ 备份
  // 清单跟随刷新；其余事件只刷任务态（file_done 高频，不陪跑备份扫描）。
  if (kind === 'task_started') void loadBackups()
  // 事件即信号：列表与任务态轻刷新（动作按钮/进度跟随）。
  void refreshTask()
}
onMounted(async () => {
  await load()
  on('tiangong_event', onTiangongEvent)
})
onUnmounted(() => {
  off('tiangong_event', onTiangongEvent)
})

// 手动切任务根 → 拉对应状态。
watch(taskRoot, () => {
  void loadStatus()
})
</script>

<template>
  <div class="page-tiangong">
    <div class="page-header">
      <h2>天工系统</h2>
      <div class="page-header-actions">
        <button class="btn" data-testid="refresh-btn" @click="load">刷新</button>
      </div>
    </div>

    <div class="page-body">
      <div class="tabs">
        <button class="tab" :class="{ active: activeTab === 'pairs' }" data-testid="tiangong-tab-pairs" @click="activeTab = 'pairs'">知识库列表</button>
        <button class="tab" :class="{ active: activeTab === 'task' }" data-testid="tiangong-tab-task" @click="activeTab = 'task'">生成任务</button>
        <button class="tab" :class="{ active: activeTab === 'kb' }" data-testid="tiangong-tab-kb" @click="activeTab = 'kb'">配对</button>
      </div>

      <div v-if="loading" style="text-align: center; padding: var(--space-8);">
        <div class="spinner spinner-lg" style="margin: 0 auto;"></div>
      </div>

      <template v-else-if="!available">
        <div class="card">
          <div class="card-body">
            <p class="empty-state" data-testid="tiangong-unavailable" style="margin: 0;">
              天工引擎未装配（tiangong feature 未编译或网关版本较旧）——生成管理面不可用。
            </p>
          </div>
        </div>
      </template>

      <template v-else>
        <!-- TAB1 知识库列表 -->
        <template v-if="activeTab === 'pairs'">
          <div class="card" style="margin-bottom: var(--space-4);">
            <div class="card-body">
              <p style="font-size: var(--text-sm); color: var(--text-secondary); margin: 0;">
                天工 = 把项目内缺失的引导文件（AGENTS.md / CLAUDE.md / TIANGONG.md）生成到知识库目录的镜像副本，
                AI 经指针声明或全文注入按需阅读。配对（项目目录 ↔ 知识库目录）按<strong>作用域</strong>存放——
                主工作区一份、每个注册项目各一份（各自 config.knowledge.json 互不干扰），
                在<strong>配对</strong>TAB 中切换作用域维护。
              </p>
              <p style="font-size: var(--text-sm); color: var(--text-secondary); margin: var(--space-2) 0 0;">
                <strong>适用场景</strong>——代码仓库与文档/知识库希望<strong>分库存放</strong>（文档独立管理、发布或共享，代码树不被
                .md 淹没），又要求两者保持<strong>目录级对应</strong>的项目：一层配对即一层对应，知识库随代码演进反复重建，互不污染。
              </p>
              <p style="font-size: var(--text-sm); color: var(--text-secondary); margin: var(--space-2) 0 0;">
                <strong>为什么可信</strong>——LLM 直接写全局文档准确性低，天工因此不让模型自由发挥：生成是<strong>程序化流水线</strong>
                （引擎扫描盘点 → 模型逐文件摘要 → 自底向上综合），目录骨架与文件清单由程序产生，模型只做叶子级摘要——
                结构准确性靠程序保证。配合版本锚定 + git diff 增量（重建不漂移）与预算保险丝（大仓库拆多次授权跑完），
                本质是 bot 框架下的目录级镜像，而非「AI 写文章」。
              </p>
            </div>
          </div>

          <p v-if="!pairs.length" class="empty-state" data-testid="tiangong-empty">
            尚无知识库配对——请在「配对」TAB 中选择作用域，添加项目目录与知识库目录。
          </p>

          <div
            v-for="(p, i) in pairs"
            :key="pairScopeId(p) + ':' + p.code_root"
            class="card pair-card"
            :data-testid="`pair-card-${i}`"
          >
            <div class="card-body">
              <div class="pair-head">
                <span
                  class="chip st-muted"
                  :data-testid="`pair-scope-${i}`"
                  :title="pairScopeDisabled(p) ? '该作用域知识库功能未启用——到「配对」TAB 启用后可生成' : `配对存放在 ${pairScopeName(p)} 作用域`"
                >{{ pairScopeName(p) }}</span>
                <strong class="pair-root" :title="p.code_root">{{ p.code_root }}</strong>
                <span class="chip" :class="statusCls(p.status)" :data-testid="`pair-status-${i}`">{{ statusLabel(p.status) }}</span>
                <span v-if="p.is_running" class="chip st-running" :data-testid="`pair-running-${i}`">{{ phaseLabel(p.phase) }}</span>
                <span class="chip st-muted">{{ p.tiangong_load === 'full' ? '全文注入' : '指针声明' }}</span>
              </div>
              <div class="pair-meta">
                <span>知识库：<code :title="p.info_root">{{ p.info_root }}</code></span>
                <span>版本 v{{ p.version }}</span>
                <span v-if="p.anchored_commit" :data-testid="`pair-anchor-${i}`">锚 <code>{{ p.anchored_commit.slice(0, 10) }}</code><span v-if="p.anchored_dirty" class="anchor-dirty">（有未提交改动）</span></span>
                <span v-else :data-testid="`pair-no-anchor-${i}`">无版本锚定</span>
                <span :data-testid="`pair-progress-${i}`">{{ p.files_done }} 文件 / {{ p.files_gap }} 缺口</span>
                <span>生成于 {{ fmtTime(p.generated_at) }}</span>
              </div>
              <div class="pair-actions">
                <button
                  class="btn btn-primary"
                  :data-testid="`pair-generate-${i}`"
                  :disabled="p.is_running || actionBusy || pairScopeDisabled(p)"
                  :title="pairScopeDisabled(p)
                    ? `作用域「${pairScopeName(p)}」知识库功能未启用——到「配对」TAB 切换到该作用域打开总开关后可生成`
                    : RESUMABLE.includes(p.status) ? '存在可续跑任务：重新生成将作废停车进度（点击后需确认）' : ''"
                  @click="doGenerate(p, 'full')"
                >生成</button>
                <button
                  class="btn"
                  :data-testid="`pair-incremental-${i}`"
                  :disabled="p.is_running || actionBusy || !p.anchored_commit || pairScopeDisabled(p)"
                  :title="pairScopeDisabled(p)
                    ? `作用域「${pairScopeName(p)}」知识库功能未启用`
                    : p.anchored_commit ? '基于版本锚 diff 增量更新' : '无版本锚定（首次生成后可用）'"
                  @click="doGenerate(p, 'incremental')"
                >增量更新</button>
                <button
                  v-if="RESUMABLE.includes(p.status)"
                  class="btn"
                  :data-testid="`pair-resume-${i}`"
                  :disabled="p.is_running || actionBusy"
                  @click="doResume(p)"
                >继续</button>
                <button
                  v-if="p.is_running"
                  class="btn danger"
                  :data-testid="`pair-cancel-${i}`"
                  @click="doCancel(p)"
                >取消</button>
                <button class="btn" :data-testid="`pair-inspect-${i}`" @click="taskRoot = p.code_root; activeTab = 'task'">查看任务</button>
              </div>
            </div>
          </div>
        </template>

        <!-- TAB2 生成任务 -->
        <template v-else-if="activeTab === 'task'">
          <div class="card" style="margin-bottom: var(--space-4);">
            <div class="card-body task-pick">
              <div class="task-pick-row">
                <label class="form-label" for="task-root-select">项目代码根</label>
                <select id="task-root-select" v-model="taskRoot" class="form-input" data-testid="task-root-select">
                  <option v-if="!pairs.length" value="">（尚无配对）</option>
                  <option v-for="p in pairs" :key="p.code_root" :value="p.code_root">{{ p.code_root }}</option>
                </select>
                <button
                  class="btn"
                  data-testid="task-open-code"
                  :disabled="!taskPair"
                  title="在系统文件管理器中打开项目目录"
                  @click="openPairDir('code')"
                >打开项目</button>
              </div>
              <div class="task-pick-row">
                <span class="form-label">知识库目录</span>
                <code v-if="taskPair" class="task-info-root" :title="taskPair.info_root" data-testid="task-info-root">{{ taskPair.info_root }}</code>
                <span v-else class="task-info-root task-info-none" data-testid="task-info-root">—</span>
                <button
                  class="btn"
                  data-testid="task-open-info"
                  :disabled="!taskPair"
                  title="在系统文件管理器中打开知识库目录"
                  @click="openPairDir('info')"
                >打开天工库</button>
              </div>
            </div>
          </div>

          <p v-if="!taskRoot" class="empty-state" data-testid="task-empty">
            尚无配对可选——请先在「配对」TAB 中添加项目目录与知识库目录。
          </p>

          <template v-else>
            <div class="card" style="margin-bottom: var(--space-4);" data-testid="task-status-card">
              <div class="card-header">
                <strong>任务状态</strong>
                <span v-if="meta" class="chip" :class="statusCls(meta.status)" data-testid="task-status">{{ statusLabel(meta.status) }}</span>
                <!-- 相位 chip：运行+停车态显示（停车在哪一相是续跑决策信息）；idle/done 与状态冗余不显示 -->
                <span
                  v-if="meta && meta.phase && meta.phase !== 'idle' && meta.phase !== 'done'"
                  class="chip"
                  :class="taskRunning ? 'st-running' : ''"
                  data-testid="task-phase"
                >{{ phaseLabel(meta.phase) }}</span>
              </div>
              <div class="card-body">
                <p v-if="statusError && !meta" class="empty-state" data-testid="task-not-generated" style="margin: 0;">
                  {{ statusError }}——回到「知识库列表」点「生成」发起。
                </p>
                <template v-else-if="meta">
                  <div class="meta-grid">
                    <span>版本：<strong>v{{ meta.version }}</strong></span>
                    <span>文件：<strong>{{ meta.files.done.length }}</strong> 完成</span>
                    <span>缺口：<strong data-testid="task-gap-count">{{ meta.files.gap.length }}</strong></span>
                    <span>模型：{{ meta.model || '—' }}</span>
                    <span>生成于：{{ fmtTime(meta.generated_at) }}</span>
                    <span v-if="meta.anchored_commit">锚点：<code>{{ meta.anchored_commit.slice(0, 10) }}</code><span v-if="meta.anchored_dirty" class="anchor-dirty" data-testid="task-anchor-dirty">（锚定时有未提交改动，不进增量）</span></span>
                    <span v-if="meta.pause_reason" class="pause-reason" data-testid="task-pause-reason">停车原因：<strong>{{ meta.pause_reason }}</strong>（点「继续」可续跑）</span>
                  </div>

                  <div v-if="meta.files.gap.length" class="gap-block">
                    <div class="section-title">缺口清单（重试耗尽；下次增量自然重试）</div>
                    <ul class="gap-list" data-testid="task-gap-list">
                      <li v-for="g in meta.files.gap" :key="g.path">
                        <code>{{ g.path }}</code>
                        <span class="gap-reason">{{ g.reason }}</span>
                      </li>
                    </ul>
                  </div>

                  <div v-if="meta.history.length" class="gap-block">
                    <div class="section-title">生成历史</div>
                    <div class="table-wrap">
                      <table class="table history-table" data-testid="task-history">
                        <thead>
                          <tr><th>时间</th><th>代</th><th>模式</th><th>结果</th><th>文件</th><th>缺口</th></tr>
                        </thead>
                        <tbody>
                          <tr v-for="(h, hi) in meta.history" :key="hi">
                            <td>{{ fmtTime(h.at) }}</td>
                            <td>v{{ h.version }}</td>
                            <td>{{ OUTCOME_LABEL[h.mode] ?? h.mode }}</td>
                            <td>{{ OUTCOME_LABEL[h.outcome] ?? h.outcome }}</td>
                            <td>{{ h.files_done }}</td>
                            <td>{{ h.gap }}</td>
                          </tr>
                        </tbody>
                      </table>
                    </div>
                  </div>

                  <div class="pair-actions">
                    <button v-if="taskRunning" class="btn danger" data-testid="task-cancel" @click="taskPair && doCancel(taskPair)">取消任务</button>
                    <button
                      v-if="!taskRunning && meta && RESUMABLE.includes(meta.status)"
                      class="btn"
                      data-testid="task-resume"
                      :disabled="actionBusy"
                      @click="taskPair && doResume(taskPair)"
                    >续跑</button>
                    <button
                      v-if="!taskRunning && meta"
                      class="btn"
                      data-testid="task-incremental"
                      :disabled="actionBusy || !meta.anchored_commit"
                      :title="meta.anchored_commit ? '基于版本锚 diff 增量更新' : '无版本锚定（首次生成后可用）'"
                      @click="taskPair && doGenerate(taskPair, 'incremental')"
                    >增量更新</button>
                  </div>
                </template>
              </div>
            </div>

            <div class="card" style="margin-bottom: var(--space-4);" data-testid="task-backups-card">
              <div class="card-header">
                <strong>历史备份</strong>
                <span class="chip st-muted">全量重建 / 恢复前自动 zip 备份（保留最近 5 份）</span>
              </div>
              <div class="card-body">
                <p v-if="backupsError" class="empty-state" data-testid="task-backups-error" style="margin: 0;">{{ backupsError }}</p>
                <p v-else-if="!backups.length" class="empty-state" data-testid="task-backups-empty" style="margin: 0;">
                  暂无备份——首次全量重建时自动创建（位于工作区 logs/tiangong/backups/）。
                </p>
                <div v-else class="table-wrap">
                  <table class="table history-table" data-testid="task-backups-table">
                    <thead>
                      <tr><th>备份文件</th><th>版本</th><th>时间</th><th>大小</th><th>归属</th><th></th></tr>
                    </thead>
                    <tbody>
                      <tr v-for="(b, bi) in backups" :key="b.archive" :data-testid="`backup-row-${bi}`">
                        <td class="bk-name" :title="b.archive"><code>{{ b.archive }}</code></td>
                        <td>{{ b.version != null ? `v${b.version}` : '—' }}</td>
                        <td>{{ fmtBackupTime(b.created_at) }}</td>
                        <td>{{ fmtSize(b.size_bytes) }}</td>
                        <td>
                          <span v-if="b.matched_code_root" :title="b.matched_code_root">{{ b.matched_code_root.split(/[\\/]/).pop() }}</span>
                          <span
                            v-else
                            class="chip st-warn"
                            data-testid="backup-orphan"
                            title="该备份缺少归属记录，或原配对已失效"
                          >归属待确认</span>
                        </td>
                        <td class="bk-actions">
                          <button
                            class="btn"
                            :disabled="backupBusy || isOrphan(b)"
                            :title="isOrphan(b) ? '无法确认备份归属，无法恢复' : '恢复此备份（覆盖当前知识库目录，当前库先自动备份）'"
                            @click="doBackupRestore(b)"
                          >恢复</button>
                          <button class="btn danger" :disabled="backupBusy" @click="doBackupDelete(b)">删除</button>
                        </td>
                      </tr>
                    </tbody>
                  </table>
                </div>
              </div>
            </div>

            <div class="card" data-testid="task-feed-card">
              <div class="card-header"><strong>实时事件</strong><span class="chip st-muted">tiangong_event</span></div>
              <div class="card-body">
                <p v-if="!feed.length" class="empty-state" data-testid="task-feed-empty" style="margin: 0;">
                  暂无事件——发起生成后，任务进度（相位/逐文件/完成）在此实时滚动。
                </p>
                <ul v-else class="feed-list" data-testid="task-feed">
                  <li v-for="(f, fi) in feed" :key="fi" class="feed-row">
                    <span class="feed-time">{{ fmtTime(f.at) }}</span>
                    <span class="feed-kind" :class="{ 'feed-bad': f.kind === 'file_gap' || f.kind === 'failed' }">{{ f.text }}</span>
                  </li>
                </ul>
              </div>
            </div>
          </template>
        </template>

        <!-- TAB3 配对（knowledge.get/set 一等编辑面；按作用域分档维护） -->
        <template v-else-if="activeTab === 'kb'">
          <div class="card" data-testid="kbtab-card">
            <div class="card-body">
              <div class="kb-scope-row">
                <label class="form-label" for="kb-scope-select">配置作用域</label>
                <select
                  id="kb-scope-select"
                  v-model="kbActiveScope"
                  class="form-input"
                  data-testid="kb-scope-select"
                  @change="onKbScopeChange"
                >
                  <option v-for="s in kbScopes" :key="s.id" :value="s.id">{{ s.name }}</option>
                </select>
                <span class="hint" style="margin: 0;">每份作用域独立的 config.knowledge.json——主工作区与各项目互不干扰。</span>
              </div>

              <p class="hint">
                知识库 = 项目引导文件（AGENTS.md / CLAUDE.md / TIANGONG.md）的知识库镜像。<strong>以知识库为主</strong>：
                镜像里已有的文件，AI 读写的都是镜像副本（本地旧副本不再被读取）；镜像里没有的文件，AI 读仍走本地，
                首次写入（write_file）会在镜像侧创建，编辑已有本地副本（edit_file）需先用 write_file 写入镜像侧。
                AI 会在上下文里看到「本项目存在天工引导文件」的提示并按需自行阅读。
              </p>

              <template v-if="kbSupported">
                <label class="form-switch">
                  <input v-model="kbEnabled" type="checkbox" data-testid="kbtab-enabled" />
                  <span>启用知识库重定向（{{ kbActiveScope === 'main' ? '主工作区' : '项目' }}作用域总开关，默认关闭）</span>
                </label>

                <div v-if="kbPairs.length" class="pair-list">
                  <div v-for="(p, i) in kbPairs" :key="i" class="kbtab-row" data-testid="kbtab-pair">
                    <div class="kbtab-fields">
                      <div class="form-group">
                        <label class="form-label">项目目录（代码根）</label>
                        <input
                          v-model="p.code_root"
                          class="form-input"
                          list="kb-dir-options"
                          placeholder="如 C:\works\proj（绝对路径）"
                        />
                      </div>
                      <div class="form-group">
                        <label class="form-label">知识库目录（信息根）</label>
                        <input
                          v-model="p.info_root"
                          class="form-input"
                          placeholder="镜像引导文件的存放目录（绝对路径）"
                        />
                      </div>
                      <div class="form-group">
                        <label class="form-label">TIANGONG 注入模式</label>
                        <select v-model="p.tiangong_load" class="form-input">
                          <option value="pointer">指针声明（只提示存在，AI 按需读）</option>
                          <option value="full">全文注入（根层生效时全文进上下文）</option>
                        </select>
                      </div>
                    </div>
                    <button class="pair-remove" type="button" title="删除该配对" :data-testid="`kbtab-remove-${i}`" @click="kbRemovePair(i)">✕</button>
                  </div>
                </div>
                <p v-else class="hint muted-hint">尚未配置任何配对——点击下方按钮添加。</p>
                <datalist id="kb-dir-options">
                  <option v-for="d in kbDirOptions" :key="d" :value="d" />
                </datalist>
                <button class="btn add-pair-btn" type="button" data-testid="kbtab-add" @click="kbAddPair">＋ 添加配对</button>

                <div class="notes">
                  <p>· 声明扫描粒度：项目根目录 + 一级子目录（更深层级请写进 TIANGONG 内容引导 AI）。</p>
                  <p>· 声明注入与路径重定向：保存后热生效，无需重启。</p>
                  <p>· 配对目录（项目目录 + 知识库目录）的围栏放行：重启网关后生效。</p>
                  <p>· 项目目录不得与主工作区重叠（镜像面不吃主工作区）；知识库目录路径不能已被文件占用。</p>
                  <p class="kb-config-path" :title="kbInfo?.config_path" data-testid="kbtab-path">配置文件：{{ kbInfo?.config_path || '—' }}</p>
                </div>
                <div v-if="kbError" class="inline-error" data-testid="kbtab-error">{{ kbError }}</div>
                <div class="kbtab-actions">
                  <button class="btn btn-primary" :disabled="kbBusy || kbLoading" data-testid="kbtab-save" @click="kbSave">
                    {{ kbBusy ? '保存中…' : '保存配对' }}
                  </button>
                </div>
              </template>
              <p v-else class="empty-state" data-testid="kbtab-unsupported" style="margin: 0;">
                知识库配置面不可用（网关版本较旧或 knowledge.get 缺席）——配对编辑不可用。
              </p>
            </div>
          </div>
        </template>
      </template>
    </div>
  </div>
</template>

<style scoped>
.pair-card {
  margin-bottom: var(--space-3);
}
/* —— TAB3 作用域选择（2026-12-07 发现①）—— */
.kb-scope-row {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  margin-bottom: var(--space-3);
}
.kb-scope-row .form-label {
  margin: 0;
  white-space: nowrap;
}
.kb-scope-row .form-input {
  width: auto;
  min-width: 180px;
}
/* —— TAB3 配对编辑器（KnowledgeSettingsModal 同族布局，全页加宽）—— */
.hint {
  font-size: var(--text-sm);
  color: var(--text-secondary);
  margin: 0 0 var(--space-3);
}
.form-switch {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 13px;
  margin: 8px 0 12px;
  cursor: pointer;
}
.pair-list {
  display: flex;
  flex-direction: column;
  gap: 10px;
  margin-bottom: 10px;
}
.kbtab-row {
  display: flex;
  align-items: flex-start;
  gap: 8px;
  padding: 12px;
  border: 1px solid var(--border);
  border-radius: 6px;
  background: var(--bg-primary);
}
.kbtab-fields {
  flex: 1;
  display: grid;
  grid-template-columns: minmax(220px, 1fr) minmax(220px, 1fr) minmax(180px, 240px);
  gap: 8px 12px;
}
.kbtab-fields .form-group {
  margin-bottom: 0;
}
.pair-remove {
  background: none;
  border: 1px solid var(--border);
  border-radius: 4px;
  color: var(--text-muted);
  cursor: pointer;
  padding: 2px 8px;
}
.pair-remove:hover {
  color: var(--danger, #e05252);
  border-color: var(--danger, #e05252);
}
.add-pair-btn {
  margin-bottom: 12px;
}
.muted-hint {
  margin-bottom: 8px;
}
.notes {
  font-size: 11px;
  color: var(--text-muted);
  line-height: 1.7;
  border-top: 1px dashed var(--border);
  padding-top: 8px;
}
.notes p {
  margin: 0;
}
.kb-config-path {
  word-break: break-all;
}
.inline-error {
  margin-top: 10px;
  padding: 8px 10px;
  border: 1px solid var(--danger, #e05252);
  border-radius: 6px;
  color: var(--danger, #e05252);
  font-size: var(--text-sm);
}
.kbtab-actions {
  margin-top: var(--space-4);
}
@media (max-width: 900px) {
  .kbtab-fields {
    grid-template-columns: 1fr;
  }
}

.pair-head {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  margin-bottom: 6px;
}
.pair-root {
  font-size: var(--text-sm);
  word-break: break-all;
}
.pair-meta {
  display: flex;
  gap: 14px;
  flex-wrap: wrap;
  font-size: var(--text-xs);
  color: var(--text-secondary);
  margin-bottom: 10px;
}
.pair-meta code {
  word-break: break-all;
}
.anchor-dirty {
  color: var(--warning, #f59e0b);
}
.pause-reason {
  color: var(--warning, #f59e0b);
}
.pair-actions {
  display: flex;
  gap: 8px;
  flex-wrap: wrap;
}
.task-pick {
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.task-pick-row {
  display: flex;
  align-items: center;
  gap: 10px;
  min-width: 0;
}
.task-pick-row .form-label {
  margin: 0;
  white-space: nowrap;
}
.task-pick-row select {
  flex: 1;
  min-width: 0;
}
.task-info-root {
  flex: 1;
  min-width: 0;
  word-break: break-all;
  font-size: var(--text-xs);
  color: var(--text-secondary);
}
.task-info-none {
  color: var(--text-muted);
}
.meta-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(160px, 1fr));
  gap: 6px 16px;
  font-size: var(--text-sm);
  color: var(--text-secondary);
}
.gap-block {
  margin-top: var(--space-4);
}
.section-title {
  font-size: var(--text-xs);
  color: var(--text-muted);
  margin-bottom: 6px;
}
.gap-list {
  margin: 0;
  padding-left: 18px;
  font-size: var(--text-xs);
  max-height: 180px;
  overflow-y: auto;
}
.gap-list li {
  margin-bottom: 2px;
}
.gap-reason {
  color: var(--text-muted);
  margin-left: 8px;
}
/* .history-table 基础视觉由全局 .table-wrap table 提供（2026-12-13 表格统一批） */
/* 备份表：文件名长（sanitize 前缀 + ts），窄列截断悬浮看全名；动作列不换行 */
.bk-name {
  max-width: 260px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.bk-actions {
  white-space: nowrap;
}
.bk-actions .btn {
  margin-right: 6px;
}
.feed-list {
  margin: 0;
  padding: 0;
  list-style: none;
  font-size: var(--text-xs);
  max-height: 240px;
  overflow-y: auto;
}
.feed-row {
  display: flex;
  gap: 10px;
  padding: 2px 0;
  border-bottom: 1px dashed var(--border);
}
.feed-time {
  color: var(--text-muted);
  white-space: nowrap;
}
.feed-kind {
  word-break: break-all;
}
.feed-bad {
  color: var(--danger, #e05252);
}
/* 状态 chip 配色（GoalsView 同族） */
.chip.st-running {
  background: color-mix(in srgb, var(--primary, #3b82f6) 15%, transparent);
  color: var(--primary, #3b82f6);
}
.chip.st-done {
  background: color-mix(in srgb, #22c55e 15%, transparent);
  color: #22c55e;
}
.chip.st-warn {
  background: color-mix(in srgb, #f59e0b 15%, transparent);
  color: #f59e0b;
}
.chip.st-bad {
  background: color-mix(in srgb, var(--danger, #e05252) 15%, transparent);
  color: var(--danger, #e05252);
}
.chip.st-muted {
  background: var(--bg-tertiary, rgba(128, 128, 128, 0.12));
  color: var(--text-secondary);
}
.btn.danger {
  color: var(--danger, #e05252);
  border-color: var(--danger, #e05252);
}
</style>
