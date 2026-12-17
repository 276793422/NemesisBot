<script setup lang="ts">
import { ref, computed, onMounted, onUnmounted } from 'vue'
import { useRouter } from 'vue-router'
import { useWSAPI } from '../composables/useWSAPI'
import { useToast } from '../composables/useToast'
import { useLoadError } from '../composables/useLoadError'
import LoadNotice from '../components/LoadNotice.vue'
import { uploadConfigZip, downloadConfigExport } from '../composables/useConfigBackup'
import { on, off } from '../composables/useSSE'

// 安全总览页（十层页面化 2026-11-10；⑪⑫⑬ 编号 2026-11-14 拍板；
// 2026-11-21 重指：⑬=危险闸，凭据隔离撤号列尾）：
// 闸门状态表（①…⑬ + 不占号的凭据隔离行，行跳对应页）+ 只读
// 状态区（estop/Plan/Full Access/免打扰——用户拍板 2：总览只显示状态，
// 操作面留侧栏/ChatPanel/审批页）+ 全局总闸（重启网关生效，编辑走设置页）+
// 审计链校验 + 高级 JSON 编辑器（自旧 SecurityView 迁移，唯一写入口）。
//
// 数据面 = `security.overview` 聚合快照（只读）+ `security.config.get`
// （JSON 编辑器载体）。层开关语义为 raw 投影（缺席=启用），展示不再二次
// 猜测；生效时机（含总闸）一律「重启网关生效」（BUG-20261126-099：
// 总闸是装配期快照——插件装配点唯一、运行期旗标零写者，并非热生效）。

const { request } = useWSAPI()
const toast = useToast()
const router = useRouter()

const loading = ref(true)
const overview = ref<any>(null)
const config = ref<any>({})
const editing = ref(false)
const editConfig = ref('')

const layers = computed(() => overview.value?.layers ?? {})
const intercepts = computed(() => overview.value?.intercepts ?? { total: 0, denied: 0, by_policy: {} })
const chain = computed(() => overview.value?.chain ?? { present: false, segments: 0 })

// ── 十层行注册表 ─────────────────────────────────────────────────────
interface LayerRow {
  num: string
  title: string
  to: string
  status: () => { label: string; tone: 'on' | 'off' | 'na' | 'warn' }
  summary: () => string
}

const ROWS: LayerRow[] = [
  {
    num: '①',
    title: '注入检测',
    to: '/security/layer/injection',
    status: () => pick(layers.value.injection?.enabled, '已启用', '已关闭'),
    summary: () => `判定阈值 ${layers.value.injection?.threshold ?? 0.7}${layers.value.injection?.threshold_configured ? '' : '（默认）'}`,
  },
  {
    num: '②',
    title: '命令守卫',
    to: '/security/layer/command',
    status: () => pick(layers.value.command_guard?.enabled, '已启用', '已关闭'),
    summary: () => `内置黑名单硬拦危险命令 · 事件 ${policyCount('command_guard')} 条`,
  },
  {
    num: '③',
    title: 'ABAC 访问控制',
    to: '/security/layer/abac',
    status: () => ({ label: '常驻', tone: 'on' }),
    summary: () => '六族规则策略引擎（随总闸，无独立开关）· 事件 ' + policyCount('abac') + ' 条',
  },
  {
    num: '④',
    title: '凭据扫描',
    to: '/security/layer/credential',
    status: () => pick(layers.value.credential?.enabled, '已启用', '已关闭'),
    summary: () => `内置 35 条规则 · vault 引用豁免 · 事件 ${policyCount('credential_scanner')} 条`,
  },
  {
    num: '⑤',
    title: 'DLP 防泄漏',
    to: '/security/layer/dlp',
    status: () => pick(layers.value.dlp?.enabled, '已启用', '已关闭'),
    summary: () => {
      const d = layers.value.dlp ?? {}
      const n = (d.rules ?? []).length
      return `处置 ${d.action || 'block'}（高置信） · 规则${n ? ` ${n} 条（过滤）` : ' 全部 38 条'}`
    },
  },
  {
    num: '⑥',
    title: 'SSRF 防护',
    to: '/security/layer/ssrf',
    status: () => pick(layers.value.ssrf?.enabled, '已启用', '已关闭'),
    summary: () => {
      const n = (layers.value.ssrf?.allowed_hosts ?? []).length
      return `内网/环回目标拦截 · 白名单 ${n} 项`
    },
  },
  {
    num: '⑦',
    title: '病毒扫描',
    to: '/scanner',
    status: () => {
      const s = overview.value?.scanner ?? {}
      if (!s.enabled) return { label: '已关闭', tone: 'off' }
      if ((s.enabled_count ?? 0) > 0 && (s.ready_count ?? 0) === 0) return { label: '未就绪', tone: 'warn' }
      return { label: '已启用', tone: 'on' }
    },
    summary: () => {
      const s = overview.value?.scanner ?? {}
      return `引擎 ${s.total ?? 0} 个 · 启用 ${s.enabled_count ?? 0} · 就绪 ${s.ready_count ?? 0}`
    },
  },
  {
    num: '⑧',
    title: '审计链',
    to: '/security/layer/audit',
    status: () => pick(layers.value.audit?.log_file_enabled, '已启用', '已关闭'),
    summary: () => `日志文件 ${layers.value.audit?.log_file_enabled ? '开' : '关'} · Merkle 链 ${layers.value.audit?.chain_enabled ? `开（${chain.value.segments} 段）` : '关'}`,
  },
  {
    num: '⑨',
    title: '沙盒隔离',
    to: '/sandbox',
    status: () => {
      const e = overview.value?.executor ?? {}
      if (!e.available) return { label: '不可用', tone: 'na' }
      if (e.enabled && e.sandbox) return { label: '已启用', tone: 'on' }
      return { label: '已关闭', tone: 'off' }
    },
    summary: () => {
      const e = overview.value?.executor ?? {}
      return e.enabled ? (e.sandbox ? 'Sandboxie 盒级隔离（Layer 2）' : '子进程剥离（Layer 1，未套盒）') : '执行体隔离未开启（config executor.enabled）'
    },
  },
  {
    num: '⑩',
    title: '虚拟化',
    to: '/vm',
    status: () => {
      const e = overview.value?.executor ?? {}
      if (!e.available) return { label: '不可用', tone: 'na' }
      return e.vm ? { label: '已启用', tone: 'on' } : { label: '已关闭', tone: 'off' }
    },
    summary: () => '桌面级 VM 执行环境（config executor.vm.enabled）',
  },
  {
    num: '⑪',
    title: 'Guardian 二审',
    to: '/security/guardian',
    status: () => {
      const m = overview.value?.guardian?.mode
      if (!m || m === 'off') return { label: '未开启', tone: 'na' }
      return { label: m === 'critical' ? 'CRITICAL 全审' : 'HIGH+ 预筛', tone: 'on' }
    },
    summary: () => '高危操作 LLM 语义二审（config security.guardian_mode）',
  },
  {
    num: '⑫',
    title: '人工审批',
    to: '/security/approval',
    status: () => {
      const a = overview.value?.approvals ?? {}
      return a.injected ? { label: '已装配', tone: 'on' } : { label: '未装配', tone: 'na' }
    },
    summary: () => '高危操作人工审批卡（「总是允许」记忆规则表可免重复确认）',
  },
  {
    num: '⑬',
    title: '危险闸',
    to: '/security/hard-gates',
    status: () => {
      const d = overview.value?.exec_deny ?? {}
      if (!d.available) return { label: '不可读', tone: 'na' }
      // 总开关（2026-12-09）：关 = 词表整表不拦截（仅追加规则仍生效），
      // 行状态诚实翻红，不得显示「N/42 条生效」假绿。
      if (d.deny_enabled === false) return { label: '已关闭', tone: 'off' }
      if (d.custom_replacement) return { label: '自定义词表', tone: 'warn' }
      return { label: `${(d.total ?? 0) - (d.disabled ?? 0)}/${d.total ?? 0} 条生效`, tone: 'on' }
    },
    summary: () => 'exec 工具内容级词表：内置规则逐条开关 + 自定义正则追加',
  },
  {
    num: '',
    title: '凭据隔离',
    to: '/vault',
    status: () => {
      const v = overview.value?.vault ?? {}
      return v.exists ? { label: '已初始化', tone: 'on' } : { label: '未初始化', tone: 'na' }
    },
    summary: () => '凭据加密托管（工具凭据槽注入，明文 key 不进提示词）——基础设施面，不占闸号',
  },
]

