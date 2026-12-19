<script setup lang="ts">
import { useRouter, useRoute } from 'vue-router'
import { computed, ref, watch, onMounted, onUnmounted, nextTick } from 'vue'
import { useAppStore } from '../stores/app'
import { useAuthStore } from '../stores/auth'
import { useWSAPI } from '../composables/useWSAPI'
import { useEditorMode } from '../composables/useEditorMode'
import { useToast } from '../composables/useToast'
import { on as onSSE, off as offSSE } from '../composables/useSSE'
import { visibleNavGroups as visibleNavGroupsFiltered } from '../skins/navModel'
import { usePanels, panelNavItems } from '../composables/usePanels'
import { usePluginUiNav, pluginUiNavItems } from '../composables/usePluginUiNav'

const router = useRouter()
const route = useRoute()
const appStore = useAppStore()
const auth = useAuthStore()
// Full Access 激活徽标（只读呈现；开关本体在 useEditorMode 单例）。
const { fullAccess } = useEditorMode()

// 导航推 item.route 真路径（id 只是契约身份——安全组 layer/guardian/approval
// 等条目 id 与路径不同形，旧「'/' + id」拼法对这些条目是死链；与皮肤契约
// contract.ts navigate() 同一真相。chat 的 route 本就是 '/'）。
function navigate(routePath: string) {
  router.push(routePath)
  appStore.showMobileSidebar = false
}

function handleLogout() {
  auth.logout()
}

// 打开主目录（2026-10-29，主题切换迁设置页【配色】TAB 后顶替侧边栏原位）：
// 系统文件管理器打开 .nemesisbot 根目录，免用户满盘找主目录位置。后端
// system.open_home_dir 服务端自解析路径；远程访问时文件管理器开在 gateway
// 所在机器（与 projects.open_dir 同一边界）。无桌面形态走诚实报错 toast。
async function openHomeDir() {
  try {
    const resp = await request('system', 'open_home_dir', {}, 8000)
    useToast().success(`已打开主目录：${resp?.opened ?? ''}`)
    appStore.showMobileSidebar = false
  } catch (e: any) {
    useToast().error(`打开主目录失败：${e?.message ?? e}`)
  }
}

// E-stop (kill switch): reflect + toggle global agent freeze via WSAPI.
// engage/release 操作的是 gateway 里和 agent loop 共享的同一个 EstopState。
const { request } = useWSAPI()
// 面板注册表（【定制】组）——拉取单例 + 变化去重都在 usePanels 内。
const { fetchPanels } = usePanels()
// 原生插件 UI 清单（「插件」组，P0.7）——同款单例 + 去重纪律。
const { fetchPluginUiList } = usePluginUiNav()
const estopEngaged = ref(false)
const estopBusy = ref(false)
let estopTimer: ReturnType<typeof setInterval> | undefined

async function refreshEstop() {
  try {
    const resp = await request('estop', 'status', {}, 5000)
    estopEngaged.value = !!(resp && resp.engaged)
  } catch {
    // WS 未就绪或后端不可用——保持原状态，下个轮询周期再试。
  }
}
async function toggleEstop() {
  if (estopBusy.value) return
  estopBusy.value = true
  try {
    const cmd = estopEngaged.value ? 'release' : 'trigger'
    const resp = await request('estop', cmd, {}, 5000)
    estopEngaged.value = !!(resp && resp.engaged)
  } catch (e) {
    console.error('[E-Stop] toggle failed:', e)
  } finally {
    estopBusy.value = false
  }
}

// L9 自更新三态长条（2026-10-21 按钮流计划 §3.6）：无更新不渲染 →【下载更新】
// → 进度条（可取消）→【开始更新】→ confirm 框 → apply（受理即回，签名校验+
// 受控重启在后端编排）。数据源 = selfupdate.status 轮询（进程内快照，10s 挂
// estop 同款计时器）+ SSE selfupdate-progress 实时进度帧。
const suState = ref<'hidden' | 'idle' | 'downloading' | 'ready' | 'applying'>('hidden')
const suVersion = ref('')
const suPct = ref<number | null>(null)
const suDownloaded = ref(0)
const suTotal = ref<number | null>(null)
const suError = ref('')
let suCheckedOnce = false // 首次主动 check 只做一次（网络失败静默，等 gateway 30s 自动 check 灌缓存）
// apply 失败反馈面（2026-10-23 挂死修复）：受理即回的失败只在 status 的
// last_apply_error 里（SSE error 帧只达在线订阅者）。suLastError 是 toast
// 去重哨兵（10s 轮询同一条失败只提示一次，新失败/新发起才重提示）；
// suBaseline=false = 本机无 applied 清单基准（存量安装首更形态）——顺序闸
// 默认 Unknown 拒绝，确认框里提前说明并随首更自动带豁免。
const suLastError = ref('')
const suBaseline = ref(true)

