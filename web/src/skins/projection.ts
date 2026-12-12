/**
 * 皮肤数据投影 + 动作白名单装配（v2 结构引擎数据面）。
 *
 * 投影（skinProjection）是宿主 → 皮肤的**唯一数据通道**：全部字段宿主
 * 算好（时间分组 / relTime / active / 连接文案 / 版本·模型分隔符……），
 * 引擎只声明式渲染（for/bind/if），皮肤包不做任何数据加工、不持逻辑。
 * 装配点 = AppLayout setup 调 `setupSkinProjection(router)`（幂等；模块级
 * effectScope——AppLayout 卸载不拆投影，皮肤热切 / 组件重挂零重建）。
 *
 * 数据源（全部现成单例，零新协议）：
 * - brand/version/scenes ← skinState.meta（useSkin 的 skins.detail）
 * - connected/connectionText/readyText/mobileOpen ← appStore
 * - statusVersion/model ← GET /api/status（REST X-Auth-Token 头鉴权，
 *   S26 起 query token 载体退役；自 AppLayout fetchStatusbar 迁入；
 *   分隔符「 · 」宿主拼好）
 * - navPrimary/navMore ← 静态导航表（SkinSidebar 迁入 + forge/license
 *   补齐原生覆盖；featureOn + router.resolve matched 双过滤防死链）
 * - sessionGroups/hasSessions ← sessionStore（SkinSidebar 时间分组迁移）
 * - estop 三态 ← WSAPI estop.status 10s 轮询（sidebar 槽在场才启停）
 * - signature ← WSAPI security.signature_verify_status（进程内不变，
 *   取到一次即止；三色口径照 Sidebar.vue sigBadge）
 * - fullAccess ← useEditorMode；theme/themeToggleLabel ← useTheme
 * - v3 chat 切片：messages（含同源 marked contentHtml）/chatBusy/inputText
 *   ← chatStore；mode ← useEditorMode
 * - v3 pages 切片：按路由注册的 WSAPI 装载器（独立于内置视图——page 槽
 *   替换视图后视图不挂载，数据必须自装载；首批 models/persona/skills）
 *
 * 动作白名单是**唯一交互出口**：route / new-chat / switch-session /
 * remove-session / fill-input / estop-toggle / toggle-theme / logout /
 * chat-send / chat-stop（+ 引擎内建 local:toggle）。confirm 在
 * remove-session 处理器内。输入 sink 是唯一写通道（chat.input）。
 */

import { effectScope, computed, reactive, watch, watchEffect } from 'vue'
import type { Router } from 'vue-router'
import { useAppStore } from '../stores/app'
import { useAuthStore } from '../stores/auth'
import { useChatStore } from '../stores/chat'
import { useSessionStore } from '../stores/session'
import type { SessionEntry } from '../composables/useChatApi'
import { httpGet } from '../composables/useWebSocket'
import { apiUrl } from '../lib/appBase'
import { useWSAPI } from '../composables/useWSAPI'
import { useToast } from '../composables/useToast'
import { useTheme } from '../composables/useTheme'
import { fullAccess } from '../composables/useEditorMode'
import { renderMarkdownHtml } from '../utils/markdown'
// L6++ 双分组派生单一真相源（与原生 SessionSidebar 同源——2026-11-18
// focus 皮肤抽取；pin/排序/谱系树口径不再各写一份）。
import { deriveSessionGroups, sessionTitle, togglePin, unpinIfDeleted, isPinned, cycleSort, sessionSort, SORT_LABELS } from '../utils/sessionGrouping'
import { useChatApi } from '../composables/useChatApi'
import { makeWfEditHiddenPredicate } from '../composables/wfEditSessions'
import { skinState, skinHasSlot, getSkinEngine } from '../composables/useSkin'
import { registerSkinActions, registerSkinFields } from './actions'
import { bridgeSend, bridgeStop } from './chatBridge'
import type { SkinNavItem, SkinProjection } from './types'