function pick(on: unknown, onLabel: string, offLabel: string): { label: string; tone: 'on' | 'off' } {
  return on ? { label: onLabel, tone: 'on' } : { label: offLabel, tone: 'off' }
}

function policyCount(policy: string): number {
  return intercepts.value.by_policy?.[policy]?.total ?? 0
}

function rowStatus(row: LayerRow) {
  return row.status()
}

// ── 只读状态区（用户拍板 2：总览只显示状态，操作面别处）──────────────
const estop = computed(() => overview.value?.estop ?? { injected: false })
const planMode = computed(() => overview.value?.plan_mode ?? { available: false, mode: null })
const editor = computed(() => overview.value?.editor ?? { injected: false })
const approvals = computed(() => overview.value?.approvals ?? { injected: false })
const signature = computed(() => overview.value?.signature ?? { injected: false })
const globalSwitch = computed(() => overview.value?.global ?? { available: false })

function modeLabel(mode: unknown): string {
  if (mode === 'plan') return 'Plan（只读）'
  if (mode === 'build') return 'Build'
  return String(mode ?? '--')
}

// ── #60 安全态势段（W3 批一收尾 2026-12-05）：趋势 / 计数 / 时间线 /
// 处置联动 / 端点占位。数据全部来自 security.overview 新增段（零新增
// 命令）；事件时间线初值 = events_timeline（jsonl 回放），SSE
// security_alert 实时 prepend（与 AppLayout 告警条同源载荷）。 ──
const alerts = computed(() => overview.value?.alerts ?? { total: 0, by_kind: {}, by_level: {}, by_day: {} })
const trends = computed<any[]>(() => overview.value?.trends?.days ?? [])
const quarantine = computed(() => overview.value?.quarantine ?? { available: false, count: null })
const evalInfo = computed(() => overview.value?.eval ?? { total_reports: 0, by_conclusion: {}, latest: null })
const responseActions = computed<any[]>(() => overview.value?.response_actions ?? [])
const endpoint = computed(() => overview.value?.endpoint ?? { available: false, note: '' })
// 合规增强包门控（批 0 编译裁剪 2026-12-06）：VITE_FEATURE_SECURITY_COMPLIANCE
// !== 'false' = 默认包含；customize 裁剪态（'false'）下 W3-W6 增量面板
//（端点健康 + 处置联动）tree-shake 掉，基础视图保留。
const complianceEnabled = import.meta.env.VITE_FEATURE_SECURITY_COMPLIANCE !== 'false'
// ── #13 模型端点健康（W3 批二 2026-12-05）：动态失败率快照（overview
// endpoint.health 段，LLM 主通道调用出口埋点自动积累）+ 按需静态探测
// （endpoint.probe：scheme 面 + 可达性）。──
const endpointModels = computed<any[]>(() => endpoint.value?.health?.models ?? [])
const endpointProbing = ref(false)
const endpointProbeResult = ref<any>(null)

async function probeEndpoint() {
  endpointProbing.value = true
  try {
    endpointProbeResult.value = await request('security', 'endpoint.probe')
  } catch (e: any) {
    toast.error('端点探测失败: ' + e)
  } finally {
    endpointProbing.value = false
  }
}

function endpointStatusLabel(s?: string): string {
  return s === 'pass' ? '正常' : s === 'warn' ? '明文' : s === 'fail' ? '异常' : '信息'
}

function endpointStatusTone(s?: string): string {
  if (s === 'pass') return 'tone-on'
  if (s === 'warn') return 'tone-warn'
  if (s === 'fail') return 'tone-off'
  return 'tone-na'
}
// ── 国标批 3（2026-12-06）：投诉举报通道（6.4）+ 服务透明度公开页（6.2）。
// 数据面 = feedback.* / transparency.* WSAPI；裁剪态（compliance off）模块
// 整体缺席，本段 UI 随 v-if="complianceEnabled" 编译期剔除。──
interface FeedbackEntry {
  id: string
  category: string
  content: string
  source: string
  status: string
  created_ts_ms: number
  deadline_ts_ms: number
  resolved_ts_ms: number | null
  note: string | null
  overdue: boolean
}
const feedbackEntries = ref<FeedbackEntry[]>([])
const feedbackStats = ref<{ total: number; pending: number; overdue: number }>({
  total: 0,
  pending: 0,
  overdue: 0,
})
const feedbackDeadline = ref(72)
const fbCategory = ref('投诉')
const fbContent = ref('')
const fbSubmitting = ref(false)

// BUG-20261218-005：加载失败 = 显式错误态（读失败渲染成「台账 0 条」= 虚假清洁陈述，缺省基底上的保存覆盖真实配置）。
const { error: feedbackLoadError, failed: feedbackBlocked, run: runFeedback } = useLoadError()
const { error: transparencyLoadError, run: runTransparency } = useLoadError()

async function loadFeedback() {
  const r = await runFeedback(() =>
    Promise.all([request('feedback', 'list'), request('feedback', 'config_get')]),
  )
  if (feedbackBlocked.value) return
  const [list, cfg] = r ?? []
  feedbackStats.value = {
    total: list?.total ?? 0,
    pending: list?.pending ?? 0,
    overdue: list?.overdue ?? 0,
  }
  feedbackEntries.value = list?.entries ?? []
  feedbackDeadline.value = cfg?.deadline_hours ?? 72
}

async function submitFeedback() {
  const content = fbContent.value.trim()
  if (!content) return
  fbSubmitting.value = true
  try {
    await request('feedback', 'submit', { category: fbCategory.value, content })
    fbContent.value = ''
    toast.success('投诉已受理，台账已留痕')
    await loadFeedback()
  } catch (e: any) {
    toast.error('提交失败: ' + e)
  } finally {
    fbSubmitting.value = false
  }
}

async function resolveFeedback(e: FeedbackEntry) {
  const note = window.prompt(`处置注记（${e.id}，可空）`) ?? ''
  try {
    await request('feedback', 'resolve', { id: e.id, note: note.trim() || undefined })
    toast.success(`${e.id} 已处置`)
    await loadFeedback()
  } catch (err: any) {
    toast.error('处置失败: ' + err)
  }
}

async function saveDeadline() {
  if (feedbackLoadError.value) return
  const hours = Number(feedbackDeadline.value)
  if (!Number.isFinite(hours) || hours < 1 || hours > 8760) {
    toast.error('处理时限须在 1..=8760 小时内')
    return
  }
  try {
    await request('feedback', 'config_set', { deadline_hours: hours })
    toast.success(`处理时限已更新为 ${hours} 小时（只影响新受理单）`)
  } catch (e: any) {
    toast.error('保存失败: ' + e)
  }
}

const transparency = ref<any>({
  enabled: false,
  service_name: '',
  operator: '',
  contact: '',
  statement: '',
  ai_disclosure: '',
  data_retention: '',
  updated_at: '',
})
const tpSaving = ref(false)

async function loadTransparency() {
  const t = await runTransparency(() => request('transparency', 'get'))
  if (transparencyLoadError.value) return
  transparency.value = t || transparency.value
}

async function saveTransparency() {
  if (transparencyLoadError.value) return
  tpSaving.value = true
  try {
    transparency.value = await request('transparency', 'set', {
      enabled: !!transparency.value.enabled,
      service_name: transparency.value.service_name ?? '',
      operator: transparency.value.operator ?? '',
      contact: transparency.value.contact ?? '',
      statement: transparency.value.statement ?? '',
      ai_disclosure: transparency.value.ai_disclosure ?? '',
      data_retention: transparency.value.data_retention ?? '',
    })
    toast.success(
      transparency.value.enabled
        ? '已保存——公开页已开启：GET /api/transparency（无需登录）'
        : '已保存——公开页保持关闭（端点 404）',
    )
  } catch (e: any) {
    toast.error('保存失败: ' + e)
  } finally {
    tpSaving.value = false
  }
}