function suFmtMb(n: number) {
  return (n / (1024 * 1024)).toFixed(1) + 'MB'
}
function suApplyProgress(downloaded: number, total: unknown) {
  suDownloaded.value = downloaded
  const t = typeof total === 'number' ? total : null
  suTotal.value = t
  suPct.value = t !== null && t > 0 ? Math.min(100, Math.round((downloaded * 100) / t)) : null
}

async function refreshSelfupdate() {
  let resp: any = null
  try {
    resp = await request('selfupdate', 'status', {}, 5000)
  } catch {
    return // WS 未就绪——保持原状态，下个轮询周期再试
  }
  if (!resp) return
  // apply 失败反馈（单一裁决点 = status 记录，SSE 帧只做「唤醒一轮刷新」）：
  // toast 去重 + 顺序闸拒绝的豁免确认都在 suHandleApplyError；包括 journal
  // 相位未清的 spawn 失败形态（此时长条隐藏，但失败仍要让用户看见）。
  if (resp.last_apply_error && resp.last_apply_error.message) {
    suHandleApplyError(resp.last_apply_error)
  }
  if (!resp.wired || !resp.platform_supported || resp.journal_phase) {
    // 未装配 / 非 Windows / 有未收口更新事务（启动收口自动处理，期间不干预）
    suState.value = 'hidden'
    return
  }
  suBaseline.value = resp.sequence_baseline_present !== false
  // apply 受理后的粘滞态：last_apply_error 在案 = 本轮编排已失败 → 解挂
  // （pending 还在 = 可直接重试的 ready 态；否则回自动判定）。无失败且
  // pending 在场 = 编排进行中，保持粘滞。失败 toast/豁免确认在上方
  // suHandleApplyError 单点（status 记录驱动，SSE 与轮询殊途同归）。
  const applyErr = resp.last_apply_error
  if (suState.value === 'applying') {
    if (!applyErr && resp.pending) return
    suState.value = resp.pending && resp.pending.release_tag ? 'ready' : 'hidden'
  }
  if (resp.pending && resp.pending.release_tag) {
    suState.value = 'ready'
    suVersion.value = resp.pending.release_tag
    return
  }
  if (resp.download && resp.download.active) {
    suState.value = 'downloading'
    suApplyProgress(resp.download.downloaded_bytes ?? 0, resp.download.total_bytes)
    return
  }
  let cc = resp.cached_check
  if (!cc && !suCheckedOnce) {
    try {
      cc = await request('selfupdate', 'check', {}, 15000)
      suCheckedOnce = true
    } catch {
      return // 网络失败静默——下次轮询若缓存已由 gateway 自动 check 灌入则自动显现
    }
  }
  if (cc && cc.update_available) {
    suVersion.value = cc.latest_tag || ''
    suError.value = (resp.download && resp.download.phase === 'error' && resp.download.error) || ''
    suState.value = 'idle'
    return
  }
  suState.value = 'hidden'
}

async function suDownload() {
  try {
    await request('selfupdate', 'download', {}, 8000)
    suState.value = 'downloading'
    suApplyProgress(0, null) // 真实进度由 SSE 帧驱动；幂等受理则下轮 status 校正
  } catch (e: any) {
    useToast().error(`下载受理失败：${e?.message ?? e}`)
  }
}

async function suCancel() {
  try {
    await request('selfupdate', 'cancel_download', {}, 5000)
  } catch { /* 取消失败不打断——下轮轮询按真实态校正 */ }
  suState.value = 'idle'
}

// apply 失败反馈单点（status 的 last_apply_error 记录驱动；去重哨兵
// suLastError——同一条失败只提示/确认一次，suApplyRequest 新发起时清空）。
// downgrade_denied = 顺序闸拒绝（存量安装首更最常见）→ 主动提供显式豁免
// 重试确认（R1 语义：豁免只放开顺序判定，签名验真照常；确认即主体意志，
// 后端审计留痕）。
function suHandleApplyError(rec: { message: string; downgrade_denied?: boolean }) {
  if (!rec || !rec.message || rec.message === suLastError.value) return
  suLastError.value = rec.message
  useToast().error(`更新执行失败：${rec.message}`)
  if (rec.downgrade_denied) {
    if (
      window.confirm(
        `版本顺序无法证明（${rec.message}）\n\n要跳过版本比对继续更新吗？签名验真照常进行，操作会记入审计链。`,
      )
    ) {
      suRetryApplyWithExemption()
    }
  }
}