/** 投影单例（reactive；引擎只读消费）。 */
export const skinProjection = reactive<SkinProjection>({
  brand: '',
  version: '',
  scenes: [],
  connected: false,
  connectionText: '未连接',
  readyText: '离线',
  statusVersion: '',
  model: '',
  mobileOpen: false,
  navPrimary: [],
  navMore: [],
  sessionGroups: [],
  projectGroups: [],
  hasSessions: false,
  currentSessionId: '',
  sortLabel: SORT_LABELS[sessionSort.value],
  estopEngaged: false,
  estopBusy: false,
  estopLabel: '急停',
  signature: { visible: false, state: 'unsigned', label: '', title: '' },
  fullAccess: false,
  theme: 'dark',
  themeToggleLabel: '',
  messages: [],
  chatBusy: false,
  inputText: '',
  mode: 'build',
  isPlan: false,
  work: null,
  pages: {},
})

// ---- 导航静态表（SkinSidebar 迁移 + forge/license 补齐原生覆盖）----

/** 主导航四项（WB 视觉形态映射真实页面；16×16 viewBox 24 描边图标）。 */
const NAV_PRIMARY: Omit<SkinNavItem, 'active'>[] = [
  {
    label: '人格',
    path: '/persona',
    icon: 'M12 12c2.21 0 4-1.79 4-4s-1.79-4-4-4-4 1.79-4 4 1.79 4 4 4zm0 2c-2.67 0-8 1.34-8 4v2h16v-2c0-2.66-5.33-4-8-4z',
  },
  { label: '代码开发', path: '/coding', icon: 'M16 18l6-6-6-6M8 6l-6 6 6 6' },
  {
    label: 'Skills',
    path: '/skills',
    icon: 'M12 2l2.4 4.86 5.36.78-3.88 3.78.92 5.34L12 14.24l-4.8 2.52.92-5.34L4.24 7.64l5.36-.78L12 2z',
  },
  {
    label: '定时任务',
    path: '/tasks',
    icon: 'M9 11l3 3L22 4 M21 12v7a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h11',
  },
]

/** 「更多」flyout：其余全部管理页（含 forge/license，功能可达性不缩水）。 */
const NAV_MORE: { id: string; label: string; path: string }[] = [
  { id: 'overview', label: '概览', path: '/overview' },
  { id: 'usage', label: '使用统计', path: '/usage' },
  { id: 'logs', label: '日志', path: '/logs' },
  { id: 'models', label: '模型', path: '/models' },
  { id: 'memory', label: '记忆', path: '/memory' },
  { id: 'persona-shop', label: '人格超市', path: '/persona-shop' },
  { id: 'mcp', label: 'MCP', path: '/mcp' },
  { id: 'hooks', label: 'HOOK', path: '/hooks' },
  { id: 'commands', label: '命令', path: '/commands' },
  { id: 'plugins', label: '插件', path: '/plugins' },
  { id: 'channels', label: '通道', path: '/channels' },
  { id: 'workflows', label: '工作流', path: '/workflows' },
  // 事件管理面（项1 事件驱动唤醒 P2）/ 循环管理面（项5 durable loop，
  // 2026-11-17 并入执行单元复合页【执行循环】TAB——旧 /loops 深链 redirect
  // 落 ?tab=loops，皮肤紧凑导航直接指向 TAB 深链）。
  { id: 'events', label: '事件', path: '/events' },
  { id: 'loops', label: '循环', path: '/executors?tab=loops' },
  { id: 'goals', label: '目标', path: '/goals' },
  { id: 'forge', label: 'Forge', path: '/forge' },
  { id: 'board', label: '看板', path: '/board' },
  { id: 'cluster', label: '集群', path: '/cluster' },
  { id: 'security-overview', label: '安全', path: '/security-overview' },
  { id: 'scanner', label: '扫描器', path: '/scanner' },
  { id: 'sandbox', label: '沙盒', path: '/sandbox' },
  { id: 'terminal', label: '终端', path: '/terminal' },
  { id: 'local-models', label: '本地模型', path: '/local-models' },
  { id: 'tools', label: 'Tools', path: '/tools' },
  { id: 'sdk', label: '二次开发', path: '/sdk' },
  { id: 'proxy-settings', label: '代理设置', path: '/proxy-settings' },
  { id: 'settings', label: '设置', path: '/settings' },
  { id: 'about', label: '关于', path: '/about' },
  { id: 'license', label: 'License', path: '/license' },
]