const loopGovernance = computed(() => Number(alerts.value.by_kind?.loop_governance ?? 0))

const KIND_LABELS: Record<string, string> = {
  pipeline_intercept: '管线拦截',
  outbound_rescan_hit: '出站重扫命中',
  approval_denied: '审批拒绝',
  approval_timeout: '审批超时',
  loop_governance: '循环治理',
  estop_triggered: '急停触发',
  estop_released: '急停释放',
  memory_quarantine: '记忆隔离',
  mcp_preinstall_risk: 'MCP 装前风险',
  chain_verify_failed: '链校验失败',
  baseline_drift: '环境基线漂移',
  model_endpoint_degradation: '端点劣化',
}

function kindLabel(k: unknown): string {
  const s = String(k ?? '')
  return KIND_LABELS[s] || s || '--'
}

function levelTone(v: unknown): string {
  if (v === 'critical') return 'tone-off'
  if (v === 'high' || v === 'medium') return 'tone-warn'
  return 'tone-na'
}

function conclusionTone(c: unknown): string {
  if (c === 'risk') return 'tone-off'
  if (c === 'safe') return 'tone-on'
  return 'tone-na'
}

interface TimelineRow {
  ts: number | string | null
  kind: string
  level: string
  tool: string
  summary: string
}

const timeline = ref<TimelineRow[]>([])
const MAX_TIMELINE = 30

function rowOf(v: any): TimelineRow {
  return {
    ts: v?.ts ?? null,
    kind: String(v?.kind ?? ''),
    level: String(v?.level ?? ''),
    tool: String(v?.tool ?? v?.tool_name ?? ''),
    summary: String(v?.summary ?? ''),
  }
}

function fmtTimelineTs(ts: unknown): string {
  if (typeof ts === 'number') return new Date(ts).toLocaleString('zh-CN')
  return formatDate(typeof ts === 'string' ? ts : undefined)
}

function trendHeight(d: any): string {
  const max = Math.max(1, ...trends.value.map((x) => x.total ?? 0))
  const pct = ((d.total ?? 0) / max) * 100
  return `${Math.max(pct, d.total ? 6 : 2)}%`
}

function trendDeniedHeight(d: any): string {
  if (!d.total) return '0%'
  return `${Math.min(100, ((d.denied ?? 0) / d.total) * 100)}%`
}

function shortDay(date: unknown): string {
  const s = String(date ?? '')
  return s.length >= 10 ? s.slice(5) : s || '--'
}

// SSE 实时 prepend（载荷字段与 useSecurityAlerts 同源；仅时间线展示，
// 不动告警条）。cap 与后端 events_timeline 一致 = 30。命名 handler +
// 挂载注册 / 卸载摘除（TiangongView 同款——setup 期裸注册会在导航去回
// 时累积死 handler）。
function onSecurityAlert(data: any) {
  if (!data || typeof data !== 'object' || !data.kind) return
  timeline.value.unshift(rowOf({ ...data, ts: Date.now() }))
  if (timeline.value.length > MAX_TIMELINE) timeline.value.pop()
}

onMounted(() => on('security_alert', onSecurityAlert))
onUnmounted(() => off('security_alert', onSecurityAlert))

// ── 审计链校验（logs 模块；层页同款按钮）──────────────────────────────
const chainVerifyResult = ref<any>(null)
const chainVerifying = ref(false)

async function verifyChain() {
  chainVerifying.value = true
  chainVerifyResult.value = null
  try {
    chainVerifyResult.value = await request('logs', 'chain_verify')
  } catch (e: any) {
    toast.error('校验失败: ' + e)
  } finally {
    chainVerifying.value = false
  }
}

// ── 高级 JSON 编辑器（旧 SecurityView 迁移；唯一任意键写入口）─────────
// BUG-20261218-006：读失败 = 显式错误态 + 写入口停用（读不到现状就不许改）。
const { error: configLoadError, failed: configBlocked, run: runConfig } = useLoadError()
const { error: overviewLoadError, failed: overviewBlocked, run: runOverview } = useLoadError()
const { error: levelLoadError, failed: levelBlocked, run: runLevel } = useLoadError()
const { error: agentLoadError, failed: agentBlocked, run: runAgent } = useLoadError()

async function loadConfig() {
  const data = await runConfig(() => request('security', 'config.get'))
  if (configBlocked.value) return
  config.value = data || {}
  editConfig.value = JSON.stringify(data, null, 2)
}

async function saveConfig() {
  if (configBlocked.value) {
    toast.error('安全配置读取失败，暂不可保存——请先重试读取')
    return
  }
  try {
    const parsed = JSON.parse(editConfig.value)
    await request('security', 'config.save', parsed)
    toast.success('已保存（层开关类改动重启网关生效）')
    editing.value = false
    await Promise.all([loadConfig(), loadOverview()])
  } catch (e: any) {
    toast.error('保存失败: ' + e)
  }
}

async function loadOverview() {
  const o = await runOverview(() => request('security', 'overview'))
  if (overviewBlocked.value) return
  overview.value = o || {}
  timeline.value = ((overview.value?.events_timeline ?? []) as any[]).map(rowOf)
}

function formatDate(ts?: string): string {
  if (!ts) return '--'
  const d = new Date(ts)
  return Number.isNaN(d.getTime()) ? ts : d.toLocaleString('zh-CN')
}

// ── 页顶三卡（off 档批 2026-12-02）：档位选择器 / 配置备份 / Agent 控制 ──

// 卡 1：安全档位（security.level.get 投影 + level.set raw 单键落盘 + apply
// 走 agent 重启通道——与后端 apply_semantics 同源）。
interface LevelInfo {
  level: string
  invalid_note: string | null
  effective_enabled: boolean
  restrict_to_workspace: boolean
  apply_semantics: string
}
const levelInfo = ref<LevelInfo | null>(null)
const levelSel = ref('basic')
const levelBusy = ref(false)

const LEVELS = [
  { v: 'basic', label: 'Basic（基础）', desc: '出厂缺省：八层管线全开' },
  { v: 'standard', label: 'Standard（标准）', desc: '基础 + 配额 / 用途登记 / 预算护栏' },
  { v: 'strict', label: 'Strict（严格）', desc: '标准 + 执行体隔离 / 默认 Plan / 装前扫描强制' },
  { v: 'off', label: 'Off（关闭）', desc: '安全管线整体关闭、围栏缺省放开——仅信任本机环境时使用' },
]

async function loadLevel() {
  const d = await runLevel(() => request('security', 'level.get'))
  if (levelBlocked.value) return
  levelInfo.value = d
  if (d?.level) levelSel.value = d.level
}

async function applyLevel() {
  if (levelBlocked.value) {
    toast.error('档位读取失败，暂不可切换——请先重试读取')
    return
  }
  const target = levelSel.value
  if (!target || target === levelInfo.value?.level) return
  const msg =
    target === 'off'
      ? '确定切换到 Off（关闭）档吗？\n\n安全管线（八层 + 审批 + Guardian）将整体关闭，工作区围栏缺省放开，本机数据与系统面自担风险。'
      : `切换安全档位到 ${target}？\n\n保存后将自动重启 Agent 生效（秒级，聊天会话保留）。`
  if (!confirm(msg)) {
    levelSel.value = levelInfo.value?.level || 'basic'
    return
  }
  levelBusy.value = true
  try {
    const d = await request('security', 'level.set', { level: target, apply: true })
    if (d?.applied) {
      toast.success(`档位已切到 ${target}，Agent 已重启生效`)
    } else {
      toast.warn(`档位已保存，但未自动重启：${d?.note || 'Agent 服务未连接'}——手动启动 Agent 后生效`)
    }
    await Promise.all([loadLevel(), loadOverview()])
  } catch (e: any) {
    toast.error('切换失败: ' + (e?.message || e))
    await loadLevel()
  }
  levelBusy.value = false
}