async function suApply() {
  const target = suVersion.value || '新版本'
  // 首更形态（无 applied 基准）提前告知：顺序闸默认 Unknown 拒绝，这里随
  // 确认框取到豁免授权一并下发（R1 语义：显式意志 + 审计留痕；签名验真
  // 与完整性闸照常，不受豁免影响）。
  const firstUpdate = !suBaseline.value
  const notice = firstUpdate
    ? `确定更新到 ${target}？本机没有已安装版本的清单基准（首次更新形态），将跳过版本顺序比对（签名验真照常）。更新将校验签名、替换程序并自动重启。`
    : `确定更新到 ${target}？更新将校验签名、替换程序并自动重启。`
  if (!window.confirm(notice)) return
  await suApplyRequest(firstUpdate ? { allow_downgrade: true } : {})
}

async function suApplyRequest(data: Record<string, unknown>) {
  try {
    await request('selfupdate', 'apply', data, 8000)
    suState.value = 'applying'
    suLastError.value = '' // 新一轮发起：允许下一次失败重新提示
  } catch (e: any) {
    useToast().error(`更新受理失败：${e?.message ?? e}`)
  }
}

// 顺序闸拒绝后的显式豁免重试（R1 语义反转的 Dashboard 面）：豁免只放开
// 顺序判定，签名验真照常；确认框文本即主体意志表达，后端审计留痕。
async function suRetryApplyWithExemption() {
  await suApplyRequest({ allow_downgrade: true })
}

function onSuProgress(d: any) {
  if (!d || typeof d !== 'object') return
  if (d.phase === 'ready' || d.phase === 'error') {
    if (d.phase === 'error' && !d.message) {
      // 不带 message = 独立下载失败（updates/ 已整清，可重下）。带 message
      // 的 apply 编排失败不在这里 toast——refreshSelfupdate 会从 status 的
      // last_apply_error 单点处理（含豁免确认），避免双弹。
      useToast().warn('更新包下载失败，已清理，可重新下载')
    }
    refreshSelfupdate() // 收口态以 status 快照为准（pending / idle 可重下）
    return
  }
  suState.value = 'downloading'
  suApplyProgress(d.downloaded_bytes ?? 0, d.total_bytes)
}

const suProgressLabel = computed(() => {
  if (suPct.value !== null) {
    return `${suPct.value}%（${suFmtMb(suDownloaded.value)} / ${suFmtMb(suTotal.value ?? 0)}）`
  }
  return suFmtMb(suDownloaded.value)
})
const suProgressWidth = computed(() => (suPct.value === null ? '40%' : suPct.value + '%'))
const suActionLabel = computed(() =>
  suState.value === 'ready' ? '开始更新' : suError.value ? '下载失败，点此重试' : '下载更新',
)
const suActionTitle = computed(() => {
  if (suState.value === 'ready') {
    return `更新包已就绪（${suVersion.value}，已通过 SHA-256 复验）：点击开始更新，确认后将校验签名并自动重启`
  }
  if (suError.value) return `上次下载失败：${suError.value}；点击重试`
  return `发现新版本 ${suVersion.value}：点击下载更新包（可随时取消）`
})
// 签名验证状态徽标（2026-09-23 接入计划 §4）：只读呈现 gateway 启动自验
// 快照（进程内不变，取到一次即止）。三色：绿=Valid（锁定版加 🔒）；
// 红=warn 态 Tampered（二进制被篡改，最危险）；黄=warn 其余失败 + off +
// 无锚降级。injected:false（测试/降级装配）不显示。
const sigLoaded = ref(false)
// 永久缺席短路（security 裁剪构建：security.signature_verify_status 随
// handler 未注册，ws_router 恒报 unknown module）——置位后停轮询，不把
// 永久缺席当 WS 未就绪无限重试。
const sigVerifyDead = ref(false)
const sigMode = ref('')
const sigLocked = ref(false)
const sigResult = ref<string | null>(null)
const sigKeyFp = ref<string | null>(null)
const sigDetail = ref('')