/** feature 裁剪门控（Sidebar.vue itemFeature 同款：VITE_FEATURE_<KEY>=false 隐藏）。 */
const ITEM_FEATURE: Record<string, string> = {
  usage: 'USAGE',
  memory: 'MEMORY',
  workflows: 'WORKFLOW',
  forge: 'FORGE',
  // 用户习惯画像页（forge B 线）：与 navModel.ITEM_FEATURE 同源（profile.*
  // 后端随 forge feature 注册，自进化组整组同门）。
  profile: 'FORGE',
  cluster: 'CLUSTER',
  // scanner 挂独立 scanner feature（2026-09-28 从 security 拆出；与
  // navModel.ITEM_FEATURE 同源——此表曾陈旧地写 security: 'SECURITY' /
  // scanner: 'SECURITY'，2026-11-10 十层页面化对齐清理）。
  scanner: 'SCANNER',
  sandbox: 'SANDBOX',
  vm: 'VM',
  board: 'BOARD',
  terminal: 'TERMINAL',
  // 安全域入口 + 本地模型页（BUG-20261204-037：与 navModel.ITEM_FEATURE
  // 同源收编——两键此前漏挂，靠 router.resolve 第二层兜住无行为差，但
  // 本表对「路径常注册」类条目（loops→LOOP）是承重层，漏法复发即死按钮）。
  'security-overview': 'SECURITY',
  'local-models': 'VOICE',
  // 事件/循环/目标管理面（项1/项5/目标系统）：events / loop / goals
  // feature 闸（与 navModel 同源映射；VITE_FEATURE_<KEY>=false 裁掉）。
  events: 'EVENTS',
  loops: 'LOOP',
  goals: 'GOALS',
}

// ---- 会话时间分组（SkinSidebar L104-138 迁移；展示名 sessionTitle
// 自 2026-11-18 起用 utils/sessionGrouping 单一真相源）----

function relTime(s: SessionEntry): string {
  if (!s.lastTime) return ''
  const t = Date.parse(s.lastTime)
  if (Number.isNaN(t)) return ''
  const diff = Date.now() - t
  if (diff < 60000) return '刚刚'
  if (diff < 3600000) return `${Math.floor(diff / 60000)} 分钟前`
  if (diff < 86400000) return `${Math.floor(diff / 3600000)} 小时前`
  return `${Math.floor(diff / 86400000)} 天前`
}

function groupSessions(sessions: SessionEntry[]): { label: string; items: SessionEntry[] }[] {
  const now = new Date()
  const startOfToday = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime()
  const dayMs = 86400000
  const groups = [
    { label: '今天', items: [] as SessionEntry[] },
    { label: '昨天', items: [] as SessionEntry[] },
    { label: '7 天内', items: [] as SessionEntry[] },
    { label: '更早', items: [] as SessionEntry[] },
  ]
  for (const s of sessions) {
    const t = s.lastTime ? Date.parse(s.lastTime) : NaN
    if (Number.isNaN(t)) groups[3].items.push(s)
    else if (t >= startOfToday) groups[0].items.push(s)
    else if (t >= startOfToday - dayMs) groups[1].items.push(s)
    else if (t >= startOfToday - 7 * dayMs) groups[2].items.push(s)
    else groups[3].items.push(s)
  }
  return groups.filter((g) => g.items.length > 0)
}

// ---- 状态栏取数（AppLayout fetchStatusbar 迁入）----

interface StatusbarStatus {
  version?: string
  model?: string
}

/** 活跃模型展示名（provider/name → name 段；OverviewView 同款口径）。 */
function shortModel(m?: string): string {
  if (!m) return ''
  const i = m.indexOf('/')
  return i >= 0 ? m.slice(i + 1) : m
}

function fetchStatusbar(): void {
  // S26（2026-12-02）：query token 载体退役——REST 面唯一凭据载体是请求头。
  // httpGet（useWebSocket）自带 X-Auth-Token（内存优先 + localStorage 兜底，
  // 与旧 ?token= 取值链同口径）；URL 恒净。
  httpGet<StatusbarStatus>(apiUrl('/api/status'))
    .then((s) => {
      // 分隔符宿主拼好（structure.html 直接 bind；  对齐原版间距）
      skinProjection.statusVersion = s.version ? ` · v${s.version}` : ''
      const m = shortModel(s.model)
      skinProjection.model = m ? ` · ${m}` : ''
    })
    .catch(() => {
      // 拉取失败静默——状态栏少两段展示，不炸
    })
}

let wired = false