// 卡 2：配置备份（config.export / config.import——只搬配置面不搬数据；
// 导出含明文凭据，卡片文案与 toast 双警示；导入白名单覆盖 + 自动备份。
// 2026-12-03 后补传输面：导出包下载到本机 + 浏览器选 zip 上传导入——
// 路径输入保留为服务器侧文件的备选通道）。
const expRedact = ref(false)
const expPersona = ref(true)
const exporting = ref(false)
const lastExport = ref('')
const lastExportName = ref('')
const importing = ref(false)
const importPath = ref('')
const downloading = ref(false)

const IMPORT_CONFIRM_MSG =
  '导入将按白名单覆盖本机同名配置文件（主 config.json / workspace 配置 / peers.toml / 人格四件套）。\n\n覆盖前自动备份到 logs/config_imports/（可回滚）。确定继续吗？'

async function doExport() {
  exporting.value = true
  try {
    const d = await request('config', 'export', {
      redact: expRedact.value,
      include_persona: expPersona.value,
    })
    lastExport.value = d?.saved || ''
    lastExportName.value = d?.file_name || ''
    toast.success(
      d?.redacted
        ? `已导出（脱敏 ${d?.redacted_count ?? 0} 项凭据）`
        : '已导出——包含明文凭据，请妥善保管导出文件'
    )
  } catch (e: any) {
    toast.error('导出失败: ' + (e?.message || e))
  }
  exporting.value = false
}

async function doDownload() {
  if (!lastExportName.value) return
  downloading.value = true
  try {
    await downloadConfigExport(lastExportName.value)
    toast.success('已开始下载（浏览器下载栏查看）')
  } catch (e: any) {
    toast.error('下载失败: ' + (e?.message || e))
  }
  downloading.value = false
}

/** 导入成功后的 toast + 页面刷新（路径导入与上传导入共用同一出口）。 */
async function announceImportResult(d: any) {
  const n = d?.imported?.length ?? 0
  const s = d?.skipped?.length ?? 0
  toast.success(
    `导入完成：${n} 个文件${s ? `（跳过 ${s} 个白名单外条目）` : ''}。重启 Agent 后生效（导出包若未脱敏，凭据已随包恢复）`
  )
  if ((d?.redacted_markers_resolved ?? 0) > 0) {
    toast.info(
      `脱敏包：${d.redacted_markers_resolved} 个凭据占位已按本机存量还原 / 摘除（无存量的键不落盘）`
    )
  }
  await Promise.all([loadLevel(), loadOverview(), loadConfig()])
}

async function doImport() {
  const p = importPath.value.trim()
  if (!p) return
  if (!confirm(IMPORT_CONFIRM_MSG)) return
  importing.value = true
  try {
    const d = await request('config', 'import', { path: p })
    await announceImportResult(d)
  } catch (e: any) {
    toast.error('导入失败: ' + (e?.message || e))
  }
  importing.value = false
}

/** 浏览器选 zip → 上传 → import（返回的服务器路径直接喂 WSAPI）。 */
async function onImportFile(e: Event) {
  const input = e.target as HTMLInputElement
  const f = input.files?.[0]
  input.value = '' // 允许重选同一文件
  if (!f) return
  if (!confirm(IMPORT_CONFIRM_MSG)) return
  importing.value = true
  try {
    const up = await uploadConfigZip(f)
    const d = await request('config', 'import', { path: up.path })
    await announceImportResult(d)
  } catch (e: any) {
    toast.error('导入失败: ' + (e?.message || e))
  }
  importing.value = false
}

// 卡 3：Agent 控制（复刻概览页同款 agent.status/start/stop——按磁盘
// config 重建 AgentLoop，是档位切换 / 导入配置的生效通道）。
const agentRunning = ref(true)
const agentLoading = ref(false)

async function loadAgentStatus() {
  const data = await runAgent(() => request('agent', 'status'))
  if (agentBlocked.value) return
  agentRunning.value = data?.running ?? true
}

/** 状态不可读时开关 = 重读（不按假状态启停 Agent）。 */
function onAgentToggle() {
  if (agentBlocked.value) {
    loadAgentStatus()
    return
  }
  return agentRunning.value ? stopAgent() : startAgent()
}

async function startAgent() {
  if (agentBlocked.value) return
  agentLoading.value = true
  try {
    const data = await request('agent', 'start')
    if (data?.started) {
      agentRunning.value = true
      toast.success('Agent 已启动，配置已重新加载')
      loadAgentStatus()
    }
  } catch (e: any) {
    toast.error('启动失败: ' + (e?.message || e))
  }
  agentLoading.value = false
}

async function stopAgent() {
  if (agentBlocked.value) return
  if (!confirm('确定停止 Agent Loop 吗？\n\nGateway 和 Web UI 将继续运行，但 Agent 将暂停处理消息。')) return
  agentLoading.value = true
  try {
    const data = await request('agent', 'stop')
    if (data?.stopped) {
      agentRunning.value = false
      toast.success('Agent 已停止，组件已卸载')
    }
  } catch (e: any) {
    toast.error('停止失败: ' + (e?.message || e))
  }
  agentLoading.value = false
}

onMounted(async () => {
  await Promise.all([loadOverview(), loadConfig(), loadLevel(), loadAgentStatus()])
  // 国标批 3：投诉台账 + 透明度配置（读失败 → 各自面板显式错误态）
  await Promise.all([loadFeedback(), loadTransparency()])
  loading.value = false
})
</script>