const sigBadge = computed(() => {
  if (!sigLoaded.value) return null
  if (sigResult.value === 'Valid') {
    return { color: 'ok', label: sigLocked.value ? '🔒 签名已验证' : '签名已验证' }
  }
  if (sigResult.value === 'Tampered') {
    return { color: 'bad', label: '签名已被篡改' }
  }
  if (sigMode.value === 'off') return { color: 'warn', label: '签名验证 关' }
  return { color: 'warn', label: '签名验证异常' }
})

// 悬浮提示人话化（2026-12-20）：原样透传后端枚举（模式: warn / 启动自验:
// Valid / 签名者: 64hex）对用户不可读——改两张映射表译成中文结论句；指纹
// 一行整个不进悬浮提示（用户看不懂，完整技术口径落关于页【关于】TAB 底部
// 「签名验证详情」）。off/降级态后端 detail 本就是中文，直接沿用。
const SIG_MODE_HUMAN: Record<string, string> = {
  enforce: '强制——签名异常时拒绝启动',
  warn: '仅告警——签名异常时继续运行并记录告警',
  off: '关闭——不做签名验证',
}
const SIG_RESULT_HUMAN: Record<string, string> = {
  Valid: '程序文件完整，与发布签名一致',
  Tampered: '程序文件与签名不符，可能已被篡改',
  NoSignature: '程序未带签名',
  SignatureInvalid: '签名无效（密码学校验不通过）',
  UnsupportedVersion: '签名版本不受支持',
  Malformed: '签名格式损坏',
  Untrusted: '签名链不在信任锚下（签名者不受信任）',
  Revoked: '签名已被吊销',
  Expired: '签名证书已过期',
}

const sigTitle = computed(() => {
  const modeHuman = SIG_MODE_HUMAN[sigMode.value] ?? sigMode.value
  const lockedNote = sigLocked.value ? '；锁定版构建，模式由出厂固定' : ''
  if (!sigResult.value) {
    // off / 无锚降级：后端 detail 已是中文结论（跳过原因/降级原因）。
    return `签名验证：${modeHuman}。${sigDetail.value}`
  }
  const first = sigResult.value === 'Valid'
    ? `签名验证通过：${SIG_RESULT_HUMAN.Valid}，本次启动自检未发现篡改。`
    : `签名验证异常：${SIG_RESULT_HUMAN[sigResult.value] ?? sigResult.value}。`
  const modeLine = `验证模式：${modeHuman}${lockedNote}`
  const runNote = sigResult.value !== 'Valid' && sigMode.value === 'warn'
    ? '\n本次按告警模式继续运行，建议核实程序来源。'
    : ''
  return `${first}\n${modeLine}${runNote}`
})

async function refreshSigVerify() {
  if (sigLoaded.value || sigVerifyDead.value) return
  try {
    const resp: any = await request('security', 'signature_verify_status', {}, 5000)
    if (!resp || !resp.injected) return // 测试/降级装配：不显示，下个轮询周期再试无害
    sigMode.value = resp.mode ?? ''
    sigLocked.value = !!resp.locked
    sigResult.value = resp.last_result ?? null
    sigKeyFp.value = resp.key_fp ?? null
    sigDetail.value = resp.detail ?? ''
    sigLoaded.value = true
  } catch (e) {
    if (String(e ?? '').includes('unknown module')) {
      // security 裁剪构建：模块永久缺席，停轮询（徽标本就不该出现在该形态）。
      sigVerifyDead.value = true
      return
    }
    // WS 未就绪（瞬态）——保持未加载，下个轮询周期再试。
  }
}

onMounted(() => {
  refreshEstop()
  refreshSigVerify()
  refreshSelfupdate()
  fetchPanels() // 面板注册表（【定制】组）；失败静默等下轮
  fetchPluginUiList() // 插件 UI 清单（「插件」组）；失败静默等下轮
  onSSE('selfupdate-progress', onSuProgress)
  estopTimer = setInterval(() => {
    refreshEstop()
    refreshSigVerify() // 已加载即 no-op；状态进程内不变，无需独立计时器
    refreshSelfupdate()
    fetchPanels() // 变化去重在 composable 内——清单不变=零响应式扰动
    fetchPluginUiList()
  }, 10000)
})
onUnmounted(() => {
  if (estopTimer) clearInterval(estopTimer)
  offSSE('selfupdate-progress', onSuProgress)
})