/**
 * 装配投影与动作白名单（AppLayout setup 调用；幂等单例）。
 * `router` 必须从 setup 上下文传入（useRouter 不能在模块层调用）。
 */
export function setupSkinProjection(router: Router): void {
  if (wired) return
  wired = true

  const appStore = useAppStore()
  const sessionStore = useSessionStore()
  const chatStore = useChatStore()
  const auth = useAuthStore()
  const { request } = useWSAPI()
  const toast = useToast()
  const { theme, toggleTheme } = useTheme()

  const scope = effectScope()
  scope.run(() => {
    // 工作流编辑会话隐藏谓词（与原生侧栏同源工厂——登记表+绑定表并集）。
    const isWfEditSession = makeWfEditHiddenPredicate(sessionStore)
    // 引擎挂投影（唯一数据通道）+ 白名单（唯一交互出口）。
    const engine = getSkinEngine()
    engine.projection = skinProjection

    registerSkinActions(engine.actionHandlers, {
      route: (arg) => {
        if (!arg) return
        engine.local.moreOpen = false
        appStore.showMobileSidebar = false
        void router.push(arg)
      },
      'new-chat': () => {
        void sessionStore.create().then((sid) => {
          if (!sid) {
            toast.error('新建会话失败')
            return
          }
          void router.push('/')
        })
      },
      'switch-session': (arg) => {
        if (!arg) return
        engine.local.moreOpen = false
        sessionStore.switchTo(arg)
        appStore.showMobileSidebar = false
        void router.push('/')
      },
      'remove-session': (arg) => {
        const s = sessionStore.sessions.find((x) => x.id === arg)
        if (!s) return
        if (!window.confirm(`删除会话「${sessionTitle(s)}」？将移入回收站，90 天后自动清除。`)) return
        void sessionStore.remove(arg).then((ok) => {
          // pin 只在真删成功后清（BUG-20261106-029 横向纪律，与原生侧栏同源）。
          if (ok) unpinIfDeleted(arg)
          else toast.error('删除会话失败')
        })
      },
      // ---- 会话操作补全（2026-11-18 focus 皮肤：能力不能丢——原生侧栏
      // 全部行级操作经动作白名单开放给结构皮肤）----
      'pin-session': (arg) => {
        if (arg) togglePin(arg)
      },
      'rename-session': (arg) => {
        const s = sessionStore.sessions.find((x) => x.id === arg)
        if (!s) return
        const name = window.prompt('会话名称', sessionTitle(s))
        if (name === null) return
        const trimmed = name.trim()
        if (!trimmed) return
        void sessionStore.rename(arg, trimmed).then((ok) => {
          if (!ok) toast.error('重命名失败')
        })
      },
      'clear-session': (arg) => {
        const s = sessionStore.sessions.find((x) => x.id === arg)
        if (!s) return
        if (!window.confirm(`清空「${sessionTitle(s)}」的所有消息？会话保留，历史清空。`)) return
        void sessionStore.clear(arg).then((ok) => {
          if (!ok) toast.error('清空失败')
        })
      },
      'export-session': (arg) => {
        const s = sessionStore.sessions.find((x) => x.id === arg)
        if (!s) return
        void sessionStore.exportSession(arg)
          .then((resp) => {
            const blob = new Blob([JSON.stringify(resp.messages, null, 2)], {
              type: 'application/json',
            })
            const url = URL.createObjectURL(blob)
            const a = document.createElement('a')
            a.href = url
            a.download = `session-${arg}.json`
            a.click()
            URL.revokeObjectURL(url)
          })
          .catch(() => toast.error('导出失败'))
      },
      'branch-session': (arg) => {
        // 默认全量分叉（对齐 CLI 省略 --at 的语义；分岔点选择等高级形态
        // 仍是原生侧栏弹窗的领地——皮肤 V1 不带弹窗组件）。
        const api = useChatApi()
        void api
          .fork(arg)
          .then(async (resp) => {
            toast.success(`已分叉出新会话（保留 ${resp.kept_messages} 条消息）`)
            await sessionStore.fetchList(true)
            sessionStore.switchTo(resp.session_id)
            void router.push('/')
          })
          .catch((e) => toast.error(String((e as Error)?.message ?? e)))
      },
      'toggle-mode': () => {
        const target = chatStore.agentMode === 'plan' ? 'build' : 'plan'
        void request('chat', 'set_mode', {
          session_id: sessionStore.currentId || '',
          mode: target,
        })
          .then((data: any) => {
            if (data?.mode === 'plan' || data?.mode === 'build') chatStore.setAgentMode(data.mode)
          })
          .catch((e) => toast.error(String((e as Error)?.message ?? e)))
      },
      'cycle-sort': () => {
        // 排序键轮转（recent→created→name，localStorage 持久）——原生侧栏
        // 顶部排序按钮同源 sessionGrouping 单例，皮肤侧栏标签跟随 sortLabel。
        cycleSort()
      },
      'fill-input': (arg) => {
        chatStore.input = arg ? `${arg}：` : ''
        chatStore.focusInputNonce++
      },
      'chat-send': () => {
        bridgeSend()
      },
      'chat-stop': () => {
        bridgeStop()
      },
      'estop-toggle': () => {
        void toggleEstop()
      },
      'toggle-theme': () => {
        toggleTheme()
      },
      logout: () => {
        auth.logout()
      },
    })

    // 连接 / 移动抽屉 / 品牌（meta 到位自动跟随）。
    watchEffect(() => {
      skinProjection.brand = skinState.meta?.brand || skinState.id
      skinProjection.version = skinState.meta?.version || ''
      skinProjection.scenes = skinState.meta?.scenes || []
      skinProjection.connected = appStore.connected
      skinProjection.connectionText = appStore.connected ? '已连接' : '未连接'
      skinProjection.readyText = appStore.connected ? '就绪' : '离线'
      skinProjection.mobileOpen = appStore.showMobileSidebar
    })

    // 主导航 active 随路由 + 未注册路由剔除（BUG-20261129-057：/coding 挂
    // LSP feature 门控，lsp=false + skins=true 裁剪组合下路由不注册，主导航
    // 曾恒渲染死按钮。navMore 有同款双过滤，主导航漏挂——条目无 id 键走不
    // 了 ITEM_FEATURE 表，router.resolve 一层即完备：feature 裁剪的路由必
    // 然 matched 空，与路由门控天然同源）。
    watchEffect(() => {
      const p = router.currentRoute.value.path
      skinProjection.navPrimary = NAV_PRIMARY.filter(
        (n) => router.resolve(n.path).matched.length > 0,
      ).map((n) => ({ ...n, active: p === n.path }))
    })

    // flyout：feature 裁剪 + 未注册路由双过滤（点了跳空的的不列）。
    skinProjection.navMore = NAV_MORE.filter(
      (it) =>
        (ITEM_FEATURE[it.id]
          ? (import.meta.env['VITE_FEATURE_' + ITEM_FEATURE[it.id]] as string | undefined) !== 'false'
          : true) && router.resolve(it.path).matched.length > 0
    ).map((it) => ({ label: it.label, path: it.path }))

    // 会话历史（时间分组 + relTime + active 全宿主算好）。
    watchEffect(() => {
      const sessions = sessionStore.sessions
      const cur = sessionStore.currentId
      const p = router.currentRoute.value.path
      skinProjection.sessionGroups = groupSessions(sessions).map((g) => ({
        label: g.label,
        sessions: g.items.map((s) => ({
          id: s.id,
          title: sessionTitle(s),
          relTime: relTime(s),
          active: s.id === cur && p === '/',
          pinned: false,
        })),
      }))
      skinProjection.hasSessions = sessions.length > 0
      skinProjection.currentSessionId = cur || ''
    })

    // L6++ 双分组（2026-11-18 focus 皮肤）：项目组/对话组/孤儿组，与原生
    // 侧栏同一 deriveSessionGroups 派生（pin/排序/谱系树口径天然一致）。
    // sidebar 槽不在场 = 置空省算（与 messages 的 chat 槽闸同款纪律）。
    watchEffect(() => {
      if (!skinHasSlot('sidebar')) {
        skinProjection.projectGroups = []
        return
      }
      const cur = sessionStore.currentId
      const p = router.currentRoute.value.path
      skinProjection.sortLabel = SORT_LABELS[sessionSort.value]
      skinProjection.projectGroups = deriveSessionGroups(
        sessionStore.sessions,
        sessionStore.projects,
        isWfEditSession,
      ).map((g) => ({
        key: g.key,
        header: g.header,
        sessions: g.items.map((s) => ({
          id: s.id,
          title: sessionTitle(s),
          relTime: relTime(s),
          active: s.id === cur && p === '/',
          pinned: isPinned(s.id),
          depth: s.lineageDepth,
        })),
      }))
    })

    // Full Access / 主题投影。
    watchEffect(() => {
      skinProjection.fullAccess = fullAccess.value
      skinProjection.theme = theme.value
      skinProjection.themeToggleLabel = theme.value === 'dark' ? '切换到亮色模式' : '切换到暗色模式'
    })

    // ---- v3 chat 切片：messages（同源 marked contentHtml）/ busy / 输入 /
    // 模式。contentHtml 只在 chat 槽在场时渲染成本才值得：无槽 = 置空并
    // 跳过全量映射；markdown 按内容字符串缓存（长会话追加消息不再对历史
    // 全量重渲，cache 超 500 条整体清——内容寻址，watchdog 重建也稳定）。
    const chatSlotActive = computed(() => skinHasSlot('chat'))
    const mdCache = new Map<string, string>()
    watchEffect(() => {
      skinProjection.chatBusy = chatStore.streaming
      skinProjection.inputText = chatStore.input
      skinProjection.mode = chatStore.agentMode
      skinProjection.isPlan = chatStore.agentMode === 'plan'
    })
    watchEffect(() => {
      if (!chatSlotActive.value) {
        skinProjection.messages = []
        skinProjection.work = null
        return
      }
      // 工具活动时间线（WorkRecorder 形态原样透传；原生 live 折叠块同源
      // 缓冲——ingest/adopt 三路入口统一落 pendingWork，零第二份转换）。
      skinProjection.work = chatStore.pendingWork
      if (mdCache.size > 500) mdCache.clear()
      const msgs = chatStore.messages
      skinProjection.messages = msgs.map((m, i) => {
        let contentHtml = ''
        if (m.role === 'assistant') {
          contentHtml = mdCache.get(m.content) ?? renderMarkdownHtml(m.content, { breaks: true })
          mdCache.set(m.content, contentHtml)
        }
        return {
          id: m.rowIndex ?? i,
          role: m.role,
          isUser: m.role === 'user',
          isError: m.role === 'error',
          content: m.content,
          contentHtml,
          time: m.timestamp,
          model: m.model ?? '',
          sourceNode: m.sourceNode ?? '',
          imageCount: m.imageCount ?? 0,
        }
      })
    })

    // 输入 sink（皮肤输入框 → chat.input 唯一写通道）。
    registerSkinFields(getSkinEngine().fieldSinks, {
      'chat.input': (v) => {
        chatStore.input = v
      },
    })

    // ---- v3 pages 切片：按路由注册的 WSAPI 装载器 ----
    // page:<path> 槽**替换**内置视图 → 视图不挂载、数据必须自装载（独立
    // 于视图生命周期）。路由激活且槽在场时拉一次；契约 = WSAPI 响应**原文**
    // （pages[path] 即响应对象，皮肤按 wsapi-commands 文档绑定字段，宿主
    // 零映射）。未注册路由 = 拉不到数据（皮肤自担空态布局）。
    const pageLoaders: Record<string, () => Promise<unknown>> = {
      '/models': () => request('models', 'list', {}, 8000),
      '/persona': () => request('persona', 'list', {}, 8000),
      '/skills': () => request('skills', 'installed', {}, 8000),
    }
    // 竞态守卫：切走再切回时，前一轮慢响应不得覆盖新一轮数据。
    const pageFetchSeq: Record<string, number> = {}
    watch(
      () => router.currentRoute.value.path,
      (p) => {
        const loader = pageLoaders[p]
        if (!loader || !skinHasSlot('page:' + p)) return
        const seq = (pageFetchSeq[p] = (pageFetchSeq[p] ?? 0) + 1)
        loader()
          .then((resp) => {
            // 拉取期间路由已切走 / 已有更新一轮 → 丢弃（防串台/防旧覆新）
            if (router.currentRoute.value.path !== p) return
            if (pageFetchSeq[p] !== seq) return
            skinProjection.pages[p] = (resp ?? {}) as Record<string, unknown>
          })
          .catch(() => {
            // WS 未就绪/后端不可用——保留旧数据（皮肤读到什么渲染什么）
          })
      },
      { immediate: true }
    )
  })

  // ---- E-Stop + 签名（Sidebar.vue 同款口径；sidebar 槽在场才轮询）----

  let estopTimer: ReturnType<typeof setInterval> | undefined

  async function refreshEstop(): Promise<void> {
    try {
      const resp = await request('estop', 'status', {}, 5000)
      skinProjection.estopEngaged = !!(resp && resp.engaged)
      skinProjection.estopLabel = skinProjection.estopEngaged ? '释放急停' : '急停'
    } catch {
      // WS 未就绪或后端不可用——保持原状态，下个轮询周期再试
    }
  }

  async function toggleEstop(): Promise<void> {
    if (skinProjection.estopBusy) return
    skinProjection.estopBusy = true
    try {
      const cmd = skinProjection.estopEngaged ? 'release' : 'trigger'
      const resp = await request('estop', cmd, {}, 5000)
      skinProjection.estopEngaged = !!(resp && resp.engaged)
    } catch (e) {
      console.error('[E-Stop] toggle failed:', e)
    } finally {
      skinProjection.estopBusy = false
    }
    skinProjection.estopLabel = skinProjection.estopEngaged ? '释放急停' : '急停'
  }
  // 签名徽标（进程内不变，取到一次即止；estop 轮询里捎带重试）。
  let sigLoaded = false
  const sigState = { mode: '', locked: false, result: null as string | null, keyFp: null as string | null, detail: '' }

  function projectSignature(): void {
    if (!sigLoaded) {
      skinProjection.signature = { visible: false, state: 'unsigned', label: '', title: '' }
      return
    }
    const { mode, locked, result, keyFp, detail } = sigState
    // 三色口径（Sidebar sigBadge）：Valid=绿 / Tampered=红 / 其余=黄。
    let state: string
    let label: string
    if (result === 'Valid') {
      state = 'verified'
      label = locked ? '🔒 签名已验证' : '签名已验证'
    } else if (result === 'Tampered') {
      state = 'invalid'
      label = '签名已被篡改'
    } else if (mode === 'off') {
      state = 'unverified'
      label = '签名验证 关'
    } else {
      state = 'unverified'
      label = '签名验证异常'
    }
    const parts = [`模式: ${mode}${locked ? '（锁定版，config 不可关）' : ''}`]
    if (result) parts.push(`启动自验: ${result}`)
    if (keyFp) parts.push(`签名者: ${keyFp}`)
    if (detail) parts.push(detail)
    skinProjection.signature = { visible: true, state, label, title: parts.join('\n') }
  }

  async function refreshSigVerify(): Promise<void> {
    if (sigLoaded) return
    try {
      const resp: any = await request('security', 'signature_verify_status', {}, 5000)
      if (!resp || !resp.injected) return // 测试/降级装配：不显示
      sigState.mode = resp.mode ?? ''
      sigState.locked = !!resp.locked
      sigState.result = resp.last_result ?? null
      sigState.keyFp = resp.key_fp ?? null
      sigState.detail = resp.detail ?? ''
      sigLoaded = true
    } catch {
      // WS 未就绪——保持未加载，下个轮询周期再试
    }
    projectSignature()
  }

  watch(
    () => skinHasSlot('sidebar'),
    (on) => {
      if (on && !estopTimer) {
        void refreshEstop()
        void refreshSigVerify()
        estopTimer = setInterval(() => {
          void refreshEstop()
          void refreshSigVerify() // 已加载即 no-op
        }, 10000)
      } else if (!on && estopTimer) {
        clearInterval(estopTimer)
        estopTimer = undefined
        projectSignature()
      }
    },
    { immediate: true }
  )

  // 状态栏取数：statusbar 槽在场拉一次（皮肤热切重进不再重复拉也无妨——
  // 同接口幂等；AppLayout 原行为同款）。
  watch(
    () => skinHasSlot('statusbar'),
    (on) => {
      if (on) fetchStatusbar()
    },
    { immediate: true }
  )

  // 会话列表入场拉取（store 内带 5s 缓存与静默容错；ChatView 也会拉，
  // 重复零开销）。
  watch(
    () => skinHasSlot('sidebar'),
    (on) => {
      if (on) {
        void sessionStore.fetchList()
        void sessionStore.fetchProjects()
      }
    },
    { immediate: true }
  )
}