<template>
  <div class="page-security-overview">
    <div class="page-header">
      <h2>安全</h2>
      <span class="layer-status" :class="globalSwitch.available ? (globalSwitch.enabled ? 'tone-on' : 'tone-off') : 'tone-na'" data-test="global-switch">
        {{ globalSwitch.available ? (globalSwitch.enabled ? '总闸开启' : '总闸关闭') : '总闸不可读' }}
      </span>
    </div>
    <div class="page-body">
      <div v-if="loading" style="text-align: center; padding: var(--space-8);">
        <div class="spinner spinner-lg" style="margin: 0 auto;"></div>
      </div>

      <div v-if="!loading">
        <!-- 页顶三卡（off 档批 2026-12-02）：档位 / 配置备份 / Agent 控制 -->
        <div class="top-cards">
          <div class="card" data-test="level-card">
            <div class="card-header"><h3>安全档位</h3></div>
            <div class="card-body">
              <!-- BUG-20261218-006：读失败 = 错误行 + 选择器禁用（读不到现状就不许改） -->
              <LoadNotice
                v-if="levelBlocked"
                label="档位读取失败（security.level.get）"
                :error="levelLoadError"
                test-id="level-load-error"
                style="margin-bottom: var(--space-2);"
                @retry="loadLevel"
              />
              <select
                v-model="levelSel"
                class="form-select"
                style="width: 100%;"
                data-test="level-select"
                :disabled="levelBusy || levelBlocked"
                @change="applyLevel"
              >
                <option v-for="l in LEVELS" :key="l.v" :value="l.v">{{ l.label }}</option>
              </select>
              <div v-if="!levelBlocked" class="hint">{{ LEVELS.find((l) => l.v === levelSel)?.desc }}</div>
              <div v-if="levelInfo?.invalid_note" class="hint warn-hint" data-test="level-invalid-note">
                ⚠ config 中存在非法档位值「{{ levelInfo.invalid_note }}」，已按 Basic 兜底
              </div>
              <div class="level-facts">
                <span class="layer-status" :class="levelInfo?.effective_enabled ? 'tone-on' : 'tone-off'" data-test="level-effective">
                  {{ levelInfo ? (levelInfo.effective_enabled ? '管线开启' : '管线关闭') : '--' }}
                </span>
                <span class="layer-status" :class="levelInfo?.restrict_to_workspace ? 'tone-on' : 'tone-warn'" data-test="level-restrict">
                  {{ levelInfo ? (levelInfo.restrict_to_workspace ? '围栏收' : '围栏放') : '--' }}
                </span>
                <span class="effective-chip">重启 Agent 生效</span>
              </div>
              <div v-if="levelSel === 'off'" class="hint" data-test="level-off-scope">
                急停开关 / 凭据 vault 掩码 / 目标文件守卫 / Dashboard 登录等安全网不随档位关闭
              </div>
            </div>
          </div>

          <div class="card" data-test="backup-card">
            <div class="card-header"><h3>配置备份</h3></div>
            <div class="card-body">
              <div class="hint" style="margin-top: 0;">
                导出全部开关配置换设备随人走；memory / 会话等本地数据不进包。未脱敏的包<b>含明文凭据</b>，请妥善保管。
              </div>
              <label class="chk"><input v-model="expRedact" type="checkbox" data-test="exp-redact" /> 脱敏导出（凭据替换占位，导入时按本机存量还原）</label>
              <label class="chk"><input v-model="expPersona" type="checkbox" /> 包含人格四件套</label>
              <div style="display: flex; gap: var(--space-2); margin-top: var(--space-2);">
                <button class="btn btn-sm btn-primary" data-test="do-export" :disabled="exporting" @click="doExport">
                  {{ exporting ? '导出中…' : '导出配置包' }}
                </button>
                <button
                  class="btn btn-sm"
                  data-test="do-download"
                  :disabled="downloading || !lastExportName"
                  title="把最近一次导出的配置包下载到本机"
                  @click="doDownload"
                >
                  {{ downloading ? '下载中…' : '下载到本机' }}
                </button>
              </div>
              <div v-if="lastExport" class="hint mono" data-test="last-export">{{ lastExport }}</div>
              <div class="card-divider"></div>
              <input
                type="file"
                accept=".zip"
                class="form-input import-file"
                data-test="import-file"
                :disabled="importing"
                @change="onImportFile"
              />
              <div class="hint">选择本机 .zip 配置包上传导入（≤64MB）</div>
              <div class="import-row" style="margin-top: var(--space-2);">
                <input
                  v-model="importPath"
                  class="form-input"
                  data-test="import-path"
                  placeholder="或填服务器上的包路径 / config_exports 下文件名"
                />
                <button class="btn btn-sm" data-test="do-import" :disabled="importing || !importPath.trim()" @click="doImport">
                  {{ importing ? '导入中…' : '导入' }}
                </button>
              </div>
              <div class="hint">导入按白名单覆盖同名配置，覆盖前自动备份（logs/config_imports/）</div>
            </div>
          </div>

          <div class="card" data-test="agent-card">
            <div class="card-header">
              <h3>Agent</h3>
              <div style="display: flex; align-items: center; gap: var(--space-3);">
                <span class="badge" :class="agentBlocked ? 'badge-neutral' : agentRunning ? 'badge-success' : 'badge-error'" data-test="agent-badge">{{ agentBlocked ? '状态不可读' : agentRunning ? '启动中' : '停止中' }}</span>
                <div v-if="agentLoading" class="spinner" style="width: 14px; height: 14px;"></div>
                <div v-else class="toggle" :class="{ active: agentRunning && !agentBlocked }" data-test="agent-toggle" @click="onAgentToggle"></div>
              </div>
            </div>
            <div class="card-body">
              <!-- BUG-20261218-006：读失败 = 错误行，开关点击转为重读（不按假状态启停 Agent） -->
              <LoadNotice
                v-if="agentBlocked"
                label="Agent 状态读取失败（agent.status）"
                :error="agentLoadError"
                test-id="agent-load-error"
                style="margin-bottom: var(--space-2);"
                @retry="loadAgentStatus"
              />
              <div class="hint" style="margin-top: 0;">
                档位切换 / 导入的配置在这里「停止 → 启动」后按磁盘 config 重建 AgentLoop（无需重启网关）。
              </div>
            </div>
          </div>
        </div>

        <!-- BUG-20261218-006：读失败 = 错误行 + 状态面不渲染（读不到现状就不许改） -->
        <LoadNotice
          v-if="overviewBlocked"
          label="安全态势读取失败（security.overview）"
          :error="overviewLoadError"
          test-id="overview-load-error"
          style="margin-bottom: var(--space-4);"
          @retry="loadOverview"
        />
        <template v-else>
        <!-- 防线状态表（①…⑬ 闸门 + 不占号的凭据隔离行） -->
        <div class="card" style="margin-bottom: var(--space-4);">
          <div class="card-header"><h3>防线总览</h3></div>
          <div class="card-body" style="padding: 0;">
            <div class="table-wrap">
              <table data-test="layers-table">
                <thead><tr><th style="width: 36px;">层</th><th>名称</th><th>状态</th><th>摘要</th><th style="width: 110px;">事件</th></tr></thead>
                <tbody>
                  <tr
                    v-for="row in ROWS"
                    :key="row.num"
                    class="layer-row"
                    :data-test="'layer-row-' + row.num"
                    @click="router.push(row.to)"
                  >
                    <td class="layer-num">{{ row.num }}</td>
                    <td>
                      <span class="layer-name">{{ row.title }}</span>
                      <span class="row-arrow">→</span>
                    </td>
                    <td>
                      <span class="layer-status" :class="'tone-' + rowStatus(row).tone" :data-test="'layer-status-' + row.num">{{ rowStatus(row).label }}</span>
                    </td>
                    <td class="layer-summary">{{ row.summary() }}</td>
                    <td class="layer-events">
                      <template v-if="row.num === '⑧'">
                        {{ intercepts.total }} 总 / {{ intercepts.denied }} 拦
                      </template>
                      <template v-else>{{ row.summary().match(/事件 (\d+) 条/)?.[1] ?? '--' }}</template>
                    </td>
                  </tr>
                </tbody>
              </table>
            </div>
          </div>
        </div>

        <!-- 只读状态区（操作面在别处）+ 全局总闸 + 链校验 -->
        <div class="overview-grid">
          <div class="card">
            <div class="card-header"><h3>运行状态</h3></div>
            <div class="card-body">
              <div class="state-grid" data-test="runtime-states">
                <div class="state-row">
                  <span class="state-key">安全总闸</span>
                  <span class="layer-status" :class="globalSwitch.available ? (globalSwitch.enabled ? 'tone-on' : 'tone-off') : 'tone-na'">
                    {{ globalSwitch.available ? (globalSwitch.enabled ? '开启' : '关闭') : '不可读' }}
                  </span>
                  <span class="effective-chip">重启网关生效</span>
                  <router-link class="state-link" to="/settings">设置页编辑 →</router-link>
                </div>
                <div class="state-row">
                  <span class="state-key">急停（estop）</span>
                  <span class="layer-status" :class="estop.injected ? (estop.engaged ? 'tone-off' : 'tone-on') : 'tone-na'">
                    {{ estop.injected ? (estop.engaged ? '已触发' : '未触发') : '未装配' }}
                  </span>
                  <span class="state-note">操作在侧栏底部按钮</span>
                </div>
                <div class="state-row">
                  <span class="state-key">Plan 模式</span>
                  <span class="layer-status" :class="planMode.available ? (planMode.mode === 'plan' ? 'tone-warn' : 'tone-on') : 'tone-na'">
                    {{ planMode.available ? modeLabel(planMode.mode) : '不可用' }}
                  </span>
                  <span class="state-note">切换在聊天面板徽标 / /plan /build</span>
                </div>
                <div class="state-row">
                  <span class="state-key">Full Access</span>
                  <span class="layer-status" :class="editor.injected ? (editor.full_access ? 'tone-warn' : 'tone-on') : 'tone-na'">
                    {{ editor.injected ? (editor.full_access ? '已开启' : '关闭') : '未装配' }}
                  </span>
                  <span class="state-note">设置页【编辑器】TAB</span>
                </div>
                <div class="state-row">
                  <span class="state-key">免打扰</span>
                  <span class="layer-status" :class="approvals.injected ? (approvals.enabled ? 'tone-warn' : 'tone-on') : 'tone-na'">
                    {{ approvals.injected ? (approvals.enabled ? `开（本次已自动批 ${approvals.auto_approved_count || 0}）` : '关') : '未装配' }}
                  </span>
                  <router-link class="state-link" to="/security/approval">审批页编辑 →</router-link>
                </div>
                <div class="state-row" v-if="signature.injected">
                  <span class="state-key">签名验证</span>
                  <span class="layer-status" :class="signature.last_result === 'Valid' ? 'tone-on' : signature.last_result === 'Tampered' ? 'tone-off' : 'tone-warn'">
                    {{ signature.last_result || '未验证' }}
                  </span>
                  <span class="state-note">模式 {{ signature.mode || '--' }}{{ signature.locked ? '（锁定版）' : '' }}</span>
                </div>
              </div>
            </div>
          </div>

          <div class="card">
            <div class="card-header">
              <h3>审计链校验</h3>
              <button class="btn btn-sm" data-test="overview-chain-verify" :disabled="!chain.present || chainVerifying" @click="verifyChain">
                {{ chainVerifying ? '校验中…' : '校验链完整性' }}
              </button>
            </div>
            <div class="card-body">
              <div class="chain-line">
                链{{ chain.present ? `在场 · ${chain.segments} 段` : '不在场（⑧ 审计链页开启 Merkle 后生成）' }}
              </div>
              <div class="hint" data-test="overview-chain-result">
                <template v-if="chainVerifyResult">
                  {{ chainVerifyResult.valid ? `✅ 通过（${chainVerifyResult.total_segments ?? 0} 段未被改写）` : `❌ 失败：首破段 #${chainVerifyResult.first_broken_index ?? '?'} · 破坏 ${chainVerifyResult.broken_count ?? '?'} 段` }}
                  <span v-if="chainVerifyResult.note" class="chain-note">ℹ️ {{ chainVerifyResult.note }}</span>
                </template>
                <template v-else>审计事件 {{ intercepts.total }} 条 / 拦截 {{ intercepts.denied }} 条（最近 100 条见⑧ 审计链页）</template>
              </div>
              <div class="hint">最近事件：
                <span v-if="intercepts.by_policy" class="mono">
                  {{ Object.entries(intercepts.by_policy).slice(0, 4).map(([k, v]: any) => `${k}×${v.total}`).join(' · ') || '暂无' }}
                </span>
              </div>
              <div class="hint" style="margin-top: var(--space-1);" v-if="layers.default_action">默认姿态（未命中规则）：{{ layers.default_action }}</div>
            </div>
          </div>
        </div>

        <!-- #60 安全态势（W3 批一收尾）：趋势 / 计数 / 事件时间线 / 处置联动 -->
        <div class="overview-grid" style="margin-top: var(--space-4);" data-test="situation-section">
          <div class="card">
            <div class="card-header"><h3>近 7 天审计趋势</h3></div>
            <div class="card-body">
              <div class="trend-chart" data-test="trend-chart">
                <div v-for="d in trends" :key="d.date" class="trend-col">
                  <div class="trend-bar-wrap">
                    <div
                      class="trend-bar"
                      :style="{ height: trendHeight(d) }"
                      :title="`${d.date}：${d.total} 事件 / ${d.denied} 拦截`"
                    >
                      <div class="trend-denied" :style="{ height: trendDeniedHeight(d) }"></div>
                    </div>
                  </div>
                  <div class="trend-label">{{ shortDay(d.date) }}</div>
                  <div class="trend-count">{{ d.total }}</div>
                </div>
              </div>
              <div class="hint">审计事件按日计数（柱内深色段 = 拦截/拒绝）；明细见⑧ 审计链页</div>
            </div>
          </div>

          <div class="card">
            <div class="card-header"><h3>安全计数</h3></div>
            <div class="card-body">
              <div class="stat-strip" data-test="stat-strip">
                <div class="stat-tile">
                  <div class="stat-val" data-test="stat-alerts">{{ alerts.total }}</div>
                  <div class="stat-key">安全告警</div>
                </div>
                <div class="stat-tile">
                  <div class="stat-val" :class="{ 'stat-hot': loopGovernance > 0 }" data-test="stat-loopgov">{{ loopGovernance }}</div>
                  <div class="stat-key">熔断硬停</div>
                </div>
                <div class="stat-tile">
                  <div class="stat-val" :class="{ 'stat-hot': quarantine.available && quarantine.count > 0 }" data-test="stat-quarantine">
                    {{ quarantine.available ? quarantine.count : '--' }}
                  </div>
                  <div class="stat-key">隔离在押</div>
                </div>
                <div class="stat-tile">
                  <div class="stat-val" data-test="stat-eval">{{ evalInfo.total_reports }}</div>
                  <div class="stat-key">eval 报告</div>
                </div>
              </div>
              <div v-if="evalInfo.total_reports > 0" class="hint">
                最新评估：
                <span class="layer-status" :class="conclusionTone(evalInfo.latest?.conclusion)">{{ evalInfo.latest?.conclusion || '未知' }}</span>
                <span class="mono" style="margin-left: var(--space-2);">{{ evalInfo.latest?.dir || '' }}</span>
              </div>
              <template v-if="complianceEnabled">
              <div class="hint" style="margin-top: var(--space-2); display: flex; align-items: center; gap: var(--space-2);">
                <span>模型端点健康</span>
                <button class="btn btn-sm" data-test="endpoint-probe" :disabled="endpointProbing" @click="probeEndpoint">
                  {{ endpointProbing ? '探测中…' : '探测端点' }}
                </button>
              </div>
              <div v-if="!endpoint.available" class="hint" data-test="endpoint-unavailable">端点监控不可用</div>
              <template v-else>
                <div v-if="endpointModels.length === 0" class="hint" data-test="endpoint-empty">
                  监控中——尚无调用样本（主通道发起后自动积累；突发劣化 >30% 会进安全事件流）
                </div>
                <div v-for="m in endpointModels" :key="m.model" class="tl-row" data-test="endpoint-row">
                  <span class="layer-status" :class="m.degraded_watch ? 'tone-warn' : 'tone-on'">
                    {{ m.degraded_watch ? '劣化' : '正常' }}
                  </span>
                  <span class="tl-detail mono" :title="m.model">{{ m.model }}</span>
                  <span class="tl-reason">{{ m.total }} 次调用 / 失败 {{ m.fail }} / 最近失败率 {{ Math.round((m.recent_fail_rate ?? 0) * 100) }}%</span>
                  <span v-if="m.degraded_watch" class="tl-ts">{{ m.last_alert_secs_ago != null ? `${m.last_alert_secs_ago}s 前告警` : '' }}</span>
                </div>
              </template>
              <template v-if="endpointProbeResult">
                <div data-test="probe-result">
                  <div class="hint" style="margin-top: var(--space-2);">静态探测（{{ endpointProbeResult.endpoints?.length ?? 0 }} 端点）</div>
                  <div v-for="e in endpointProbeResult.endpoints ?? []" :key="e.api_base || '(none)'" class="tl-row" data-test="probe-row">
                    <span class="layer-status" :class="endpointStatusTone(e.tls?.status)">{{ endpointStatusLabel(e.tls?.status) }}</span>
                    <span class="layer-status" :class="endpointStatusTone(e.reachability?.status)">{{ endpointStatusLabel(e.reachability?.status) }}</span>
                    <span class="tl-detail mono" :title="e.api_base">{{ e.api_base || '(未配置 api_base)' }}</span>
                    <span class="tl-reason">{{ (e.tls?.detail || '') + '；' + (e.reachability?.detail || '') }}</span>
                  </div>
                </div>
              </template>
              </template>
            </div>
          </div>

          <div class="card">
            <div class="card-header">
              <h3>安全事件时间线</h3>
              <span class="hint" style="margin: 0;">{{ timeline.length }} 条 · 实时</span>
            </div>
            <div class="card-body timeline-body">
              <div v-if="timeline.length === 0" class="hint" data-test="timeline-empty">暂无安全事件——告警流静默即常态</div>
              <div v-for="(e, i) in timeline" :key="(String(e.ts) || '') + '-' + i" class="tl-row" data-test="timeline-row">
                <span class="layer-status" :class="levelTone(e.level)">{{ e.level || '--' }}</span>
                <span class="tl-kind">{{ kindLabel(e.kind) }}</span>
                <span class="tl-detail mono">{{ e.tool ? `[${e.tool}] ` : '' }}{{ e.summary || '--' }}</span>
                <span class="tl-ts">{{ fmtTimelineTs(e.ts) }}</span>
              </div>
            </div>
          </div>

          <div v-if="complianceEnabled" class="card">
            <div class="card-header"><h3>处置联动</h3></div>
            <div class="card-body">
              <div v-if="responseActions.length === 0" class="hint" data-test="actions-empty">
                暂无处置记录——处置联动（#56）动作未触发，或审计链未启用
              </div>
              <div v-for="(a, i) in responseActions" :key="i" class="tl-row" data-test="action-row">
                <span class="layer-status tone-warn">{{ a.action || '--' }}</span>
                <span class="tl-detail mono">{{ a.target || '--' }}</span>
                <span class="tl-reason">{{ a.reason || '' }}</span>
                <span class="tl-ts">{{ fmtTimelineTs(a.ts) }}</span>
              </div>
              <div class="hint">恢复入口：暂停节点走节点页 resume；插件 PluginsView 开启；技能删 config 的 agents.skills_disabled 条目</div>
            </div>
          </div>
        </div>
        </template>

        <!-- 国标批 3（2026-12-06）：投诉举报通道（6.4）+ 服务透明度（6.2） -->
        <div v-if="complianceEnabled" class="card" style="margin-top: var(--space-4);" data-test="feedback-card">
          <div class="card-header">
            <h3>投诉举报通道</h3>
            <button class="btn btn-sm" data-test="feedback-refresh" @click="loadFeedback">刷新</button>
          </div>
          <div class="card-body">
            <div v-if="feedbackLoadError" class="hint warn-hint" data-test="feedback-load-error">
              无法读取投诉台账（feedback.list / config_get）— {{ feedbackLoadError }}
            </div>
            <div v-else class="hint" data-test="feedback-stats">
              台账 {{ feedbackStats.total }} 条 · 待处理
              <span :class="feedbackStats.pending > 0 ? 'tone-warn' : 'tone-on'">{{ feedbackStats.pending }}</span>
              · 逾期
              <span :class="feedbackStats.overdue > 0 ? 'tone-off' : 'tone-on'">{{ feedbackStats.overdue }}</span>
            </div>
            <div style="display: flex; gap: var(--space-2); margin-top: var(--space-2); flex-wrap: wrap;">
              <select v-model="fbCategory" class="form-select" style="width: auto;" data-test="fb-category">
                <option>投诉</option>
                <option>举报</option>
                <option>内容问题</option>
                <option>功能问题</option>
                <option>其他</option>
              </select>
              <input
                v-model="fbContent"
                class="form-input"
                style="flex: 1; min-width: 200px;"
                placeholder="投诉 / 举报内容"
                data-test="fb-content"
                @keydown.enter="submitFeedback"
              />
              <button class="btn btn-sm" :disabled="fbSubmitting" data-test="fb-submit" @click="submitFeedback">提交</button>
            </div>
            <div v-if="!feedbackLoadError && feedbackEntries.length === 0" class="hint" data-test="fb-empty" style="margin-top: var(--space-2);">
              暂无投诉举报记录
            </div>
            <div
              v-for="e in feedbackEntries"
              :key="e.id"
              class="tl-row"
              data-test="fb-row"
              style="margin-top: var(--space-2);"
            >
              <span class="layer-status" :class="e.status === 'resolved' ? 'tone-on' : e.overdue ? 'tone-off' : 'tone-warn'">
                {{ e.status === 'resolved' ? '已处置' : e.overdue ? '逾期' : '待处理' }}
              </span>
              <span class="tl-kind">{{ e.id }} · {{ e.category }}</span>
              <span class="tl-detail">{{ e.content }}</span>
              <span class="tl-ts">{{ fmtTimelineTs(e.created_ts_ms) }}</span>
              <button
                v-if="e.status !== 'resolved'"
                class="btn btn-sm"
                :data-test="`fb-resolve-${e.id}`"
                style="margin-left: var(--space-2);"
                @click="resolveFeedback(e)"
              >处置</button>
            </div>
            <div style="display: flex; gap: var(--space-2); margin-top: var(--space-3); align-items: center;">
              <label>处理时限（小时）：</label>
              <input
                v-model.number="feedbackDeadline"
                type="number"
                min="1"
                max="8760"
                class="form-input"
                style="width: 90px;"
                :disabled="!!feedbackLoadError"
                data-test="fb-deadline"
              />
              <button class="btn btn-sm" :disabled="!!feedbackLoadError" data-test="fb-deadline-save" @click="saveDeadline">保存</button>
              <span class="hint">只影响新受理单，不回溯既有条目</span>
            </div>
          </div>
        </div>

        <div v-if="complianceEnabled" class="card" style="margin-top: var(--space-4);" data-test="transparency-card">
          <div class="card-header">
            <h3>服务透明度公开页</h3>
            <label style="display: flex; align-items: center; gap: var(--space-2); font-weight: normal;">
              <input v-model="transparency.enabled" type="checkbox" :disabled="!!transparencyLoadError" data-test="tp-enabled" />
              开启公开页
            </label>
          </div>
          <div class="card-body">
            <div class="hint">
              开启后 <code>GET /api/transparency</code> 公开可读（无需登录）；关闭或缺席时端点 404。
              适用范围声明模板见工作区根目录 <code>APPLICABILITY_STATEMENT.md</code>。
            </div>
            <div v-if="transparencyLoadError" class="hint warn-hint" data-test="tp-load-error" style="margin-top: var(--space-2);">
              无法读取透明度配置（transparency.get）— {{ transparencyLoadError }}
              <button class="btn btn-sm" style="margin-left: var(--space-2);" data-test="tp-retry" @click="loadTransparency">重试</button>
            </div>
            <template v-else>
            <div style="display: flex; gap: var(--space-2); margin-top: var(--space-2); flex-wrap: wrap;">
              <input v-model="transparency.service_name" class="form-input" style="flex: 1; min-width: 160px;" placeholder="服务名称" data-test="tp-service-name" />
              <input v-model="transparency.operator" class="form-input" style="flex: 1; min-width: 160px;" placeholder="运营主体" data-test="tp-operator" />
              <input v-model="transparency.contact" class="form-input" style="flex: 1; min-width: 160px;" placeholder="联系方式" data-test="tp-contact" />
            </div>
            <textarea v-model="transparency.statement" class="form-textarea" style="margin-top: var(--space-2);" rows="2" placeholder="服务声明（能力边界、适用范围）" data-test="tp-statement"></textarea>
            <textarea v-model="transparency.ai_disclosure" class="form-textarea" style="margin-top: var(--space-2);" rows="2" placeholder="AI 使用披露（哪些环节由 AI 参与生成）" data-test="tp-ai-disclosure"></textarea>
            <textarea v-model="transparency.data_retention" class="form-textarea" style="margin-top: var(--space-2);" rows="2" placeholder="数据保留说明（留存项 / 期限 / 删除途径）" data-test="tp-data-retention"></textarea>
            </template>
            <div style="display: flex; gap: var(--space-2); margin-top: var(--space-2); align-items: center;">
              <button class="btn btn-sm" :disabled="tpSaving || !!transparencyLoadError" data-test="tp-save" @click="saveTransparency">保存</button>
              <span v-if="transparency.updated_at" class="hint">最近更新：{{ transparency.updated_at }}</span>
            </div>
          </div>
        </div>

        <!-- 高级 JSON 编辑器（唯一任意键写入口） -->
        <div class="card" style="margin-top: var(--space-4);">
          <div class="card-header">
            <h3>安全策略 JSON（高级）</h3>
            <div style="display: flex; gap: var(--space-2);">
              <template v-if="!editing">
                <button class="btn btn-sm" data-test="json-edit" :disabled="configBlocked" @click="editing = true">编辑</button>
              </template>
              <template v-else>
                <button class="btn btn-sm" @click="editing = false">取消</button>
                <button class="btn btn-sm btn-primary" data-test="json-save" @click="saveConfig">保存</button>
              </template>
            </div>
          </div>
          <div class="card-body">
            <div class="hint" style="margin: 0 0 var(--space-2);">
              完整 security 配置档（config.security.json）整体写回。层开关/策略下拉等常规编辑在各层页；这里兜底任意键编辑。保存后重启网关生效。
            </div>
            <!-- BUG-20261218-006：读失败 = 错误行 + 编辑钮禁用（读不到现状就不许改） -->
            <LoadNotice
              v-if="configBlocked"
              label="安全配置读取失败（security.config.get）"
              :error="configLoadError"
              test-id="json-load-error"
              style="margin-bottom: var(--space-2);"
              @retry="loadConfig"
            />
            <textarea
              v-if="editing"
              v-model="editConfig"
              class="form-textarea"
              style="min-height: 50vh; font-family: var(--font-mono); font-size: var(--text-xs);"
              data-test="json-editor"
            ></textarea>
            <pre v-else class="json-preview" data-test="json-preview">{{ editConfig }}</pre>
          </div>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.top-cards {
  display: grid;
  grid-template-columns: minmax(0, 1fr) minmax(0, 1.5fr) minmax(0, 1fr);
  gap: var(--space-4);
  margin-bottom: var(--space-4);
}
@media (max-width: 1100px) {
  .top-cards {
    grid-template-columns: 1fr;
  }
}
.level-facts {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  flex-wrap: wrap;
  margin-top: var(--space-2);
}
.warn-hint {
  color: var(--warning, #e5a00d);
}
.chk {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  font-size: var(--text-sm);
  margin-top: var(--space-2);
  cursor: pointer;
}
.card-divider {
  border: none;
  border-top: 1px solid var(--border, rgba(128, 128, 128, 0.2));
  margin: var(--space-3) 0;
}
.import-row {
  display: flex;
  gap: var(--space-2);
}
.import-row .form-input {
  flex: 1;
  min-width: 0;
}
/* 原生文件选择（浏览器选 zip 上传通道；native input 样式对齐表单控件）。 */
.import-file {
  display: block;
  width: 100%;
  font-size: var(--text-xs);
  color: var(--text-secondary);
}
.hint {
  font-size: var(--text-xs);
  color: var(--text-muted, #888);
  margin-top: var(--space-1);
}
/* #59 静态加密：vault 锁定时加密段未参与校验——后端诚实注记展示 */
.chain-note {
  display: block;
  color: #d97706;
  margin-top: var(--space-1);
}
.mono {
  font-family: var(--font-mono, 'Consolas', monospace);
  font-size: var(--text-xs);
}
.layer-status {
  font-size: var(--text-xs);
  padding: 1px 10px;
  border-radius: 999px;
  border: 1px solid currentColor;
  white-space: nowrap;
}
.layer-status.tone-on {
  color: var(--success, #2da44e);
  background: color-mix(in srgb, var(--success, #2da44e) 12%, transparent);
}
.layer-status.tone-off {
  color: var(--error, #cf222e);
  background: color-mix(in srgb, var(--error, #cf222e) 12%, transparent);
}
.layer-status.tone-warn {
  color: var(--warning, #e5a00d);
  background: color-mix(in srgb, var(--warning, #e5a00d) 12%, transparent);
}
.layer-status.tone-na {
  color: var(--text-muted, #888);
  background: var(--bg-elev, rgba(128, 128, 128, 0.12));
}
.layer-num {
  font-size: var(--text-md, 15px);
  font-weight: 600;
}
.layer-row {
  cursor: pointer;
}
.layer-row:hover {
  background: var(--bg-elev, rgba(128, 128, 128, 0.08));
}
.layer-name {
  font-weight: 500;
}
.row-arrow {
  margin-left: var(--space-2);
  font-size: var(--text-xs);
  color: var(--text-muted, #888);
  opacity: 0;
  transition: opacity 0.15s;
}
.layer-row:hover .row-arrow {
  opacity: 1;
}
.layer-summary {
  font-size: var(--text-xs);
  color: var(--text-muted, #888);
}
.layer-events {
  font-size: var(--text-xs);
  font-family: var(--font-mono, 'Consolas', monospace);
  white-space: nowrap;
}
.overview-grid {
  display: grid;
  grid-template-columns: minmax(0, 1.4fr) minmax(0, 1fr);
  gap: var(--space-4);
}
@media (max-width: 900px) {
  .overview-grid {
    grid-template-columns: 1fr;
  }
}
.state-grid {
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
}
.state-row {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  flex-wrap: wrap;
}
.state-key {
  font-size: var(--text-sm);
  min-width: 96px;
}
.state-note {
  font-size: var(--text-xs);
  color: var(--text-muted, #888);
}
.state-link {
  font-size: var(--text-xs);
}
.effective-chip {
  font-size: var(--text-xs);
  padding: 0 8px;
  border-radius: 999px;
  border: 1px dashed var(--success, #2da44e);
  color: var(--success, #2da44e);
}
.chain-line {
  font-size: var(--text-sm);
}
.json-preview {
  font-family: var(--font-mono, 'Consolas', monospace);
  font-size: var(--text-xs);
  max-height: 40vh;
  overflow: auto;
  background: var(--bg-elev, rgba(128, 128, 128, 0.06));
  padding: var(--space-2);
  border-radius: var(--radius-md, 8px);
  margin: 0;
}
/* ── #60 安全态势段 ── */
.trend-chart {
  display: flex;
  align-items: stretch;
  gap: var(--space-2);
  height: 120px;
  margin-bottom: var(--space-2);
}
.trend-col {
  flex: 1;
  display: flex;
  flex-direction: column;
  align-items: center;
  min-width: 0;
}
.trend-bar-wrap {
  flex: 1;
  width: 100%;
  max-width: 42px;
  display: flex;
  align-items: flex-end;
  justify-content: center;
}
.trend-bar {
  width: 100%;
  background: color-mix(in srgb, var(--success, #2da44e) 28%, transparent);
  border-radius: 3px 3px 0 0;
  position: relative;
  overflow: hidden;
  display: flex;
  flex-direction: column;
  justify-content: flex-end;
}
.trend-denied {
  width: 100%;
  background: color-mix(in srgb, var(--error, #cf222e) 62%, transparent);
}
.trend-label {
  font-size: var(--text-xs);
  color: var(--text-muted, #888);
  margin-top: var(--space-1);
  white-space: nowrap;
}
.trend-count {
  font-size: var(--text-xs);
  font-family: var(--font-mono, 'Consolas', monospace);
}
.stat-strip {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: var(--space-2);
}
.stat-tile {
  text-align: center;
  padding: var(--space-2) 0;
  background: var(--bg-elev, rgba(128, 128, 128, 0.06));
  border-radius: var(--radius-md, 8px);
}
.stat-val {
  font-size: 20px;
  font-weight: 600;
  font-family: var(--font-mono, 'Consolas', monospace);
}
.stat-val.stat-hot {
  color: var(--warning, #e5a00d);
}
.stat-key {
  font-size: var(--text-xs);
  color: var(--text-muted, #888);
  margin-top: 2px;
}
.timeline-body {
  display: flex;
  flex-direction: column;
  gap: var(--space-1);
  max-height: 320px;
  overflow: auto;
}
.tl-row {
  display: flex;
  align-items: baseline;
  gap: var(--space-2);
  font-size: var(--text-xs);
  min-width: 0;
}
.tl-kind {
  font-weight: 500;
  white-space: nowrap;
}
.tl-detail {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--text-secondary, #aaa);
}
.tl-reason {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--text-muted, #888);
}
.tl-ts {
  white-space: nowrap;
  color: var(--text-muted, #888);
}
</style>