// 导航分组清单 + feature 门控已上收 skins/navModel.ts（P2b 契约层单一
// 真相源）：Sidebar 与 window.NemesisSkin.nav.model() 消费同一份模型，
// 两处列表漂移 = 契约测试红。这里只保留响应式投影。
// 【定制】动态分组（2026-10-31 面板扩展 P2）在**渲染层**合并：静态契约
// （navModel + 契约测试的「grouped ⊆ NAV_GROUPS」不变量）不动，插件面板
// 页由 panelNavItems 供数、/panel/:route 静态参数路由承载。
// 位置（2026-11-01 用户决策）：插在【团队】之后——面板是团队协作域的
// 扩展面，不沉到全部分组末尾；团队组被 feature 裁掉时（IoT 构建）回落
// 追加到末尾。
// 「插件」动态分组（P0.7 基建通用化）：带 UI 面的原生插件
// （plugins.ui.list）由 pluginUiNavItems 供数、/plugins-ui/:plugin 静态
// 参数路由承载，插在【定制】之后（同类动态装配面相邻）。
const visibleNavGroups = computed(() => {
  const groups = visibleNavGroupsFiltered()
  let out = groups
  // VITE_FEATURE_PANEL 门控（BUG-20261216-019）：面板路由被裁掉时侧栏
  // 不再注入「定制」分组（注册表是运行期数据，构建期门是唯一同步闸）。
  const panelGated = import.meta.env.VITE_FEATURE_PANEL !== 'false'
  const panelItems = panelGated ? panelNavItems() : []
  if (panelItems.length) {
    const copy = [...out]
    const at = copy.findIndex((g) => g.title === '团队')
    copy.splice(at >= 0 ? at + 1 : copy.length, 0, { title: '定制', items: panelItems })
    out = copy
  }
  const pluginItems = pluginUiNavItems()
  if (pluginItems.length) {
    const copy = [...out]
    const at = copy.findIndex((g) => g.title === '定制')
    copy.splice(at >= 0 ? at + 1 : copy.length, 0, { title: '插件', items: pluginItems })
    out = copy
  }
  return out
})

// 折叠分组（2026-11-06 用户决策：左侧导航收敛；默认名单 2026-11-17 分组
// 重组同步，同日能力组三分拆出模型/通道两新组入名单）：分组标题变可点
// 开关，仓库型组默认收起；导航进组内页面自动展开；状态持久化 localStorage。
// 纯渲染层行为——navModel 契约（皮肤脚本编程面）不动。
//
// 存量语义（2026-11-17）：存储只记**显式意志**（手动点过/导航自动展开过
// 的组），没动过的组按默认名单兜底——否则名单新增组对已有存储的老用户
// 永远不生效（旧实现首载把默认值物化进 state，存储一旦存在即冻结）。
const NAV_COLLAPSE_KEY = 'nb_nav_collapsed_groups'
const NAV_DEFAULT_COLLAPSED = ['模型', '能力', '通道', '自动化', '开发', '配置', '安全', '其他']
const collapsedGroups = ref<Record<string, boolean>>(loadCollapsedGroups())

function isCollapsed(title: string): boolean {
  const v = collapsedGroups.value[title]
  return v !== undefined ? v : NAV_DEFAULT_COLLAPSED.includes(title)
}

function loadCollapsedGroups(): Record<string, boolean> {
  try {
    const raw = localStorage.getItem(NAV_COLLAPSE_KEY)
    if (raw) {
      const parsed = JSON.parse(raw)
      if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
        return parsed as Record<string, boolean>
      }
    }
  } catch {
    // 存储损坏/隐私模式——回落默认形态
  }
  return {}
}

function persistCollapsedGroups() {
  try {
    localStorage.setItem(NAV_COLLAPSE_KEY, JSON.stringify(collapsedGroups.value))
  } catch {
    // 写不进就只保留会话内状态
  }
}

function toggleGroup(title: string) {
  if (appStore.sidebarCollapsed) return // 图标窄条无标签语义，不响应折叠
  collapsedGroups.value[title] = !isCollapsed(title)
  persistCollapsedGroups()
}

// 导航进入被折叠组内的页面 → 自动展开该组（与手动切换同口径持久化）。
// 不带 immediate：本组页面上手动收起后刷新不反弹，跨页导航才触发。
watch(
  () => route.path,
  async (path) => {
    const hit = visibleNavGroups.value.find((g) => g.items.some((i) => i.route === path))
    if (hit && isCollapsed(hit.title)) {
      collapsedGroups.value[hit.title] = false
      persistCollapsedGroups()
    }
    // active 条目滚进可视区（安全组 14 条目把导航区撑出滚动窗——点进层页
    // 后高亮项在折叠线下，侧栏看起来像导航失败）。jsdom 无 scrollIntoView，
    // 可选调用兜底（测试环境静默跳过）。
    await nextTick()
    document.querySelector('.sidebar .nav-item.active')?.scrollIntoView?.({ block: 'nearest' })
  },
)
</script>

<template>
  <aside class="sidebar" data-nb-shell="sidebar" :class="{ collapsed: appStore.sidebarCollapsed, 'mobile-open': appStore.showMobileSidebar }">
    <div class="sidebar-header">
      <div class="sidebar-logo">
        <svg class="sidebar-logo-icon" width="20" height="20" viewBox="0 0 256 256" fill="none" xmlns="http://www.w3.org/2000/svg">
          <g transform="translate(8, 18)">
            <line x1="120" y1="30" x2="120" y2="5" stroke="#2C3E50" stroke-width="4" stroke-linecap="round"/>
            <circle cx="120" cy="5" r="6" fill="#FF4D4D"/>
            <circle cx="117" cy="3" r="2" fill="#FFF" opacity="0.6"/>
            <rect x="68" y="30" width="104" height="80" rx="15" fill="#4A90E2" stroke="#2C3E50" stroke-width="4"/>
            <rect x="53" y="55" width="15" height="30" rx="5" fill="#4A90E2" stroke="#2C3E50" stroke-width="4"/>
            <rect x="172" y="55" width="15" height="30" rx="5" fill="#4A90E2" stroke="#2C3E50" stroke-width="4"/>
            <circle cx="95" cy="60" r="9" fill="#2C3E50"/>
            <circle cx="145" cy="60" r="9" fill="#2C3E50"/>
            <circle cx="92" cy="57" r="3" fill="#FFF"/>
            <circle cx="142" cy="57" r="3" fill="#FFF"/>
            <circle cx="82" cy="80" r="5" fill="#FF6B6B" opacity="0.8"/>
            <circle cx="158" cy="80" r="5" fill="#FF6B6B" opacity="0.8"/>
            <path d="M 105 85 Q 120 100 135 85" stroke="#2C3E50" stroke-width="4" fill="transparent" stroke-linecap="round"/>
            <rect x="78" y="120" width="84" height="65" rx="12" fill="#4A90E2" stroke="#2C3E50" stroke-width="4"/>
            <circle cx="100" cy="145" r="5" fill="#FF8C42"/>
            <circle cx="120" cy="145" r="5" fill="#2ECC71"/>
            <circle cx="140" cy="145" r="5" fill="#FF6B6B"/>
            <rect x="45" y="135" width="33" height="16" rx="8" fill="#4A90E2" stroke="#2C3E50" stroke-width="4"/>
            <rect x="162" y="135" width="33" height="16" rx="8" fill="#4A90E2" stroke="#2C3E50" stroke-width="4"/>
            <rect x="92" y="185" width="14" height="22" rx="4" fill="#4A90E2" stroke="#2C3E50" stroke-width="4"/>
            <rect x="78" y="200" width="35" height="15" rx="7" fill="#4A90E2" stroke="#2C3E50" stroke-width="4"/>
            <rect x="134" y="185" width="14" height="22" rx="4" fill="#4A90E2" stroke="#2C3E50" stroke-width="4"/>
            <rect x="127" y="200" width="35" height="15" rx="7" fill="#4A90E2" stroke="#2C3E50" stroke-width="4"/>
          </g>
        </svg>
        <h1>NemesisBot</h1>
      </div>
    </div>

    <div class="sidebar-status">
      <span class="status-dot" :class="appStore.connected ? 'connected' : 'disconnected'"></span>
      <span>{{ appStore.connected ? '已连接' : '未连接' }}</span>
    </div>

    <nav class="sidebar-nav">
      <div v-for="group in visibleNavGroups" :key="group.title" class="nav-section">
        <div
          class="nav-section-title nav-section-toggle"
          :class="{ 'is-collapsed': isCollapsed(group.title) }"
          :title="isCollapsed(group.title) ? '展开 ' + group.title : '收起 ' + group.title"
          @click="toggleGroup(group.title)"
        >
          <span class="nav-chevron" aria-hidden="true">▸</span>
          <span>{{ group.title }}</span>
        </div>
        <a
          v-for="item in group.items"
          v-show="!isCollapsed(group.title)"
          :key="item.id"
          class="nav-item"
          :class="{ active: route.path === item.route }"
          @click="navigate(item.route)"
        >
          <span class="nav-icon">
            <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path :d="item.icon"/></svg>
          </span>
          <span class="nav-label">{{ item.label }}</span>
        </a>
      </div>
    </nav>

    <div class="sidebar-footer">
      <!-- 签名验证状态徽标（2026-09-23 接入计划 §4）：只读三色，gateway 注入状态后显示 -->
      <a
        v-if="sigBadge"
        class="nav-item sig-badge"
        :class="sigBadge.color"
        :title="sigTitle"
      >
        <span class="nav-icon">
          <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z"/></svg>
        </span>
        <span class="nav-label">{{ sigBadge.label }}</span>
      </a>
      <!-- Full Access 激活徽标（2026-09-20）：放行中必须始终可见（急停旁） -->
      <a
        v-if="fullAccess"
        class="nav-item editor-badge"
        title="Full Access 放行中（运行时开关，Agent 重启后自动关闭）— 聊天工具栏或设置页【编辑器】可关闭"
      >
        <span class="nav-icon">⚡</span>
        <span class="nav-label">Full Access 中</span>
      </a>
      <a
        class="nav-item estop-btn"
        :class="{ engaged: estopEngaged }"
        :title="estopEngaged ? '急停中——点击释放' : '触发急停（冻结全部 agent 活动）'"
        @click="toggleEstop()"
      >
        <span class="nav-icon">
          <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><line x1="9" y1="9" x2="15" y2="15"/><line x1="15" y1="9" x2="9" y2="15"/></svg>
        </span>
        <span class="nav-label">{{ estopBusy ? '处理中…' : (estopEngaged ? '⛔ 急停中（点此释放）' : '急停 E-Stop') }}</span>
      </a>
      <!-- 打开主目录（2026-10-29）：顶替迁走的主题切换按钮；模式切换在
           设置页【配色】TAB。系统文件管理器打开 .nemesisbot 根目录。 -->
      <a class="nav-item" title="在系统文件管理器中打开主目录（.nemesisbot 根目录）" @click="openHomeDir()">
        <span class="nav-icon">
          <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z"/></svg>
        </span>
        <span class="nav-label">打开主目录</span>
      </a>
      <!-- L9 自更新三态长条（2026-10-21 按钮流计划 §3.6）：无更新不渲染；
           hidden 之外四态 =【下载更新】/ 进度条+取消 /【开始更新】/ 更新执行中 -->
      <div v-if="suState !== 'hidden'" class="nav-item selfupdate-item">
        <div v-if="suState === 'downloading'" class="su-progress" title="正在下载更新包（完成后需点击开始更新）">
          <div class="su-progress-top">
            <span class="su-progress-title">正在下载更新…</span>
            <a class="su-cancel" title="取消下载（已下载内容将清空）" @click="suCancel()">✕</a>
          </div>
          <div class="su-progress-track">
            <div class="su-progress-fill" :class="{ indeterminate: suPct === null }" :style="{ width: suProgressWidth }"></div>
          </div>
          <div class="su-progress-text">{{ suProgressLabel }}</div>
        </div>
        <a v-else-if="suState === 'applying'" class="su-action applying" title="签名校验与程序替换进行中，成功后自动重启（重启期间连接会短暂中断）">
          <span class="nav-icon">⏳</span>
          <span class="nav-label">更新执行中，即将重启…</span>
        </a>
        <a v-else class="su-action" :title="suActionTitle" @click="suState === 'ready' ? suApply() : suDownload()">
          <span class="nav-icon">
            <svg v-if="suState === 'ready'" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polyline points="23 4 23 10 17 10"/><polyline points="1 20 1 14 7 14"/><path d="M3.51 9a9 9 0 0 1 14.85-3.36L23 10M1 14l4.64 4.36A9 9 0 0 0 20.49 15"/></svg>
            <svg v-else width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><polyline points="7 10 12 15 17 10"/><line x1="12" y1="15" x2="12" y2="3"/></svg>
          </span>
          <span class="nav-label">{{ suActionLabel }}</span>
        </a>
      </div>
      <a class="nav-item" @click="handleLogout()">
        <span class="nav-icon">
          <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4"/><polyline points="16 17 21 12 16 7"/><line x1="21" y1="12" x2="9" y2="12"/></svg>
        </span>
        <span class="nav-label">退出</span>
      </a>
    </div>

    <div class="sidebar-toggle" @click="appStore.toggleSidebar()">
      <span>{{ appStore.sidebarCollapsed ? '\u00BB' : '\u00AB' }}</span>
    </div>
  </aside>
</template>

<style scoped>
/* 折叠分组开关（2026-11-06 导航收敛）：▸ 展开态朝下（rotate 90°），收起态朝右 */
.nav-section-toggle {
  cursor: pointer;
  user-select: none;
  display: flex;
  align-items: center;
  gap: 6px;
}
.nav-section-toggle:hover {
  opacity: 0.8;
}
.nav-chevron {
  display: inline-block;
  font-size: 10px;
  line-height: 1;
  transition: transform 0.15s ease;
  transform: rotate(90deg);
}
.nav-section-toggle.is-collapsed .nav-chevron {
  transform: rotate(0deg);
}
/* 整栏收起（56px 图标条）：组开关无标签语义，藏箭头、禁手势 */
.sidebar.collapsed .nav-chevron {
  display: none;
}
.sidebar.collapsed .nav-section-toggle {
  cursor: default;
}
.editor-badge {
  color: #e6a23c;
}
/* 签名验证徽标三色（2026-09-23 接入计划 §4）：
   ok=Valid 绿 / bad=Tampered 红（warn 态继续运行，必须刺眼）/ warn=其余+off+降级 黄 */
.sig-badge.ok {
  color: #2ecc71;
}
.sig-badge.bad {
  color: #ff4d4d;
  font-weight: 600;
  background: rgba(255, 77, 77, 0.14);
}
.sig-badge.warn {
  color: #e6a23c;
}
.estop-btn {
  cursor: pointer;
}
.estop-btn.engaged {
  color: #ff4d4d;
  background: rgba(255, 77, 77, 0.14);
  font-weight: 600;
}
.estop-btn.engaged .nav-icon {
  animation: estop-pulse 1.4s ease-in-out infinite;
}
@keyframes estop-pulse {
  0%, 100% { opacity: 1; }
  50% { opacity: 0.35; }
}
/* L9 自更新三态长条（2026-10-21 按钮流计划 §3.6） */
.selfupdate-item {
  display: block;
  padding: 0;
}
.su-action {
  display: flex;
  align-items: center;
  gap: 10px;
  width: 100%;
  padding: 10px 14px;
  color: #4a9eff;
  cursor: pointer;
}
.su-action:hover {
  background: rgba(74, 158, 255, 0.12);
}
.su-action.applying {
  color: #e6a23c;
  cursor: default;
}
.su-progress {
  width: 100%;
  padding: 8px 14px;
}
.su-progress-top {
  display: flex;
  justify-content: space-between;
  align-items: center;
  font-size: 12px;
}
.su-cancel {
  cursor: pointer;
  color: #ff6b6b;
  padding: 0 4px;
}
.su-cancel:hover {
  color: #ff4d4d;
}
.su-progress-track {
  height: 6px;
  border-radius: 3px;
  background: rgba(128, 128, 128, 0.25);
  overflow: hidden;
  margin: 6px 0 4px;
}
.su-progress-fill {
  height: 100%;
  border-radius: 3px;
  background: #4a9eff;
  transition: width 0.2s ease;
}
/* 总大小未知（Content-Length 缺位）→ 往复滑块表意「进行中」 */
.su-progress-fill.indeterminate {
  animation: su-indeterminate 1.2s ease-in-out infinite;
}
@keyframes su-indeterminate {
  0% { margin-left: -40%; }
  100% { margin-left: 100%; }
}
.su-progress-text {
  font-size: 11px;
  opacity: 0.75;
}
/* 收起态（56px 栏）：进度条压成迷你轨道——藏两行文本（类名不带 nav-label，
   收起态 display:none 射程外，曾继承 .nav-item 的 nowrap 溢出栏外压盖主
   内容），保留 ✕ 取消钮 + 居中窄轨道；容器 title hover 提示仍在。 */
.sidebar.collapsed .selfupdate-item {
  margin: 1px 4px;
}
.sidebar.collapsed .su-progress {
  padding: 8px;
}
.sidebar.collapsed .su-progress-title,
.sidebar.collapsed .su-progress-text {
  display: none;
}
.sidebar.collapsed .su-progress-top {
  justify-content: center;
}
.sidebar.collapsed .su-progress-track {
  margin: 4px 0 0;
}
</style>
