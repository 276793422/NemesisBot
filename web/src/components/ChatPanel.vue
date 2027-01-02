<script setup lang="ts">
import { ref, reactive, nextTick, onMounted, onUnmounted, watch, computed, inject } from 'vue'
import { useChatStore, type ChatMessage } from '../stores/chat'
import { useAppStore } from '../stores/app'
import { useAuthStore } from '../stores/auth'
import { connect, send, sendHistoryRequest, onMessage, removeMessageHandler, wsStatus, type MediaRef } from '../composables/useWebSocket'
import { useWSAPI } from '../composables/useWSAPI'
// L2（devtool-upgrade 阶段 6）：SSE resync 提示 → 会话全量刷新兜底。
import { on as onSSE, off as offSSE } from '../composables/useSSE'
import { useInboxStatus } from '../composables/useInboxStatus'
// P4（能力扩展 WS8）：chat.queue_status 徽标（steer/followUp 分队列计数）。
import { useQueueStatus } from '../composables/useQueueStatus'
import { useSlashCommands, filterSlashCommands, type SlashCommand } from '../composables/useSlashCommands'
// I5（2026-10-17）：文件树 📌 上下文文件——发送时随 chat.send 上报。
import { useFileTreePanel } from '../composables/useFileTreePanel'
import { useSessionStore } from '../stores/session'
import { uploadImage, validateImageFile, type UploadedImage } from '../composables/useImageUpload'
import { useToast } from '../composables/useToast'
import { useApprovals } from '../composables/useApprovals'
import { useEditorMode } from '../composables/useEditorMode'
import { useSessionAllowAll } from '../composables/useSessionAllowAll'
// 会话工具状态单例（2026-11-19 拆分迁移）：思考强度/分享/委派状态真值，
// 与 SessionResourcesPanel「会话工具」分节共享（弹窗渲染仍在本组件）。
import { useComposerTools } from '../composables/useComposerTools'
import { RESOURCES_PANEL_CTL, type ResourcesPanelCtl } from '../composables/useResourcesPanel'
import { useVoiceControls } from '../composables/useVoiceControls'
// 提案 C（2026-11-19）：资源窗开合控制由 ChatView 提供（provide/inject）；
// 无 ChatView 的挂载面 = null → 输入框右侧资源窗开关按钮不渲染。
const resourcesCtl = inject<ResourcesPanelCtl | null>(RESOURCES_PANEL_CTL, null)
// 2026-11-12 会话分叉入口（PLAN 234）：fork 走 HTTP（WSAPI 无 sessions.fork）
// + 「⋯」菜单与全局右键菜单互斥单开。
import { useChatApi } from '../composables/useChatApi'
import { useContextMenu } from '../composables/useContextMenu'
// 皮肤结构挂载点（主页启动器槽）：skinHasSlot('launcher') 才渲染
import { skinHasSlot } from '../composables/useSkin'
import SkinSlot from './SkinSlot.vue'
// v3 chat 槽：真实发送/停止管线注册进委托桥（皮肤 chat-send/chat-stop 动作
// 经桥调用，零管线复制；卸载注销——桥空时动作诚实 no-op）
import { registerChatBridge, unregisterChatBridge } from '../skins/chatBridge'
// H2 (2026-09-05): todo 清单面板（todowrite 工具的实时渲染）。
import TodoPanel from './chat/TodoPanel.vue'

import ShareModal from './ShareModal.vue'
// 角色目录与客户端委派（2026-09-28）：委派弹窗（roles.list + chat.spawn）。
import DelegateDialog from './DelegateDialog.vue'
import HistoryPickerModal from './chat/HistoryPickerModal.vue'
// 2026-10-30 Work 时间线：长任务「叙述+工具」交错折叠块（落地态+live 态
// 共用），取代旧 ToolCallCard 卡片组 + roundTexts 折叠条。
import WorkTimelineBlock from './chat/WorkTimelineBlock.vue'
// 子代理可见性（2026-11-03）：当前会话派生的子代理/委派任务摘要抽屉
// （零行隐藏；详情深链 /executors?tab=subagents&focus=<id>）。
import SubagentDrawer from './chat/SubagentDrawer.vue'
// M5 (2026-09-05): 会话级 context/cost 常驻条——cost 格式化与侧栏共用。
import { fmtCost } from '../composables/useUsageFormat'
// 滚动跟随（2026-11-09 滚动/焦点/选择批）：follow 三规则 + MutationObserver 贴底。
import { useStickToBottom } from '../composables/useStickToBottom'
import { escapeHtml, renderMarkdownHtml } from '../utils/markdown'
import { planRegenerate, type RegenPlan } from '../utils/regenerate'
import { MENU_ICON } from '../utils/sessionMenu'
import hljs from 'highlight.js/lib/core'
import javascript from 'highlight.js/lib/languages/javascript'
import typescript from 'highlight.js/lib/languages/typescript'
import python from 'highlight.js/lib/languages/python'
import rust from 'highlight.js/lib/languages/rust'
import bash from 'highlight.js/lib/languages/bash'
import json from 'highlight.js/lib/languages/json'
import xml from 'highlight.js/lib/languages/xml'
import css from 'highlight.js/lib/languages/css'
import sql from 'highlight.js/lib/languages/sql'
import yaml from 'highlight.js/lib/languages/yaml'
import markdown from 'highlight.js/lib/languages/markdown'
// M2 (2026-09-05): diff 语言高亮——A2/A5 工具回灌的 ```diff 代码块获得行级 +/- 高亮。
import diff from 'highlight.js/lib/languages/diff'
import 'highlight.js/styles/github-dark.min.css'

hljs.registerLanguage('javascript', javascript)
hljs.registerLanguage('typescript', typescript)
hljs.registerLanguage('python', python)
hljs.registerLanguage('rust', rust)
hljs.registerLanguage('bash', bash)
hljs.registerLanguage('json', json)
hljs.registerLanguage('xml', xml)
hljs.registerLanguage('html', xml)
hljs.registerLanguage('css', css)
hljs.registerLanguage('sql', sql)
hljs.registerLanguage('yaml', yaml)
hljs.registerLanguage('markdown', markdown)
hljs.registerLanguage('diff', diff)

const props = defineProps<{
  standalone?: boolean
  /** WS protocol module to send/receive on. Defaults to 'chat'. */
  module?: string
  /** Extra fields merged into each send + history_request data payload. */
  moduleData?: Record<string, unknown>
  /** Override the assistant welcome title / heading. */
  titleOverride?: string
  /** Override the textarea placeholder. */
  placeholderOverride?: string
  /** D-3（2026-09-23 多会话并行清账）：嵌入宿主钉死的会话 id（工作流
   *  「对话生成」等）。传入后本面板的所有收发/轮询/占用态都锚定该会话，
   *  **绝不跟随也不抢占全局选中**（currentId）；缺省 = 跟随全局（旧行为）。 */
  sessionId?: string
}>()

const chatStore = useChatStore()
const appStore = useAppStore()
const auth = useAuthStore()
const { request } = useWSAPI()
const chatApi = useChatApi()
const sessionStore = useSessionStore()

// Multi-session: in the default chat module, attach the active conversation
// id so the backend routes to `agent:main:session:{sid}` (server.rs/loop.rs).
const isDefaultChat = computed(() => (props.module ?? 'chat') === 'chat')

// 皮肤槽位：主页启动器（空会话时品牌 + 场景标签，结构引擎渲染）。
// 皮肤未提供 launcher 槽（CSS-only 包 / 无皮肤）或非默认聊天模块时
// 零渲染——默认观感零变化。
const launcherMode = computed(
  () =>
    skinHasSlot('launcher') &&
    isDefaultChat.value &&
    chatStore.messages.length === 0 &&
    !chatStore.historyLoading &&
    !historyLoadFailed.value
)

// fill-input 动作（场景 chip 预填）落 chatStore.input 后聚焦信号 → 聚焦
// 输入框（皮肤包无 JS，聚焦只能宿主驱动）。
watch(
  () => chatStore.focusInputNonce,
  () => nextTick(() => chatInput.value?.focus())
)

// D-3：本面板实际显示的会话 id——全部会话寻址（收发、历史、补拉、占位轮询、
// inbox/usage 查询、占用表）的唯一入口。旧代码散落 ~40 处直引
// `sessionStore.currentId`，嵌入面板（agent-gen）因此被迫抢写全局选中——
// 跨会话串扰的直接根源（BUG 2026-09-23_workflow-agentgen-session-crosstalk）。
const effectiveSid = computed(() => props.sessionId ?? sessionStore.currentId)

// 本会话的发送占用态：busy 表按会话隔离（chat.busyBySid），旧的全局布尔
// 曾让异会话 turn 的 busy 泄漏进本视图（发送被静默吞掉 / 假占位）。
const streaming = computed(() => chatStore.isBusy(effectiveSid.value))

function activeModuleData(): Record<string, unknown> {
  const md: Record<string, unknown> = { ...(props.moduleData ?? {}) }
  if (isDefaultChat.value && effectiveSid.value) {
    md.session_id = effectiveSid.value
  }
  return md
}

// L6++（2026-09-08）：项目 chip——当前会话归属项目时，欢迎语上方显示
// 「⟦项目名⟧」（注册表联结显示名；已移除/未知 pid 不显示，不误导）。
const activeProjectName = computed(() => {
  const pid = sessionStore.sessions.find(s => s.id === effectiveSid.value)?.projectId
  return pid ? sessionStore.projectNameOf(pid) : null
})

// U7 inbox visibility (G1): queue/steer state of the active session.
const {
  status: inboxStatus,
  refresh: refreshInbox,
  startPolling: startInboxPolling,
  stopPolling: stopInboxPolling,
  steerEnabled,
  queueEnabled,
  queuedTotal,
  queueFull,
} = useInboxStatus()

// P4（能力扩展 WS8）：chat.queue_status 徽标——steer/followUp 分队列计数。
// 生命周期与 inbox 轮询同进退（syncInboxMode / busy 发送 / streaming 收尾）。
const {
  refresh: refreshQueueStatus,
  startPolling: startQueuePolling,
  stopPolling: stopQueuePolling,
  steerCount,
  followUpCount,
  hasQueued,
} = useQueueStatus()

// I5：文件树 📌 上下文文件单例（设定在 FileTreePanel，本组件只在发送时读）。
const fileTree = useFileTreePanel()

/** Re-fetch the inbox mode snapshot (mount / session switch / reconnect). */
function syncInboxMode() {
  if (!isDefaultChat.value) return
  void refreshInbox(effectiveSid.value || '')
  void refreshQueueStatus(effectiveSid.value || '')
}

/** busy 时发送是否仍然有效（默认 chat + queue/steer 模式）。 */
const canQueueWhileBusy = computed(() => isDefaultChat.value && queueEnabled.value)

// --- F1: plan/build 模式徽标（chat.get_mode 对齐 + chat.set_mode 切换 +
// ModeChanged push 实时刷新；后端模式是 loop 级全局态，徽标只做呈现） ---

/** 进会话 / 重连时对齐一次真实模式（失败保持当前值，不炸 UI）。
 *  与 refreshUsage 同款守卫：无活跃会话不发请求（徽标保持 build 默认，
 *  ModeChanged push 对任意 web: 会话兜底刷新）。 */
function syncAgentMode() {
  if (!isDefaultChat.value) return
  const sid = effectiveSid.value
  if (!sid) return
  request('chat', 'get_mode', { session_id: sid })
    .then((data) => {
      if (effectiveSid.value !== sid) return
      if (data?.mode === 'plan' || data?.mode === 'build') chatStore.setAgentMode(data.mode)
    })
    .catch(() => {})
}

/** 点击徽标切换模式（await 回包后更新；失败 toast 不翻转）。 */
async function toggleAgentMode() {
  const target = chatStore.agentMode === 'plan' ? 'build' : 'plan'
  try {
    const data = await request('chat', 'set_mode', {
      session_id: effectiveSid.value || '',
      mode: target,
    })
    if (data?.mode === 'plan' || data?.mode === 'build') chatStore.setAgentMode(data.mode)
  } catch (e) {
    toast.error(String((e as Error)?.message ?? e))
  }
}

// --- G3: 会话级思考强度（chat.get_effort 对齐 + chat.set_effort 切换；
// 后端按会话分键——只影响当前会话，同 loop 其他会话不受牵连；仅内存态，
// 重启后回落 config 模型级默认）---
// 2026-11-19 拆分迁移：状态真值挪进 useComposerTools 单例（与资源窗
// 「会话工具」分节共享）；下拉 UI 也迁到资源窗，本组件只保留调用时机
// （WS ready / 会话切换 / 挂载对齐）与探针标记拉取。
const {
  loadEffortMarks,
  syncSessionEffort: syncComposerEffort,
  showShare,
  showDelegate,
  showHistoryPicker,
} = useComposerTools()

/** 进会话对齐（晚到回包围栏闭包：本组件持 effectiveSid 真值）。 */
function syncSessionEffort() {
  if (!isDefaultChat.value) return
  syncComposerEffort(effectiveSid.value ?? '', () => effectiveSid.value ?? '')
}

/** 输入以插队标记（⚡ 主标记 / `!` 隐藏别名）开头且处于 steer 模式 → 提示将以插队发送。 */
const showSteerHint = computed(
  () => steerEnabled.value && /^[!！⚡]/u.test(chatStore.input.trimStart()),
)

// --- Full Access 编辑器放行开关（2026-09-20 用户裁决）---
// 模块级单例（useEditorMode）：聊天框旁按钮与设置页【编辑器】TAB 同源。
// 点击语义：关 FA 必须随关 ext（服务端联动会把 (false, true) 折回
// full=true，前端显式双关才能真关掉）；开 ext 时确保 full 开。

const { fullAccess, externalWrite, editorAvailable, setEditorAccess } = useEditorMode()

async function toggleFullAccess() {
  if (fullAccess.value) {
    await setEditorAccess(false, false)
  } else {
    await setEditorAccess(true, externalWrite.value)
  }
}

async function toggleExternalWrite() {
  // ext 依赖 full：按钮仅在 fullAccess 时可点（disabled），此处仍显式带 full。
  await setEditorAccess(true, !externalWrite.value)
}

// --- 会话级全部放行开关（2026-10-24 长任务无人值守计划 Feature A）---
// 作用域是单个会话（不是运行时全局态）：开启后本会话所有安全审批卡
// （含 CRITICAL + 紫微 force）自动放行——硬拒绝与急停不在放行之列。
// 持久真相源在会话 sidecar（无 TTL、重启自动恢复），与 Full Access 的
// 「运行时态重启失效」刻意相反。模块级单例（useSessionAllowAll）。

const { allowAllBySession, sessionAllowAvailable, refreshSessionAllow, setSessionAllow } =
  useSessionAllowAll()

/** 当前会话的放行态（未查询过 = false）。 */
const sessionAllowActive = computed(
  () => !!effectiveSid.value && (allowAllBySession.value[effectiveSid.value]?.enabled ?? false)
)

async function toggleSessionAllow() {
  await setSessionAllow(effectiveSid.value, !sessionAllowActive.value)
}

// 会话切换 / 初始化时拉取当前会话的放行态（容错静默——开关缺省视为关）。
watch(
  effectiveSid,
  (sid) => {
    if (sid && isDefaultChat.value) void refreshSessionAllow(sid)
  },
  { immediate: true }
)

/** 一键插队：给输入加 `⚡ ` 标记（已有标记则不动；`!` 是后端隐藏别名，
 *  同样不重复加）。 */
function prefixSteer() {
  if (!/^[!！⚡]/u.test(chatStore.input.trimStart())) {
    chatStore.input = '⚡ ' + chatStore.input
  }
  chatInput.value?.focus()
}

// --- P4（能力扩展 WS8）：发送三态选择器 ------------------------------
// 立即发送（默认）/ ⚡插队（steer，⚡ 标记语义，`!` 为后端隐藏别名）/
// ⏭排队（followUp，现有队列机制）。纯发送侧路由变换，不改后端协议。

/** 本次发送的投递方式；跨会话保持（用户偏好，粘滞到手动切换）。
 *  2026-11-24 三键迁移资源窗：状态真值迁 chat store（资源窗「发送方式」
 *  卡与输入框旁小徽标共享同一份）——这里留可写 computed 做本地投影，
 *  模板 `sendMode = 'x'` 写法零改动。 */
const sendMode = computed({
  get: () => chatStore.sendMode,
  set: (v: 'now' | 'steer' | 'queue') => { chatStore.sendMode = v },
})

/** 只读小徽标（迁移拍板项）：资源窗**收起时**输入框旁的当前发送方式可见
 *  性（展开态让位资源窗本体的「发送方式」卡——卡就是真值面，徽标是收起
 *  态的补偿可见性，避免同一状态两处同屏）。仅注入面在场时渲染（standalone
 *  无资源窗，下方选择器本身就是真值面）；now 是默认态无需占用视线。点击
 *  重开资源窗（守卫仅防竞态：徽标只在收起态渲染）。 */
const sendModeBadgeVisible = computed(() =>
  !!resourcesCtl && !resourcesCtl.open.value && sendMode.value !== 'now',
)
const sendModeBadgeLabel = computed(() =>
  sendMode.value === 'steer' ? '⚡插队' : '⏭排队',
)
function openResourcesPanel() {
  if (resourcesCtl && !resourcesCtl.open.value) resourcesCtl.toggle()
}

/** 插队选项仅在 steer 模式下有意义（queue 模式下 `!` 会被后端当普通
 *  消息排队——前端不提供假插队）。 */
const steerOptionAvailable = computed(() => isDefaultChat.value && steerEnabled.value)

/** BUG-1（2026-10-23）：【立即】按钮忙碌时的**实际路由**展示。后端插队
 *  通道只在 steer 模式存在（admission.rs 仅 ConcurrentMode::Steer 认插队
 *  标记 ⚡/`!`，queue 模式一律入队），所以忙碌时「立即」的字面必须跟着
 *  降级：steer 模式 → 立即→插队（发送侧自动补 `⚡ `）；queue 模式 →
 *  立即→排队。空闲恢复「立即」。按钮高亮 = 用户偏好，字面 = 实际通道，
 *  两者不再相反。 */
const nowLabel = computed(() => {
  if (!streaming.value) return '立即'
  return steerOptionAvailable.value ? '立即→插队' : '立即→排队'
})
const nowTitle = computed(() =>
  !streaming.value
    ? '立即发送（默认）：agent 忙碌时自动插队（steer 模式）或排队（queue 模式）'
    : steerOptionAvailable.value
      ? '忙碌中：本次发送将插队注入当前轮'
      : '忙碌中：当前为排队模式（后端未开插队通道），本次发送将排队，本轮结束后自动执行',
)

/** 按三态归约上行文本：
 *  - steer：确保 `⚡ ` 标记（已带 ⚡/`!`/`！` 不重复加；`!` 是后端
 *    隐藏别名，照样命中）。
 *  - queue：剥掉行首 ⚡/`!`/`！` 标记——显式选择「排队」压过文本里的
 *    路由标记（否则用户选了排队仍会被后端路由成插队）；⚡ 后的变体
 *    选择符 VS16 一并剥除（⚡️ 两码元形态，残留会污染排队文本）。
 *  - now：原样；但忙碌时按字面语义升级为 steer（自动补 `⚡ ` 注入当前
 *    轮）——旧行为被服务端排队、徽章盖「已排队」，按钮高亮【立即】
 *    行为却是【排队】（BUG 2026-10-23 对话链路三缺陷 BUG-1）。空闲时
 *    标记会被后端剥掉（admission 空闲态剥标记），补前缀无害。 */
function applySendMode(text: string): string {
  if (sendMode.value === 'steer') {
    return /^[!！⚡]/u.test(text.trimStart()) ? text : '⚡ ' + text
  }
  if (sendMode.value === 'queue') {
    // 剥除与检测同口径（后端 is_steer_message 容许行首空白）——否则
    // 「 ！ xx」检测说有前缀、剥除剥不掉，显式排队出列后仍被后端
    // 路由成插队。
    return text.replace(/^\s*[!！⚡]\u{fe0f}?\s*/u, '')
  }
  if (streaming.value && steerOptionAvailable.value) {
    return /^[!！⚡]/u.test(text.trimStart()) ? text : '⚡ ' + text
  }
  return text
}

// --- M5: 会话级 context/cost 常驻条 ---
// context% 来自 chat.context_status（与压缩压力同口径的尾部 token 估算）；
// cost 来自 logs.session_usage（request_logs 按 session_key 聚合）。
// 刷新时机：进会话 / 响应落地（turn 完成）/ 30s 兜底轮询。
const ctxPct = ref<number | null>(null)
const sessCost = ref<number | null>(null)
// B4.5 构成分解（chat.context_status breakdown/anchor_* 字段）：七段
// 配色细分 used 填充 + 压缩竖线 + ●实报/○估算 叙事（2026-11-09 用户拍板
// 7 段口径：系统提示词/工具/MCP/SKILL/MEMORY/摘要/对话，严格按注入机制
// 拆分）。旧后端无 breakdown 时回落纯文本徽标（M5 原形态，pct_trigger 优先）。
interface CtxBreakdown {
  system: number
  tools: number
  mcp: number
  skill: number
  memory: number
  summary: number
  history: number
  free: number
}
const ctxBreakdown = ref<CtxBreakdown | null>(null)
const ctxAnchor = ref<{ tokens: number | null; delta: number; state: string } | null>(null)
const ctxWindow = ref<number | null>(null)
const ctxTriggerPct = ref<number | null>(null)
const ctxTriggerTok = ref<number | null>(null)

function refreshUsage() {
  if (!isDefaultChat.value) return
  const sid = effectiveSid.value
  if (!sid) return
  // 响应可能晚于会话切换——回包时校验还是当前会话（同 TodoPanel 纪律）。
  request('chat', 'context_status', { session_id: sid })
    .then((data) => {
      if (effectiveSid.value !== sid) return
      const c = data?.context
      const pctWin = typeof c?.pct === 'number' ? c.pct : null
      const bd = c?.breakdown
      if (bd && typeof bd === 'object') {
        // B4：breakdown 在场 = 构成条形态。% 切换 used/window 同口径
        // （条形填充与标签一致；压缩点改由竖线表达位置）。
        ctxPct.value = pctWin ?? (typeof c?.pct_trigger === 'number' ? c.pct_trigger : null)
        ctxBreakdown.value = {
          system: Number(bd.system) || 0,
          tools: Number(bd.tools) || 0,
          mcp: Number(bd.mcp) || 0,
          skill: Number(bd.skill) || 0,
          memory: Number(bd.memory) || 0,
          summary: Number(bd.summary) || 0,
          history: Number(bd.history) || 0,
          free: Number(bd.free) || 0,
        }
        ctxAnchor.value = {
          tokens: typeof c?.anchor_tokens === 'number' ? c.anchor_tokens : null,
          delta: typeof c?.delta_tokens === 'number' ? c.delta_tokens : 0,
          state: typeof c?.anchor_state === 'string' ? c.anchor_state : 'absent',
        }
        const win = typeof c?.window === 'number' ? c.window : null
        ctxWindow.value = win
        const trig = typeof c?.trigger === 'number' ? c.trigger : null
        ctxTriggerTok.value = trig
        ctxTriggerPct.value =
          win && trig !== null && win > 0 ? Math.min(100, Math.max(0, (trig / win) * 100)) : null
      } else {
        // 旧后端/无 breakdown：M5 原口径（pct_trigger =「距压缩还有多远」优先）。
        ctxPct.value = typeof c?.pct_trigger === 'number' ? c.pct_trigger : pctWin
        ctxBreakdown.value = null
        ctxAnchor.value = null
        ctxWindow.value = null
        ctxTriggerPct.value = null
        ctxTriggerTok.value = null
      }
      // 压缩进行中恢复（2026-11-09 方案 A）：后端登记表投影。三字段同读，
      // 旧后端（无键）= undefined 不动本地状态。
      const compRunning = typeof c?.compaction_running === 'boolean' ? c.compaction_running : null
      if (compRunning !== null) {
        syncCompactionRunning(
          compRunning,
          typeof c?.compaction_started_at === 'string' ? c.compaction_started_at : undefined,
          typeof c?.compaction_label === 'string' ? c.compaction_label : undefined,
        )
      }
    })
    .catch(() => {})
  request('logs', 'session_usage', { session_id: sid })
    .then((data) => {
      if (effectiveSid.value !== sid) return
      sessCost.value = typeof data?.total_cost_usd === 'number' ? data.total_cost_usd : null
    })
    .catch(() => {})
}

const unwatchUsage = watch(
  effectiveSid,
  () => {
    ctxPct.value = null
    sessCost.value = null
    ctxBreakdown.value = null
    ctxAnchor.value = null
    ctxWindow.value = null
    ctxTriggerPct.value = null
    ctxTriggerTok.value = null
    usageTipShow.value = false
    refreshUsage()
  },
)

// B4.5 构成条（2026-11-09 展示面设计定稿 §7.1 + 7 段化拍板）：条 100% =
// 窗口总长，段宽度 = 段值/窗口 × 100（used 段合计 = used/window = 填充；
// 段值合计 == used 由后端比例投影保证）；空闲段（free）低对比铺满剩余。
// 段顺序 = 用户拍板列举序：系统提示词 → 工具 → MCP → SKILL → MEMORY →
// 摘要 → 对话。
const usageSegments = computed(() => {
  const bd = ctxBreakdown.value
  const win = ctxWindow.value
  if (!bd || !win || win <= 0) return []
  const parts = [
    { key: 'system', val: bd.system },
    { key: 'tools', val: bd.tools },
    { key: 'mcp', val: bd.mcp },
    { key: 'skill', val: bd.skill },
    { key: 'memory', val: bd.memory },
    { key: 'summary', val: bd.summary },
    { key: 'history', val: bd.history },
  ]
  return parts.map((p) => ({ key: p.key, pct: (p.val / win) * 100 }))
})

const freeSegPct = computed(() => {
  const bd = ctxBreakdown.value
  const win = ctxWindow.value
  if (!bd || !win || win <= 0) return 0
  return (bd.free / win) * 100
})

// 设计定稿 §7.1 文案警示：历史段逼近竖线（距触发点 ≤ 窗口 5%）转警示色
// （取代 ≥80% 阈值作警示触发，hot 语义保留）；越过竖线 = 压缩 stuck/失败
// 可见（红）；超窗口 = 条钳满格 + 红「超限」。触发点缺席回落 ≥80% hot。
const usageHot = computed(() => {
  const pct = ctxPct.value ?? 0
  if (ctxTriggerPct.value !== null) return pct >= ctxTriggerPct.value - 5
  return pct >= 80
})
const usageOver = computed(() => {
  const pct = ctxPct.value ?? 0
  return ctxTriggerPct.value !== null && pct > ctxTriggerPct.value
})
const usageOverLimit = computed(() => (ctxPct.value ?? 0) >= 100)

// 锚点叙事角标：fresh=●实报锚定 / stale=◐增量在途 / absent=○估算。
const anchorMark = computed(() => {
  switch (ctxAnchor.value?.state) {
    case 'fresh':
      return '●'
    case 'stale':
      return '◐'
    default:
      return '○'
  }
})

const fmtTok = (n: number): string => n.toLocaleString('en-US')

// 设计定稿 §7.2 hover 明细（文字版，弹层挂左侧文案框）：七段（~ 估算
// 口径）+ 已用/触发点（锚定口径头）+ 窗口行。迷你条 = ▉ 重复，宽度按
// 段值占 used 比例（≤12 格）。
const usageTipShow = ref(false)
// 延迟关闭（2026-11-17 用户点名）：弹层绝对定位在文字上方 8px 间隙处
//（.usage-tip bottom: calc(100% + 8px)），鼠标从文字移向弹层时穿过间隙
// 触发 mouseleave —— 立即关闭 = 人还没到弹层就没了。改走「离开延迟
// 1s 关闭 + 重入取消」：重新进入文字或弹层（弹层是 DOM 子元素，二者
// 都触发本元素 mouseenter）即取消；彻底移开 1s 后才收起。
let usageTipCloseTimer: ReturnType<typeof setTimeout> | null = null
function usageTipEnter() {
  if (usageTipCloseTimer !== null) {
    clearTimeout(usageTipCloseTimer)
    usageTipCloseTimer = null
  }
  usageTipShow.value = true
}
function usageTipLeave() {
  if (usageTipCloseTimer !== null) clearTimeout(usageTipCloseTimer)
  usageTipCloseTimer = setTimeout(() => {
    usageTipShow.value = false
    usageTipCloseTimer = null
  }, 1000)
}
onUnmounted(() => {
  if (usageTipCloseTimer !== null) clearTimeout(usageTipCloseTimer)
})
const usedTokens = computed(() => {
  const bd = ctxBreakdown.value
  if (!bd) return 0
  return bd.system + bd.tools + bd.mcp + bd.skill + bd.memory + bd.summary + bd.history
})
function usageMiniBar(v: number): string {
  const used = usedTokens.value
  if (used <= 0 || v <= 0) return ''
  const cells = Math.max(1, Math.min(12, Math.round((v / used) * 12)))
  return '▉'.repeat(cells)
}
const usageTipRows = computed(() => {
  const bd = ctxBreakdown.value
  if (!bd) return []
  return [
    { key: 'system', label: '系统提示', val: `~${fmtTok(bd.system)} tok`, bar: usageMiniBar(bd.system) },
    { key: 'tools', label: '工具定义', val: `~${fmtTok(bd.tools)} tok`, bar: usageMiniBar(bd.tools) },
    { key: 'mcp', label: 'MCP', val: `~${fmtTok(bd.mcp)} tok`, bar: usageMiniBar(bd.mcp) },
    { key: 'skill', label: 'SKILL', val: `~${fmtTok(bd.skill)} tok`, bar: usageMiniBar(bd.skill) },
    { key: 'memory', label: 'MEMORY', val: `~${fmtTok(bd.memory)} tok`, bar: usageMiniBar(bd.memory) },
    { key: 'summary', label: '历史摘要', val: `~${fmtTok(bd.summary)} tok`, bar: usageMiniBar(bd.summary) },
    { key: 'history', label: '会话历史', val: `~${fmtTok(bd.history)} tok`, bar: usageMiniBar(bd.history) },
  ]
})

// 提示词内容可视化（2026-11-13）：段圆点 → 同色按钮，点击新标签页打开
// 独立查看器页。一次性页面语义（2026-11-13 UX 收口）：先 chat.prompt_ticket
// 取一次性票据（服务端 TTL 10s 单次消费，绑定会话+段），URL 携 &ticket=
// 打开——链接打开一次后即失效，查看器内容驻留内存可持续查看。相对路径
// （base './' + 桥子路径 <base href> 同款语义）；hash 路由不影响 path 解析。
async function openPromptSegment(key: string) {
  const sid = effectiveSid.value
  if (!sid) return
  try {
    const data = await request('chat', 'prompt_ticket', { session_id: sid, segment: key })
    const ticket = data?.ticket
    if (!ticket) throw new Error('未取到一次性访问票据')
    window.open(
      `prompt-viewer/index.html?session=${encodeURIComponent(sid)}&segment=${encodeURIComponent(key)}&ticket=${encodeURIComponent(ticket)}`,
      '_blank',
      'noopener',
    )
  } catch (e) {
    toast.error(`无法打开提示词查看器：${String((e as Error)?.message ?? e)}`)
  }
}
const usageTipHead = computed(() => {
  const bd = ctxBreakdown.value
  const trig = ctxTriggerTok.value
  if (!bd || trig === null) return ''
  const used = usedTokens.value
  const a = ctxAnchor.value
  if (a?.state === 'stale') {
    return `已用(实报 ${fmtTok(a.tokens ?? 0)} + 增量 ~${fmtTok(a.delta)}) / 触发点 ${fmtTok(trig)}`
  }
  if (a?.state === 'fresh') {
    return `已用(实报锚定) ${fmtTok(a.tokens ?? used)} / 触发点 ${fmtTok(trig)}`
  }
  return `已用(~${fmtTok(used)} 估算) / 触发点 ${fmtTok(trig)}`
})
const usageTipWindow = computed(() => {
  const win = ctxWindow.value
  if (!win) return ''
  const tp = ctxTriggerPct.value !== null ? Math.round(ctxTriggerPct.value) : null
  const over = usageOver.value ? '；⚠ 已越过压缩线' : ''
  const limit = usageOverLimit.value ? '；⚠ 超出窗口' : ''
  return tp !== null
    ? `窗口 ${fmtTok(win)}（触发点 = 窗口的 ${tp}%）${over}${limit}`
    : `窗口 ${fmtTok(win)}${over}${limit}`
})

let usagePollTimer: ReturnType<typeof setInterval> | null = null

// Voice toolbar state（2026-11-19 九键全迁资源窗：状态真值挪进
// useVoiceControls 模块级单例——资源窗「语音」分节与本组件（standalone/
// workflow 挂载面保留的原工具栏）读写同一份；STT push 帧处理仍留本组件）。
const {
  sttReady,
  ttsReady,
  voiceDictation,
  voiceDialogue,
  voicePlayback,
  voiceRealtime,
  silenceTimeout,
  initVoiceState,
  toggleDictation,
  toggleDialogue,
  togglePlayback,
  toggleRealtime,
} = useVoiceControls()
// 流式 partial 的拼接锚（stt_accumulate 设置，auto_send 清空）。
let lastAccumulated = ''
// partial 草稿过期定时器：3s 无后续 partial/accumulate/auto_send 跟进即撤
// 草稿（说话人被段尾声纹拒判时草稿无人覆盖，不能一直挂在输入框）。
let partialExpiryTimer: ReturnType<typeof setTimeout> | null = null
function clearPartialExpiry() {
  if (partialExpiryTimer) {
    clearTimeout(partialExpiryTimer)
    partialExpiryTimer = null
  }
}

const chatMessages = ref<HTMLDivElement | null>(null)
const chatInput = ref<HTMLTextAreaElement | null>(null)

function renderMarkdown(text: string): string {
  // 代码高亮不在此处：marked v15 已移除 highlight 选项（传了也是静默
  // no-op），统一由 renderCodeBlocks() 在 DOM 插入后对 pre code 跑
  // hljs.highlightElement。
  try {
    return renderMarkdownHtml(text, { breaks: true })
  } catch {
    // 降级路径必须保住消毒闸不变量：原文过 escapeHtml 变纯文本再进
    // v-html，不能把未转义原文直接喂 v-html（等于绕过 renderMarkdownHtml）。
    return escapeHtml(text).replace(/\n/g, '<br>')
  }
}

// Cache rendered HTML to avoid re-computing markdown on every Vue re-render.
const renderedHtmlCache = new WeakMap<ChatMessage, string>()

function getRenderedHtml(msg: ChatMessage): string {
  if (!renderedHtmlCache.has(msg)) {
    renderedHtmlCache.set(msg, renderMarkdown(msg.content))
  }
  return renderedHtmlCache.get(msg)!
}

function getAvatar(role: string): string {
  if (role === 'user') return 'U'
  return 'NB'
}

function formatTime(timestamp: string): string {
  const date = new Date(timestamp)
  const now = new Date()
  const isToday = date.getFullYear() === now.getFullYear()
    && date.getMonth() === now.getMonth()
    && date.getDate() === now.getDate()
  if (isToday) {
    return date.toLocaleTimeString('zh-CN', {
      hour: '2-digit',
      minute: '2-digit',
      second: '2-digit',
      hour12: false,
    })
  }
  const y = date.getFullYear()
  const M = String(date.getMonth() + 1).padStart(2, '0')
  const d = String(date.getDate()).padStart(2, '0')
  const time = date.toLocaleTimeString('zh-CN', {
    hour: '2-digit',
    minute: '2-digit',
    second: '2-digit',
    hour12: false,
  })
  return `${y}-${M}-${d} ${time}`
}

/** Format the model badge: "provider/name" → "provider · name".
 *  Bare name if there's no slash (e.g. continuation path stamps model_name only).
 *  Empty string when model is absent (caller's v-if hides the badge). */
function modelBadge(model: string | undefined): string {
  if (!model) return ''
  const idx = model.indexOf('/')
  if (idx <= 0) return model
  return model.slice(0, idx) + ' · ' + model.slice(idx + 1)
}

/**
 * N5: 交付物缺省标题 = 文件名（与后端工具侧缺省规则一致——title 空/缺失
 * 时前端兜底取 basename；正反斜杠都切，兼容 Windows 绝对路径）。
 */
function deliverableFileName(path: string): string {
  return path.split(/[\\/]/).pop() || path
}

/**
 * E2: 并发回执徽章——识别 AgentLoop 的排队/插话回执（前缀见 loop.rs
 * gate_inbound 的 busy 收据文案；⏳ 还有 /compact /clear 忙时拒绝回执，
 * 语义是"已忽略"不是"已排队"，所以匹配具体前缀而非裸 emoji）。
 * 后端文案改动时徽章退化为不显示，正文永远完整可见——纯前端装饰。
 */
function concurrencyBadge(msg: { role: string; content: string }): { cls: string; label: string } | null {
  if (msg.role !== 'assistant') return null
  if (msg.content.startsWith('⚡ 已接收为紧急插话')) return { cls: 'badge-warning', label: '插话' }
  if (msg.content.startsWith('⏳ 当前正在处理上一条消息')) return { cls: 'badge-info', label: '已排队' }
  if (msg.content.startsWith('⏳ 排队已满')) return { cls: 'badge-error', label: '排队满' }
  return null
}

// --- 压缩注记徽标（2026-11-09 徽标化）---------------------------------
// 压缩过程注记不再渲染蓝底长文 system 条——与工具调用同族的折叠小徽标
// （--info 蓝系，用户拍板「颜色就和现在一样，一眼看出是在解决问题」）。
// 三路同源同一谓词同一渲染分支：实时帧 note_kind / 历史行 note_kind /
// chat.sync 事件 note_kind。

/** 旧数据兜底：note_kind 键引入前落盘的压缩注记（历史 jsonl 残留）——
 *  文案前缀圈定压缩家族（busy 回执 ⏳ / [System:] 前缀不误入）。 */
const COMPACT_NOTE_LEGACY_RE =
  /^\[(自动压缩|自动压缩·恢复|压缩预警|自动摘要无事可做|自动压缩已暂停)\]/

function isCompactNote(msg: ChatMessage): boolean {
  if (msg.noteKind === 'compaction' || msg.noteKind === 'compaction_start') return true
  return msg.role === 'system' && COMPACT_NOTE_LEGACY_RE.test(msg.content)
}

/** 进行中动画徽标（compaction_start 不落盘——完成回执/assistant 到场即移除，
 *  见 removeCompactRunningNotes 调用点）。 */
function isCompactNoteRunning(msg: ChatMessage): boolean {
  return msg.noteKind === 'compaction_start'
}

// --- 限流进度徽标（2026-11-20）-----------------------------------------
// 429 重试进度帧（后端 note_kind=rate_limit，role=system 投影，瞬态不落盘）
// 渲染为压缩徽标同款折叠小徽标 + 倒计时。此前 role=assistant 走正常回复
// 语义：flushPendingWork 把进行中时间线挂到回执上（打断中间流程）+
// setBusy(false)（停止按钮消失）+ 永久留屏——三现象同根因，徽标化后
// 完成语义分支天然不触发，全部消失。

/** 限流进度徽标谓词。 */
function isRateLimitNote(msg: ChatMessage): boolean {
  return msg.noteKind === 'rate_limit'
}
// 单例摘除在 chatStore.removeRateLimitNotes（新进度帧到达 / 终局回复到场）。

/** 帧内容解析（后端文案单一真相源 recovery.rs：「⏳ {label}（{model}），第
 *  N/M 次重试，等待 S 秒…」）——retry/max/wait 三元组；不匹配 = null
 *  （渲染退化为静态徽标，不猜）。 */
function parseRateLimitFrame(content: string): { retry: number; max: number; wait: number } | null {
  const m = /第\s*(\d+)\s*\/\s*(\d+)\s*次重试，等待\s*(\d+)\s*秒/.exec(content)
  if (!m) return null
  return { retry: Number(m[1]), max: Number(m[2]), wait: Number(m[3]) }
}

/** 倒计时态：剩余秒。基准在消费端本地锚定——后端 receive 帧不带 timestamp
 *  键（server.rs send_to_session 只盖 role/content/model/session_id/note_kind/
 *  occupies/seq；时间戳只在落盘历史行里有，瞬态徽标不落盘），消息时间戳恒
 *  undefined，不可用。改为「首见内容 = 基准时刻」：进度帧内容与上次见到的
 *  不同（首帧 / 单例替换递进帧 / sync 补拉恢复重灌）= 新等待窗口，基准重置；
 *  内容不变 = 同窗口，elapsed 累加递减。1s tick；归零 = 「重试中…」（下一
 *  进度帧到达重置，限流恢复终局回复扫除）。 */
const rateLimitRemaining = ref<number | null>(null)
let rateLimitTickTimer: ReturnType<typeof setInterval> | null = null
let rateLimitSeenContent: string | null = null
let rateLimitBaseMs = 0
function rateLimitTick(): void {
  const m = chatStore.messages.find(isRateLimitNote)
  if (!m) return
  const now = Date.now()
  if (m.content !== rateLimitSeenContent) {
    rateLimitSeenContent = m.content
    rateLimitBaseMs = now
  }
  const parsed = parseRateLimitFrame(m.content)
  if (!parsed) return
  const elapsed = Math.max(0, Math.round((now - rateLimitBaseMs) / 1000))
  rateLimitRemaining.value = Math.max(0, parsed.wait - elapsed)
}
const rateLimitRunning = computed(() => chatStore.messages.some(isRateLimitNote))
watch(
  rateLimitRunning,
  (on) => {
    if (on && rateLimitTickTimer === null) {
      rateLimitTick() // 到场即建基准，不等第一拍
      rateLimitTickTimer = setInterval(rateLimitTick, 1000)
    } else if (!on && rateLimitTickTimer !== null) {
      clearInterval(rateLimitTickTimer)
      rateLimitTickTimer = null
      rateLimitRemaining.value = null
      rateLimitSeenContent = null
    }
  },
  { immediate: true },
)
onUnmounted(() => {
  if (rateLimitTickTimer !== null) {
    clearInterval(rateLimitTickTimer)
    rateLimitTickTimer = null
  }
})
/** 徽标尾部倒计时投影：解析失败/已过 wait = 「重试中…」。 */
function rateLimitTailLabel(msg: ChatMessage): string {
  const parsed = parseRateLimitFrame(msg.content)
  if (!parsed) return ''
  const remaining = rateLimitRemaining.value
  if (remaining === null) return `等待 ${parsed.wait} 秒`
  return remaining > 0 ? `等待 ${remaining} 秒` : '重试中…'
}

// --- 忙碌回执徽标 + 插话注入注记（2026-11-20 插话打断感修复）-----------
// 忙碌期瞬态回执（⚡ 插话已接收 / ⏳ 排队中 / ⏳ /compact /clear 已忽略 /
// ⏳ 远端派发已忽略）此前 role=assistant——回执帧到场即触发完成语义：
// setBusy(false)（停止按钮消失）+ flushPendingWork 挂载（进行中时间线被
// 冻结到回执上）+ 永久留屏——插话像"把 AI 打断了、AI 先答了一句再没下文"。
// 修复后后端盖 note_kind=busy_receipt → server.rs 投影 role=system，完成
// 语义分支天然不触发（busy/停止按钮/排队徽标全程存活），徽标化渲染，
// 终局回复到场统一扫除（单条 AI 回复消化一切）。与 rate_limit 同族形态：
// 压缩徽标同款折叠小徽标，静态灰系（过程反馈，非异常警示）。

/** 忙碌回执徽标谓词（瞬态不落盘，终局回复/错误帧扫除）。 */
function isBusyReceiptNote(msg: ChatMessage): boolean {
  return msg.noteKind === 'busy_receipt'
}

/** 插话注入注记谓词（2026-11-21 二次改版：注记进 work 时间线过程流）。
 *  注记行照常入列（jsonl 占行锚——锚位/rewind 数学不动、sync 重放/历史
 *  合并对齐不受影响），渲染层整行隐藏（v-for 行 v-show）——插话落点的
 *  可见面 = assistant 行 work 键注记轮（WorkTimelineBlock 过程流内）。
 *  谓词保留供 v-show 与 isProcessRow（无头像语义不变）。 */
function isSteerInjectNote(msg: ChatMessage): boolean {
  return msg.noteKind === 'steer_inject'
}

/** 系统通告注记徽标谓词（2026-11-21 幻影通告根治）：busy 期间 stash 的
 *  系统通告（后台任务完成/events/durable loop/审批续行）在轮边界合并注入
 *  的注记（note_kind=bg_notice，role=system 投影实时帧 + system 行落盘
 *  占行锚——同压缩注记族）。折叠单行徽标，点击展开全文；不被终局回复
 *  扫除（通告事实常驻，与压缩完成注记同语义）。 */
function isBgNoticeNote(msg: ChatMessage): boolean {
  return msg.noteKind === 'bg_notice'
}

/** message 工具中途回复注记谓词（2026-12-07 接线批）。注记行照常入列
 *  （jsonl 占行锚——锚位/rewind 数学不动），渲染层整行隐藏（v-for 行
 *  v-show）——可见面 = assistant 行 work 键回复轮（WorkTimelineBlock
 *  过程流内绿色段）。与 steer_inject 同族形态。 */
function isMidReplyNote(msg: ChatMessage): boolean {
  return msg.noteKind === 'mid_reply'
}

/** 回退注记条谓词（2026-12-31 toast 持久对位面批）：rewind/redo 机体提交
 *  成功后后端落盘 note_kind=rewind system 行——撤掉/恢复多少消息、文件
 *  回滚写删逐文件明细、失败项、强制标志。历史行/回退后 resyncFromLog/
 *  撤销回退后 resyncFromLog 三路同源（后端落盘 → 读侧映射 noteKind 直通，
 *  无实时帧）。常显细条不折叠——它就是给「回退动了什么」的长久可见面。
 *  撤销回退时后端 redo 机体把本行随回退区间一并截掉（守卫注记过滤口径）。 */
function isRewindNote(msg: ChatMessage): boolean {
  return msg.noteKind === 'rewind'
}

// --- 系统通知条（2026-11-16 系统注入消息渲染成用户气泡 BUG）-------------
// role=user 的内部注入行渲染为折叠单行通知条而非用户气泡——通知轮是真实
// 轮次（agent 会回复），行照常占行号锚/可 rewind，只是展示形态区分于真人
// 发言。仅历史行携带（内部注入不经 WS 售票点，无实时帧与 sync 事件）。
// msg_class 单轨（2026-11-21 A2 拍板 MUST）：`system_notice` 值 = 后端
// system_notice_of 的 class 投影 kind slug（Notice 四族 events/loop/
// approval_continuation/merged + Instruction 四族 goal_round/cron_tick/
// wal_resume/board_dispatch；旧章/旧行 = 永久兼容读，未知 slug 优雅兜底
// ⚙ 系统通知）。内部消息**永不渲染成用户气泡**：Notice = 通知条（虚线），
// Instruction = 指令徽标行（实线变体）。

/** 通知条谓词：role=user 且带 systemNotice（class kind slug 投影）或
 *  cronJobId（旧 cron 行章）标记。 */
function isSystemNotice(msg: ChatMessage): boolean {
  return msg.role === 'user' && !!(msg.systemNotice || msg.cronJobId)
}

/** kind 徽标表（A2）：slug → 图标 + 类别词。值域 = nemesis-types
 *  NoticeKind/InstructionKind 的 slug() 投影；`durable_loop` 是 loop 生产者
 *  旧章值别名（后端 from_slug 同款保留）。表外 slug（退役生产者残留
 *  background 系列 / hook 注入的 system 章 / 未来新增）走 ⚙ 系统通知优雅
 *  兜底。 */
const NOTICE_KIND_TABLE: Record<string, { glyph: string; label: string }> = {
  events: { glyph: '📡', label: '事件唤醒' },
  loop: { glyph: '🔁', label: '循环推进' },
  durable_loop: { glyph: '🔁', label: '循环推进' },
  approval_continuation: { glyph: '📨', label: '审批续行' },
  merged: { glyph: '🔔', label: '合并通告' },
  goal_round: { glyph: '🎯', label: '目标轮次' },
  cron_tick: { glyph: '⏰', label: '定时任务' },
  wal_resume: { glyph: '↻', label: '续轮恢复' },
  board_dispatch: { glyph: '📋', label: '看板派发' },
}

/** Instruction 族 slug（指令徽标行——实线变体，视觉区分于 Notice 通知条
 *  的虚线灰）。 */
const INSTRUCTION_KIND_SLUGS = new Set(['goal_round', 'cron_tick', 'wal_resume', 'board_dispatch'])

function noticeKindInfo(msg: ChatMessage): { glyph: string; label: string } {
  const slug = msg.systemNotice
  if (slug && NOTICE_KIND_TABLE[slug]) return NOTICE_KIND_TABLE[slug]
  // 旧 cron 行（仅 cron_job_id 章，无 slug）保持既有 ⏰ 定时任务形态。
  if (msg.cronJobId) return { glyph: '⏰', label: '定时任务' }
  return { glyph: '⚙', label: '系统通知' }
}

/** 通知条图标：kind 表命中用表值；旧 cron 行 ⏰；未知/旧章 ⚙。 */
function systemNoticeGlyph(msg: ChatMessage): string {
  return noticeKindInfo(msg).glyph
}

/** 通知条类别词：kind 表命中用表值；旧 cron 行「定时任务」；未知/旧章
 *  「系统通知」。 */
function systemNoticeLabel(msg: ChatMessage): string {
  return noticeKindInfo(msg).label
}

/** A2 形态族：Instruction 族 → 'instruction'（指令徽标行实线变体），
 *  其余（Notice 通知条/未知 slug/旧章）→ 'notice'。旧 cron 行无 slug，
 *  归 notice 族虚线形态（永久兼容读——旧行保持旧观感）。 */
function systemNoticeFamily(msg: ChatMessage): 'instruction' | 'notice' {
  return msg.systemNotice && INSTRUCTION_KIND_SLUGS.has(msg.systemNotice) ? 'instruction' : 'notice'
}

/** A4（2026-11-19 头像语义）：过程行谓词——压缩注记徽标 / 系统通知条是
 *  过程时间线的一部分，不是 NB 的发言。头像只属于答案：过程行一律无头像
 *  细条（头像没出现 = 还在跑；头像出现 = 答案到了），与 live 占位行（无
 *  头像）同一语义。 */
function isProcessRow(msg: ChatMessage): boolean {
  return isCompactNote(msg) || isRateLimitNote(msg) || isBusyReceiptNote(msg) || isSteerInjectNote(msg) || isBgNoticeNote(msg) || isMidReplyNote(msg) || isRewindNote(msg) || isSystemNotice(msg)
}

/** 压缩进行中（实时态）：驱动 context 进度条流光特效（2026-11-09 用户点名——
 *  特效挂输入框上方 usage 条，不挂消息流徽标）。compaction_start 实时帧在场
 *  = true；✓ 回执到场扫除 → false → 特效停。切会话/刷新丢失 = 特效消失，
 *  与瞬态徽标同语义。 */
const compactionRunning = computed(() => chatStore.messages.some(isCompactNoteRunning))

/** 压缩计时（2026-11-09 用户需求）：进行中徽标末尾实时显示已压缩时长。
 *  起点 = 徽标帧时间戳（服务端盖章；sync 补拉同值→计时连续）；1s tick，
 *  仅压缩期间跑表。完成回执的权威耗时由后端写入 ✓ 文本（落盘永久可查），
 *  这里只是进行中的实时投影。 */
const nowTick = ref(Date.now())
let compactTickTimer: ReturnType<typeof setInterval> | null = null
watch(
  compactionRunning,
  (on) => {
    if (on && compactTickTimer === null) {
      nowTick.value = Date.now()
      compactTickTimer = setInterval(() => (nowTick.value = Date.now()), 1000)
    } else if (!on && compactTickTimer !== null) {
      clearInterval(compactTickTimer)
      compactTickTimer = null
    }
  },
  { immediate: true },
)
onUnmounted(() => {
  if (compactTickTimer !== null) {
    clearInterval(compactTickTimer)
    compactTickTimer = null
  }
})
function compactStartedAtMs(): number {
  const m = chatStore.messages.find(isCompactNoteRunning)
  const t = m?.timestamp ? Date.parse(m.timestamp) : NaN
  return Number.isFinite(t) ? t : Date.now()
}
function compactElapsedLabel(): string {
  const secs = Math.max(0, Math.round((nowTick.value - compactStartedAtMs()) / 1000))
  return secs >= 60
    ? `${Math.floor(secs / 60)}分${String(secs % 60).padStart(2, '0')}秒`
    : `${secs} 秒`
}

/** 压缩进行中恢复（2026-11-09 方案 A）：后端登记表（compaction_in_flight）
 *  经 chat.context_status 投影的同步端。running 且本地无徽标 → 按服务端
 *  原钟物化进行中徽标（addMessage 同款形状，无 seq——非环内事件）；计时
 *  起点 = 服务端 started_at（跨刷新连续：刷新时已压 40 秒 → 恢复后显示
 *  40 秒，不归零）；not running 且本地有 → 摘除（30s 轮询兜底：完成回执
 *  可能在断连窗口错过）。与实时 compaction_start 帧幂等（徽标在场 =
 *  no-op，不重复物化）。 */
function syncCompactionRunning(running: boolean, startedAt?: string, label?: string) {
  const has = chatStore.messages.some(isCompactNoteRunning)
  if (running && !has) {
    chatStore.addMessage({
      role: 'system',
      content: label || '[自动压缩] 正在折叠较早历史为摘要…',
      timestamp: startedAt || new Date().toISOString(),
      noteKind: 'compaction_start',
    })
  } else if (!running && has) {
    chatStore.removeCompactRunningNotes()
  }
}

/** 徽标标签 = 去掉档位前缀的正文（「[自动压缩] 已折叠…」→「已折叠…」）。
 *  折叠态 CSS 截断（ellipsis），点开看全文。 */
function compactNoteLabel(msg: ChatMessage): string {
  return msg.content.replace(/^\[[^\]]+\]\s*/, '')
}

/** 折叠/展开状态按消息对象身份记（reactive Set）——按索引记会被
 *  prepend/清洗的列表变动错位。 */
const expandedCompactNotes = reactive(new Set<ChatMessage>())
function toggleCompactNote(msg: ChatMessage) {
  if (expandedCompactNotes.has(msg)) expandedCompactNotes.delete(msg)
  else expandedCompactNotes.add(msg)
}

// --- 长用户消息折叠（2026-11-20 用户需求）：用户消息超阈值默认折叠，
// 「展开全文/收起」切换。与压缩注记同款 Set 身份记法；仅 role=user 生效
// （assistant 走 markdown 长文滚动，不在本需求射程）。阈值：600 字符或
// 18 行任一超即折叠——日常长日志/长粘贴都命中，普通消息零影响。
const expandedUserMessages = reactive(new Set<ChatMessage>())
const USER_COLLAPSE_CHARS = 600
const USER_COLLAPSE_LINES = 18
function isLongUserMessage(msg: ChatMessage): boolean {
  if (msg.role !== 'user') return false
  const c = msg.content ?? ''
  if (c.length > USER_COLLAPSE_CHARS) return true
  return c.split('\n').length > USER_COLLAPSE_LINES
}
function isUserMessageCollapsed(msg: ChatMessage): boolean {
  return isLongUserMessage(msg) && !expandedUserMessages.has(msg)
}
function toggleUserMessage(msg: ChatMessage) {
  if (expandedUserMessages.has(msg)) expandedUserMessages.delete(msg)
  else expandedUserMessages.add(msg)
}

// --- 滚动跟随（2026-11-09 滚动/焦点/选择批）---------------------------
// useStickToBottom 三规则：滚轮上滚即时放弃跟随 / scroll 采样意图判定
// （scrollTop 上移量超出钉底恒等式可解释的量才放弃——纯几何下移不杀跟随，
// 2026-11-25 拽底循环根修 + 2026-11-26 收缩误杀根修）/ 非上移距底阈值恢复
// + 跟随时内容变化贴底（MutationObserver 子树监听）。旧实现只靠
// scroll 事件维护 flag，而内容增长不触发 scroll 事件——「回复到了却不滚」
// 的根因；重灌/重同步用视口锚保位（capture/restore），不再无条件贴底。
// 回到底部浮钮在 .chat-messages-wrap（滚动容器外）悬浮——UI 状态自身的
// 插拔不再喂给贴底 Observer（同族自反馈的纵深防御）。
const {
  follow: chatFollow,
  unreadBelow,
  stick: scrollToBottomIfNear,
  jumpToBottom: scrollToBottom,
  scrollToBottomSmooth,
  captureViewportAnchor,
  restoreViewportAnchor,
  resetFollow: resetChatFollow,
  attach: attachScrollFollow,
  detach: detachScrollFollow,
} = useStickToBottom(() => chatMessages.value)

// --- BUG-3（2026-10-23 对话链路三缺陷）：失败待续状态条 -----------------
// 错误收尾轮后用户「完全看不到任何可能让任务继续做下去的标记」。会话
// 最后一条消息为 error 且当前空闲 = 上一轮异常中止；状态条常驻 + 一键
// 从断点继续。发送新消息视为已接手（dismiss，下一轮失败重新亮出）。
const failedTurnDismissed = ref(false)
const lastTurnFailed = computed(() => {
  if (streaming.value || failedTurnDismissed.value) return false
  const msgs = chatStore.messages
  const last = msgs[msgs.length - 1]
  return !!last && last.role === 'error'
})
watch(streaming, (busy) => {
  if (busy) failedTurnDismissed.value = false
})
function continueFailedTurn() {
  failedTurnDismissed.value = true
  chatStore.input = '继续：从上一步中断处接着做。先简要说明当前进度与剩余步骤，再继续执行。'
  sendMessage()
}

// Track whether user is near the bottom of the chat.
// If user scrolled up to read history, don't auto-scroll on new messages.
// （2026-11-09 滚动批：userNearBottom flag 由 useStickToBottom 的 follow
//  取代——flag 只在 scroll 事件里重算而内容增长不触发 scroll，是「回复
//  到了却不滚」的根因；此处旧实现整体移除。）

function onChatAreaClick(ev: MouseEvent) {
  // 2026-11-09 焦点批：消息区点击不再抢焦点——拖选结束松开鼠标必然派发
  // click，无条件 focus 会把选区打掉（焦点进文本框 = 文档选区塌陷，Ctrl+C
  // 复制的是输入框空缓冲）。回焦输入框的正道是键入路由（onGlobalKeydown）。
  onFileLinkClick(ev)
}

// 键入即聚焦：焦点不在任何可编辑元素时，可打印字符直接落入输入框
//（首字符不丢——本地拼接 + preventDefault，不赌 keypress 落点）。
// 消息区点击不抢焦点后的回焦正道。
function onGlobalKeydown(e: KeyboardEvent) {
  if (e.defaultPrevented || e.ctrlKey || e.metaKey || e.altKey) return
  const target = e.target as HTMLElement | null
  // 空格/Enter 在按钮/链接/菜单项上是激活语义，不劫持（含组合中的确认键）
  if (
    (e.key === ' ' || e.key === 'Enter') &&
    target?.closest('button, a, [role="button"], [role="tab"], [role="menuitem"]')
  ) {
    return
  }
  // IME 按键（key='Process' 或 isComposing）：绝不代插、不 preventDefault——
  // 组合内容归输入法。但组合「首击」落在非编辑元素上时（消息区点击不再抢
  // 焦点的设计后果：焦点停在 body），同步把焦点搬进输入框，让随后的
  // compositionstart 直接落在输入框——否则中文输入法用户在页面任意处打字，
  // 拼音组合挂在 body 浮窗上、上屏即丢、焦点永不进输入框（2026-11-09
  // 用户实测：纯英文键路由正常但挂输入法打字无效）。
  const inEditable =
    !!target &&
    (target.tagName === 'INPUT' ||
      target.tagName === 'TEXTAREA' ||
      target.tagName === 'SELECT' ||
      target.isContentEditable)
  if (e.isComposing || e.key === 'Process') {
    if (!inEditable && chatInput.value && chatMessages.value && chatMessages.value.offsetParent !== null) {
      chatInput.value.focus()
    }
    return
  }
  if (e.key.length !== 1) return
  if (inEditable) return
  if (!chatInput.value) return
  // 多面板共存（主聊天 + workflow 嵌入等）时只响应可见实例
  if (chatMessages.value && chatMessages.value.offsetParent === null) return
  chatStore.input += e.key
  e.preventDefault()
  chatInput.value.focus()
}

// 文件链接点击（问题 2，2026-10-19）：markdown linkify 产出的
// .file-link 经事件委托调 fs.open——后端做 containment + 扩展名白名单：
// 目录/白名单文件直接打开，其余类型降级为文件管理器定位（不执行）。
// 会话内相对路径按 session root 解析（项目会话落在项目目录）。
async function onFileLinkClick(ev: MouseEvent) {
  const el = (ev.target as HTMLElement | null)?.closest('a.file-link') as HTMLElement | null
  if (!el) return
  ev.preventDefault()
  const path = el.dataset.path
  if (!path) return
  try {
    const res = await request('fs', 'open', {
      path,
      session_id: effectiveSid.value || undefined,
    })
    // 存在性分级（2026-11-14）：祖先目录回退产物 exists=false（文件未
    // 命中、已打开最近存在祖先目录）——warn 注记，不冒充成功。
    if (res?.exists === false) {
      toast.warn(`文件未找到（${res?.path ?? path}），已打开最接近的目录`)
    } else if (res?.action === 'reveal') {
      toast.info('该文件类型不支持直接打开，已在文件管理器中定位')
    } else if (res?.kind === 'dir') {
      toast.success('已在文件管理器中打开目录')
    } else {
      toast.success('已用默认应用打开文件')
    }
  } catch (e: any) {
    toast.error(`打开失败：${e?.message ?? e}`)
  }
}

// P1（2026-09-21）：tool_event 载荷 → store 状态的唯一转换。实时 push
// （handleWSMessage）与 chat.sync 回放（syncMissedChat / primeSeqBaseline）
// 共用——回放端语义与实时端完全一致，不出现第二份转换逻辑漂移。
// 2026-10-30：转换目标从平行缓冲（pendingToolEvents/pendingRoundTexts）
// 换成 work 时间线单一缓冲（ingestWork*，分组规则与后端 WorkRecorder
// 同构）；ingestWorkTool* 按 call_id 幂等。
function applyToolEventPayload(ev: any) {
  const p = ev?.data ?? {}
  if (ev?.kind === 'ToolStarted') {
    chatStore.ingestWorkToolStart(p.call_id, p.tool, p.args_preview)
  } else if (ev?.kind === 'ToolFinished') {
    chatStore.ingestWorkToolFinish(
      p.call_id,
      p.ok === true,
      typeof p.duration_ms === 'number' ? p.duration_ms : 0,
      p.result_preview,
    )
  } else if (ev?.kind === 'ToolOutput') {
    // 2026-11-08 exec 执行中输出尾窗（ToolOutput 实时流）：call_id 置空
    // （工具层不可见 dispatch id），store 侧倒序挂到最后一个 running 条目
    // ——「sleep + background_output 轮询」旧玩法的前端替代面。
    if (typeof p.tail === 'string' && p.tail) {
      chatStore.ingestWorkToolOutput(
        p.tail,
        typeof p.total_bytes === 'number' ? p.total_bytes : 0,
      )
    }
  } else if (ev?.kind === 'ModeChanged') {
    // F1：模式切换事件（/plan /build slash 或 chat.set_mode 发布）——
    // 徽标实时刷新。会话过滤由调用方完成。
    if (p.mode === 'plan' || p.mode === 'build') chatStore.setAgentMode(p.mode)
  } else if (ev?.kind === 'RoundText') {
    // 中间轮输出（过程叙述 + 思考链；2026-10-31 批次二起皆空才不发）
    // ——live 折叠块内展开显示，最终回复落地时 flush 挂载到该消息。
    if (
      (typeof p.content === 'string' && p.content) ||
      (typeof p.reasoning === 'string' && p.reasoning)
    ) {
      chatStore.ingestWorkRoundText(
      p.content ?? '',
      p.reasoning ?? '',
      // R575（BUG-20261106-005）：环内 seq 随行传递——store 侧按 seq 幂等
      // 去重（环回放与实时帧双通道投递同一事件只成一轮；无 seq 旧帧不去重）。
      typeof ev?.seq === 'number' ? ev.seq : undefined,
    )
    }
  }
}

function handleWSMessage(data: any) {
  // M1b: tool_event push（M1a AgentEvent 通道；无 module 字段的 push 帧）。
  // 按当前会话过滤。2026-09-20 BUG-A：帧内层 chat_id 是连接级 id
  // （`web:{连接id}`，session.rs 连接建立时派生），与前端会话 id 不同域，
  // 恒不等 → 全部实时帧被丢弃（工具卡/任务清单/模式徽标零反应）。现
  // 优先用 web pump 注入的 `session_id`（会话 id，session_key 末段，与
  // currentId 同域）；旧帧无该字段时回退旧 chat_id 逻辑（兼容）。
  if (data.type === 'push' && data.cmd === 'tool_event') {
    const ev = data.data
    const p = ev?.data ?? {}
    if (typeof p.session_id === 'string' && p.session_id.length > 0) {
      // 无会话锚（effectiveSid 空 = standalone/未选中/降级 legacy 路径）时
      // 保持接受——与下方 receive 分支的 legacy 语义对齐；否则新建会话的
      // 实时工具帧会因「空锚恒不等」全量丢弃（2026-09-26 BUG 第二形态，
      // 与 2026-09-20 BUG-A 的 chat_id 域不等同构）。
      if (effectiveSid.value && p.session_id !== effectiveSid.value) return
    } else {
      const expected = effectiveSid.value ? `web:${effectiveSid.value}` : null
      if (expected ? p.chat_id !== expected : !String(p.chat_id ?? '').startsWith('web:')) return
    }
    applyToolEventPayload(ev)
    // P8 精修：tool 帧带环内 seq（pump 注入）——与 chat 行统一推进补拉
    // 游标。否则本端实时收到工具事件而游标不动，chat.activity（seq 更大）
    // 会把本端误判成「落后端」触发无谓的全量刷新。
    if (typeof ev?.seq === 'number') lastChatSeq = Math.max(lastChatSeq, ev.seq)
    return
  }
  // N5（2026-10-13 机会项）：deliverables push（present_files 登记事件，
  // 后端落盘后发布、先于 assistant 回复帧）。会话过滤与 tool_event 同款；
  // 异会话的交付物不入缓冲（历史映射兜底）。
  if (data.type === 'push' && data.cmd === 'deliverables') {
    const p = data.data ?? {}
    if (typeof p.session_id === 'string' && p.session_id.length > 0) {
      // 无会话锚时保持接受（与 tool_event 分支的 legacy 豁免同语义）。
      if (effectiveSid.value && p.session_id !== effectiveSid.value) return
    } else {
      const expected = effectiveSid.value ? `web:${effectiveSid.value}` : null
      if (expected ? p.chat_id !== expected : !String(p.chat_id ?? '').startsWith('web:')) return
    }
    if (Array.isArray(p.files)) {
      chatStore.appendPendingDeliverables(
        p.files.filter(
          (f: any) => f && typeof f.path === 'string' && f.path,
        ),
      )
    }
    return
  }
  // B3（2026-11-09）：provider 流式思考增量（think_start/think_delta/
  // think_end 相位帧，ephemeral 不参与断线补拉）。只接 think_* 相位——正文
  // start/delta/end 相位与 typing 指示/终答回复通路职责重叠（receive 帧
  // 是权威终态），不重复消费。⚠ 帧内 seq 是 sink 流内计数器（每流从 0
  // 重开），不是环 seq——严禁推进 lastChatSeq 补拉游标（与 tool_event
  // 分支的本质差异）。会话过滤与 tool_event 同款。
  if (data.type === 'push' && data.cmd === 'provider_stream_event') {
    const p = data.data ?? {}
    if (typeof p.session_id === 'string' && p.session_id.length > 0) {
      if (effectiveSid.value && p.session_id !== effectiveSid.value) return
    } else {
      const expected = effectiveSid.value ? `web:${effectiveSid.value}` : null
      if (expected ? p.chat_id !== expected : !String(p.chat_id ?? '').startsWith('web:')) return
    }
    const phase = typeof p.phase === 'string' ? p.phase : ''
    if (phase === 'think_start') {
      // 新流（重试 = 新流）：上一 attempt 的思考残尾作废（与后端 sink
      // reset_for_new_stream 同源语义）。
      chatStore.clearLiveThinking()
      thinkStreamActive = true
    } else if (phase === 'think_delta') {
      if (typeof p.text === 'string' && p.text) chatStore.ingestLiveThinkingDelta(p.text)
    } else if (phase === 'think_end') {
      // 思考流收口（2026-11-25）：旗标复位——此后轮询拍 adopt 恢复全清语义
      //（已累积内容由轮发布 RoundText 时 store 清，注释见下）。
      thinkStreamActive = false
    } else if (phase === 'start' || phase === 'delta') {
      // 插话窗正文增量（2026-11-25 插话中间过程补全）：⚡ 注记到插话回应
      // 之间的正文流渲染为注记行下 live 预览（此前整窗零输出——非流式
      // 模型连思考增量都没有，用户看到「大段空白然后回应突然落出」）。
      // start = 换流重开（插话专轮内叙述流→回应流多次换流，预览恒对准
      // 当前流）；delta 仅窗口内摄取。主终答正文维持不消费——「receive
      // 帧权威」拍板（B3 2026-11-09）不碰，窗口旗标由 store 的
      // ingestSteerNote / ingestSteerResponse 精确开关。
      if (phase === 'start') chatStore.clearSteerLive()
      else if (chatStore.steerWindowActive && typeof p.text === 'string' && p.text) {
        chatStore.ingestSteerBodyDelta(p.text)
      }
    }
    // think_end：保留已累积内容供回看；轮发布（RoundText）时 store 清。
    return
  }
  // 委派回执落会话（2026-11-04 委派 UX fire-and-forget）：子代理回复（或
  // 失败注记）落盘后 pump 定向父会话房间广播 `subagent_reply`——当前面板
  // 正在看该会话就以日志为真相源 resync（回复行自动出现）；非当前会话不
  // 动（切回时 loadHistory 从磁盘加载，弹窗侧 toast 已全局通知完成）。
  // 缺陷 D 修复（2026-11-23）：本 push 可落在父会话新 busy 轮中途（子代理
  // 后台跑期间用户继续对话）——busy 中 resync 走 keepLiveState 保留活
  // 时间线、不杀 busy，见 handleHistoryResponse pendingResync 分支。
  if (data.type === 'push' && data.cmd === 'subagent_reply') {
    const p = data.data ?? {}
    if (typeof p.session_id === 'string' && p.session_id.length > 0) {
      if (effectiveSid.value && p.session_id !== effectiveSid.value) return
    } else {
      const expected = effectiveSid.value ? `web:${effectiveSid.value}` : null
      if (expected ? p.chat_id !== expected : !String(p.chat_id ?? '').startsWith('web:')) return
    }
    resyncFromLog()
    return
  }
  // BUG②（2026-11-05）死房间补拉 hint：目标连接房间消亡（页面刷新）导致
  // 最终回复帧投递失败时，后端向全部活房间扇出 chat_dirty（只带 session_id
  // + reason，帧本身已在后端环形缓冲——record 先于 broadcast 不变量）。
  // 当前面板正在看该会话 → 节流（trailing ~800ms）触发 chat.sync 增量补拉；
  // 异会话/无锚忽略（hint 是定向会话信号，无 legacy chat_id 回退面）。
  if (data.type === 'push' && data.cmd === 'chat_dirty') {
    const p = data.data ?? {}
    if (p.session_id && p.session_id === effectiveSid.value) {
      if (!chatDirtySyncTimer) {
        chatDirtySyncTimer = setTimeout(() => {
          chatDirtySyncTimer = null
          void syncMissedChat()
        }, 800)
      }
    }
    return
  }
  if (data.module !== undefined) {
    const activeModule = props.module ?? 'chat'
    if (data.type === 'message' && data.module === activeModule) {
      if (data.cmd === 'receive') {
        // L6++：帧带 agent 会话 id 时按本面板会话过滤——异会话的回复不进当前
        // 视图（后端已持久化，切到该会话时从磁盘加载），否则切走后晚到的
        // 回复会串进当前视图。无该字段 = 旧路径帧，保持接受（legacy 兼容）。
        const frameSid = data.data?.session_id
        if (frameSid && effectiveSid.value && frameSid !== effectiveSid.value) {
          // D-3：异会话帧先落账再过滤——busy 表按会话隔离后，异会话回复的
          // 完成语义必须照常清算（该会话的占用态 + B2 在飞登记），否则嵌入
          // 面板卸载窗口/无视图归属的会话 busy 永挂。assistant 帧才是完成
          // 信号（user 回声帧不是——与下方完成语义同口径）。
          if (data.data.role === 'assistant') {
            chatStore.setBusy(frameSid, false)
            chatStore.clearInflightTurn(frameSid)
          }
          return
        }
        // 无 session_id 帧（旧路径/legacy 广播）或本面板无会话锚
        // （standalone/未选中）→ 保持接受（legacy 兼容语义）。
        // SB（2026-09-17）兜底：帧的会话不在列表中（session.created 事件
        // 丢失 / B 端路径无事件 / SSE 断窗）→ force 刷新列表（同 sid 3s
        // 节流）。事件丢失时这是列表可见性的第二道闸。
        if (frameSid && !sessionStore.sessions.some(s => s.id === frameSid)) {
          maybeRefreshSessionsFor(frameSid)
        }
        const incomingRole = data.data.role || 'assistant'
        const incomingContent = data.data?.content
        // L2：推送帧带会话内单调 seq——更新补拉游标（sync 去重 + 重连续传）。
        if (typeof data.data?.seq === 'number') {
          lastChatSeq = Math.max(lastChatSeq, data.data.seq)
        }
        const last = chatStore.messages[chatStore.messages.length - 1]
        // 压缩注记徽标（2026-11-09 徽标化）：进行中动画徽标是临时态——完成
        // 回执（note_kind=compaction）或 assistant 回复到场即移除（回执可能
        // 被后端限频闸抑制，assistant 到场兜底扫除，不留悬挂动画）。注记帧
        // role="system"，完成语义分支（下方 assistant 判定）天然不触发。
        // ⚠ 隐式不变量（2026-11-23 插队时间线消失家族审计定案）：server.rs
        // role 投影单点——note_kind 非空恒 role="system"，一切回执/注记帧
        // 永不进下方 assistant 分支（flush 挂载 + busy-kill 对任何 assistant
        // 帧无差别生效）。未来任何 mid-turn assistant 帧泄漏（新回执类型忘
        // 盖 note_kind / 投影回归）都会瞬间杀 busy + 抢挂活时间线——动回执
        // 形态前先读此注。历史注（2026-11-09）：当年回执曾恒 role=assistant，
        // 靠 ⏳ 前缀例外防压缩窗口误扫；note_kind 投影上线后该例外只剩防御
        // 价值，保留不删。
        // ⏳ 前缀的 assistant 收据例外（2026-11-09 BUG：手动压缩进行中发消息
        // → 排队回执「⏳ 当前正在处理上一条消息…」role=assistant——压缩正是
        // 「上一条消息」，排队收据到场 ≠ 压缩结束，扫掉会让分钟级压缩窗口
        // 重新失去反馈）。终局回复无 ⏳ 前缀，兜底扫除语义不变。
        if (
          data.data.note_kind === 'compaction' ||
          (incomingRole === 'assistant' && !String(incomingContent ?? '').startsWith('⏳'))
        ) {
          chatStore.removeCompactRunningNotes()
        }
        // 限流进度帧（2026-11-20）：单例——新进度帧到达先摘旧徽标，下方
        // addMessage 落新徽标（N 次重试恒一条动态徽标，倒计时随新帧 wait
        // 重置）；终局回复到场由完成语义分支扫除（下方 assistant/error）。
        if (data.data.note_kind === 'rate_limit') {
          chatStore.removeRateLimitNotes()
        }
        // 插话注入注记（2026-11-21 二次改版——用户拍板「注记插进 LLM 返回
        // 的过程中」）：live 载体帧并入进行中时间线（pendingWork 注记轮），
        // 前端在思考卡/工具行同一过程流里渲染插话落点；消息行照常入列
        // （jsonl 占行锚——锚位/rewind 数学不动），渲染层隐藏（模板
        // v-show），独立注记行不再露出。仅 receive 帧摄取——sync 重放不
        // 调用（live 帧已在缓冲，重放再摄取成双份）；断线窗口丢失由
        // assistant 行 work 键兜底（后端 finish 落盘同源）。
        if (data.data.note_kind === 'steer_inject') {
          chatStore.ingestSteerNote(String(data.data.content ?? ''))
        }
        // 插话专轮收口回应（2026-11-21 插话专轮批）：瞬态帧（occupies=None，
        // 不落 jsonl 行、无行锚）——只摄取进进行中时间线（注记轮
        // steer_response 段，WorkTimelineBlock 注记行下方渲染），不入列消息
        // 行（无行锚的 system 行永不被扫除，会悬挂）、不触发完成语义；历史
        // 回看由 assistant 行 work 键的同名段兜底（后端 finish 落盘同源）。
        // sync 重放分支不摄取（live 已在缓冲，重放再摄取成双份）。
        if (data.data.note_kind === 'steer_response') {
          chatStore.ingestSteerResponse(String(data.data.content ?? ''))
          return
        }
        // message 工具中途回复（2026-12-07 接线批）：live 载体帧并入进行中
        // 时间线（pendingWork 回复轮，WorkTimelineBlock 绿色段），消息行
        // 照常入列（jsonl 占行锚 occupies=true——锚位/rewind 数学不动），
        // 渲染层隐藏（v-show）。仅 receive 帧摄取——sync 重放不调用
        // （live 帧已在缓冲，重放再摄取成双份）；断线窗口丢失由 assistant
        // 行 work 键兜底（后端 finish 落盘同源）。
        if (data.data.note_kind === 'mid_reply') {
          chatStore.ingestMidReply(String(data.data.content ?? ''))
        }
        // Skip addMessage if the watchdog already recovered this exact
        // response from session_log (late-arriving live frame, same tail).
        // 九轮复查（2027-01-01）：同文比对加 seq 精确化——seq 双方在场且不等
        // = 环里两条不同的行，必非重复。此前纯文本比对会把「连续两条逐字节
        // 同文的 assistant 回复」（排队两 turn 转正/模型对同文提问输出相同
        // 短答）的第二条误吃：视图丢行，且游标已推进到该帧 seq（上方 L2 块
        // 先行）——增量补拉恒跳过，此行直到全量 reload 才能回来。seq 任一方
        // 缺席（乐观回显行/watchdog replace 恢复行不透传 seq/legacy 无 seq
        // 帧）维持文本判定——那三类正是本臂的设计目标场景（回声盖章/迟到
        // live 帧去重）；sync 回放路径无此问题（consumeReplayRow 的已盖章
        // 边界闸天然放行后续同文行，BUG-20261217-026 修复形态）。
        const frameSeq = typeof data.data?.seq === 'number' ? data.data.seq : undefined
        const isDuplicateRecovery =
          !!last &&
          last.role === incomingRole &&
          incomingContent != null &&
          last.content === incomingContent &&
          !(
            last.seq !== undefined &&
            frameSeq !== undefined &&
            last.seq !== frameSeq
          )
        if (!isDuplicateRecovery) {
          // 2026-10-30：assistant 响应落地时，把本 turn 活时间线挂载到该
          // 消息（实时 push + work_current 恢复共用同一缓冲；flush 即取走，
          // 避免误挂下一轮）。直答（无中间轮）= undefined 不占字段。
          const work = incomingRole === 'assistant' ? chatStore.flushPendingWork() : undefined
          // N5：交付物同轮收尾——登记 push 先于回复帧（后端落盘后发布），
          // flush 挂载到本条 assistant 消息（空缓冲 = undefined 不占字段）。
          const deliverables =
            incomingRole === 'assistant' && chatStore.pendingDeliverables.length
              ? chatStore.flushPendingDeliverables()
              : undefined
          chatStore.addMessage({
            role: incomingRole,
            content: data.data.content,
            timestamp: data.timestamp,
            model: data.data.model,
            // 系统注入行（2026-11-19）：hook 提示词注入 / cron tick 的
            // user 行经后端 SystemNotice 事件转 receive 帧实时到达——
            // 标记透传给通知条分支（历史行 system_notice / cron_job_id
            // 同一谓词渲染，缺省 undefined = 普通气泡旧行为）。
            systemNotice: data.data.system_notice,
            cronJobId: data.data.cron_job_id,
            // 集群续行归属（2026-09-23）：worker 节点名 →「节点 X」徽章。
            sourceNode: data.data.source_node,
            // A1：环 seq 随消息存档——历史响应 last_seq 到达后据此剔除
            // 「先于快照渲染」的重复 assistant 帧。
            seq: frameSeq,
            // 压缩注记徽标（2026-11-09）：帧 note_kind 透传——compaction=静态
            // 折叠徽标 / compaction_start=进行中动画徽标（不落盘，临时态）。
            noteKind: data.data.note_kind,
            // 行号锚漂移根修（2026-11-11）：帧占行三态透传——瞬态回执
            // （occupies=false）不编号、落盘 system 注记（true）编号、
            // 缺省=旧规则。store addMessage 消费。
            occupies: data.data.occupies,
            work,
            deliverables,
          })
        } else {
          // R263（BUG-20261030-208）横向同类：watchdog 已从磁盘恢复同尾消息
          // （时间线/交付物已随行渲染），迟到 live 帧跳过挂载——但缓冲必须
          // 同步排空（内容与磁盘行重复，丢弃即可），否则残留混进下一 turn。
          // 缺陷 B 修复（2026-11-23 插队时间线消失家族审计）：排空仅限本
          // turn 已收尾态（streaming=false——watchdog 恢复后的迟到帧正是此
          // 形态）。busy 中本臂命中的最高频路径是插队/排队发送的回声帧
          // （后端入站咽喉点无条件先于 busy 裁决回推 user 回声，与乐观回显
          // 行同文同 role）——此刻活时间线缓冲是进行中真相，排空即「瞬间
          // 消失」（消失窗口=剩余任务时长，注记要等轮边界 claim 才到）。
          // busy 中保留缓冲，轮边界注记摄取/终局回复挂载统一收尾。
          if (!streaming.value) {
            chatStore.flushPendingWork()
            chatStore.flushPendingDeliverables()
          }
          // ①（2026-11-16 用户消息重复渲染修复）：重复帧 = 环里已有此行
          // ——把环 seq 盖回已渲染的行（user 回声帧盖乐观回显、assistant
          // 重复帧盖 legacy 无 seq 行）。盖章后该行获得确认标记：sync 回放
          // 消费面（consumeReplayRow）把它剔出候选、A1 语义面一致；游标
          // 推进（上方 L2 块）本就先行，此处只补行侧锚。
          if (frameSeq !== undefined && last.seq === undefined) {
            last.seq = frameSeq
          }
        }
        // HOOK 注入轮停止按钮（2026-11-20）：system_notice 帧（hook 提示词
        // 注入 / cron tick）是 user 帧——P8 语义不置 busy，但注入后的后端轮
        // 此刻真实在跑（几十秒到分钟级），此前除 estop 无停止手段。帧到达即
        // 置 busy（停止按钮亮）+ 在飞登记（切走切回 detectPendingTurn 与
        // watchdog 活跃判定沿用既有 inflight 通道）；回复到场走下方 assistant
        // 完成分支正常收尾。停止按钮 stopGeneration → agent.cancel 按
        // session_id 路由，注入轮可在轮边界/工具 chokepoint 被断。
        if (data.data.system_notice || data.data.cron_job_id) {
          chatStore.setBusy(effectiveSid.value, true)
          chatStore.markInflightTurn(effectiveSid.value, String(incomingContent ?? '').slice(0, 80))
          clearWatchdog()
        }
        // P8 补全（2026-09-21）：user 回声帧（后端入环回推，多端一致）不是
        // 完成信号——不关 streaming、不清 watchdog（本地发送态保持到
        // assistant 回复到场）；完成语义只属于 assistant 帧。
        if (incomingRole === 'assistant') {
          chatStore.setBusy(effectiveSid.value, false)
          // B2：本会话回复到场——在飞登记完成使命。
          chatStore.clearInflightTurn(effectiveSid.value)
          // 限流进度徽标（2026-11-20）：终局回复到场 = 限流已恢复——进度
          // 徽标扫除（sync 补拉恢复的过期徽标同样被此处收走）。⏳ 前缀
          // 排队收据例外（与上方压缩扫除同款豁免）：收据到场 ≠ 上一条
          // 消息的限流结束，扫掉会丢失进行中反馈。
          if (!String(incomingContent ?? '').startsWith('⏳')) {
            chatStore.removeRateLimitNotes()
          }
          // 忙碌回执徽标（2026-11-20 插话打断感修复）：终局回复到场 =
          // 单条 AI 回复消化插话+原任务完成——全部 ⚡/⏳ 回执徽标扫除
          // （sync 补拉恢复的过期徽标同样被此处收走）。无需前缀豁免：
          // busy_receipt 谓词只认 note_kind，回执帧本身已是 role=system，
          // 不会进入本分支；能进来的必是真终局回复。
          chatStore.removeBusyReceiptNotes()
          clearWatchdog()
          // M5：turn 完成（历史已落 store）→ 刷新 context/cost 常驻条。
          refreshUsage()
          // P2（2026-09-21）：回复已显示 → 立即 detect 停轮清占位。此前
          // receive 分支不调 detectPendingTurn，且上方已把补拉游标推进到
          // 回复自身 seq（此后 sync 恒 n=0）——「sync 拉到新行才停轮」
          // 路径被 receive 自己堵死，占位只能等 busy=false 兜底节奏消失
          //（实测残留 4.6-6.8s）。assistant 到场即 detect：尾部已是回复
          // → 停轮，占位即时消失。
          detectPendingTurn()
        }

        // TTS playback: if enabled, send AI response to backend for synthesis
        // realtime 接力帧（voice_relayed）已由后端合成播放，前端跳过自身播放
        //（否则同一句话播两遍）。
        if (voicePlayback.value && ttsReady.value && data.data.role !== 'user' && data.data.content && !data.data.voice_relayed && !data.data.note_kind) {
          request('voice', 'tts_playback', { text: data.data.content }).catch(() => {})
        }
      } else if (data.cmd === 'history_response') {
        handleHistoryResponse(data.data)
      } else if (data.cmd === 'history') {
        // Legacy chat history reply uses cmd 'history' (data shape is the same).
        handleHistoryResponse(data.data)
      } else if (data.cmd === 'error') {
        // R263（BUG-20261030-208）：错误帧同样终结 turn——本 turn 已积累的
        // 时间线/交付物 flush 挂到错误消息上（与上方 assistant 分支同构）。
        // 后端错误轮也 finalize 落盘 work 键（turn.rs 恒 finalize），重载后
        // 错误行同样带时间线——live 挂载与之对齐。不清的话：live 块永挂
        // （模板 v-if 含 pendingWork），且下一同会话 turn 的事件混进同一
        // 缓冲、下一回复落地时整包误挂到新消息（视图级跨轮污染）。
        const work = chatStore.flushPendingWork()
        const deliverables = chatStore.pendingDeliverables.length
          ? chatStore.flushPendingDeliverables()
          : undefined
        chatStore.addMessage({
          role: 'error',
          content: data.data.content || data.data,
          timestamp: data.timestamp,
          work,
          deliverables,
        })
        chatStore.setBusy(effectiveSid.value, false)
        // B2：错误帧同样终结在飞轮次（后端拒绝/装配失败等）。
        chatStore.clearInflightTurn(effectiveSid.value)
        // 压缩注记徽标（2026-11-09）：错误帧终结 turn——进行中动画徽标兜底扫除。
        chatStore.removeCompactRunningNotes()
        // 限流进度徽标（2026-11-20）：错误帧同样终结 turn——进度徽标扫除。
        chatStore.removeRateLimitNotes()
        // 忙碌回执徽标（2026-11-20 插话打断感修复）：错误帧同样终结 turn
        // ——⚡/⏳ 回执扫除（错误即终局，回执无理由独留）。
        chatStore.removeBusyReceiptNotes()
        clearWatchdog()
      }
    } else if (data.type === 'system' && data.module === 'error' && data.cmd === 'notify') {
      // R263 同族扫齐（2026-11-25 终局 live 缓冲残留修复）：本 turn 已积累
      // 的时间线/交付物 flush 挂到错误消息上（与 cmd=error 分支同构）。此前
      // 只扫 busy/徽标/inflight 漏了 work 缓冲——残留会让【执行态】live 块
      // 永挂（模板 v-if 含 pendingWork），且下一同会话 turn 的事件混进同一
      // 缓冲（视图级跨轮污染）。
      const work = chatStore.flushPendingWork()
      const deliverables = chatStore.pendingDeliverables.length
        ? chatStore.flushPendingDeliverables()
        : undefined
      chatStore.addMessage({
        role: 'error',
        content: data.data.content || data.data,
        timestamp: data.timestamp,
        work,
        deliverables,
      })
      chatStore.setBusy(effectiveSid.value, false)
      // WS 协议层错误兜底（2026-11-20 四问题横扫补齐）：busy 已关——进行中
      // 徽标与在飞登记没理由独留（与 cmd=error 分支同构的终局扫除；主链路
      // turn 错误不走此帧——这是 WS 坏帧兜底通道，罕见但对称补齐成本为零）。
      chatStore.removeCompactRunningNotes()
      chatStore.removeRateLimitNotes()
      // 忙碌回执徽标（2026-11-20）：WS 坏帧兜底通道同构终局扫除。
      chatStore.removeBusyReceiptNotes()
      chatStore.clearInflightTurn(effectiveSid.value)
    }
  }

  // Voice push messages
  if (data.type === 'push' && data.module === 'voice') {
    if (data.cmd === 'stt_to_input' && data.data?.text) {
      chatStore.input += data.data.text
    } else if (data.cmd === 'stt_accumulate' && data.data?.text) {
      // realtime 流式草稿的拼接锚：partial 只覆盖当前段，累积缓冲在此。
      lastAccumulated = data.data.text
      chatStore.input = data.data.text
      clearPartialExpiry()
    } else if (data.cmd === 'stt_partial' && data.data?.text) {
      // 流式 partial 草稿（realtime stream_stt）：灰字预览语义——拼在累积
      // 缓冲后上屏；段尾 final 的 accumulate 帧会覆盖回来。partial 先于段
      // 尾声纹校验上屏，被拒说话人的草稿无人覆盖——3s 无后续跟进即过期
      // 撤掉（恢复到累积锚，owner 已确认的文本不动）。
      chatStore.input = lastAccumulated
        ? `${lastAccumulated} ${data.data.text}`
        : data.data.text
      clearPartialExpiry()
      partialExpiryTimer = setTimeout(() => {
        partialExpiryTimer = null
        if (chatStore.input !== lastAccumulated) chatStore.input = lastAccumulated
      }, 3000)
    } else if (data.cmd === 'stt_auto_send' && data.data?.text) {
      clearPartialExpiry()
      lastAccumulated = ''
      chatStore.input = data.data.text
      sendMessage()
    } else if (data.cmd === 'barge_in_triggered') {
      // 打断标注（P1 决策：前端 badge，不伪造 assistant chat_log 条目）——
      // 本地系统注记，不进历史、不进轮次上下文。
      chatStore.addMessage({
        role: 'error',
        content: '⛔ 已打断',
        timestamp: new Date().toISOString(),
      })
    } else if (data.cmd === 'engine_fault') {
      if (data.data?.engine === 'stt') {
        sttReady.value = false
        voiceDictation.value = false
        voiceDialogue.value = false
      }
      if (data.data?.engine === 'tts') {
        ttsReady.value = false
        voicePlayback.value = false
      }
    } else if (data.cmd === 'speaker_rejected') {
      chatStore.addMessage({
        role: 'error',
        content: '⚠ 声纹验证未通过，语音输入已忽略',
        timestamp: new Date().toISOString(),
      })
    }
  }

  nextTick(() => {
    scrollToBottomIfNear()
    renderCodeBlocks()
  })
}

// --- L2（devtool-upgrade 阶段 6）：WS chat 帧断线补拉 ---
// 后端为每个 chat 推送帧盖会话内单调 seq（chat_event_log 环形缓冲，窗口 200）。
// 重连成功且历史已载 → chat.sync {after_seq: lastChatSeq} 补齐缺口；
// gap=true（缺口滑出窗口/网关重启 seq 重置）→ reset + 全量重载兜底。
// 只对默认 chat 模块生效（workflow_chat 引擎自管，帧不在补拉通道里）。
let lastChatSeq = 0
// 思考流活性（2026-11-25 观看端闪屏修复）：provider_stream_event think_* 流
// 进行中 = liveThinking 增量通道活着——占位轮询拍 adoptWorkSnapshot 时按它
// 决定是否保留 live 流缓冲（详见 store adoptWorkSnapshot）。think_start 置位
// / think_end 复位（旧网关无 think_end 帧 = 旗标悬挂——自愈链：轮发布
// RoundText 经 ingestWorkRoundText 清 liveThinking，残留旗标只会让下一拍
// adopt 多保留一次空缓冲，无实害）；换会话归零。
let thinkStreamActive = false
// chat_dirty hint 的补拉节流窗（trailing）：窗内重复 hint 不叠加多次 sync。
let chatDirtySyncTimer: ReturnType<typeof setTimeout> | null = null

// SB（2026-09-17）兜底：receive 帧的会话不在列表 → force 刷新（同 sid 3s
// 节流，防风暴）。这是 session.created SSE 事件丢失时的第二道闸。
const sessionRefreshAt = new Map<string, number>()
function maybeRefreshSessionsFor(sid: string) {
  const now = Date.now()
  const last = sessionRefreshAt.get(sid) ?? 0
  if (now - last < 3000) return
  sessionRefreshAt.set(sid, now)
  void sessionStore.fetchList(true)
}

// 历史载入后对齐 seq 基线 + 回放尾部工具流程：
// 1) 基线（原 L2 逻辑）：历史帧（chat_log 路径）不带 seq，不锚基线的话
//    首次重连补拉会从 0 起重放出已载历史。只取最新游标不渲染；本轮已有
//    活帧（lastChatSeq>0）或拿不到基线（gap/失败）则保持现状——重连补拉
//    的 gap→重载兜底链仍然成立。fire-and-forget，失败静默。
// 2) P1c（2026-09-21）：chat_log 只有 user/assistant 文本行，工具事件只
//    存在于 chat_event_log——reset+loadHistory 全量重载（SSE resync /
//    watchdog / 换会话 / 重挂载补偿）后工具卡全部消失（用户实测「中间的
//    流程本来也该在，但是都没了」）。此处按「倒数第二条 assistant 行之后」
//    回放 tool 条目：覆盖最后一轮完成段（挂回历史 assistant 消息）+ 进行
//    中段（留 pendingToolEvents 区，占位旁渲染，收尾由 receive/sync flush）。
//    更早轮次的工具卡不重建（历史窗口有限，重放成本随深度膨胀；最近一轮
//    + 进行中是「中间流程」的主要可见诉求）。
// 3) 2026-09-21 watchdog 重灌复用：全量重灌分支（replaceMessages）同样
//    只有文本行——提炼 replayToolsFromRing 供 primeSeqBaseline（挂载基线）
//    与 watchdog 重灌后共用,重灌后最后一轮工具卡不再丢失。

/** 从环回放最近一轮工具事件并挂卡（F5/重灌后「中间流程」恢复的共用主体）。
 * 前提:视图已由 chat_log 历史渲染(user/assistant 文本行);本函数只负责
 * tool 条目→挂载。fire-and-forget,失败静默。 */
async function replayToolsFromRing() {
  const sid = effectiveSid.value
  if (!sid) return
  const res = await request('chat', 'sync', { session_id: sid, after_seq: 0 })
  // 会话围栏（2026-09-24）：回放在飞期间切走 → 旧会话的工具卡/游标推进
  // 不得落到新会话视图（同 syncMissedChat 纪律）。
  if (effectiveSid.value !== sid) return
  if (!res?.gap && Array.isArray(res?.events) && res.events.length) {
    const events = res.events
    const tail = events[events.length - 1]
    if (typeof tail?.seq === 'number') lastChatSeq = Math.max(lastChatSeq, tail.seq)
    // 回放窗口起点：倒数第二条 assistant 行（含）——其后的第一个
    // assistant 是最后一轮回复，其前的 tool 属于它；其后剩余 tool 属于
    // 进行中轮次。assistant 不足两条则从 0 起全回放（短历史无损）。
    const aPositions = events
      .map((e: any, i: number) => (e.kind !== 'tool' && e.role === 'assistant' ? i : -1))
      .filter((i: number) => i >= 0)
    const from = aPositions.length >= 2 ? aPositions[aPositions.length - 2] : 0
    const replayAssistants = aPositions.filter((i: number) => i >= from)
    let seen = 0
    for (let i = from; i < events.length; i++) {
      const ev = events[i]
      if (ev.kind === 'tool' && ev.tool) {
        applyToolEventPayload(ev.tool)
        continue
      }
      if (ev.role === 'assistant') {
        // 该 assistant 行已由 chat_log 历史渲染——把此前摄取的时间线挂回
        // 列表中对应位置的 assistant（回放段第 j 个 assistant ↔ 列表倒数
        // 第 k-j 个）；列表 assistant 数不足（窗口滑出）时兜底挂到最后一条。
        // 历史行已带 work 键（后端 2026-10-30 落盘）时保留行内完整版，
        // 不被窗口有限的回放重建覆盖。
        const w = chatStore.flushPendingWork()
        if (w || chatStore.pendingDeliverables.length) {
          const assistants = chatStore.messages.filter((m: any) => m.role === 'assistant')
          const k = replayAssistants.length
          const target =
            assistants[assistants.length - (k - seen)] ?? assistants[assistants.length - 1]
          if (target) {
            // 历史行已带 work 键（后端 2026-10-30 落盘）时保留行内完整版，
            // 不被窗口有限的回放重建覆盖。
            if (w && !target.work) {
              target.work = w
            }
            // N5：环回放不携带交付物（未落环），但缓冲可能持有「push 已到、
            // 回复帧已由历史/回放渲染」场景的交付物——同位挂载防误挂下轮。
            if (chatStore.pendingDeliverables.length) {
              target.deliverables = [
                ...(target.deliverables ?? []),
                ...chatStore.flushPendingDeliverables(),
              ]
            }
          }
        }
        seen++
      }
    }
  }
}

/** 从环回放最近一轮工具事件并挂卡（P1c）；同时锚定补拉游标兜底。
 * fallbackSeq = 历史响应的 last_seq（后端随历史采样环 latest_seq，环空省略）。
 * 为什么需要：会话生命周期事件超过环容量（200）后，观看端首屏历史落地时
 * 游标还是 0，after_seq=0 的窗口起点早已滑出环 → chat.sync 恒 gap=true →
 * replayToolsFromRing 的游标推进闸（!gap 才锚）永远不命中 → 游标滞留 0 →
 * 此后每个补拉（activity 信号 / 占位轮询 4s 拍）都判 gap → syncMissedChat
 * 走 reset+loadHistory 全量循环 = 观看端/切回端「白屏狂闪、内容反复消失」。
 * 修法（2026-11-25）：历史落地即以 last_seq 同步锚定游标（在 await 之前，
 * 闭合回放在飞窗口内 activity/轮询拍打进来时游标仍为 0 的竞窗），再照旧
 * 环回放补工具卡——回放成功由 tail.seq Math.max 收敛（≥last_seq）；gap 或
 * 回放失败则游标保持 last_seq，从它起补拉只拉快照之后的新行，永不 gap。
 * needReplay 按锚定前的游标判定（与旧守卫同语义：视图已有活帧锚定的游标
 * = live 帧已推进到当前，环重放只会重复挂卡）。 */
async function primeSeqBaseline(fallbackSeq = 0, forceReplay = false) {
  if (!isDefaultChat.value) return
  const hadBaseline = lastChatSeq > 0
  const needReplay = !hadBaseline || forceReplay
  // 游标只推进不倒退：保留 2026-11-25 闪屏修复的基线锚定语义（forceReplay
  // 仅放开环回放补挂工具卡，绝不把 lastChatSeq 归零致 200 事件环撞 gap）。
  if (fallbackSeq > 0) lastChatSeq = Math.max(lastChatSeq, fallbackSeq)
  if (!needReplay) return
  try {
    await replayToolsFromRing()
  } catch (e) {
    // 基线拿不到就保持锚定值（或 0）；缺陷 ⑤（2026-11-23）：不再纯静默
    // ——回放失败 = 最后轮工具卡可能缺失且用户无从知晓，warn 留观测痕。
    console.warn('[seq] primeSeqBaseline 环回放失败——最后轮工具卡可能缺失', e)
  }
}

async function syncMissedChat() {
  if (!isDefaultChat.value) return
  const sid = effectiveSid.value
  if (!sid || chatStore.historyLoading) return
  try {
    const res = await request('chat', 'sync', { session_id: sid, after_seq: lastChatSeq })
    // 会话围栏（2026-09-24，与 refreshUsage/syncAgentMode 同纪律）：在飞期间
    // 切走 → 本响应属于旧会话，整包丢弃。切换链已自行 reset+重拉；不拦的
    // 话旧会话事件会追加进新会话视图，还会把旧会话 seq 推进补拉游标。
    if (effectiveSid.value !== sid) return
    if (res?.gap) {
      // 旧在飞登记随 reset 作废——否则其迟到 timeout 误判新请求。
      inFlightHistory.clear()
      // 缺陷 D 同族修复（2026-11-23）：busy 中 gap 全量重拉，reset 清活
      // 时间线缓冲（busy 表 D-3 纪律不清，streaming 仍真）——补
      // work_current 接管恢复活 turn 过程视图（活累加器无环滑窗限制；
      // refreshWorkCurrent 内部 turn 悬置闸放行 busy 态）。
      const wasStreaming = streaming.value
      chatStore.reset()
      lastChatSeq = 0
      loadHistory()
      if (wasStreaming) void refreshWorkCurrent(effectiveSid.value)
      return
    }
    let added = false
    let gotAssistant = false
    for (const ev of res?.events ?? []) {
      // 重放与活帧的赛窗：sync 在途时新帧可能已从 live 通道到达并推进游标
      //——seq ≤ 游标的重放帧跳过，避免双渲染。
      if (typeof ev.seq === 'number' && ev.seq <= lastChatSeq) continue
      // 插话专轮收口回应帧（2026-11-21 插话专轮批）：重放完全跳过——瞬态
      // 帧不落盘（重放按磁盘行序回放，环内迟到帧不该落成可见行），live
      // 路径已在缓冲摄取，再摄取成双份。断线窗口丢失由 assistant 行 work
      // 键的同名段兜底（后端 finish 落盘同源）。
      if (ev.note_kind === 'steer_response') continue
      if (ev.kind === 'tool' && ev.tool) {
        // P1a（2026-09-21）：补拉的 tool 条目转回工具事件（与实时帧同一
        // 转换）——断线重连窗口内的工具流程不再丢：ToolStarted 落补拉
        // 窗口时后续 assistant 行到场所 flush 挂载；assistant 已过、轮次
        // 进行中则在 pendingToolEvents 区渲染（占位旁）。
        applyToolEventPayload(ev.tool)
        if (typeof ev.seq === 'number') lastChatSeq = Math.max(lastChatSeq, ev.seq)
        added = true
        continue
      }
      // ③（2026-11-16 用户消息重复渲染修复）：补拉 user/assistant 行先走
      // 「回放消费」——视图里已有同一行的本地未确认形态（发送链乐观回显 /
      // legacy 无 seq 行）则认领盖章并跳过渲染。旧「尾行同文比对」只看
      // 一行：补拉批量 ≥2 行（断线窗口跨多轮）时，中间行渲染推进尾巴后，
      // 后续同文行必然漏比对 → 级联重复（路径 α：光标陈旧 + 重放批 ≥2
      // user 行的根因形态）。认领面规则见 store consumeReplayRow。
      if (
        (ev.role === 'user' || ev.role === 'assistant') &&
        chatStore.consumeReplayRow(
          ev.role,
          String(ev.content ?? ''),
          typeof ev.seq === 'number' ? ev.seq : undefined,
        )
      ) {
        // R263 同族：认领 = 该行已在视图（时间线/交付物已随 live 渲染），
        // 但缓冲必须同步排空（assistant 认领臂），否则残留混进下一 turn。
        if (ev.role === 'assistant') {
          chatStore.flushPendingWork()
          chatStore.flushPendingDeliverables()
        }
        if (typeof ev.seq === 'number') lastChatSeq = Math.max(lastChatSeq, ev.seq)
        continue
      }
      // 2026-10-30：assistant 行落地时挂载本 turn 活时间线（与 receive
      // 分支同语义；此前补拉路径无 flush——重连补进的回复永远裸奔）。
      const work = ev.role === 'assistant' ? chatStore.flushPendingWork() : undefined
      // N5：补拉路径的交付物同轮收尾——环内 chat 行不带 deliverables（未
      // 落环），但登记 push 已实时到达、回复帧丢失走补拉的场景下，缓冲里
      // 的交付物挂到补拉恢复的回复上（与 toolEvents 同语义）。
      const deliverables =
        ev.role === 'assistant' && chatStore.pendingDeliverables.length
          ? chatStore.flushPendingDeliverables()
          : undefined
      // 压缩注记徽标（2026-11-09）：重放序列里完成回执/assistant 行也在
      // 本批——按序处理时先扫掉进行中动画徽标（与 receive 分支同谓词，
      // ⏳ 前缀收据例外同源：排队/维护收据不是压缩终局）。
      if (
        ev.note_kind === 'compaction' ||
        (ev.role === 'assistant' && !String(ev.content ?? '').startsWith('⏳'))
      ) {
        chatStore.removeCompactRunningNotes()
      }
      // 限流进度徽标（2026-11-20）：单例同 receive 分支——重放窗口多条
      // 进度帧只留最新一条；重放里 assistant 行到场同样扫除（限流已恢复，
      // 过期进度徽标必须让位于终局回复；⏳ 排队收据例外不适用——那是
      // assistant 前缀豁免，进度徽标谓词只认 note_kind）。忙碌回执徽标
      // 同理（2026-11-20 插话打断感修复）：重放里 assistant 行到场 =
      // 终局回复已发生，⚡/⏳ 回执全部过期扫除；steer_inject 不在扫除
      // 之列——落盘保留语义。
      if (ev.note_kind === 'rate_limit' || ev.note_kind === 'busy_receipt' || ev.role === 'assistant') {
        chatStore.removeRateLimitNotes()
        chatStore.removeBusyReceiptNotes()
      }
      chatStore.addMessage({
        role: ev.role,
        content: ev.content,
        // HD（2026-09-17）：优先用后端记录时刻——重放载荷此前无时间戳，
        // 补拉消息显示为拉取时刻而非真实发生时刻；旧条目无 ts 回退本地钟。
        timestamp: ev.ts || new Date().toISOString(),
        model: ev.model,
        // 集群续行归属：环帧同样带节点名（send_to_session 落环时已写键）。
        sourceNode: ev.source_node,
        // A1：环 seq 存档（与 receive 分支同字段——历史快照到货后剔除用）。
        seq: typeof ev.seq === 'number' ? ev.seq : undefined,
        // 压缩注记徽标（2026-11-09）：环事件 note_kind 透传（重放窗口内
        // compaction_start 也会重现，随后续回执/assistant 行到场扫除）。
        noteKind: ev.note_kind,
        // 行号锚漂移根修（2026-11-11）：补拉重放与实时帧对同一 jsonl 锚
        // 算出同一个数——环事件带键（gate 盖章经 record 落环）原样透传。
        occupies: ev.occupies,
        work,
        deliverables,
      })
      if (ev.role === 'assistant') gotAssistant = true
      if (typeof ev.seq === 'number') lastChatSeq = Math.max(lastChatSeq, ev.seq)
      added = true
    }
    if (added) {
      nextTick(() => scrollToBottomIfNear())
      // 切页恢复：补拉到新行后重新评估「尾部悬空 user」——assistant 行
      // 到达则停轮清占位；补拉后仍悬空则维持/重启占位轮询。
      detectPendingTurn()
    }
    // B2：补拉到 assistant 行 = 该会话在飞轮次已收尾。
    if (gotAssistant) {
      chatStore.clearInflightTurn(sid)
    }
  } catch {
    // sync 失败不炸 UI——watchdog / 下轮重连兜底
  }
}

// SSE resync 提示（缺口滑出重放窗口/网关重启）→ 全量重载兜底。
// BUG 2026-09-21 ③：历史加载失败态（historyLoaded=false）下不得拦截——
// resync 信号本身就是「重试一次全量拉取」的天然时机。
function onSSEResync() {
  if (!isDefaultChat.value) return
  if (chatStore.historyLoading) return
  // 旧在飞登记随 reset 作废——否则其迟到 timeout 误判新请求。
  inFlightHistory.clear()
  chatStore.reset()
  lastChatSeq = 0
  resetActivityLag() // 全量重载后挂着的 activity 补拉已无意义（游标归零重拉）
  loadHistory()
}

// P8（2026-09-21）：多端同会话——任一端写入新帧（chat 行/工具事件）时
// 后端广播 SSE `chat.activity {session_id, seq, kind}`。本端自己的写入由
// WS 实时帧先行推进 lastChatSeq → 信号 seq ≤ 游标即「自己或已追平」，零
// 开销短路；落后（lastChatSeq < seq）才响应。P8 补全（2026-09-21）：user
// 行入环（process_messages 入站点 record）后，user/assistant/tool 三类条
// 目都在补拉窗口里——增量 sync 全覆盖，不再按 kind 分流（gap 缺口滑出窗
// 口由 syncMissedChat 内部 reset+loadHistory 兜底）。此前 kind="chat" 走
// 全量刷新的根因是 user 行只在 chat_log、增量补不到；且帧路由经
// broadcast(chat_id) 是连接级——第二标签完全收不到本轮（user 行与回复都
// 不出现，表现为「另一端死了」）。
let activityLagSeq = 0
let activityDebounce: number | null = null
let activityLastRefreshAt = 0
let activityStreamRetries = 0
// 会话边界 / 全量重载链共用：清掉挂着的 activity 补拉状态（lag 游标、
// 重试预算、在途防抖 timer）。不清理的话旧会话积压的 fire() 会在新会话
// 上空转（activityLagSeq 是旧会话 seq 空间的值，> 归零后的游标 → 触发
// 一次对新会话的多余 syncMissedChat）或最多 20×1.5s 空转重试。
function resetActivityLag() {
  if (activityDebounce !== null) {
    clearTimeout(activityDebounce)
    activityDebounce = null
  }
  activityLagSeq = 0
  activityStreamRetries = 0
}
function onChatActivity(payload: any) {
  if (!isDefaultChat.value) return
  if (payload?.session_id !== effectiveSid.value) return
  const seq = typeof payload?.seq === 'number' ? payload.seq : 0
  if (seq <= lastChatSeq) return
  activityLagSeq = Math.max(activityLagSeq, seq)
  activityStreamRetries = 0 // 新信号=新 lag 事件：重置本事件的重试预算（防上一事件耗尽后链永久死亡）
  // 防抖：高频信号合并为一次响应；5s 冷却防风暴循环。
  if (activityDebounce !== null) clearTimeout(activityDebounce)
  const fire = () => {
    if (activityLagSeq <= lastChatSeq) {
      activityStreamRetries = 0
      return // 响应间隙实时帧已追平
    }
    if (streaming.value) {
      // 本端发送中：流式态自管理，不打断。pending 保留 + 有界自重试——
      // 流式窗口内的多端写入在流式结束后的第一个重试 tick 补拉（回灌帧
      // 自然推进 lastChatSeq → 重试空转 → 链自灭）。此前直接 return 且无
      // 重调度：若之后无新信号，pending 永不消费（流式版冷却吞尾）。
      if (activityStreamRetries < 20) {
        activityStreamRetries++
        activityDebounce = window.setTimeout(() => {
          activityDebounce = null
          fire()
        }, 1500)
      }
      return
    }
    activityStreamRetries = 0
    activityLagSeq = 0
    activityLastRefreshAt = Date.now()
    // 增量补齐（user/assistant/tool 同通道）；gap → 全量兜底在函数内部。
    syncMissedChat()
  }
  activityDebounce = window.setTimeout(() => {
    activityDebounce = null
    if (Date.now() - activityLastRefreshAt < 5000) {
      // 冷却窗内到达的信号不丢：保留 pending，冷却到期补跑一次。此前直接
      // return 丢弃——断线重连场景 SSE 重连补发旧信号写满冷却窗后，尾端
      // 多端写入的 activity 落在窗内被吞，之后无新信号则该批写入永不补拉
      //（断线恢复 e2e 实测：B 补拉后 2s 的 C 恰落冷却窗，DOM 永缺）。
      activityDebounce = window.setTimeout(() => {
        activityDebounce = null
        fire()
      }, 5000 - (Date.now() - activityLastRefreshAt) + 50)
      return
    }
    fire()
  }, 800)
}

// --- Watchdog: recover from a lost live response frame ---
// If `streaming` stays true past WATCHDOG_MS with no receive/error frame, the
// WS frame was likely lost (e.g. half-open connection). The response is already
// persisted to session_log, so resync by reloading the latest page and
// REPLACING the message list (no dedup / stable-id needed). Default chat only
// — workflow_chat streaming is engine-driven, not in this session_log path.
//
// 2026-09-21 修复(真机复现:exec 审批挂起 45s → 视图被磁盘 50 条重灌,工具
// 卡/占位全冲掉):watchdog 只认 receive 帧,不认识「轮次活着但静默」的
// 中段——CRITICAL 审批挂起(WebApproval 阻塞等 respond,最长 300s)与长工具
// 执行期间天然无 receive 帧。onWatchdog 触发时先看活跃迹象(本会话审批
// 挂起 / 本轮工具事件未收尾),有则只续期不重灌;活跃续期单独上限
// (12 次 ≈ 9 分钟,覆盖 300s 审批超时 + 模型处理拒绝的余量),超限走原
// 恢复路径。审批超时自动拒绝后链路自洽:拒绝理由回灌模型 → 模型产出最终
// 回复 → receive 帧关 streaming;残留的 running 工具事件由该回复的
// flushPendingToolEvents 挂载收尾。
const WATCHDOG_MS = 45000
const MAX_WATCHDOG_ATTEMPTS = 3
const MAX_WATCHDOG_ACTIVE_EXTENDS = 12
let watchdogTimer: ReturnType<typeof setTimeout> | null = null
let watchdogAttempts = 0
let watchdogActiveExtends = 0
let pendingWatchdogReload = false
// 本轮发送文本——watchdog 恢复判定「回复已落」的语义锚(见响应处理分支
// pendingWatchdogReload 的 landed 判定):从磁盘历史尾部向前找本轮 user 行,
// 其间出现 assistant 行即已落。计数式判定(磁盘 50 条 vs 发送时视图 ~20
// 条的 assistant 数)窗口错位,磁盘计数天然偏大,轮次还在跑也被判已落 →
// 误重灌,已废弃。
let watchdogSentContent = ''

function clearWatchdog() {
  if (watchdogTimer) {
    clearTimeout(watchdogTimer)
    watchdogTimer = null
  }
}
function armWatchdog() {
  clearWatchdog()
  watchdogTimer = setTimeout(onWatchdog, WATCHDOG_MS)
}
function startWatchdog(sentContent = '') {
  watchdogAttempts = 0
  watchdogActiveExtends = 0
  pendingWatchdogReload = false
  watchdogSentContent = sentContent
  armWatchdog()
}
function reloadLatest() {
  pendingWatchdogReload = true
  const requestId = 'watchdog_' + Date.now()
  inFlightHistory.set(requestId, { kind: 'watchdog' })
  sendHistoryRequest(requestId, 50, null, {
    module: props.module,
    moduleData: activeModuleData(),
  })
}
function onWatchdog() {
  watchdogTimer = null
  if (!streaming.value) return
  if (!isDefaultChat.value) return
  // 轮次活跃迹象 → 续期不重灌:审批挂起(全局单例 pendingApprovals,含
  // 其他会话的挂起——多等一个周期无害)或本轮工具事件未 flush(回复未到
  // 即未收尾,含 running/finished 残留——它们都要等回复到场才挂载清空)。
  // 刻意**不加** inflight 臂(2026-11-20 批 3 实测推翻 PLAN 原案):inflight
  // 登记在 watchdog 本职场景(回复已落盘但 live 帧丢失)恒在场——发送时
  // 登记、回复帧丢了没机会清;加它会把恢复路径延迟到 12×45s 续期上限
  // (≈9 分钟),比 45s 重灌更糟。切回丢中间流程的修法是快照恢复通道
  // (detectPendingTurn streaming 分支拉 work_current),不是延迟重灌。
  if (pendingApprovals.length > 0 || chatStore.pendingWork !== null) {
    watchdogActiveExtends++
    if (watchdogActiveExtends <= MAX_WATCHDOG_ACTIVE_EXTENDS) {
      armWatchdog()
      return
    }
  }
  watchdogAttempts++
  reloadLatest()
}

// ---------------------------------------------------------------------------
// M6（devtool-upgrade 阶段 7）：消息级回退——E3 rewind/redo 的首个前端入口。
// message_index = 后端 chat_log jsonl 行号（ChatMessage.rowIndex：历史批次
// 连续推导 + live 递增；客户端渲染的 error/system 不占行——后端落盘的
// system 行（排队回执/compact 注记）占行，已在行号锚推导计入，
// BUG-20261106-037）。回退是前缀截断
// （保留目标之前、其后全部移除——undo 栈可 redo）。前端回退按钮组统一走
// mode "before"（2026-10-20 横向扫描统一）：目标 = 本轮提问行
// （planRegenerate 结构回溯，对 steer 插话/system 行稳健——旧「撤销此问
// R-1 / 删除整轮 A-2」行界算术在含插话的轮上会把 cut 落进本轮、半删假成
// 功）。重新生成 = 回退后自动重发提问原文（utils/regenerate 守卫裁决：
// 插话/系统触发/含图/斜杠命令只回退不重发）；撤销此问/删除整轮 = 同一截
// 断的两个入口（提问行/回复行），不重发；首轮不再隐藏（before(0)=清空会
// 话，确认护栏在）。旧 turn 对齐模式（mode "turn"）后端保留（API 兼容 +
// 驱动脚本），前端不再使用。
// 仅主聊天模块可用——sessions.rewind_to_message 按会话归属路由项目 loop
// （L6++ G6），workflow_chat 等模块会话键不同。
// ---------------------------------------------------------------------------

const rewinding = ref(false)
// L4 分享 / 委派（2026-09-28）弹窗触发器：2026-11-19 拆分迁移进
// useComposerTools 单例（触发按钮挪到资源窗「会话工具」分节，弹窗渲染
// 仍在本组件——ShareModal/DelegateDialog 挂载点不动）。

/** 委派已发出（2026-11-04 委派 UX fire-and-forget）：弹窗发出即关，`done`
 *  在发送时触发（此时服务端尚未落盘）。延迟重同步让委派请求行（服务端
 *  client_spawn 收到即写 user 行）出现在会话里；子代理回复完成后由
 *  `subagent_reply` push 再次 resync（回复行自动追加），本函数不等回复。 */
function onDelegateDone(): void {
  window.setTimeout(() => {
    resyncFromLog()
  }, 600)
}

/** rewind/redo 后全量重同步：无条件以 chat_log 为真相源 replace 重建视图，
 *  并用响应 oldest_index 重建行号（与 watchdog 分支的区别：不依赖 streaming
 *  条件——回退发生在非 streaming 态）。返回 Promise：响应落地（replace 完
 *  成）或 10s 安全超时后 resolve——重新生成的重发链 await 它，保证本地回显
 *  不被 replace 冲掉；普通 rewind/redo 调用方忽略返回值照旧。 */
let pendingResync = false
function resyncFromLog(): Promise<void> {
  return new Promise((resolve) => {
    let done = false
    const finish = () => {
      if (done) return
      done = true
      clearTimeout(timer)
      resolve()
    }
    // 安全超时：响应丢失（断连/围栏丢弃）不挂死重发链——视图可能停留旧
    // 数据，发送链照常推进（watchdog 兜轮次恢复）。
    const timer = setTimeout(finish, 10_000)
    pendingResync = true
    const requestId = 'resync_' + Date.now()
    inFlightHistory.set(requestId, { kind: 'resync', onDone: finish })
    sendHistoryRequest(requestId, 100, null, {
      module: props.module,
      moduleData: activeModuleData(),
    })
  })
}

function rewindToastSummary(resp: any) {
  // 真实消息行数优先（removed_messages=后端过滤旧回退注记行后的口径）；
  // 老后端无此字段回落 raw removed_count（wire 兼容）。
  const parts: string[] = [
    `撤掉 ${resp?.removed_messages ?? resp?.removed_count ?? 0} 条消息`,
  ]
  if (resp?.file_restore === 'applied') {
    // 文件清单在嵌套 restored_files 下（rewind/redo 同构），不是顶层
    // written/deleted——顶层读取恒 undefined → toast 恒显示「写 0 / 删 0」
    // （BUG-20261031-253）。
    parts.push(
      `文件回滚：写 ${resp?.restored_files?.written?.length ?? 0} / 删 ${resp?.restored_files?.deleted?.length ?? 0}`,
    )
  } else if (resp?.file_restore_note) {
    parts.push(String(resp.file_restore_note))
  } else {
    parts.push('文件未动')
  }
  toast.success(`已回退：${parts.join('；')}`)
}

/** 重新生成/撤销此问/删除整轮的共享回退核（2026-10-20 横向扫描统一）：
 *  planRegenerate 轮首定位 → 非末轮确认 → mode:"before" 截断（本轮提问行
 *  起、其后全部移除、文件滚回提问前）→ 重同步。返回定位结果供调用方续作
 *  （重发/不重发）；null = 定位失败/用户取消/blocked（均已 toast）。
 *  rewinding 用 try/finally 复位——blocked 早退若跳过复位会把全部回退/重
 *  做按钮永久锁死（本文件上一版回归，P20 冲突触发即现形）。 */
async function rewindToTurnStart(msg: ChatMessage): Promise<RegenPlan | null> {
  if (rewinding.value || !isDefaultChat.value) return null
  const sid = effectiveSid.value
  if (!sid || msg.rowIndex === undefined) return null
  const plan = planRegenerate(chatStore.messages, msg.rowIndex, msg.role)
  if (!plan) {
    toast.warn('找不到本轮提问行，无法回退')
    return null
  }
  if (!confirmIfTurnsFollow(turnEndIndexOf(msg))) return null

  rewinding.value = true
  try {
    let resp = await request('sessions', 'rewind_to_message', {
      session_id: sid,
      message_index: plan.turnStart,
      mode: 'before',
      // B2 锚定（2026-11-11 slash 回声漂移机制解）：turnStart 由
      // 「历史批次推导 + live 递增」混合而来，被拦截不落盘的斜杠命令回声
      // 会把 live 计行抬高（虚高累积）→ 按裸 index 截断会错行。带上本行
      // 正文，后端按内容重定位真实行（零命中 fail-closed 拒绝，不盲截）。
      anchor_content: plan.content,
    })
    // P20 冲突拒绝 = 零副作用：不重发、不重同步。M4 对称补全
    // （2026-11-12）：后端波及面默认拒绝有两个清单——conflicts（checkpoint
    // 后被外部修改）与 other_session_paths（回退窗口内其他会话的改动）。
    // 确认卡文案 = 诚实化（BUG-20261124-001 复查）：旧「回退将覆盖以下改
    // 动」在撞号误报时代会列出与本次回退无关的文件；后端收窄后清单已是
    // 回退的真实波及面，文案按清单语义直说（每文件带下场注记），不再虚
    // 指「回退窗口」范围。
    // blocked ≠ 只有 conflict（复查 2026-11-12 收窄回归修复）：restore_failed
    // /commit_failed（rewind.rs 文件恢复/日志写回失败，同样零改动、可处理后
    // 重试）必须诚实报错终止，不能穿透 rewindToastSummary 假成功——旧代码
    // 宽条件 if(resp?.blocked) 全拦，窄化时必须保留非 conflict 臂。
    if (resp?.blocked) {
      if (resp?.reason !== 'conflict') {
        toast.error(`回退未执行：${resp?.note ?? '被后端拒绝，未做任何改动'}`)
        return null
      }
      const conflicts: { path?: string }[] = resp?.conflicts ?? []
      const others: string[] = resp?.other_session_paths ?? []
      const total = conflicts.length + others.length
      const lines = [
        ...conflicts.map((c) => `${c.path ?? '?'}（外部修改过，将被回退覆盖）`),
        ...others.map((p) => `${p}（其他会话的改动，将被回退覆盖）`),
      ].join('\n')
      if (
        !window.confirm(
          `本次回退将覆盖以下 ${total} 个文件：\n${lines}\n\n列表即回退的实际波及面；确认覆盖并回退？`,
        )
      )
        return null
      resp = await request('sessions', 'rewind_to_message', {
        session_id: sid,
        message_index: plan.turnStart,
        mode: 'before',
        force: true,
        // B2 锚与首个请求同带（BUG-20261124-024）：锚定位在冲突预检之前
        // （rewind.rs resolve_anchor_index 先行）——force 重试丢锚 = 按
        // 可能被斜杠回声抬高的裸 index 重定位，确认的是锚定行的波及面、
        // 截的却是漂移行（错窗回滚）；且丢掉零命中 fail-closed 防线
        // （确认窗口内会话被切换/截断时盲截）。force 只豁免 conflict
        // 预检，不豁免锚定位。
        anchor_content: plan.content,
      })
      // force 只强过 conflict 预检——restore/commit 类失败仍可 blocked。
      if (resp?.blocked) {
        toast.error(`强制回退仍被拒绝：${resp?.note ?? '未做任何改动'}`)
        return null
      }
    }
    rewindToastSummary(resp)
    // BUG-20261217-018：回退成功且后端报 redoable → 本会话亮「撤销回退」
    // （redo 后端能力完整、此前 UI 零消费；撤掉的对话此前无任何撤销回退面）。
    if (resp?.redoable) redoAvailable.value = true
    // 等重同步落地再续作：本地回显若抢在 replace 前入列，会被整视图替换
    // 冲掉（流式占位同理）。响应丢失由 resync 的 10s 安全超时放行。
    await resyncFromLog()
    // 会话一致性守卫：await 窗口内用户切走了会话（resync 响应被切换围栏
    // 丢弃时此处由 10s 安全超时放行），续作若照走，重新生成的重发链会把
    // 旧会话的提问原文发进新会话并触发真实执行——中止并告知。回退本身按
    // 显式 sid 已落在旧会话（正确），只裁掉续作。
    if (effectiveSid.value !== sid) {
      toast.warn('会话已切换，已中止回退后续操作')
      return null
    }
    return plan
  } catch (e: any) {
    toast.error(e?.message || String(e))
    return null
  } finally {
    rewinding.value = false
  }
}

/** 非末轮回退确认：本轮之后还有行 = 其后对话一并移除（回退是前缀截断，
 *  中间轮点击任何回退按钮都会带走后面所有轮——把既有语义显式化）。回退注
 *  记行不算「对话」——回退后尾部的 system 注记行不得触发假确认。 */
function confirmIfTurnsFollow(turnEnd: number): boolean {
  const hasLater = chatStore.messages.some(
    (m) => (m.rowIndex ?? -1) > turnEnd && !isRewindNote(m),
  )
  return !hasLater || window.confirm('该轮之后还有对话，将一并移除（文件改动回滚）。继续？')
}

/** 本轮最后一行的行号（「其后还有对话」的判定锚）：assistant 行即回复本
 *  行；user 行向后找第一条 assistant（steer 插话行也计入本轮）。 */
function turnEndIndexOf(msg: ChatMessage): number {
  if (msg.role === 'assistant') return msg.rowIndex!
  const reply = chatStore.messages.find(
    (m) => m.rowIndex !== undefined && m.rowIndex > msg.rowIndex! && m.role === 'assistant',
  )
  return reply?.rowIndex ?? msg.rowIndex!
}

/** 重新生成：回退到提问前 + 自动重发提问原文（守卫命中只回退，原文回填
 *  输入框手动发——sendValidated 复用输入框发送续体：回显/锚定/busy/
 *  watchdog 全内置）。 */
async function doRegenerate(msg: ChatMessage) {
  const plan = await rewindToTurnStart(msg)
  if (!plan) return
  if (plan.noResendReason) {
    chatStore.input = plan.content
    toast.warn(`已回退到提问：${plan.noResendReason}，已回填输入框，请手动发送`)
  } else {
    sendValidated(plan.content, [])
  }
}

/** 撤销此问/删除整轮共享：回退并删除本轮（提问行起、其后全部移除），不
 *  重发。两按钮是同一截断的提问行/回复行入口；轮内 user 行（含插话）随
 *  轮原子移除。 */
async function doDeleteTurn(msg: ChatMessage) {
  await rewindToTurnStart(msg)
}

// ---------------------------------------------------------------------------
// BUG-20261217-018：sessions.redo 前端接线——后端 E3 redo 能力完整（per-session
// undo 栈 cap8 LIFO + 冲突预检/force 语义，R6303 实机驱动 11/11），UI 零消费点
// （无按钮/无斜杠/无面板项）：用户回退（撤销此问/删除整轮/重新生成）后无法
// 撤销回退，且 rewindActions 的首轮守卫移除正当性注释（「before(0)=清空会话
// 合法且有确认/重做兜底」）引用的兜底实际不存在。接线形态：回退成功
// （receipt redoable=true）后当前会话亮「撤销回退」条；redo 栈无深度查询
// 面——条按会话粘滞（切会话即收），空栈点击由后端诚实报错 toast 承接。
// 冲突臂对齐 rewindToTurnStart 同款确认 + force 重试（drifted_paths 清单）。
// ---------------------------------------------------------------------------
const redoAvailable = ref(false)
watch(effectiveSid, () => {
  redoAvailable.value = false
})

function redoToastSummary(resp: any) {
  // 真实消息行数优先（restored_messages=过滤旧注记行）；老后端回落 raw。
  const parts: string[] = [
    `恢复 ${resp?.restored_messages ?? resp?.restored_count ?? 0} 条消息`,
  ]
  if (resp?.file_restore === 'applied') {
    parts.push(
      `文件前向：写 ${resp?.restored_files?.written?.length ?? 0} / 删 ${resp?.restored_files?.deleted?.length ?? 0}`,
    )
  } else if (resp?.file_restore_note) {
    parts.push(String(resp.file_restore_note))
  } else {
    parts.push('文件未动')
  }
  toast.success(`重做成功：${parts.join('；')}`)
}

async function doRedoRewind() {
  if (rewinding.value || !isDefaultChat.value) return
  const sid = effectiveSid.value
  if (!sid) return
  rewinding.value = true
  try {
    let resp = await request('sessions', 'redo', { session_id: sid })
    if (resp?.blocked) {
      if (resp?.reason !== 'conflict') {
        toast.error(`重做未执行：${resp?.note ?? '被后端拒绝，未做任何改动'}`)
        return
      }
      const drifted: string[] = resp?.drifted_paths ?? []
      const lines = drifted.map((p) => `${p}（外部修改过，将被重做覆盖）`).join('\n')
      if (
        !window.confirm(
          `本次重做将覆盖以下 ${drifted.length} 个文件：\n${lines}\n\n列表即重做的实际波及面；确认覆盖并重做？`,
        )
      )
        return
      resp = await request('sessions', 'redo', { session_id: sid, force: true })
      // force 只强过 conflict 预检——restore/commit 类失败仍可 blocked。
      if (resp?.blocked) {
        toast.error(`强制重做仍被拒绝：${resp?.note ?? '未做任何改动'}`)
        return
      }
    }
    redoToastSummary(resp)
    redoAvailable.value = false
    await resyncFromLog()
  } catch (e: any) {
    // 空栈 = 后端诚实报错（「没有可重做的回退」）——粘滞条的预期失败路径。
    toast.error(e?.message || String(e))
  } finally {
    rewinding.value = false
  }
}

/** 消息气泡的回退动作组（行号不可用=诚实不给入口）。四按钮统一走
 *  rewindToTurnStart（mode:"before" + 轮首定位）：重新生成附自动重发；撤
 *  销此问/删除整轮 = 同一截断（提问行/回复行两个入口）不重发；非末轮点
 *  击任一按钮先确认（其后对话一并移除）。首轮不再隐藏——旧 R>0/A>1 守卫
 *  是为行界算术防负数设的，before(0)=清空会话合法且有确认/重做兜底。 */
function rewindActions(msg: ChatMessage) {
  if (!isDefaultChat.value) return []
  if (msg.role !== 'user' && msg.role !== 'assistant') return []
  if (msg.rowIndex === undefined) return []
  // 图标走 MENU_ICON 16px 槽（单一真相源 utils/sessionMenu.ts）——项内不再
  // 内嵌 glyph 前缀（↻/⏪/⑂ 各自渲染宽度不一，文字起点对不齐，2026-12-20）。
  const acts: { icon: string; label: string; title: string; run: () => void }[] = []
  if (msg.role === 'user') {
    acts.push({
      icon: MENU_ICON.regenerate,
      label: '重新生成',
      title: '回退到提问前并重新回答（其后对话一并移除，文件回滚）',
      run: () => doRegenerate(msg),
    })
    acts.push({
      icon: MENU_ICON.rewind,
      label: '撤销此问',
      title: '删除本轮提问与回复（文件改动尽力回滚；其后对话一并移除）',
      run: () => doDeleteTurn(msg),
    })
  } else {
    acts.push({
      icon: MENU_ICON.regenerate,
      label: '重新生成',
      title: '撤掉这条回复并重新回答（其后对话一并移除，文件回滚）',
      run: () => doRegenerate(msg),
    })
    acts.push({
      icon: MENU_ICON.rewind,
      label: '删除整轮',
      title: '删除本轮提问与回复（文件改动尽力回滚；其后对话一并移除）',
      run: () => doDeleteTurn(msg),
    })
  }
  return acts
}

// ---------------------------------------------------------------------------
// 2026-11-12 会话分叉入口（PLAN 234 批次 5）：message-time 的回退按钮组收编
// 为「⋯」三点菜单——rewind 两项原样入列（语义/非末轮确认护栏零变化），
// assistant 行追加「从此分叉」直达 fork（不开弹窗，分叉入口只在回复
// 消息上）。菜单项图标走 MENU_ICON 16px 槽（2026-12-20，去 glyph 前缀）。
// 与全局右键菜单互斥单开：本菜单打开先关右键菜单；右键方向由
// registerCloser 登记（useContextMenu 事件开头统一回调）。
// ---------------------------------------------------------------------------

const { close: closeContextMenu, registerCloser, registerContextMenuItems } = useContextMenu()

/** 当前展开「⋯」菜单的消息行号（null=全关；单值天然互斥单开）。 */
const msgMenuFor = ref<number | null>(null)
/** 菜单打开时的视口坐标（钉死不跟随滚动——点外即关，跟随无意义）。 */
const msgMenuPos = ref({ x: 0, y: 0 })
/** 分叉请求在途（菜单项置灰防双击双 fork）。 */
const forkingFrom = ref(false)

function closeMsgMenu() {
  msgMenuFor.value = null
}

function toggleMsgMenu(msg: ChatMessage, e: MouseEvent) {
  if (msgMenuFor.value === msg.rowIndex) {
    closeMsgMenu()
    return
  }
  // 互斥单开：本菜单开 → 先关全局右键菜单。
  closeContextMenu()
  msgMenuFor.value = msg.rowIndex ?? null
  // 贴边收口（小菜单按估宽收——渲染后实测修正的成本高于收益）。
  msgMenuPos.value = {
    x: Math.min(e.clientX, window.innerWidth - 190),
    y: Math.min(e.clientY, window.innerHeight - 150),
  }
}

/** 「⋯」菜单项：rewind 组沿用 rewindActions（含 isDefaultChat/行号守卫，
 *  非默认聊天模块触发钮整个不渲染）+ assistant 行追加「从此分叉」。 */
function msgMenuActions(msg: ChatMessage) {
  const acts: { icon: string; label: string; title: string; disabled?: boolean; run: () => void }[] =
    rewindActions(msg)
  if (msg.role === 'assistant') {
    acts.push({
      icon: MENU_ICON.fork,
      label: '从此分叉',
      title: '以这条回复为界复制出新会话（会话资产/记忆随分叉复制）',
      disabled: forkingFrom.value,
      run: () => void doForkFrom(msg),
    })
  }
  return acts
}

function runMsgMenuAction(a: { run: () => void }) {
  closeMsgMenu()
  a.run()
}

/** 直达 fork：传 jsonl 绝对行号 + B2 内容锚（BUG-2 修复，2026-11-23——
 *  换算在后端 message_index_to_turn；旧形态前端在「已加载窗口」内自数
 *  user 轮得窗口相对值传 at_turn，70 轮会话被切到第 6 轮的实录根因，
 *  forkTurnIndexOf 已随之删除）。走 HTTP /api/chat/sessions/{id}/fork
 *  （WSAPI sessions 模块无 fork 命令，ForkSessionModal 同款通道）。后端
 *  按会话资产区语义整体复制 home。 */
async function doForkFrom(msg: ChatMessage) {
  if (forkingFrom.value) return
  const sid = effectiveSid.value
  if (!sid) return
  if (msg.rowIndex === undefined) {
    toast.warn('找不到本轮提问行，无法分叉')
    return
  }
  closeMsgMenu()
  forkingFrom.value = true
  try {
    const resp = await chatApi.fork(sid, {
      message_index: msg.rowIndex,
      anchor_content: msg.content,
    })
    toast.success(`已分叉出新会话（保留 ${resp.kept_messages ?? 0} 条消息）`)
    await sessionStore.fetchList(true)
    sessionStore.switchTo(resp.session_id)
  } catch (e: any) {
    toast.error(e?.message || String(e))
  } finally {
    forkingFrom.value = false
  }
}

/** Esc 关菜单（capture 抢在输入框 Esc 语义前；菜单关闭时不拦）。 */
function onMsgMenuKeydown(e: KeyboardEvent) {
  if (e.key === 'Escape' && msgMenuFor.value !== null) {
    closeMsgMenu()
    e.stopPropagation()
  }
}

/** onMounted 装的清理闭包（互斥登记注销 + Esc listener 摘除）；onUnmounted 消费。 */
let onMsgMenuCleanup: (() => void) | null = null

// ---------------------------------------------------------------------------
// 右键菜单贡献项（2026-11-13）：文件链接（markdown linkify 产出的
// a.file-link）右键追加「复制路径 / 打开所在目录」两项（菜单底部）。
// 打开走 fs.reveal——reveal 语义：目录链接直接打开该目录，文件链接打开
// 所在目录并选中该文件（explorer /select），与左键 fs.open 的「能用就开」
// 分工（右键诉求是找文件/移动走，不执行）。相对路径按 effectiveSid 会话
// 根解析（项目会话落项目目录）——贡献函数活在组件侧正是为了拿到会话上下
// 文；只对本面板消息区内的链接出项，多面板共存（主聊天 + workflow 嵌入）
// 互不串。
// ---------------------------------------------------------------------------

/** 贡献函数：命中本面板消息区内的 a.file-link 才出项；否则空数组。 */
function fileLinkMenuItems(t: EventTarget | null) {
  const el = t instanceof HTMLElement ? t : null
  const a = el?.closest('a.file-link') as HTMLAnchorElement | null
  if (!a?.dataset.path) return []
  if (!chatMessages.value || !chatMessages.value.contains(a)) return []
  const path = a.dataset.path
  return [
    {
      label: '复制路径',
      title: '复制解析后的绝对路径（相对/跨根链接按会话根与项目目录解析）',
      run: () => void copyLinkPath(path),
    },
    {
      label: '打开所在目录',
      title: '在文件管理器中打开所在目录（文件同时选中，便于移动）',
      run: () => void revealLinkDir(path),
    },
  ]
}

// 剪贴板写入（2026-11-14 B4 根修）：navigator.clipboard 仅 secure context
// （HTTPS/localhost）——LAN HTTP 部署恒 undefined 或 NotAllowedError，
// 此前复制路径在该形态下必败。隐藏 textarea + execCommand('copy') 回退
// 是无 HTTPS 依赖的通路（execCommand 虽标记废弃，剪贴板场景浏览器仍
// 全量保留）。
async function writeClipboard(text: string): Promise<boolean> {
  if (navigator.clipboard?.writeText) {
    try {
      await navigator.clipboard.writeText(text)
      return true
    } catch {
      // secure context 但权限被拒（iframe/用户设置等）→ 落 execCommand 回退
    }
  }
  try {
    const ta = document.createElement('textarea')
    ta.value = text
    ta.setAttribute('readonly', '')
    ta.style.position = 'fixed'
    ta.style.opacity = '0'
    document.body.appendChild(ta)
    ta.select()
    const ok = document.execCommand('copy')
    document.body.removeChild(ta)
    return ok
  } catch {
    return false
  }
}

// 复制路径（2026-11-14 B3 根修）：先 fs.resolve 解析成绝对路径（与
// 打开/定位同一解析阶梯——相对/跨根/越界判定同源），再复制。此前直接
// 复制 data-path 原文（相对串），粘进资源管理器打不开。exists=false =
// 祖先回退产物（文件未找到），warn 注记不冒充成功。
async function copyLinkPath(path: string) {
  try {
    const res = await request('fs', 'resolve', {
      path,
      session_id: effectiveSid.value || undefined,
    })
    const abs: string = res?.path ?? path
    if (await writeClipboard(abs)) {
      if (res?.exists === false) {
        toast.warn(`文件未找到，已复制其所在目录路径：${abs}`)
      } else {
        toast.success(`已复制路径：${abs}`)
      }
    } else {
      toast.error('复制失败：剪贴板不可用')
    }
  } catch (e: any) {
    toast.error(`复制失败：${e?.message ?? e}`)
  }
}

async function revealLinkDir(path: string) {
  try {
    const res = await request('fs', 'reveal', {
      path,
      session_id: effectiveSid.value || undefined,
    })
    if (res?.exists === false) {
      toast.warn(`文件未找到，已打开其所在目录：${res?.path ?? path}`)
    } else if (res?.kind === 'dir') {
      toast.success('已在文件管理器中打开目录')
    } else {
      toast.success('已打开所在目录并选中文件')
    }
  } catch (e: any) {
    toast.error(`打开失败：${e?.message ?? e}`)
  }
}

// M6：命令面板「插入不发送」——草稿追加进输入框并聚焦（消费后清空）。
watch(
  () => chatStore.commandDraft,
  (d) => {
    if (!d) return
    chatStore.input = chatStore.input ? chatStore.input.replace(/\s*$/, '') + ' ' + d : d
    chatStore.commandDraft = ''
    nextTick(() => chatInput.value?.focus())
  },
)

// HD（2026-09-17）：历史请求在飞登记——request_id 路由围栏（对齐
// useWSAPI 的 reqId 关联范式）。此前 handleHistoryResponse 从不比对
// request_id：会话切换 reset() 清掉 historyLoading 守卫后，两个在飞
// 请求的响应先后到达各前插一次 → 消息成对重复（U,NB,U,NB）；迟到的
// hist_ 响应还会冒领 pendingResync / pendingWatchdogReload 标志，拿错误
// 请求的 payload 整段替换。围栏语义：响应按 request_id 匹配在飞登记，
// 不匹配（迟到/并行/他请求）直接丢弃；会话切换时整表作废。
const inFlightHistory = new Map<
  string,
  { kind: 'page' | 'resync' | 'watchdog'; paginated?: boolean; onDone?: () => void }
>()

function handleHistoryResponse(data: any) {
  // 围栏第一道：request_id 必须匹配一个在飞请求，否则丢弃（不前插、
  // 不清 historyLoading、不冒领任何标志）。
  const inflight = data?.request_id ? inFlightHistory.get(data.request_id) : undefined
  if (!inflight) {
    return
  }
  inFlightHistory.delete(data.request_id)
  // 围栏第二道：会话归属——响应携带 session_id 且与本面板会话不符（快速
  // 切换会话时旧会话响应迟到 / 嵌入面板异会话响应）→ 丢弃，防串台。
  if (data?.session_id && effectiveSid.value && data.session_id !== effectiveSid.value) {
    return
  }

  // W4（2026-10-14 审计）：只有常规翻页/首拉响应清 historyLoading——
  // watchdog/resync 响应若也清，翻页在飞窗口内到达的 W/R 响应会把闸提前
  // 抬起，滚动处理器随即再发同 oldestIndex 的第二页，两响应各过各的栅栏
  // → 同批行前置两遍（重复消息）。page 响应由自己清；page 请求蒸发的
  // 残局由 loadHistory 的 10s 安全超时兜底。
  if (inflight.kind === 'page') {
    chatStore.historyLoading = false
  }
  if (!data) return

  // P2（2026-09-11）：历史到手 = 未读已见 → 清零未送达徽标（本地立即置 0 +
  // 后端 sidecar 计数清除；无未读时本地短路零开销）。放在所有早退分支之前，
  // resync/watchdog 路径同样视为已读。
  if (effectiveSid.value) sessionStore.markDelivered(effectiveSid.value)
  // P4：本响应已通过会话归属围栏 → 视图归属当前会话，钉住（见
  // loadedHistorySid 声明）。resync/watchdog 分支的 replace 与翻页 prepend
  // 同样是完整视图语义，统一在此设置。
  loadedHistorySid = effectiveSid.value ?? null
  loadingHistorySid = null

  // M6：rewind/redo 后的重同步（无条件 replace + oldest_index 重建行号）。
  // kind 门控（BUG-20261127-019）：旗标只认 resync 登记的响应。服务端
  // WSAPI 每消息 tokio::spawn 并发派发（websocket_handler.rs），响应顺序
  // 不保证与请求一致；翻页响应若在旗标置位后才到达（rewind 的 jsonl 重写
  // 与翻页读同会话锁争用即可乱序），无门控时会冒领旗标走本分支——拿最旧
  // 翻页窗口整表 replace 视图（读位丢失+窗口闪跳），真 resync 响应反落
  // 合并路径。门控后跨 kind 响应按自身 kind 走翻页/合并路径，旗标留给
  // 真响应；双 resync 并发（BUG-20261127-011）同为 resync kind，孤儿
  // 兑现语义不变。
  if (pendingResync && inflight.kind === 'resync') {
    pendingResync = false
    // 视口锚保位（2026-11-09 滚动批）：重灌不再无条件贴底——用户正读着
    // 上文被拽到底已多次被点名；锚滑出（列表变短等）回落条件贴底。
    const viewportAnchor = captureViewportAnchor()
    // 缺陷 D 修复（2026-11-23 插队时间线消失家族审计）：busy 中 resync
    // （fire-and-forget 委派的 subagent_reply 落在下一轮中途 / busy 中发
    // 委派的 600ms 重同步）以前无守卫地整表 replace + setBusy(false)——
    // 活 turn 时间线被清空（瞬间消失）且 busy 指示被杀，本路径又零恢复
    // （无环回放无 work_current）。busy 态改走 keepLiveState：行照常换
    // （subagent 回复行要进视图），活时间线/live 思考/交付物原样保留
    // （同步原子替换，无闪烁无丢失），busy 与 watchdog 语义不动（turn
    // 还在跑）。空闲态（rewind 典型）行为不变。
    const wasStreaming = streaming.value
    const rawMsgs: any[] = data.messages || []
    const oldest = typeof data.oldest_index === 'number' ? data.oldest_index : null
    chatStore.replaceMessages(
      rawMsgs.map((m: any, j: number) => ({
        role: m.role,
        content: m.content,
        timestamp: m.timestamp || new Date().toISOString(),
        model: m.model,
        sourceNode: m.source_node,
        imageCount: Array.isArray(m.images) ? m.images.length : undefined,
        deliverables: Array.isArray(m.deliverables) ? m.deliverables : undefined,
        work: m.work ?? undefined,
        // 压缩注记徽标（2026-11-09）：历史行 note_kind 透传（compaction_start
        // 不落盘，历史里只有静态注记）。
        noteKind: m.note_kind,
        // 系统通知标记（2026-11-16）：历史行 system_notice / cron_job_id
        // 透传——role=user 的系统注入行渲染通知条而非用户气泡。
        systemNotice: m.system_notice,
        cronJobId: m.cron_job_id,
        rowIndex: oldest !== null ? oldest + j : undefined,
      })),
      { keepLiveState: wasStreaming },
    )
    // BUG-20261120-006 同根第二面：resync 同为 replace 语义——分页游标
    // （oldestIndex/hasMoreHistory）按本响应重同步，否则回退/redo/委派后
    // 滚到顶翻页用陈旧 before_index 前插已在视图内的行（整批重复）。
    // historyLoaded 守卫同 watchdog 分支（false 时重连全量重拉须走
    // mergeHistoryTail，游标非空会把重拉钉成 paginated 无条件前插）。
    if (chatStore.historyLoaded) {
      chatStore.oldestIndex = oldest
      chatStore.hasMoreHistory = data.has_more || false
    }
    // busy 中（wasStreaming=true）不杀 busy 不清 watchdog——turn 还在跑，
    // busy 语义/恢复检查原样保留；迟到回复照常经 assistant 帧收尾。
    if (!wasStreaming) {
      chatStore.setBusy(effectiveSid.value, false)
      clearWatchdog()
    }
    nextTick(() => {
      if (!restoreViewportAnchor(viewportAnchor)) scrollToBottomIfNear()
    })
    // 重新生成的重发链在等这个响应（视图 replace 完成 = 可安全回显重发）。
    inflight.onDone?.()
    return
  }

  // Watchdog-driven resync: if a genuinely new assistant message is in
  // session_log, the lost response landed — replace from source of truth and
  // un-stick. Otherwise keep the current view and re-check (never drop the
  // just-sent user message).
  // kind 门控（BUG-20261127-019，同 pendingResync）：翻页响应在旗标置位后
  // 到达不得冒领——否则翻页旧窗走 landed 判定，窗口内恰有同文 user 行及其
  // 旧回复（重发场景）时 landed+anchor 双真 → mid-turn replaceMessages +
  // setBusy(false) + clearWatchdog：活 turn 视图被旧窗打乱、busy 指示被杀、
  // 恢复检查被取消。门控后翻页响应照常前插，旗标留给真 watchdog 响应。
  if (pendingWatchdogReload && inflight.kind === 'watchdog') {
    pendingWatchdogReload = false
    const rawMsgs: any[] = data.messages || []
    // 「回复已落」语义化判定:磁盘历史尾部向前,遇到本轮发送文本的 user
    // 行之前是否出现 assistant 行(行序即落盘序)。原判定
    // latestAssistantCount > assistantCountAtSend 拿磁盘 50 条窗口的
    // assistant 计数与发送时视图(~20 条)比较——窗口错位,磁盘计数天然
    // 偏大,轮次还在跑(审批挂起/长工具)也被判已落 → 误重灌(真机
    // 2026-09-21:审批挂起 45s 触发,n=22→50,工具卡/占位全冲)。
    // 同文重发:只看最后一条同文 user 之后——更早的同文行不影响。
    let landed = false
    let anchorSeen = false
    for (let i = rawMsgs.length - 1; i >= 0; i--) {
      const m = rawMsgs[i]
      if (m.role === 'assistant') { landed = true; continue }
      if (m.role === 'user') {
        if ((m.content || '') === watchdogSentContent) { anchorSeen = true; break }
        continue // 更早 user 行(同文重发等),继续向前
      }
    }
    // 缺陷 A 修复（2026-11-23 插队时间线消失家族审计）第三道：锚行必须在
    // 场才判「已落」。锚缺失（插队/排队注入原文永不落盘——claim 只物化
    // `[steer]` 行；或 50 条窗口截断）时扫到的 assistant 只能属于旧轮
    // ——不可判定按未落续查，绝不拿旧 assistant 冒充本轮回复误重灌
    // （真机 2026-09-21 审批挂起 45s 误重灌同族根因）。
    if (landed && !anchorSeen) landed = false
    if (streaming.value && landed) {
      // 视口锚保位（2026-11-09 滚动批）：重灌不再无条件贴底。
      const viewportAnchor = captureViewportAnchor()
      // BUG-20261120-006：重灌批是磁盘真相信——与 resync/prependHistory
      // 同构，响应恒带 oldest_index（raw 行号坐标，分页契约），照
      // oldest + j 推导行号。旧行为整批 fresh 无行号 → nextRowIndex 归
      // null → 全视图回退/重生成/删除入口静默消失、fork 点击报「找不到
      // 本轮提问行」，直至切会话才自愈；新 live 行也不再编号。
      const oldest = typeof data.oldest_index === 'number' ? data.oldest_index : null
      chatStore.replaceMessages(
        rawMsgs.map((m: any, j: number) => ({
          role: m.role,
          content: m.content,
          timestamp: m.timestamp || new Date().toISOString(),
          model: m.model,
          sourceNode: m.source_node,
          imageCount: Array.isArray(m.images) ? m.images.length : undefined,
          deliverables: Array.isArray(m.deliverables) ? m.deliverables : undefined,
          work: m.work ?? undefined,
          // 压缩注记徽标（2026-11-09）：历史行 note_kind 透传。
          noteKind: m.note_kind,
          // 系统通知标记（2026-11-16）：同上，watchdog 重灌同款透传。
          systemNotice: m.system_notice,
          cronJobId: m.cron_job_id,
          rowIndex: oldest !== null ? oldest + j : undefined,
        })),
      )
      // BUG-20261120-006 同根第二面：replace 分支早退不同步分页游标
      // （oldestIndex/hasMoreHistory 停留在首拉旧值）→ 之后滚到顶触发的
      // 翻页用陈旧 before_index 取「已在视图内」的行 → prependHistory 无
      // 条件前插 = 整批重复（重复渲染 ①②③ 同族）。historyLoaded 守卫：
      // false 时（justCreated 跳拉/历史失败角）保持 null——重连的全量重拉
      // 须走 mergeHistoryTail 去重，此处若同步游标会把那次重拉钉成
      // paginated 无条件前插（W1 语义），反而制造重复。
      if (chatStore.historyLoaded) {
        chatStore.oldestIndex = oldest
        chatStore.hasMoreHistory = data.has_more || false
      }
      chatStore.setBusy(effectiveSid.value, false)
      clearWatchdog()
      // 重灌只有文本行——从环回放挂回最后一轮工具卡(与 F5/切回的
      // primeSeqBaseline 同语义;重灌丢卡 = P1 修复的同族问题)。
      // 缺陷 ⑤（2026-11-23）：回放失败不再静默吞——丢卡不可见，用户无从
      // 知道少了什么；warn 留观测痕。
      void replayToolsFromRing().catch((e: unknown) => {
        console.warn('[watchdog] 环回放失败——最后一轮工具卡可能缺失', e)
      })
      // 缺陷 A 修复（2026-11-23）第四道（修复方向④）：补 work_current
      // 拉取——若本轮实际还在跑（landed 误判残差，锚扫描/重锚双保险后
      // 应极罕见），后端活累加器快照接管回填过程视图；turn 真收尾时后端
      // 槽已清，null 盲区反向闸让本次拉取自然 no-op。
      // epoch 闸（2027-01-01 六轮复查）：本调用点在 setBusy(false) 之后，
      // streaming/pendingTurn 双 false——既有 flag 闸恒拦，此回填自诞生
      // 从未生效（请求发出、响应恒弃）。改走 epoch 闸：捕获时刻起无任何
      // stop（新发送接管/切换）才采纳；半开吞帧场景（回复落盘但 work/
      // deliverables 帧丢失）由此真正拿到过程视图回填。
      void refreshWorkCurrent(effectiveSid.value, { epoch: pendingTurnEpoch })
      nextTick(() => {
        if (!restoreViewportAnchor(viewportAnchor)) scrollToBottomIfNear()
      })
    } else if (streaming.value && watchdogAttempts < MAX_WATCHDOG_ATTEMPTS) {
      // Response not landed yet (maybe still running) — re-check later.
      armWatchdog()
    } else {
      // 放弃臂——缺陷 C 修复（2026-11-23 插队时间线消失家族审计）改写
      // W5 原语义：attempts 烧穿 = 「磁盘迟迟未见回复」，**不能证明 turn
      // 已死**——纯 LLM 长调用窗 pendingWork=null → 续期臂失明 → attempts
      // 烧穿是常态路径（>3 分钟静默即触发）。旧 dropSessionState 杀 busy
      // 把活 turn 打成假空闲（停止按钮消失，用户继续发消息/改文件而
      // agent 还在跑）——假空闲比假忙碌危险：假忙碌有停止按钮可逃。
      // 改法：只停 watchdog（不再自动恢复检查），busy 与 B2 在飞登记
      // 原样保留（真 turn 迟到的回复帧照常经 receive 收尾；真死 turn
      // 用户手动停止/estop——停止按钮仍在；B2 占位轮询有硬上限自清），
      // 补一次 work_current（活 turn 过程视图回填；死 turn 后端槽空，
      // null 盲区反向闸自然 no-op）+ 诚实 toast 告知降级。busyBySid 残留
      // true 条目由下一轮发送/回复生命周期覆盖（有界），不采纳 W3 的
      // 「false 形态慢泄漏」清账理由——那是杀 busy 旧方案的配套。
      clearWatchdog()
      void refreshWorkCurrent(effectiveSid.value)
      toast.warn('长时间未见回复，已停止自动恢复检查；若已卡死请手动停止')
    }
    return
  }

  const historyMessages = data.messages || []

  // A1/②（2026-09-22 聊天切会话竞态 → 2026-11-16 用户消息重复渲染修复升级）：
  // prepend 前清洗「实时帧先到的尾巴」。清洗规则（顺序敏感）：
  // ① ② 尾段对齐合并先行：两列表从尾同步向头逐行比对（role+content），
  //    连续一致段 = 同一批 jsonl 行的两份渲染（乐观回显/live 帧 vs 快照）
  //    ——整段由批次副本替换，批次只插入视图没有的更旧前缀。旧 A2 只比
  //    一行，历史批量 ≥2 行与视图尾巴重复时必然漏（路径 β：historyLoaded
  //    =false 会话重连全量重拉无 reset → 已渲染行整段重复）。
  // ② A1 seq 剔除后置兜底：历史已含回复 ⟹ 快照读取晚于其落盘 ⟹ last_seq
  //    ≥ 其环 seq——扫残余（合并后批次副本不带 seq，A1 只作用于未被认领
  //    的 live 行，不重复不丢失）。**必须在合并之后跑**：先 A1 会把视图里
  //    的 assistant 重复行先删掉，行走对齐在中间断档提前停止 → 认领段
  //    缩短 → 夹在中间的 user 乐观行残留重复。
  // W1 修正（2026-09-22 审计修复）：翻页请求（在飞登记 paginated 钉子）
  // 跳过两规则——翻页批次严格更旧、与尾部实时帧零交集，清洗既无必要也有害
  // （宁可不删不错删）。
  const newMessages: ChatMessage[] = historyMessages.map((m: any) => ({
    role: m.role,
    content: m.content,
    timestamp: m.timestamp || new Date().toISOString(),
    model: m.model,
    sourceNode: m.source_node,
    imageCount: Array.isArray(m.images) ? m.images.length : undefined,
    deliverables: Array.isArray(m.deliverables) ? m.deliverables : undefined,
    // Work 时间线（2026-10-30）：已完成任务的过程折叠块数据源——历史行
    // `"work"` 键整行透传（后端整行透传链已验证，前端零转换）。
    work: m.work ?? undefined,
    // 压缩注记徽标（2026-11-09）：历史行 note_kind 透传（jsonl 整行
    // 透传链同一渲染分支——切走再切回看到的是同一枚折叠徽标，不蹦蓝底长文）。
    noteKind: m.note_kind,
    // 系统通知标记（2026-11-16）：历史行 system_notice / cron_job_id
    // 透传（同一整行透传链）——系统注入行渲染通知条而非用户气泡。
    systemNotice: m.system_notice,
    cronJobId: m.cron_job_id,
  }))
  // 后端随历史采样环 latest_seq（环空省略）：非翻页分支用于清掉被环丢弃的
  // assistant 残行 + primeSeqBaseline 游标兜底（2026-11-25 观看端闪屏修复）。
  const lastSeq = typeof data.last_seq === 'number' ? data.last_seq : 0
  // W6（审计收尾）：若 A1 剔除了带 work/deliverables 的实时 assistant 帧，
  // 历史重渲染可能缺过程卡，且 live 帧已把 lastChatSeq 推到 >0 使
  // primeSeqBaseline 早退——记录该事实，下面放开一次环回放补卡（游标不归零）。
  let droppedAssistantHadWork = false
  if (!inflight.paginated) {
    if (historyMessages.length > 0) {
      chatStore.mergeHistoryTail(
        newMessages,
        typeof data.oldest_index === 'number' ? data.oldest_index : null,
      )
    }
    if (lastSeq > 0) {
      droppedAssistantHadWork = chatStore.messages.some(
        m =>
          m.role === 'assistant' &&
          m.seq !== undefined &&
          m.seq <= lastSeq &&
          (!!m.work || !!m.deliverables?.length),
      )
    }
    chatStore.dropAssistantBelowSeq(lastSeq)
  } else if (historyMessages.length > 0) {
    // M6：批次行号连续——oldest_index 传给 store 逐条编号（E3 rewind 定位）。
    chatStore.prependHistory(
      newMessages,
      typeof data.oldest_index === 'number' ? data.oldest_index : null,
    )
  }

  if (historyMessages.length > 0) {
    const container = chatMessages.value
    const oldScrollHeight = container ? container.scrollHeight : 0

    nextTick(() => {
      if (container) {
        const newScrollHeight = container.scrollHeight
        container.scrollTop = newScrollHeight - oldScrollHeight
      }
    })
  }

  chatStore.hasMoreHistory = data.has_more || false
  chatStore.oldestIndex = data.oldest_index
  chatStore.historyLoaded = true
  // BUG 2026-09-21 ③：本会话历史成功落地——清失败态与自动重试账目。
  historyLoadFailed.value = false
  historyRetryCount = 0
  clearHistoryRetryTimer()
  // L2：历史落地后对齐补拉基线（只取游标，不渲染；详见 primeSeqBaseline）。
  // last_seq 随行传入作游标兜底（2026-11-25 观看端闪屏修复：环窗口滑出时
  // 环回放锚不上游标，滞留 0 = 占位轮询恒 gap → reset+loadHistory 白屏循环）。
  // W6：若 A1 删掉了带过程卡的 live assistant 帧，放开一次环回放补挂。
  primeSeqBaseline(lastSeq, droppedAssistantHadWork)
  // 切页恢复：历史落地后检测「尾部悬空 user 行」→ 处理中占位 + 轮询
  // （assistant 行落盘后下一轮重拉自动补上并停轮）。
  detectPendingTurn()

  if (chatStore.oldestIndex === 0 || !data.has_more) {
    chatStore.hasMoreHistory = false
    // BUG-20261127-010：翻页触底不拽人——翻页批次抵达历史起点（oldest_index
    // = 0 / has_more=false）时，上方 scrollTop 补偿已把视口锚定在刚前插的
    // 最旧内容上；此前的无条件贴底会把用户从「刚翻到的最旧消息」拽回最新
    // 回复（scrollToBottom=jumpToBottom 还会强制重臂 follow、清未读）。与
    // 2026-11-09 滚动批「用户正读着上文被拽到底已多次被点名」同族——该批
    // 把 resync/watchdog 两处无条件贴底改成了锚恢复+条件贴底，此处是漏网的
    // 第三处（翻页响应同样流经本尾部块）。初拉/重连全量（paginated=false）
    // 保持贴底——会话打开/恢复的意图明确，行为不变。
    if (!inflight.paginated) nextTick(() => scrollToBottom())
  }

  // BUG-20261127-011：孤儿 resync 响应的 onDone 兑现——双 resync 并发时
  // （subagent_reply 与 rewind 的重同步重叠等），pendingResync 旗标被首个
  // 响应消费后，第二个 resync 响应落进上面的合并路径（此时视图已被首个
  // 响应 replace，合并是全认领重建，视图终态与 resync 分支同构）。onDone
  // 此前只在 resync 分支兑现 → 第二个请求的 await 方（rewindToTurnStart
  // 的重发链等）只能干等 10s 安全超时。响应既已落地且视图终态正确，在此
  // 即时兑现（page/watchdog 登记不带 onDone，本调用对它们是 no-op）。
  inflight.onDone?.()
}

// P4（2026-09-21）：全量历史的「已载会话 / 在飞目标会话」钉子——
// loadedHistorySid：视图当前完整载入的会话（handleHistoryResponse 会话
// 围栏通过后设置）；loadingHistorySid：在飞全量拉取的目标会话（loadHistory
// 发起时设置，响应落地转正）。currentId watch 据此跳过「同会话重复
// reset+重拉」：切回刚看过的会话视图即最新（保留工具卡/占位轮询状态），
// 登录序列「WS 建连 × 默认会话选中」双触发也只剩一次真拉取。切到其他
// 会话时两枚钉子随新会话的历史响应改写，再切回正常重拉，无陈旧风险。
let loadedHistorySid: string | null = null
let loadingHistorySid: string | null = null

// BUG 2026-09-21 ③：历史加载失败不再静默。失败判定 = 10s safety timeout
// （请求蒸发/响应丢失，如重启断连窗口）；成功（handleHistoryResponse 围栏
// 通过）即清。失败态可见 + 有限自动重试（≤2 次退避，断连中不消耗次数、
// 交给重连补偿）；超次数后显示手动「重新加载历史」。
const historyLoadFailed = ref(false)
let historyRetryCount = 0
let historyRetryTimer: number | null = null
// 安全超时句柄（BUG-20261213-002）：匿名 setTimeout 曾不在卸载清理面——
// 死实例回调经 inFlightHistory.has 复活重试链，全局钉 historyLoading。
let historySafetyTimer: number | null = null
const HISTORY_RETRY_MAX = 2

function clearHistoryRetryTimer() {
  if (historyRetryTimer !== null) {
    clearTimeout(historyRetryTimer)
    historyRetryTimer = null
  }
}

/** 换会话 / 重挂载 / 手动重载时复位失败态（旧会话的失败不带到新会话）。 */
function resetHistoryLoadFailure() {
  historyLoadFailed.value = false
  historyRetryCount = 0
  clearHistoryRetryTimer()
}

/** 有限自动重试：2s/4s 退避；WS 未连时不消耗次数（重连补偿会认失败态）。 */
function scheduleHistoryRetry() {
  if (historyRetryTimer !== null) return
  if (historyRetryCount >= HISTORY_RETRY_MAX) return
  historyRetryCount += 1
  const delay = 2000 * historyRetryCount
  historyRetryTimer = window.setTimeout(() => {
    historyRetryTimer = null
    if (wsStatus.value === 'connected') {
      if (!chatStore.historyLoaded) loadHistory()
    } else {
      historyRetryCount -= 1
      // 断连中：不再排下一拍——重连 watch 的失败态分支接管。
    }
  }, delay)
}

/** 手动重载（失败态按钮）——复位失败态后走常规 loadHistory。 */
function manualReloadHistory() {
  resetHistoryLoadFailure()
  loadHistory()
}

function loadHistory() {
  if (chatStore.historyLoading) return
  chatStore.historyLoading = true
  loadingHistorySid = effectiveSid.value
  const requestId = 'hist_' + Date.now()
  inFlightHistory.set(requestId, {
    kind: 'page',
    // W1（2026-09-22 审计修复）：发请求时钉「本次是否翻页」。oldestIndex
    // 初始 null（chat.ts）、切会话 reset 归 null、每次历史响应后回写——
    // 发请求时非 null ⟺ 在翻页。翻页批次严格更旧，A1/A2 尾部清洗必须
    // 跳过（见 handleHistoryResponse 的 W1 注释）。
    paginated: chatStore.oldestIndex != null,
  })
  const limit = 20
  sendHistoryRequest(requestId, limit, chatStore.oldestIndex, {
    module: props.module,
    moduleData: activeModuleData(),
  })

  // Safety timeout: reset loading flag if no response in 10s（超时同时作废
  // 在飞登记——迟到的响应不再被围栏放行）。per-request 围栏：只有本请求
  // 仍在登记表（未被响应、未被会话切换作废）才允许动全局状态——否则
  // 更早请求的迟到 timer 会误杀当前在飞请求（清掉别人的 loading、用别人
  // 的 10s 到期给本请求判死），真机挂起场景实测复现。
  // BUG-20261213-002：句柄入 historySafetyTimer（卸载对称清理）。
  if (historySafetyTimer !== null) clearTimeout(historySafetyTimer)
  historySafetyTimer = window.setTimeout(() => {
    historySafetyTimer = null
    if (!inFlightHistory.has(requestId)) return
    inFlightHistory.delete(requestId)
    chatStore.historyLoading = false
    // BUG 2026-09-21 ③：历史未落地 + 请求蒸发 → 失败态可见 + 有限自动
    // 重试。此前静默清 flag，重连补偿看到「在飞」假象跳过重拉，视图
    // 永远空壳且与「会话本来就空」不可区分。
    if (!chatStore.historyLoaded && isDefaultChat.value) {
      historyLoadFailed.value = true
      scheduleHistoryRetry()
    }
  }, 10000)
}

// ---------------------------------------------------------------------------
// 切页恢复（2026-09-21 切标签页丢消息修复）：后端 user 行已在 turn 开始时
// 落盘，但 assistant 行要等 turn 完成才落——切走再切回（loadHistory）若
// AI 仍在处理，历史尾部是「悬空 user 行」。pendingTurn 是本组件对该形态
// 的呈现态（不入 store）：复用 typing-indicator 显示「处理中」占位 + 定时
// 重拉历史，assistant 行落盘后自动出现并停轮。busy=false（agent.inbox_status，
// 与发送同规则的会话键）连续 2 次重拉仍无回复 → 轮次已死（重启/异常），
// 诚实停轮、悬空 user 行保留展示（与 steer 悬空形态一致）；15 分钟硬上限
// 兜底防无限轮询。
// ---------------------------------------------------------------------------

const pendingTurn = ref(false)
// BUG 2026-09-21 ①：占位区的限流重试实时态（agent.retry_status 轮询）——
// 切走切回后用户看到「第 N/M 次重试」而非哑转圈；重试不落盘（既有裁决
// 进度只走实时帧），这里是唯一的过程可见面。
const retryStatus = ref<{ retry: number; max_retries: number; wait_secs: number; remaining_secs?: number; model: string; label?: string } | null>(null)
// 倒计时滚动（2026-11-17）：wait_secs 是本轮完整等待值（写侧每轮只写一次
// 快照），直显会静止不动。本地秒级 tick 在轮询拍（4s）间插值：每拍拿后端
// remaining_secs（按快照写入至今 elapsed 折算的剩余值，单调递减）重置基准，
// 拍间每秒 -1——数字持续下滚且不回跳。旧后端无 remaining_secs 字段回落
// wait_secs（首拍起点正确，只是拍间无后端折算）。
const retrySecs = ref(0)
let retrySecsTimer: number | null = null
let pendingTurnTimer: number | null = null
let pendingTurnDeadPolls = 0
let pendingTurnStartedAt = 0
// 2027-01-01 半开连接吞消息修复：起轮前探测在途标记（防 detect 高频调用
// 双发 inbox_status 探测）。查询在途时新到的 detect 直接 return；标记在
// stopPendingTurnPolling 统一清（回复到场/清算等收尾路径都会经过它）。
let pendingTurnProbing = false
// 接管世代（2027-01-01 四轮复查）：stopPendingTurnPolling 每次递增——stop =
// 轮询态清场 = 在途探测/在途拍全部作废。发起时捕获世代，回落裁决前验证：
// 不符（期间发生过发送接管/切换/清算）则回落的 busy 快照属于接管前的旧世
// 界，不得对接管后的新状态执行起轮/清算——否则「恢复轮询在途拍 × 用户发
// 送」交错会把刚发出的消息按死轮清算误撤（假「未能送达」toast 诱导重发 =
// 重复投递）。会话围栏（sid 比对）是世代的子集：切换必经 stop 递增。
let pendingTurnEpoch = 0
// 幻影撤回的「近期发送」保护窗：发送后 30s 内后端即使报 idle 也不判死
// （turn 准入有延迟，刚发的消息可能还没把 busy 顶起来）——保守回落旧
// 占位 + 轮询形态，由死轮计数兜底清算。超窗 + idle + 无重试 = 确凿残局。
const PENDING_TURN_RECENT_SEND_MS = 30 * 1000
const PENDING_TURN_POLL_MS = 4000
const PENDING_TURN_MAX_DEAD_POLLS = 2
const PENDING_TURN_MAX_MS = 15 * 60 * 1000

function stopRetrySecsTick() {
  if (retrySecsTimer !== null) {
    clearInterval(retrySecsTimer)
    retrySecsTimer = null
  }
  retrySecs.value = 0
}

function startRetrySecsTick(base: number) {
  retrySecs.value = Math.max(0, Math.floor(base))
  if (retrySecsTimer === null) {
    retrySecsTimer = window.setInterval(() => {
      if (retrySecs.value > 0) retrySecs.value -= 1
    }, 1000)
  }
}

function stopPendingTurnPolling() {
  if (pendingTurnTimer !== null) {
    clearInterval(pendingTurnTimer)
    pendingTurnTimer = null
  }
  if (pendingTurn.value) pendingTurn.value = false
  // B2（2026-11-19 切换恢复整改）：恢复中旗标在此统一收口——停轮的全部
  // 路径（回复到场 / 死轮清算 / 硬上限到期 / streaming 接管）都经此，骨架
  // 不留残骸。置位在 detectPendingTurn 起轮分支（晚于任何 stop 调用）。
  chatStore.workRestoring = false
  retryStatus.value = null
  stopRetrySecsTick()
  pendingTurnDeadPolls = 0
  // 2027-01-01：探测在途标记统一在此清——查询回调里 tail 变 assistant /
  // streaming 接管等路径都走 stop，探测标记不清会让后续 detect 全被挡死。
  pendingTurnProbing = false
  // 接管世代递增（2027-01-01 四轮复查）：作废全部在途探测/在途拍——它们
  // 回落时凭世代不符退位（见 pendingTurnEpoch 注释）。
  pendingTurnEpoch += 1
}

/** 幻影乐观行撤回（2027-01-01 半开连接吞消息修复）：尾部行 = 乐观回显
 *  （optimistic）+ 未盖章（seq 缺席 = 环里从未出现对应 user 行——回声帧
 *  与补拉认领都会盖章）+ 本会话在飞登记在场。三者齐备 = 该消息从未到达
 *  服务器（半开僵尸连接吞没等），撤回气泡；缺任一不动（保守——盘上悬空
 *  user 行保留展示是既有诚实语义，登记缺席交给其他链路）。返回是否撤了。
 *  pendingDelivery 行除外（2027-01-01 二轮复查补）：该标记 = sendRaw 返回
 *  false 的诚实入队标记——消息还在前端队列等重连 flush 投递，并未丢失；
 *  撤回气泡 = 对用户说谎且诱导重发（重连后新旧两条重复投递）。僵尸形态
 *  （sendRaw 返回 true 被静默吞没）不带此标记，不受影响。
 *  BUG-20270101-018：命中后自尾向前连撤整段幻影（连续 optimistic+无 seq
 *  +非 pendingDelivery 的 user 行）——steer/queue busy 连发多条同被半开
 *  连接吞没时后发登记覆盖前发，清算撤走尾行并清登记后，前发幻影失去登记
 *  闸永滞假「已发送」；段内安全性凭已送达⇒已认领环不变量（探测已证后端
 *  idle 超窗，未认领 = 必未送达），段边界 = 认领行/非乐观行/pendingDelivery。
 *  返回撤回条数（0 = 无）。 */
function revokePhantomOptimisticTail(sid: string | null): number {
  const msgs = chatStore.messages
  const last = msgs[msgs.length - 1]
  if (!last || last.role !== 'user' || !last.optimistic || last.seq !== undefined) return 0
  if (!sid || !chatStore.inflightTurnOf(sid)) return 0
  if (last.pendingDelivery) return 0
  let start = msgs.length - 1
  while (start > 0) {
    const m = msgs[start - 1]
    if (m.role !== 'user' || !m.optimistic || m.seq !== undefined || m.pendingDelivery) break
    start -= 1
  }
  const count = msgs.length - start
  msgs.splice(start)
  return count
}

/** 孤儿清扫（BUG-20270101-020）：认领序反转 = 可证孤儿——回声/补拉按
 *  服务器入站序盖 seq，后发行已认领而更早的乐观行仍未认领 ⇒ 该行帧必未
 *  到达服务器（半开吞没），撤回不诬。锚 = 最后一条已认领 user 行（assistant
 *  帧恒带 seq 但不作锚——busy 排队注入行合法滞留未认领）；只清锚上方
 *  optimistic+无 seq+非 pendingDelivery 行，锚下方回声可能仍在途，不碰。
 *  返回撤回条数（0 = 无）。 */
function revokeOrphanOptimisticAboveClaimed(): number {
  const msgs = chatStore.messages
  let anchor = -1
  for (let i = msgs.length - 1; i >= 0; i--) {
    const m = msgs[i]
    if (m.role === 'user' && m.seq !== undefined) {
      anchor = i
      break
    }
  }
  if (anchor < 0) return 0
  const orphans: number[] = []
  for (let i = 0; i < anchor; i++) {
    const m = msgs[i]
    if (m.role === 'user' && m.optimistic && m.seq === undefined && !m.pendingDelivery) orphans.push(i)
  }
  if (orphans.length === 0) return 0
  for (let k = orphans.length - 1; k >= 0; k--) msgs.splice(orphans[k], 1)
  return orphans.length
}

/** 残局清算（2027-01-01）：探测/死轮裁决「后端 idle + 尾部悬空」后的收口
 *  ——幻影乐观行撤回 + toast 告知；盘上悬空 user 行保留展示（诚实停轮，
 *  既有语义）；在飞登记/过程缓冲照死轮清算同款清账。 */
/** 幻影撤回 toast（条数感知文案，settle 与孤儿清扫共用，BUG-20270101-020）。 */
function toastPhantomRevoke(count: number) {
  if (count === 1) {
    toast.warn('上一条消息未能送达服务器（连接曾中断），已撤回，请重发')
  } else if (count > 1) {
    toast.warn(`有 ${count} 条消息未能送达服务器（连接曾中断），已撤回，请重发`)
  }
}

function settleDanglingResidue(sid: string | null) {
  // BUG-20270101-020：孤儿清扫与尾部连段撤回并跑（认领序反转证据独立于
  // 尾部闸，覆盖「认领行封尾后尾部闸恒 return 0」的复合残局）。
  const revoked = revokePhantomOptimisticTail(sid) + revokeOrphanOptimisticAboveClaimed()
  toastPhantomRevoke(revoked)
  chatStore.clearInflightTurn(sid)
  // R263 同款：死轮的时间线/交付物缓冲一并撤下（后端 idle，不会有帧来
  // flush；空缓冲时均为 no-op）。
  chatStore.adoptWorkSnapshot(null)
  chatStore.flushPendingDeliverables()
  stopPendingTurnPolling()
}

/** 待送达徽标生命周期（2027-01-01 三轮复查）：徽标只承诺「已入队等重连
 *  flush」。auth_ok（wsStatus→connected）即队列开闸——消息已交给传输层，
 *  标记随即解除：正常送达由回声帧/补拉盖章收编（badge 条件含 seq 缺席，
 *  本就自然熄灭）；被半开连接吞没则行退化为普通幻影乐观行，切页探测的
 *  残局清算恢复撤回能力（否则标记永挂 + revoke 的 pendingDelivery 排除
 *  把清算撤回永久拦死，假「待送达」无恢复路径）。immediate 覆盖卸载窗口
 *  内重连的形态（重挂载时补清；badge 只在本面板可见，覆盖可见生命周期
 *  即完整）。已知边界：auth_ok 置位后 flush 若再撞断线（消息留队），到下
 *  次 auth_ok 前的秒级窗口内 badge 缺席——欠陈述，无重复投递危害。 */
watch(() => wsStatus.value === 'connected', (up) => {
  if (!up) return
  for (const m of chatStore.messages) {
    if (m.pendingDelivery) m.pendingDelivery = false
  }
}, { immediate: true })

/** 起轮（占位 + 骨架 + 轮询 + work_current 首拉）——探测裁决 busy=true /
 *  证据不足（近期发送/限流重试中/查询失败）时的保守路径，与旧行为一致。 */
function startPendingTurnPollingNow(sid: string | null) {
  if (pendingTurnTimer !== null) return
  pendingTurnDeadPolls = 0
  pendingTurnStartedAt = Date.now()
  pendingTurn.value = true
  // B2（2026-11-19 切换恢复整改）：恢复期立起「过程视图恢复中」骨架——
  // work_current 回包落地前占位行不再裸等（快照采纳后让位给真时间线；
  // null 盲区不解骨架，轮询下一拍继续）。
  chatStore.workRestoring = true
  pendingTurnTimer = window.setInterval(() => {
    void pollPendingTurn()
  }, PENDING_TURN_POLL_MS)
  // 2026-10-30：起轮即拉一次 work_current——切走再切回的全量恢复不等待
  // 首个 4s 轮询节拍（长任务中途切回立见完整过程视图）。pollAlive：
  // 挂起期间发送接管（stop 清 pendingTurn）→ 迟到旧 turn 快照不得 adopt。
  void refreshWorkCurrent(sid, { pollAlive: true })
}

/** 悬空判定的同步守卫段（detectPendingTurn 与探测回调共用）：返回 true =
 *  已就地处置（回复到场清账 / 无悬空 / streaming 接管），调用方不得继续
 *  立骨架；false = 确属「悬空 + 非本地发送态」，进入探测/裁决。探测回调
 *  里复跑此段：探测在途期间回复可能已到场（迟到 busy 快照不得给已完结
 *  轮次立骨架）。 */
function resolvePendingTurnGuards(sid: string | null): boolean {
  const msgs = chatStore.messages
  const last = msgs[msgs.length - 1]
  // 尾部 assistant = 回复已到场——无论历史渲染还是实时帧，在飞登记清账。
  // D-3：busy 一并清算——重挂载补偿的 reset 不再清 busy 表（按会话隔离），
  // 卸载窗口内完成的轮次（完成帧丢失）靠此处收尾，否则输入框永锁。
  if (last && last.role === 'assistant') {
    chatStore.setBusy(sid, false)
    chatStore.clearInflightTurn(sid)
    // BUG-20270101-020：回复到场 = 补拉早已完成（重连秒级 vs turn 分钟级）
    // ——认领行上方仍无 seq 的乐观行必未被服务器收录，就地孤儿清扫，
    // 否则认领行封尾后尾部闸清算永不可及，幻影滞留整会话。
    toastPhantomRevoke(revokeOrphanOptimisticAboveClaimed())
    stopPendingTurnPolling()
    return true
  }
  const inflight = !!chatStore.inflightTurnOf(sid)
  const dangling = (!!last && last.role === 'user') || inflight
  if (!dangling) {
    stopPendingTurnPolling()
    return true
  }
  // 本地发送态（streaming）不接管——占位已由 streaming 渲染。但切走再切回
  // （重挂载 reset 清了前端缓冲，busy 表不清 → streaming=true）时过程视图
  // 是空的——后端 work_current 快照（per-session 桶）是唯一数据源（2026-11-20
  // 批 3：此前的直接 return 让快照恢复通道在 busy 态死掉，中间流程概率消失
  // 的主洞）。采纳闸放行 streaming 态（refreshWorkCurrent 内部），此处补调。
  if (streaming.value) {
    stopPendingTurnPolling()
    void refreshWorkCurrent(sid)
    return true
  }
  return false
}

/** 历史加载完成后检测「尾部悬空 user 行」（非本地发送态）——命中则探测
 *  后端后启动占位 + 轮询；尾部已是 assistant（或空/加载中）则停轮。幂等。
 *  B2（2026-09-22）：检测条件放宽——除悬空 user 行外，本会话有「在飞
 *  turn 登记」（发送后切走再切回，chat_log 可能连 user 行都还没落）同样
 *  纳入恢复面，消除「纯空视图无任何反馈」的空窗。尾部已是
 *  assistant = 回复已到场（历史渲染或实时帧），登记完成使命一并清除。
 *
 *  2027-01-01 半开连接吞消息修复（骨架先查后端再立）：悬空 + 非 streaming
 *  时不再无条件立「恢复中」骨架——先探测 agent.inbox_status：后端确实在
 *  跑（busy）照常立骨架；后端 idle 且无重试在途且发送已超保护窗 = 确凿
 *  残局（消息被僵尸连接吞没 / 轮次已死），直接清算（幻影撤回 + 诚实停
 *  轮），不立「正在恢复过程视图」误导。证据不足（查询失败 / 近期发送 /
 *  限流重试中）回落旧形态（立骨架 + 轮询，死轮计数兜底）。 */
function detectPendingTurn() {
  const sid = effectiveSid.value
  if (resolvePendingTurnGuards(sid)) return
  if (pendingTurnTimer !== null || pendingTurnProbing) return
  // 探测裁决（2027-01-01）：先查后端再立骨架。
  pendingTurnProbing = true
  const probeEpoch = pendingTurnEpoch
  void (async () => {
    const snap = await refreshInbox(sid || '')
    // 探测在途期间的接管（切换 / 本地发送 / 清算——都经 stop 递增世代）：
    // 快照归属已由 composable 围栏丢弃，回落的裁决输入属于旧世界。只
    // return，不摘 probing——自己的标记已随 stop 统一清口摘除，此刻标记若
    // 非空则属于接管后的新探测，不得误摘。
    if (effectiveSid.value !== sid || pendingTurnEpoch !== probeEpoch) {
      return
    }
    // 复跑同步守卫：探测在途期间回复可能已到场 / streaming 可能已接管。
    if (resolvePendingTurnGuards(sid)) {
      pendingTurnProbing = false
      return
    }
    if (snap === null) {
      // 查询失败（后端不可用/断线中）——证据不足，保守回落旧形态
      // （立骨架 + 轮询，死轮计数兜底）。
      pendingTurnProbing = false
      startPendingTurnPollingNow(sid)
      return
    }
    if (snap.busy !== false) {
      // 后端确实在跑（busy=true）——照常立骨架 + 轮询。busy 缺席（畸形
      // 快照）按证据不足处理，同走保守路径。
      pendingTurnProbing = false
      startPendingTurnPollingNow(sid)
      return
    }
    // 后端明确 idle（busy === false）：先排除限流重试在途（重试等待期
    // busy 可能是 false，但轮次活着——占位要显示「第 N/M 次重试」进度）。
    let retrying = false
    try {
      const rs = await request('agent', 'retry_status', { session_id: sid || '' })
      retrying = !!rs?.retrying
    } catch {
      /* 查不到按无重试处理 */
    }
    if (effectiveSid.value !== sid || pendingTurnEpoch !== probeEpoch) {
      // 同臂①：接管世代不符，回落的全部输入属于旧世界。
      return
    }
    if (retrying) {
      pendingTurnProbing = false
      startPendingTurnPollingNow(sid)
      return
    }
    // 近期发送保护窗：发送 30s 内后端报 idle 不判死（turn 准入延迟窗口，
    // 刚入环的消息可能还没把 busy 顶起来）——回落旧形态交给死轮计数。
    const rec = chatStore.inflightTurnOf(sid)
    if (rec && Date.now() - rec.sentAt < PENDING_TURN_RECENT_SEND_MS) {
      pendingTurnProbing = false
      startPendingTurnPollingNow(sid)
      return
    }
    // 确凿残局：后端 idle + 无重试 + 超保护窗——直接清算（幻影撤回 + 诚实
    // 停轮），不立「正在恢复过程视图」骨架。
    pendingTurnProbing = false
    settleDanglingResidue(sid)
  })()
}

/** Work 时间线活查询（2026-10-30 ChatPanel 长任务时间线改造）：chat.work_current
 *  整体快照 → adoptWorkSnapshot 接管 pending 缓冲。执行中 turn 的过程视图
 *  数据源（后端活累加器无环 200 条滑窗限制），切走再切回/刷新页面的恢复
 *  通道。四道闸：会话围栏（响应期间切走丢弃）、turn 仍悬置（回复已落地则
 *  快照作废——迟到快照不得复活成 live 块盖在最终回复下面）、busy 中 null
 *  快照反向闸（2026-11-03 BUG ②：后端槽空/帧晚到窗口——历史注记：后端
 *  曾是 loop 级单槽（三窗口含异会话覆盖），BUG-20261106-039 起改 per-session
 *  分桶，异会话覆盖窗口不复存在；本闸保留——返回 work:null 是查询盲区不是
 *  「没有在跑的工作」，照单全收会把
 *  正在展示的 live 块清空收起；真正清空走 pollPendingTurn 死轮清算路径）、
 *  后端不可用/旧版无命令静默（回落环回放兜底）。
 *  opts.pollAlive（2027-01-01 五轮复查）：poll 上下文调用方（起轮直拍 +
 *  拍内刷新）传 true——work_current 挂起期间可能发生「本地发送接管」
 *  （stop 清 pendingTurn、streaming=true），既有 turn 悬置闸对接管态恒放行
 *  （streaming=true），迟到响应会把旧 turn 的活累加器快照 adopt 进新 turn
 *  的过程视图且可残留整轮。resolution 时要求轮询仍在（不变量：poll 存活
 *  必 !streaming——发送接管与 guards streaming 臂都会停轮递增世代）。
 *  opts.epoch（2027-01-01 六轮复查）：landed 补拉上下文（watchdog landed 臂
 *  在 turn 本地收尾后调用，streaming/pendingTurn 双 false）——既有 flag 闸在
 *  此上下文恒拦，第四道修复（2026-11-23）的回填自诞生从未生效。epoch 闸
 *  替代 flag 闸：挂起期间发生过任何 stop（新发送接管/切换/清理）→ 世代
 *  不符 → 迟到快照退位（接管污染危害不重开）；无 stop → 采纳（turn 真
 *  收尾时后端槽已清，null 反向闸自然 no-op）。 */
async function refreshWorkCurrent(
  sid: string | null,
  opts: { pollAlive?: boolean; epoch?: number } = {},
) {
  if (!sid) return
  try {
    const res = await request('chat', 'work_current', { session_id: sid })
    if (effectiveSid.value !== sid) return
    if (opts.epoch !== undefined) {
      if (pendingTurnEpoch !== opts.epoch) return
    } else {
      if (opts.pollAlive && !pendingTurn.value) return
      if (!pendingTurn.value && !streaming.value) return
    }
    if (res?.work == null) return
    // preserveLiveStreams（2026-11-25 观看端闪屏修复）：思考流/插话流进行中
    // 时保留 live 缓冲——周期轮询拍的 adopt 若无条件清空，思考卡/插话预览
    // 每拍被抹、下一个 delta 才重建 = 4s 周期闪。旗标 false（无 live 流）
    // 时行为与旧全清一致。
    chatStore.adoptWorkSnapshot(res.work, { preserveLiveStreams: thinkStreamActive })
    // B2：快照采纳 = 恢复完成——骨架让位给真时间线。null 盲区（上面
    // return）不复位：骨架继续显示，等轮询下一拍重试。
    chatStore.workRestoring = false
  } catch {
    /* 旧网关无 work_current / 网络抖动——静默，环回放兜底 */
  }
}

async function pollPendingTurn() {
  if (!pendingTurn.value) return
  const sid = effectiveSid.value
  // 接管世代（2027-01-01 四轮复查）：拍内任何 await 间隙都可能发生「本地
  // 发送接管」（stop 递增世代）——迟到的旧拍此后一律退位。会话围栏是世代
  // 的子集（切换必经 stop 递增），保留作防御纵深。
  const pollEpoch = pendingTurnEpoch
  if (Date.now() - pendingTurnStartedAt > PENDING_TURN_MAX_MS) {
    chatStore.clearInflightTurn(sid) // B2：硬上限到期清账
    stopPendingTurnPolling()
    return
  }
  // busy 快照（查询失败 available:false → busy=false → 走死轮计数，
  // 不会卡死轮询）。
  await refreshInbox(sid || '')
  // 围栏①（2027-01-01 二轮复查补 + 四轮复查扩世代）：切换 watch / 发送接管
  // 停的是定时器，拦不住在途拍——迟到旧拍此后一律不得动共享轮询态/在飞
  // 登记/死轮计数。危害面实例：拍挂起期间用户发送（接管，世代+1），拍回
  // 落 busy=false 旧快照 → 死轮凑满 → settle 撤回刚发送的消息 + 假「未能
  // 送达」toast 诱导重复投递。
  if (effectiveSid.value !== sid || pendingTurnEpoch !== pollEpoch) return
  const busy = inboxStatus.value?.busy === true
  // BUG 2026-09-21 ①：同拍查限流重试态——retrying 时占位区显示进度文案。
  // 查询失败静默（retryStatus 保持旧值/空，不影响停轮判定）。
  try {
    const rs = await request('agent', 'retry_status', { session_id: sid || '' })
    // 围栏③（2027-01-01 六轮复查）：retry_status 是 fence① 与 fence② 之间
    // 唯一有无围栏 await 的裸写——挂起期间接管/切换（stop 已清 retryStatus
    // 与秒级 tick）后迟到响应会复活 retryStatus 并重启 tick（interval 体
    // 不自停，泄漏到下次 stop；异会话场景=新会话占位显示旧会话重试条）。
    // 迟到旧拍在此整体退位，后续 refreshWorkCurrent/sync 也不做。
    if (effectiveSid.value !== sid || pendingTurnEpoch !== pollEpoch) return
    retryStatus.value = rs?.retrying
      ? { retry: rs.retry, max_retries: rs.max_retries, wait_secs: rs.wait_secs, remaining_secs: rs.remaining_secs, model: rs.model, label: rs.label }
      : null
    // 倒计时基准重置（2026-11-17）：后端 remaining_secs 单调递减（elapsed
    // 折算），本地 tick 从它续走；retrying 终局 → tick 一并停。
    if (retryStatus.value) {
      startRetrySecsTick(retryStatus.value.remaining_secs ?? retryStatus.value.wait_secs)
    } else {
      stopRetrySecsTick()
    }
  } catch {
    /* 后端不可用/非 default chat——占位退化为转圈，无害 */
  }
  // 重拉走 L2 增量补拉（chat.sync after_seq，append 语义）而不是
  // loadHistory——后者是 prepend 翻页通道，重拉全量会重复插行。assistant
  // 行落盘后 sync 返回该事件 append 到尾部，syncMissedChat 内部的
  // detectPendingTurn 停轮清占位。同拍刷新 work 时间线快照（活累加器
  // 全量，叙述轮推进可见）。pollAlive：拍挂起期间发送接管 → 本拍
  // 迟到的旧 turn 快照不得 adopt 进新 turn 视图（五轮复查）。
  await refreshWorkCurrent(sid, { pollAlive: true })
  await syncMissedChat()
  // 围栏②：同围栏①（世代 + 会话双验证）。
  if (effectiveSid.value !== sid || pendingTurnEpoch !== pollEpoch) return
  if (!busy) {
    // 近期发送保护窗（2027-01-01 四轮复查）：与 detect 探测保护窗同语义
    // ——turn 准入延迟窗口内后端报 idle 不判死。缺此窗的危害链：保护窗
    // 起轮（探测证据不足回落）后，2 拍 idle（8s）就够死轮清算——撤回
    // 「已送达但准入慢」的消息 + 假「未能送达」toast 诱导重发 = 重复投递。
    // 真被半开吞没的消息窗口过后照常诚实清算（30s 窗 + 2 拍，不多兜 8s）。
    const rec = chatStore.inflightTurnOf(sid)
    const inSendWindow = !!rec && Date.now() - rec.sentAt < PENDING_TURN_RECENT_SEND_MS
    if (!inSendWindow) {
      pendingTurnDeadPolls += 1
      if (pendingTurnDeadPolls >= PENDING_TURN_MAX_DEAD_POLLS) {
        // 幻影撤回（2027-01-01 半开连接吞消息修复；BUG-20270101-018 起连段
        // 一并撤）：尾部乐观行（无 seq = 从未被环认领）+ 在飞登记在场 = 消息
        // 从未到达服务器——撤回气泡 + 诚实 toast，不留幻影。盘上悬空 user 行
        // （已落盘）不在此列。
        const revoked = revokePhantomOptimisticTail(sid)
        if (revoked === 1) {
          toast.warn('上一条消息未能送达服务器（连接曾中断），已撤回，请重发')
        } else if (revoked > 1) {
          toast.warn(`有 ${revoked} 条消息未能送达服务器（连接曾中断），已撤回，请重发`)
        }
        // B2：轮次已死（重启/异常）——登记一并清账，悬空 user 行保留展示
        // （诚实停轮，与 steer 悬空形态一致）。
        chatStore.clearInflightTurn(sid)
        // R263（BUG-20261030-208）横向同类：死轮的时间线/交付物缓冲一并撤下
        // ——后端已重启，不会有 assistant 帧来 flush（live 块无可挂载），
        // 残留只会永挂输入区上方。
        chatStore.adoptWorkSnapshot(null)
        chatStore.flushPendingDeliverables()
        stopPendingTurnPolling()
      }
    }
  } else {
    pendingTurnDeadPolls = 0
  }
}
// ---------------------------------------------------------------------------
// T8 多模态（2026-09-03）：图片附件（上传端点 /api/upload/image → chat.send
// media）。三种入口：📎 选择文件、粘贴（clipboard files）、拖拽到输入区。
// 上传成功后持 id 等待随消息发送；不做 canvas 压缩，超限由前置校验与后端
// 同一口径拒绝。
// ---------------------------------------------------------------------------

const toast = useToast()
// 2026-09-21 watchdog 活跃续期判据:审批挂起(WebApproval 阻塞等 respond
// 期间无 receive 帧,45s 静默不该触发恢复)。全局单例的挂起列表,含其他
// 会话的审批——误续期一个周期无害,不做会话过滤。
const { pendingApprovals } = useApprovals()
// pathOnly：历史消息填入的图片走本地路径点名语义（chat.send media {path}）
// ——没有 uploads id，发送时 map 分流 {path}（后端 attach_turn_images 验真）。
type PendingImage = UploadedImage & { name: string; pathOnly?: boolean }
const pendingImages = ref<PendingImage[]>([])
const uploadingImages = ref(0)
const imageFileInput = ref<HTMLInputElement | null>(null)
const dragOver = ref(false)
// 前置上限与后端真相源一致：image_path_detector::MAX_IMAGES_PER_MESSAGE = 8
// （D6，2026-09-03 用户定值；此前前端写 4 与后端 8 不一致）。
const MAX_IMAGES_PER_MESSAGE = 8

/** 收文件 → 逐个前置校验 + 异步上传（并发安全：计数器占位防超量）。 */
function addImageFiles(files: FileList | File[] | null) {
  if (!files) return
  for (const f of Array.from(files)) {
    if (pendingImages.value.length + uploadingImages.value >= MAX_IMAGES_PER_MESSAGE) {
      toast.warn(`每条消息最多附带 ${MAX_IMAGES_PER_MESSAGE} 张图片`)
      break
    }
    const invalid = validateImageFile(f)
    if (invalid) {
      toast.warn(invalid)
      continue
    }
    uploadingImages.value++
    // 会话资产区独立（2026-11-12）：默认/项目聊天会话的图片落该会话 home
    // （分叉独立语义）；非 chat 模块或无会话 id → 主 workspace（旧行为）。
    uploadImage(f, isDefaultChat.value ? effectiveSid.value || undefined : undefined)
      .then(up => {
        pendingImages.value.push({ ...up, name: f.name })
      })
      .catch(e => {
        toast.error(String((e as Error)?.message ?? e))
      })
      .finally(() => {
        uploadingImages.value--
      })
  }
}

function removePendingImage(idx: number) {
  pendingImages.value.splice(idx, 1)
}

function pickImages() {
  imageFileInput.value?.click()
}

function onImageFilesChosen(e: Event) {
  const input = e.target as HTMLInputElement
  addImageFiles(input.files)
  input.value = ''
}

function onPaste(e: ClipboardEvent) {
  // 只在有图片文件时接管；纯文本粘贴走默认行为。
  const files = e.clipboardData?.files
  if (files && files.length > 0) {
    e.preventDefault()
    addImageFiles(files)
    return
  }
  // I4（devtool-upgrade 阶段 4）：超长纯文本粘贴折叠为占位符（原文暂存本地，
  // 发送时还原全文）。短文本不干预。
  const text = e.clipboardData?.getData('text/plain') ?? ''
  if (text.length > PASTE_FOLD_THRESHOLD) {
    e.preventDefault()
    insertPastePlaceholder(text)
  }
}

// --- I4: 超长粘贴折叠 -------------------------------------------------------
// >2000 字符的纯文本粘贴 → 输入区只留占位符 `[Pasted ~N lines #p1]`，原文存
// pastedTexts 映射；chips 行点击展开预览；发送时占位符还原为全文（上行与本
// 地回显都是全量）。纯前端，后端协议不变。

const PASTE_FOLD_THRESHOLD = 2000

/** 占位符文本的识别正则（插入与还原共用同一格式——单一真相源在 pastePlaceholder）。 */
const PASTE_PLACEHOLDER_RE = /\[Pasted ~\d+ (?:lines|chars) #(p\d+)\]/g

/** 占位符 → 原文映射。p 计数器组件生命周期内递增；发送后清空重来。 */
const pastedTexts = ref(new Map<string, string>())
const expandedPastes = ref(new Set<string>())
let pasteSeq = 0

/** 尺寸标签：多行显示行数，单行显示字符数。 */
function pasteSizeLabel(text: string): string {
  const lines = text.split('\n').length
  return lines > 1 ? `~${lines} lines` : `~${text.length} chars`
}

function pastePlaceholder(id: string, text: string): string {
  return `[Pasted ${pasteSizeLabel(text)} #${id}]`
}

/** 当前输入里仍存在的占位符 id（chips 只显示这些——手动删掉占位符，chip 即消失）。 */
const activePasteIds = computed(() => {
  const ids: string[] = []
  for (const m of chatStore.input.matchAll(PASTE_PLACEHOLDER_RE)) {
    if (pastedTexts.value.has(m[1]) && !ids.includes(m[1])) ids.push(m[1])
  }
  return ids
})

/** 占位符 → 原文还原；映射中不存在的 id（用户手打的同形文本）原样保留。 */
function expandPastedPlaceholders(text: string): string {
  return text.replace(PASTE_PLACEHOLDER_RE, (m, id: string) => pastedTexts.value.get(id) ?? m)
}

/** 把占位符插入光标处（替换选区），原文存入映射。 */
function insertPastePlaceholder(text: string) {
  const id = `p${++pasteSeq}`
  pastedTexts.value.set(id, text)
  const placeholder = pastePlaceholder(id, text)
  const el = chatInput.value
  const input = chatStore.input
  const start = Math.min(el?.selectionStart ?? input.length, input.length)
  const end = Math.min(el?.selectionEnd ?? input.length, input.length)
  const from = Math.min(start, end)
  const to = Math.max(start, end)
  chatStore.input = input.slice(0, from) + placeholder + input.slice(to)
  if (el) {
    // 与 handleInput 同款高度自适应（折叠让输入框变矮）。
    el.style.height = 'auto'
    el.style.height = Math.min(el.scrollHeight, 150) + 'px'
    nextTick(() => {
      el.focus()
      const pos = from + placeholder.length
      try {
        el.setSelectionRange(pos, pos)
      } catch {
        /* jsdom 等环境可能不支持——光标位置非关键路径 */
      }
    })
  }
}

function togglePasteExpand(id: string) {
  const next = new Set(expandedPastes.value)
  if (next.has(id)) next.delete(id)
  else next.add(id)
  expandedPastes.value = next
}

function onDragOver(e: DragEvent) {
  e.preventDefault()
  dragOver.value = true
}

function onDragLeave() {
  dragOver.value = false
}

function onDrop(e: DragEvent) {
  e.preventDefault()
  dragOver.value = false
  addImageFiles(e.dataTransfer?.files ?? null)
}

function sendMessage(opts?: { skipSlashRoute?: boolean }) {
  // I4: 发送前把折叠占位符还原为全文（上行与本地回显都是全量）。
  const content = expandPastedPlaceholders(chatStore.input).trim()
  // 历史重发选择器：/history 打开浮层（重发原文恰为 "/history" 时
  // 由 skipSlashRoute 跳过，不会被再次拦截）。
  if (!opts?.skipSlashRoute && content === '/history') {
    showHistoryPicker.value = true
    chatStore.clearInput()
    return
  }
  // 历史消息填入的图片走 {path} 点名（无 uploads id）；上传图片走 {id}。
  const media = pendingImages.value.map(p => (p.pathOnly ? { path: p.path } : { id: p.id }))
  if (!content && media.length === 0) return
  // LO1（2026-09-04 四轮盲审）：上传未完成时发送被拒——旧行为静默 return，
  // 用户按 Ctrl+Enter 毫无反馈（以为已发出）。toast 明示原因。
  if (uploadingImages.value > 0) {
    toast.warn('图片仍在上传中，请稍候再发送')
    return
  }
  // U7: queue/steer 模式下 busy 发送是合法操作（后端排队/插队）；reject 模式维持原样。
  if (streaming.value && !canQueueWhileBusy.value) return

  // P4（能力扩展 WS8）：三态路由归约（插队补 `⚡ ` 标记 / 排队剥标记）。
  // 归约后可能为空（输入恰好只有标记且选了排队）→ 无内容无图诚实不发。
  // BUG-1（2026-10-23）：忙碌时「立即」自动升级 steer——发送后 toast 回显
  // 实际通道，按钮语义与实际路由一致（排队模式 toast「已排队」）。
  const busySteerUpgrade = streaming.value && sendMode.value === 'now' && steerOptionAvailable.value
  const routed = applySendMode(content)
  if (!routed && media.length === 0) return

  // 发送前快照 streaming 态：sendValidated 在已有会话路径上无 await 挡在
  // setBusy(true) 之前（同步前缀），下方 toast 链若读实时 streaming 会把
  // 每次普通发送误报成「已排队」（2026-11-07 e2e 全量实录：幽灵排队 toast
  // 撞上 processes-visual 的 toast 断言 + 污染视觉截图）。
  const wasStreaming = streaming.value
  sendValidated(routed, media, wasStreaming)
  if (busySteerUpgrade) {
    toast.info('忙碌中：【立即】已插队注入当前轮（不想打断请选 ⏭排队）')
  } else if (wasStreaming && sendMode.value === 'steer') {
    toast.info('已发送插队（⚡ 标记），将注入当前轮的下一步')
  } else if (wasStreaming) {
    // 显式排队，或 queue 模式下「立即」的降级路由（BUG-1 主场景：
    // 此前这里静默——按钮高亮【立即】、实际排队，用户零反馈）。
    toast.info('已排队，当前轮结束后自动执行')
  }
}

// --- 历史消息选择器（HistoryPickerModal）两动作落点 ---

/** 历史行 → 待发附件（本地路径点名语义，pathOnly={path} 发送）。 */
function pickerImagesToPending(images: string[]) {
  for (const p of images) {
    if (pendingImages.value.length >= MAX_IMAGES_PER_MESSAGE) break
    pendingImages.value.push({ id: '', path: p, size: 0, name: baseNameOf(p), pathOnly: true })
  }
}

function baseNameOf(p: string): string {
  const i = Math.max(p.lastIndexOf('/'), p.lastIndexOf('\\'))
  return i >= 0 ? p.slice(i + 1) : p
}

/** 填入：覆盖输入框草稿（选择器语义=替换不是追加），带图行挂 path 附件。 */
function onPickerFill(payload: { content: string; images: string[] }) {
  chatStore.input = payload.content
  pickerImagesToPending(payload.images)
  showHistoryPicker.value = false
  toast.success('已填入输入框（覆盖原草稿），可修改后发送')
  nextTick(() => chatInput.value?.focus())
}

/** 直接发送：复用 sendMessage 全链（占位符展开/上传闸/busy 三态路由/toast
 *  全继承，不在此重写发送逻辑）；原文恰为 "/history" 时跳过 slash 拦截。 */
function onPickerSend(payload: { content: string; images: string[] }) {
  showHistoryPicker.value = false
  chatStore.input = payload.content
  pickerImagesToPending(payload.images)
  sendMessage({ skipSlashRoute: true })
}

/** 输入校验通过后的实际发送（sendMessage 的 async 续体；2026-09-26 起
 *  无会话锚时先建会话——见 sendValidated 内注释）。busyAtSend = 发送前
 *  busy 快照（sendMessage 的 wasStreaming）——缺陷 A 修复（2026-11-23）
 *  起 busy 注入不重置 watchdog（见下方 startWatchdog 处注释）。 */
async function sendValidated(
  content: string,
  media: MediaRef[],
  busyAtSend = false,
) {
  // 侧栏「新建对话」→ 秒发竞速修复（2026-11-07 FF chat e2e 全量实录）：
  // sessionStore.create 的 sessions.create 是网络往返，往返期间 effectiveSid
  // 仍指旧会话——此刻读锚发送会把消息+回复绑到旧会话（快速真实用户同样可
  // 触发）。先等在途 create 落定再回显读锚；落定且切换目标=新建会话时，
  // 切换 watch 已跑 reset（目标零消息不重拉——见会话切换 watch），回显后
  // 补行号锚（与 justCreated 跳过分支同语义）。
  const settledCreates = await sessionStore.settlePendingCreates()
  const switchedToFresh = settledCreates.includes(effectiveSid.value)
  // 先本地回显用户消息（即时反馈），再做会话锚定——顺序不可倒：watch 是
  // flush:'pre' 微任务，create() 内 switchTo 排队的 watcher 触发早于本
  // 函数 await 续体，此刻回显若未发生，切换链会先把视图 reset 掉。
  chatStore.addMessage({
    role: 'user',
    // 纯图无文字时回显占位（发送内容保持原样，不污染提示词）。
    content: content || (media.length ? '[图片]' : ''),
    timestamp: new Date().toISOString(),
    imageCount: media.length || undefined,
    // ③（2026-11-16 用户消息重复渲染修复）：乐观行标记——此行先于后端
    // 回执创建，sync 回放消费面（consumeReplayRow）据此把它与历史区
    // 同文行区分开（历史行永不带标记），回声帧/补拉盖章 seq 后标记
    // 自然失活。
    optimistic: true,
  })
  if (switchedToFresh) chatStore.anchorFreshSession()

  // 皮肤 launcher / 首用未选中态发送（2026-09-26 用户实测 BUG 根修）：
  // 此前 chat.send 不带 session_id → 后端自动落连接级会话 → 回复帧的
  // session_id 与本地空锚恒不等 → tool_event 实时帧全被「异会话」过滤
  // 丢弃、回复落地也无进行中指示，用户体验为「右侧啥都没有，过一会突然
  // 蹦一句话，点会话才看到工具记录」。先建会话锚定，全链帧同域。
  // 2026-12-04 legacy 大桶根修：无锚 chat.send 在服务端被守卫拒绝（身份
  // 是持久化对话的代价，不再静默物化进全局共享桶）——standalone 页同样
  // 在此建会话（sid 由 ChatApp 壳持久化 localStorage，每浏览器一个稳定
  // 会话）；create 失败 = 无身份可锚 → 撤回乐观回显 + 诚实报错不发。
  if (!effectiveSid.value && (props.module ?? 'chat') === 'chat') {
    const minted = await sessionStore.create(undefined, undefined, { markJustCreated: true })
    if (!minted && !effectiveSid.value) {
      const msgs = chatStore.messages
      const last = msgs[msgs.length - 1]
      if (last?.optimistic && last.seq === undefined) msgs.pop()
      toast.error('会话创建失败，消息未发送（请检查网关连接后重试）')
      return
    }
  }

  chatStore.clearInput()
  pendingImages.value = []
  // I4: 粘贴折叠状态一并清空（占位符已全部还原，映射/展开态/计数器重置）。
  pastedTexts.value = new Map()
  expandedPastes.value = new Set()
  pasteSeq = 0
  chatStore.setBusy(effectiveSid.value, true)
  // B2：登记在飞 turn（不被会话切换 reset 清掉）——切走再切回时占位/
  // 轮询凭此恢复；assistant/error/sync 收尾时清除。
  chatStore.markInflightTurn(effectiveSid.value, content)
  // 本地发送接管占位——清掉可能残留的切页恢复轮询（streaming 态由
  // watchdog 负责，两套机制不叠加）。
  stopPendingTurnPolling()
  // 传入本轮文本:watchdog 恢复判定「回复已落」的语义锚(见响应处理
  // 分支 pendingWatchdogReload 的 landed 判定)。
  // 缺陷 A 修复（2026-11-23 插队时间线消失家族审计）②：busy 中发送
  // （插队/排队注入）**不重置** watchdog——插队是「注入当前轮」不是新
  // turn，重置会把语义锚换成永不落盘的插队原文（claim 只物化 `[steer]`
  // 行）→ landed 扫描必失配 → 撞旧 assistant 误判已落 → 误重灌杀 busy
  // （真机 2026-09-21 审批挂起 45s 同族根因），同时烧掉原 turn 的恢复
  // 预算。原 turn 的 watchdog 仍在（assistant 未到 clearWatchdog 不发生）
  // 照常守护本轮回复。排队注入同理（暂存非新 turn；其未来轮回复丢失由
  // 人工停止/切页 detectPendingTurn 兜底——排队转正时本 watchdog 早已
  // GIVEUP，无锚错挂面）。hook 注入轮本就 clearWatchdog（P8），busy 注入
  // 跳过重锚后维持该态，无新暴露面。
  if (!busyAtSend) startWatchdog(content)

  // Reset textarea height
  if (chatInput.value) chatInput.value.style.height = 'auto'

  // Send with voice_playback flag if playback is enabled
  // I5：📌 上下文文件（文件树设定）随发送上报 chat.send data.open_files——
  // 后端清洗后注入每轮快照节，模型可见路径、真读仍走 read_file + 安全 8 层。
  // 仅默认聊天模块携带（workflow 等模块 send 语义不同）；未设定不带字段，
  // 老协议零影响。activeModuleData 是发送/历史共用水桶，open_files 只属于
  // 发送——在此单点附加，不进 activeModuleData。
  const sendModuleData = activeModuleData()
  if (isDefaultChat.value && fileTree.currentFile.value) {
    sendModuleData.open_files = [fileTree.currentFile.value]
  }
  // 半开连接吞消息修复（2027-01-01 发送结果诚实化）：send() 返回 false =
  // 未能即时发出（断线/认证窗口，消息进前端 messageQueue 等重连 flush）
  // ——乐观行打「待送达」标记 + 诚实 toast，不再把入队当送达。（sendRaw
  // 对半开僵尸连接返回 true 是前端无法分辨的形态，由 detectPendingTurn
  // 的探测裁决兜底撤回幻影。）
  const deliveredNow = send(content, voicePlayback.value, {
    module: props.module,
    moduleData: sendModuleData,
    media,
  })
  if (!deliveredNow) {
    const msgs = chatStore.messages
    const last = msgs[msgs.length - 1]
    // 只标本次发送的乐观行（会话切换 reset 后尾行可能已不是它）。
    if (last?.optimistic && last.seq === undefined) last.pendingDelivery = true
    toast.warn('网络连接未就绪，消息已排队，连接恢复后自动送达')
  }

  // U7: busy 发送 → 立即拉一次队列快照并轮询，chip 才能出现。
  // 2026-11-03 BUG 修复：轮询不再 gated canQueueWhileBusy——busy 中轮询
  // 同时是 mode 快照的自愈通道（刷新失败后快照恢复 → 发送闸/输入框随之
  // 解锁）。gated 形态下「快照失败 → queueEnabled=false → 轮询不启动 →
  // 快照永不恢复」是死锁环。startPolling 自身幂等（已在轮询则 no-op）。
  // 门控 isDefaultChat（2026-11-18 自查修正；isDefaultChat 判的是 module
  // 而非「主聊天 vs 嵌入」）：module≠chat 的面板（workflow_chat standalone）
  // 其 watch(streaming) 启停臂与 syncInboxMode 全被 isDefaultChat 守卫挡
  // 掉，发送路径一旦启动轮询就挂载期内永无停止路径（每 4s 空转直到卸载）。
  // 旧 canQueueWhileBusy 门（含 isDefaultChat 与项）恰好挡住此路径，翻
  // 「无条件」时漏了这层。module='chat' 的面板（主聊天 + sessionId 嵌入
  // 如 WorkflowAgentGen）有完整停止路径（watch !s 臂 + composable
  // onUnmounted），turn 结束即停，不受此门影响。
  if (isDefaultChat.value) {
    startInboxPolling(effectiveSid.value || '')
    // P4（能力扩展 WS8）：queue_status 徽标同节奏轮询。
    startQueuePolling(effectiveSid.value || '')
  }

  // If dialogue mode is active, reset the accumulation buffer to prevent duplicate send
  if (voiceDialogue.value) {
    request('voice', 'stt_dialogue_reset').catch(() => {})
  }

  // 2026-11-09 滚动批：发送后平滑滚到底回看回复（动画可被滚轮上滚打断，
  // ChatGPT 同语义）；不再强制复位跟随 flag——旧写法把用户在上方的阅读态
  // 一并打掉，之后所有新回复都会拽人。跟随态由 useStickToBottom 统一裁决。
  nextTick(() => scrollToBottomSmooth())
  nextTick(() => {
    chatInput.value?.focus()
  })
}

// F2（2026-10-31 停止按钮 BUG）：「停止中」诚实过渡标记——取消受理后后端
// 要走到检查点（LLM 调用中=立即中断；工具执行中=当前工具/串行批当前工具
// 跑完；并行批=批尾）才实际停，期间 UI 保持 busy 如实反映，停止按钮置灰
// 防重复点击。收尾由后端「已取消」assistant 帧 / error 帧沿既有清账路径
// 完成（busy=false → streaming 消失），本函数不再立即假完成。
// 三轮自查补正：stopping 记会话归属（stoppingSid）——多会话并发时 A 点停止
// 后切到 B，B 自己的在跑任务不该被 A 的过渡态污染（按钮错误置灰点不了）；
// 置灰只对被取消的那个会话生效（stoppingForCurrent）。
const stopping = ref(false)
const stoppingSid = ref<string | null>(null)
const stoppingForCurrent = computed(
  () => stopping.value && stoppingSid.value === effectiveSid.value,
)
let stoppingFallbackTimer: ReturnType<typeof setTimeout> | null = null
function clearStopping() {
  stopping.value = false
  stoppingSid.value = null
  if (stoppingFallbackTimer) {
    clearTimeout(stoppingFallbackTimer)
    stoppingFallbackTimer = null
  }
}
// 收尾帧（assistant「已取消」/ error「已取消（用户中断）」）清 busy →
// streaming 消失 → 按钮卸载；此处同步摘过渡标记，防下次 send 后按钮带残态。
// watch 锚定**被停止会话**的 busy 投影（不锚 effectiveSid——视图切换不该
// 干扰 A 的收尾观察）。
watch(
  () => (stoppingSid.value ? chatStore.isBusy(stoppingSid.value) : false),
  (busy) => {
    if (!busy && stopping.value) clearStopping()
  },
)

function stopGeneration() {
  // stopGeneration only applies to the default chat module (cancels the
  // agent loop). Workflow_chat streams are driven by the workflow engine,
  // not the agent loop, so agent.cancel is a no-op there — we hide the
  // stop button in that case via `showStopButton`.
  // F1（2026-10-31 停止按钮 BUG）：带 session_id 取消——项目会话跑在独立
  // AgentLoop（L6++），不带 session_id 的取消恒落主 loop，项目 loop 的
  // 取消令牌表永远收不到信号 = 停止按钮对项目会话完全失效（任务跑到自然
  // 结束）。后端按 session_id 走 resolve_session_loop 单一裁决点，主/项目
  // 两态都正确路由。空 sid 不传（保持旧 cancel_all 兜底语义）。
  // 点击时刻捕获 sid——timer/回调闭包里一律用捕获值：响应/兜底到期时用户
  // 可能已切走，effectiveSid.value 是执行时刻的值，引用它会误清别的会话
  // 的 busy（捕获值让兜底精确指向被取消的那个会话）。
  const sid = effectiveSid.value
  const cancelData = sid ? { session_id: sid } : {}
  // F2：受理即进入过渡态；后端收尾帧丢失（罕见）时 20s 强制复位兜底，
  // 不加「已停止生成」假行（与 W5 同口径：不确定就不谎报）。
  stopping.value = true
  stoppingSid.value = sid
  if (stoppingFallbackTimer) clearTimeout(stoppingFallbackTimer)
  stoppingFallbackTimer = setTimeout(() => {
    stoppingFallbackTimer = null
    if (stopping.value) {
      clearStopping()
      chatStore.setBusy(sid, false)
      chatStore.clearInflightTurn(sid)
      // 终局 live 缓冲扫除（2026-11-25 BUG：执行态永挂）：后端收尾帧丢失
      // = 不会有 assistant 帧来 flush，残留 pendingWork 让 live 块永挂
      //（模板 v-if 含 pendingWork）。若 turn 实际仍在跑，后续工具事件经
      // ingestWorkToolStart→ensurePendingWork 重建缓冲，自愈无实害。
      chatStore.flushPendingWork()
      chatStore.flushPendingDeliverables()
    }
  }, 20000)
  request('agent', 'cancel', cancelData).then((res) => {
    if (res && res.cancelled > 0) {
      // 受理成功：保持过渡态，收尾交给后端「已取消」帧（检查点语义见上）。
    } else {
      // W5（2026-09-23）：cancelled=0 = 后端没有在跑的轮次——本地点击
      // 的停止意图仍然生效，UI 的 streaming/在飞登记是陈旧态（回复丢失
      // 或早已完成而前端漏了收尾），必须复位，否则停止按钮永远不消失。
      // 不加「已停止生成」系统行——后端确认无在跑轮次，加行是假话。
      clearStopping()
      chatStore.setBusy(sid, false)
      chatStore.clearInflightTurn(sid)
      // 终局 live 缓冲扫除（2026-11-25 同上）：回复早已完成而前端漏了收尾
      // = 不会再有 assistant 帧，残留 pendingWork 让 live 块永挂。
      chatStore.flushPendingWork()
      chatStore.flushPendingDeliverables()
    }
  }).catch(() => {
    // cancel 请求本身失败（网络抖动/网关不可达）：turn 状态未知——先按
    // 用户停止意图终局收口（同上扫 live 缓冲防永挂）；若后端 turn 实际
    // 还在跑，重连/补拉通道的环回放经 ensurePendingWork 重建时间线。
    clearStopping()
    chatStore.setBusy(sid, false)
    chatStore.flushPendingWork()
    chatStore.flushPendingDeliverables()
  })
}

const showStopButton = computed(() => {
  const activeModule = props.module ?? 'chat'
  return activeModule === 'chat'
})

// Voice toolbar toggle functions（2026-11-19 九键全迁：开关函数挪进
// useVoiceControls 单例——资源窗「语音」分节与本组件共用；本组件模板的
// 绑定名不变，经解构继续可用。saveVoiceConfig 的 toolbar_collapsed 退役
// 注记随实现一起迁走）。

function handleKeydown(e: KeyboardEvent) {
  if (e.ctrlKey && e.key === 'Enter') {
    e.preventDefault()
    sendMessage()
    return
  }
  // slash 命令菜单打开时接管导航键（Enter/Tab 选中，↑↓ 移动，Esc 关闭）。
  if (handleSlashKeydown(e)) return
  // @文件引用补全菜单打开时同样接管（与 slash 互斥：'/' 开头 vs '@' 词首）。
  if (handleAtKeydown(e)) return
}

// ---------------------------------------------------------------------------
// 自定义 slash 命令补全（2026-08-29）：输入 / + 名称片段时弹出命令菜单。
// 选中只负责把 "/name 命令" 填进输入框；模板展开在后端 AgentLoop 入口
// （rewrite_custom_command），对所有通道生效。
// ---------------------------------------------------------------------------

const slash = useSlashCommands()
const slashItems = ref<SlashCommand[]>([])
const slashIndex = ref(0)
const slashOpen = computed(() => slashItems.value.length > 0)

watch(() => chatStore.input, input => {
  // 首次输入 / 时静默拉取命令表（失败无补全，不影响输入）。
  if (input.startsWith('/') && !slash.loaded.value) void slash.load()
  slashItems.value = filterSlashCommands(input, slash.commands.value)
  if (slashIndex.value >= slashItems.value.length) slashIndex.value = 0
})

function applySlashCommand(cmd: SlashCommand) {
  // 参数提示以灰字形式预填（用户替换为真实参数）；无参数提示则留一个空格。
  chatStore.input = `/${cmd.name}${cmd.argument_hint ? ' ' + cmd.argument_hint : ' '}`
  slashItems.value = []
  chatInput.value?.focus()
}

function handleSlashKeydown(e: KeyboardEvent): boolean {
  if (!slashOpen.value) return false
  if (e.key === 'ArrowDown') {
    e.preventDefault()
    slashIndex.value = (slashIndex.value + 1) % slashItems.value.length
    return true
  }
  if (e.key === 'ArrowUp') {
    e.preventDefault()
    slashIndex.value = (slashIndex.value - 1 + slashItems.value.length) % slashItems.value.length
    return true
  }
  if (e.key === 'Enter' || e.key === 'Tab') {
    e.preventDefault()
    const cmd = slashItems.value[slashIndex.value]
    if (cmd) applySlashCommand(cmd)
    return true
  }
  if (e.key === 'Escape') {
    slashItems.value = []
    return true
  }
  return false
}

function handleInput(e: Event) {
  const el = e.target as HTMLTextAreaElement
  el.style.height = 'auto'
  el.style.height = Math.min(el.scrollHeight, 150) + 'px'
}

// ---------------------------------------------------------------------------
// @文件引用补全（I2，devtool-upgrade 阶段 3）：输入尾部 `@片段` 时弹 workspace
// 路径列表（后端 fs.complete_path，与 fs_watcher 共用忽略表，≤20 条）。
// 选中把 @token 原位替换为 `@相对路径 `（目录带尾斜杠，续打下一层）；
// #L 行号语法由用户手打（@src/main.rs#L10-20，后端切片）。
// ---------------------------------------------------------------------------

const atItems = ref<string[]>([])
const atIndex = ref(0)
const atTruncated = ref(false)
const atOpen = computed(() => atItems.value.length > 0)
let atDebounce: ReturnType<typeof setTimeout> | null = null

/// 光标前的 `@片段` token（词首 @ 才触发：前一字符是空白/行首——邮箱
/// user@x 不算）。与后端 token 语义同形（非空白非 @ 非反引号）。
/// 未聚焦（含测试环境）视作光标在文本尾。
function currentAtToken(): { prefix: string; start: number } | null {
  const input = chatStore.input
  const el = chatInput.value
  const focused = !!el && document.activeElement === el
  const pos = (focused && el.selectionStart != null) ? el.selectionStart : input.length
  const m = input.slice(0, pos).match(/(^|\s)@([^\s@`]*)$/)
  if (!m) return null
  return { prefix: m[2], start: pos - m[2].length - 1 }
}

watch(() => chatStore.input, () => {
  const tok = currentAtToken()
  if (!tok) {
    atItems.value = []
    // token 消失须同步撤销在途 debounce——否则 150ms 后请求照发、回包把
    // 已关闭的菜单重新弹开（幽灵菜单 + Enter 被拦截吞键）。
    if (atDebounce !== null) {
      clearTimeout(atDebounce)
      atDebounce = null
    }
    return
  }
  if (atDebounce) clearTimeout(atDebounce)
  atDebounce = setTimeout(async () => {
    try {
      const out = await request('fs', 'complete_path', { prefix: tok.prefix })
      // 响应围栏：请求在途期间 token 可能已删除/变更——陈旧回包不得应用。
      // 菜单只是 currentAtToken 的视图（与 syncMissedChat/handleHistoryResponse
      // 的响应围栏同模式：回包应用前先验当前态仍匹配）。
      const cur = currentAtToken()
      if (!cur || cur.prefix !== tok.prefix) return
      atItems.value = (out?.paths as string[] | undefined) ?? []
      atTruncated.value = !!(out?.truncated)
      atIndex.value = 0
    } catch {
      // 失败臂同围栏：陈旧失败不得清掉新 token 刚填的菜单。
      const cur = currentAtToken()
      if (!cur || cur.prefix !== tok.prefix) return
      atItems.value = [] // 补全失败静默——不影响输入
    }
  }, 150)
})

function applyAtCompletion(path: string) {
  const tok = currentAtToken()
  if (!tok) {
    atItems.value = []
    return
  }
  const input = chatStore.input
  const end = tok.start + 1 + tok.prefix.length
  chatStore.input = input.slice(0, tok.start) + '@' + path + ' ' + input.slice(end)
  atItems.value = []
  nextTick(() => {
    chatInput.value?.focus()
    const caret = tok.start + 1 + path.length + 1
    chatInput.value?.setSelectionRange(caret, caret)
  })
}

function handleAtKeydown(e: KeyboardEvent): boolean {
  if (!atOpen.value) return false
  if (e.key === 'ArrowDown') {
    e.preventDefault()
    atIndex.value = (atIndex.value + 1) % atItems.value.length
    return true
  }
  if (e.key === 'ArrowUp') {
    e.preventDefault()
    atIndex.value = (atIndex.value - 1 + atItems.value.length) % atItems.value.length
    return true
  }
  if (e.key === 'Enter' || e.key === 'Tab') {
    e.preventDefault()
    const p = atItems.value[atIndex.value]
    if (p) applyAtCompletion(p)
    return true
  }
  if (e.key === 'Escape') {
    atItems.value = []
    return true
  }
  return false
}

function renderCodeBlocks() {
  nextTick(() => {
    if (chatMessages.value) {
      chatMessages.value.querySelectorAll('pre code:not(.hljs)').forEach((block) => {
        hljs.highlightElement(block as HTMLElement)
      })
    }
  })
}

// initVoiceState（2026-11-19 迁 useVoiceControls 单例，幂等；调用时机留在
// 本组件：WS ready / 会话切换钩子在这边，资源窗挂载时也各自调一次）。

// Scroll listener for history
let scrollHandler: (() => void) | null = null

function setupScrollListener() {
  scrollHandler = () => {
    const container = chatMessages.value
    if (!container) return
    if (container.scrollTop <= 50 && chatStore.hasMoreHistory && !chatStore.historyLoading && chatStore.historyLoaded) {
      loadHistory()
    }
  }
}

// Watch WS status
const unwatchStatus = watch(wsStatus, (val) => {
  // F-B（2026-09-04 四轮盲审）：standalone 只是自管连接状态展示，不等于
  // 不要历史——旧分支把整个 body 跳过，独立聊天页永远是空会话（仅新消息
  // 可见）。连接建立拉历史 + 断连复位 streaming 两态通用。
  if (props.standalone) {
    if (val === 'connected' && (!chatStore.historyLoaded || historyLoadFailed.value)) {
      loadHistory()
    } else if (val === 'connected' && chatStore.historyLoaded) {
      // L2：重连（非首连）→ 断线补拉而非整页重载。
      syncMissedChat()
    }
    if (val === 'disconnected' && streaming.value) {
      chatStore.setBusy(effectiveSid.value, false)
    }
    return
  }
  appStore.connected = val === 'connected'
  // BUG 2026-09-21 ③：失败态（timeout 清了 historyLoading 的在飞假象）也
  // 触发重连重拉——此前条件只看 historyLoaded，重连时若原请求蒸发，
  // 这里的 loadHistory 会被入口守卫挡掉（historyLoading 假象残留）或因
  // 条件不满足而不发，空壳视图没有自愈入口。
  if (val === 'connected' && (!chatStore.historyLoaded || historyLoadFailed.value)) {
    loadHistory()
  } else if (val === 'connected' && chatStore.historyLoaded) {
    // L2：重连（非首连）→ 断线补拉而非整页重载。
    syncMissedChat()
  }
  // Reset streaming flag on disconnect to prevent stuck UI
  if (val === 'disconnected' && streaming.value) {
    chatStore.setBusy(effectiveSid.value, false)
  }
  // 断连期间轮询重拉无意义——停掉；重连后 loadHistory 会重新 detect。
  if (val === 'disconnected' && pendingTurn.value) {
    stopPendingTurnPolling()
  }
  if (val === 'connected') {
    initVoiceState()
    syncInboxMode()
    syncAgentMode()
    syncSessionEffort()
  }
})

// U7: streaming 结束 → 停轮询并刷新一次（队列里剩余条数清零/被消费）。
// streaming 开始 → 启动轮询（2026-11-03 BUG 自愈兜底）：busy-send 之外的
// busy 形态（steer 注入、IM 通道发起、页面刷新时已在跑的 turn）也要有
// mode 快照活水——否则那些路径下快照一旦失败同样永久锁死且无人再拉。
// startPolling 幂等（busy-send 路径已启动则 no-op）。
const unwatchStreaming = watch(streaming, (s) => {
  if (!isDefaultChat.value) return
  if (s) {
    startInboxPolling(effectiveSid.value || '')
    startQueuePolling(effectiveSid.value || '')
  } else {
    stopInboxPolling()
    stopQueuePolling()
    syncInboxMode()
  }
})

// Multi-session: when the active conversation id changes, reset the chat
// state and reload that conversation's history (backend routes by session_id).
// D-3：监听 effectiveSid 而非裸 currentId——嵌入宿主（sessionId 钉死）时
// 全局选中切换不再触发本面板 reset/重拉（视图锚定自己的会话）；props 变化
// （宿主重绑，如 draft_apply 后落到正式会话）同样走这条切换链。
const unwatchSession = watch(
  effectiveSid,
  (newId, oldId) => {
    if (!isDefaultChat.value || newId === oldId) return
    // 七轮复查（2027-01-01）：watchdog 定时器跨切换存活是串扰缺口——切换
    // watch 此前只清 pendingWatchdogReload 旗标（reload 未发时旗标置位无
    // 意义），定时器本体不清。串扰链：A 发送武装 watchdog → A 轮静默
    // （半开/纯 LLM 长调用，pendingWork=null 续期臂失明）→ 用户切到 B 且
    // B 忙 → onWatchdog 开火读的是 B 的 streaming、reloadLatest 拉的是 B
    // 的历史、landed 判定拿 A 的 watchdogSentContent 在 B 磁盘里扫锚——
    // B 尾部恰有同文 user 行（「继续」/「run tests」类高频同文）→ 误判
    // landed → 对 B 做 mid-turn replaceMessages + setBusy(B,false)：B 活轮
    // 被打成假空闲（停止按钮消失、busy 中发送的 steer 语义被绕过——正是
    // 2026-11-23 缺陷 C「假空闲比假忙碌危险」同族）；无锚则续查烧穿放弃臂
    // ——A 的「长时间未见回复」toast 打在 B 的观看上下文。清点须在 P4
    // 早退分支之前：切回已加载会话同样是切换动作（watchdog 属于刚离开的
    // 会话）。A 的恢复职责移交 pending-turn 轮询（切回时 detect 兜底，
    // busy 中 sync 每拍补拉，回复落盘 4s 内可见——快于 watchdog 的 45s）。
    clearWatchdog()
    // P4（2026-09-21）：同会话免重拉——已完整载入（newId === loadedHistorySid
    // 且 historyLoaded）或在飞的正是本会话历史（loadingHistorySid === newId，
    // 响应围栏与渲染目标都是 newId）：跳过 reset+重拉。会话相关的模式
    // 徽标仍要对齐。此时不动 inFlightHistory（在飞的正是本会话，要放行）。
    if (
      newId &&
      ((newId === loadedHistorySid && chatStore.historyLoaded) ||
        newId === loadingHistorySid ||
        // 刚由本面板发送链 create() 的会话（launcher/未选中态发送即锚定，
        // 2026-09-26）：服务端历史在首条消息落盘前必为空，reset 会毁掉
        // 尚未落盘的本地回显，loadHistory 纯多余——无条件跳过。消费即清，
        // 防陈旧标记误杀日后对该会话的正常重拉。
        newId === sessionStore.justCreatedSid)
    ) {
      if (newId === sessionStore.justCreatedSid) sessionStore.justCreatedSid = null
      // M6-fix：全新会话建立行号锚——服务端 jsonl 为空，视图内（含发送链
      // 先行的本地回显）user/assistant 行即第 0..n-1 行。不建锚则本轮全部
      // live 行无 rowIndex，回退/重新生成按钮组首轮恒不渲染。
      chatStore.anchorFreshSession()
      syncInboxMode()
      syncAgentMode()
      syncSessionEffort()
      return
    }
    // HD：换会话 → 作废全部在飞历史请求（旧会话响应迟到时被围栏丢弃）。
    // 草稿随会话走（2026-11-07）：旧会话草稿入表、新会话草稿出表——reset()
    // 不再碰 input（后台全量重建路径共用该入口，不得抹用户草稿）。
    chatStore.carryInput(oldId, newId)
    inFlightHistory.clear()
    // 分支旗标一并作废（组件实例级残留）：所属请求已被上面 clear 作废，
    // 不清则新会话首个历史响应会被 resync/watchdog 分支误消费——包括
    // setBusy(effectiveSid,false) 误清新会话的在飞 busy。
    pendingResync = false
    pendingWatchdogReload = false
    // 换会话 → 旧会话的切页恢复轮询随之作废（新会话历史落地后重新 detect）。
    stopPendingTurnPolling()
    // BUG 2026-09-21 ③：旧会话的加载失败态不带到新会话。
    resetHistoryLoadFailure()
    chatStore.reset()
    lastChatSeq = 0 // L2：换会话 → 补拉游标归零（seq 是会话内单调的）
    thinkStreamActive = false // 旧会话思考流旗标不带到新会话（reset 已清缓冲）
    resetChatFollow() // 换会话 → 跟随态回初值、未读清零（2026-11-09 滚动批）
    resetActivityLag() // 旧会话的 activity 残留状态（lag 游标/重试链/在途 timer）不带到新会话
    // BUG-20261213-003：📌 文件上下文是即时意图（useFileTreePanel 注释自述
    // 「刷新即清比带陈旧路径诚实」）——旧会话钉的路径不带到新会话，否则
    // A 会话的 open_files 静默注入 B 会话每轮上下文。
    fileTree.currentFile.value = null

    if (newId && wsStatus.value === 'connected') {
      // 2026-11-07 侧栏新建→秒发竞速修复之二（FF chat e2e 全量实录）：已知
      // 零消息会话（乐观行恒 0；服务端 list 计数=jsonl 行数，0 即服务端必空）
      // 跳过 loadHistory——空拉唯一可能的「产出」是空响应回填，抹掉切换竞速
      // 窗口内的本地回显（发送链 settle 续体的 echo 晚于本 watch 的 reset）。
      // 与 justCreated 跳过分支同款建行号锚（reset 已把锚置 null，不补则
      // 首轮回显/live 行不编号，回退按钮组首轮恒不渲染）。计数未知/非零
      // 维持既有重拉。
      const targetRow = sessionStore.sessions.find((s) => s.id === newId)
      if (targetRow?.messageCount === 0) {
        chatStore.anchorFreshSession()
      } else {
        loadHistory()
      }
    }
    syncInboxMode()
    syncAgentMode()
    syncSessionEffort()
  },
)

onMounted(() => {
  onMessage(handleWSMessage)
  setupScrollListener()
  // L2：SSE resync 提示 → 会话全量刷新兜底（缺口滑出重放窗口/网关重启）。
  onSSE('resync', onSSEResync)
  // P8：多端同会话感知信号 → 落后端防抖全量刷新（见 onChatActivity）。
  onSSE('chat.activity', onChatActivity)

  // v3 chat 槽委托桥：真实管线入口（sendMessage/stopGeneration）供皮肤
  // chat-send / chat-stop 动作调用。仅默认聊天模块注册（嵌入面板不抢桥，
  // 后注册覆盖语义会把主聊天页的皮肤动作路由进工作流会话）。
  if (isDefaultChat.value) {
    registerChatBridge({ send: sendMessage, stop: stopGeneration, addFiles: addImageFiles })
    // effort 探针标记（probe 二期）：默认模型 effort_marks 拉取（失败=
    // 空标记诚实不标，不打扰聊天主链路）。
    void loadEffortMarks()
  }

  // Non-default module (e.g., workflow_chat) must NOT share conversation
  // state with a prior chat session in the same tab — reset before binding.
  // input 也不共享（reset 已不碰 input，模块边界显式清）。
  const activeModule = props.module ?? 'chat'
  if (activeModule !== 'chat') {
    chatStore.clearInput()
    chatStore.reset()
  }

  nextTick(() => {
    scrollToBottom()
    if (chatMessages.value && scrollHandler) {
      chatMessages.value.addEventListener('scroll', scrollHandler)
    }
    // 滚动跟随接线（scroll/wheel 监听 + 内容 ResizeObserver 贴底）。
    attachScrollFollow()
    // 键入即聚焦（2026-11-09 焦点批）：document 级 keydown 路由。
    document.addEventListener('keydown', onGlobalKeydown)
  })

  // 未读计数（2026-11-09 滚动批）：不在底部时新增消息计未读（回底浮钮
  // 徽标）；首元素位移（前插历史/全量重灌）= 历史装载语义，不计。
  watch(
    () => [chatStore.messages.length, chatStore.messages[0]] as const,
    ([n, first], [o, oldFirst]) => {
      if (n <= o || first !== oldFirst) return
      if (!chatFollow.value) unreadBelow.value += n - o
    },
  )

  // If not standalone, check if we need to connect
  if (!props.standalone) {
    const token = auth.token
    if (token) {
      connect(null, token)
    }
  }
  // justCreatedSid 只服务于「挂载中面板」发送链的 create→watcher 交接；
  // 若会话是在面板卸载窗口内经侧栏新建的，重挂载时本函数的初始加载会正常
  // 拉历史——陈旧标记必须在此消费掉，否则日后切走再切回该会话会被
  // watcher 误判为「刚建空会话」而跳过重拉（2026-09-26 修复件）。
  sessionStore.justCreatedSid = null
  // F-B：历史首拉对两种模式一致——standalone 的 connect 由 auth store 在
  // 登录时完成，挂载时可能已 connected（watcher 不回放旧值，这里直接查）。
  if (wsStatus.value === 'connected' && !chatStore.historyLoaded && !chatStore.historyLoading) {
    loadHistory()
  } else if (wsStatus.value === 'connected' && chatStore.historyLoaded && isDefaultChat.value) {
    // 路由卸载重挂载补偿：离开聊天页（如切到定时/Skills 再回来）期间
    // ChatPanel 被卸载，messageHandler 随之移除——卸载窗口内晚到的
    // receive 帧无人接收而丢失（后端 session_log 照常落盘）。Pinia store
    // 是全局单例、historyLoaded 残留 true，重挂载若跳过重载，视图就停留
    // 在旧数据（直到手动 F5 整页刷新）。重挂载即强制全量重拉（与
    // onSSEResync 同链：reset + 补拉游标归零 + loadHistory），丢帧窗口闭合。
    resetHistoryLoadFailure()
    chatStore.reset()
    lastChatSeq = 0
    loadHistory()
  }

  // Initialize voice toolbar state after WS is ready
  if (wsStatus.value === 'connected') {
    initVoiceState()
  }

  // U7: 挂载时拉一次 inbox 模式（失败则保守按 reject 处理）。
  syncInboxMode()

  // F1: 挂载时对齐一次真实模式（徽标初值 build 是保守猜测）。
  syncAgentMode()
  syncSessionEffort()
  // M5: 常驻条初拉 + 30s 兜底轮询（refreshUsage 内部自带 default-chat 守卫）。
  refreshUsage()
  usagePollTimer = setInterval(refreshUsage, 30000)

  // 2026-11-12「⋯」消息菜单：右键菜单互斥登记（右键事件开头统一回调关
  // 本菜单）+ Esc 关闭（capture）。卸载对称注销。
  // 2026-11-13 右键菜单贡献项：文件链接「复制路径/打开所在目录」同批装卸。
  const unregisterMsgMenuCloser = registerCloser(closeMsgMenu)
  const unregisterCtxItems = registerContextMenuItems(fileLinkMenuItems)
  window.addEventListener('keydown', onMsgMenuKeydown, true)
  onMsgMenuCleanup = () => {
    unregisterMsgMenuCloser()
    unregisterCtxItems()
    window.removeEventListener('keydown', onMsgMenuKeydown, true)
  }
})

onUnmounted(() => {
  if (chatMessages.value && scrollHandler) {
    chatMessages.value.removeEventListener('scroll', scrollHandler)
  }
  detachScrollFollow()
  // 2026-11-12「⋯」菜单：互斥登记 + Esc listener 对称注销。
  if (onMsgMenuCleanup) {
    onMsgMenuCleanup()
    onMsgMenuCleanup = null
  }
  document.removeEventListener('keydown', onGlobalKeydown)
  removeMessageHandler(handleWSMessage)
  offSSE('resync', onSSEResync)
  offSSE('chat.activity', onChatActivity)
  // v3 chat 槽委托桥注销（与注册同门控——嵌入面板卸载不得清主面板注册）。
  if (isDefaultChat.value) {
    unregisterChatBridge()
  }
  // BUG 2026-09-21 ③：卸载清自动重试定时器（残留会在下个实例外开火）。
  clearHistoryRetryTimer()
  // BUG-20261213-002：卸载对称清安全超时 + 在飞历史表——死实例残留回调
  // 曾复活重试链全局钉 historyLoading，静默吞掉新实例的历史加载。
  if (historySafetyTimer !== null) {
    clearTimeout(historySafetyTimer)
    historySafetyTimer = null
  }
  // page 类在飞的孤儿旗标一并清：响应只会到死实例（handler 已摘）/被新
  // 实例围栏丢弃，没有任何活路径能再清它——不清则挂载首拉的
  // `!historyLoading` 守卫与重连 watch 的 loadHistory 入口守卫双双被钉死
  // （reset 只在会话切换补偿里清，两条挂载路径不经过它）。
  const hadPageInFlight = [...inFlightHistory.values()].some((e) => e.kind === 'page')
  if (hadPageInFlight) {
    chatStore.historyLoading = false
  }
  inFlightHistory.clear()

  clearPartialExpiry()
  // chat_dirty 补拉节流 timer 同理清（残留 timer 在卸载后开火会跑旧实例
  // 的 syncMissedChat 闭包——W4 审计同款纪律）。
  if (chatDirtySyncTimer !== null) {
    clearTimeout(chatDirtySyncTimer)
    chatDirtySyncTimer = null
  }
  if (activityDebounce !== null) {
    clearTimeout(activityDebounce)
    activityDebounce = null
  }
  // W4（2026-10-14 审计）：卸载清 watchdog 定时器与 @ 补全 debounce——
  // 与上同理，残留 timer 在下个实例外开火（onWatchdog 读新实例的
  // streaming/ref 状态可能误触 reloadLatest 重灌；at 补全回包写新实例
  // 的 atItems）。
  clearWatchdog()
  if (atDebounce !== null) {
    clearTimeout(atDebounce)
    atDebounce = null
  }
  // F2 兜底 timer 同族清理（W4 纪律，2026-11-06 审计）：stopGeneration 的
  // 20s 强制复位兜底若跨卸载存活，会在死闭包上开火——stopping 在旧闭包里
  // 恒 true（其清除者收尾帧处理与 busy watch 都随实例销毁），于是对捕获
  // sid 盲写全局 busy 表 + 清在飞登记：后端仍在工具检查点等待的在跑轮
  // （工具 >20s 是常态）被提前显示为空闲，同会话 20s 窗口内新发 turn 的
  // 占用态也被误杀。busy 的收尾归各会话自己的收尾帧/断连复位，卸载后
  // 代清越俎代庖；clearStopping 同步摘过渡态 + 取消 timer。
  clearStopping()
  unwatchStatus()
  unwatchSession()
  unwatchStreaming()
  unwatchUsage()
  // 切页恢复轮询随组件卸载终止（重挂载时 loadHistory 重新 detect）。
  stopPendingTurnPolling()
  if (usagePollTimer) {
    clearInterval(usagePollTimer)
    usagePollTimer = null
  }
  // 离开 chat 页时停掉活跃的 STT 会话，避免后端 orphan 后再回来 "already running" 卡死
  // （组件重挂载后 voiceDictation 是新 ref=false，但后端会话还在跑 → 重启报错 → 永远起不来）
  if (voiceDictation.value) {
    request('voice', 'stt_to_input_stop').catch(() => {})
  }
  if (voiceDialogue.value) {
    request('voice', 'stt_dialogue_stop').catch(() => {})
  }
  if (voicePlayback.value) {
    request('voice', 'tts_playback_stop').catch(() => {})
  }
})
</script>

<template>
  <div class="page-chat" :class="{ 'nb-launcher-mode': launcherMode }">
    <!-- H2: todo 清单面板（todowrite 实时刷新 + 进会话拉取）。会话锚定本面板
         effectiveSid（2026-09-24 串扰修复：嵌入面板钉死会话，不得显示全局
         选中会话的清单——曾因此渲染进工作流「对话生成」）。 -->
    <TodoPanel v-if="isDefaultChat" :session-id="effectiveSid" />

    <!-- v3 chat 槽：皮肤声明 chat 槽时整区替换消息流+输入区（发送/停止经
         委托桥走 ChatPanel 真实管线）；仅默认聊天模块生效（workflow_chat
         等嵌入面板不被皮肤接管、不抢委托桥）；无槽 = 内置渲染原样。 -->
    <SkinSlot v-if="isDefaultChat && skinHasSlot('chat')" name="chat" />
    <template v-else>
    <!-- Messages -->
    <!-- 消息区包裹层（2026-11-25 拽底循环修复）：relative 定位上下文——
         回到底部浮钮悬浮于此层（滚动容器之外），滚动容器的 MutationObserver
         观察子树从此只含内容节点。flex 纵列 + min-height:0 保持
         .chat-messages 的 flex:1 + overflow-y:auto 滚动语义不变（三处宿主
         有界高度契约照旧作用于 .page-chat 根）。 -->
    <div class="chat-messages-wrap">
    <div ref="chatMessages" class="chat-messages" @click="onChatAreaClick">
      <!-- History loading indicator -->
      <div v-if="chatStore.historyLoading" class="history-loading" style="text-align: center; padding: 8px; color: var(--text-muted); font-size: var(--text-xs);">
        <span class="spinner" style="width:14px;height:14px;border-width:2px;vertical-align:middle;"></span>
        <span style="vertical-align:middle;"> 加载历史消息...</span>
      </div>

      <!-- 皮肤槽位：主页启动器（空会话时品牌 + 场景标签；结构引擎渲染） -->
      <SkinSlot v-if="launcherMode" name="launcher" />

      <!-- Welcome message -->
      <!-- BUG 2026-09-21 ③：历史加载失败态优先于欢迎语——空视图与「会话本
           来就空」不可区分是本案空壳视图的直接成因；显式给失败态 + 手动
           重试入口（自动重试见 loadHistory 的 timeout 分支）。 -->
      <div v-if="chatStore.messages.length === 0 && historyLoadFailed" class="message assistant">
        <div class="message-avatar">NB</div>
        <div class="message-content">
          <div class="message-bubble">
            <p>⚠️ 历史消息加载失败（网络或服务暂不可达）。数据并未丢失。</p>
            <button class="btn btn-secondary btn-sm" type="button" @click="manualReloadHistory">重新加载历史</button>
          </div>
        </div>
      </div>
      <div v-else-if="chatStore.messages.length === 0 && !launcherMode" class="message assistant">
        <div class="message-avatar">NB</div>
        <div class="message-content">
          <div class="message-bubble">
            <!-- L6++：项目会话欢迎语 chip（组头同源联结的项目名） -->
            <div v-if="activeProjectName" class="project-chip">⟦{{ activeProjectName }}⟧</div>
            <p>{{ props.titleOverride || '你好！我是 NemesisBot。有什么可以帮助你的吗？' }}</p>
          </div>
        </div>
      </div>

      <!-- 插话注入注记行（2026-11-21 二次改版）+ message 中途回复注记行
           （2026-12-07 接线批）整行隐藏：注记已并入 work 时间线（「LLM
           返回的过程」内渲染落点），独立注记行不再露出；行保留在 messages
           数组（jsonl 占行锚/对齐合并数学不动），仅显示面归零（v-show
           display:none，不占布局）。 -->
      <div
        v-for="(msg, idx) in chatStore.messages"
        :key="idx"
        v-show="!isSteerInjectNote(msg) && !isMidReplyNote(msg)"
        class="message"
        :class="msg.role"
      >
        <!-- A4（2026-11-19 头像语义）：过程行（压缩注记/系统通知）不渲染
             头像——头像只属于答案，过程一律细条。 -->
        <div v-if="!isProcessRow(msg)" class="message-avatar">{{ getAvatar(msg.role) }}</div>
        <div class="message-content">
          <!-- 2026-10-30 Work 时间线：本 turn 的「叙述+工具」交错过程折叠块
               （历史行 work 键 / 实时 flush 挂载双路；默认收起，点开回看）。 -->
          <WorkTimelineBlock v-if="msg.work" :work="msg.work" />
          <!-- 压缩注记徽标（2026-11-09 徽标化）：压缩过程注记与工具调用同族的
               折叠小徽标（--info 蓝系），替代旧蓝底长文 system 条。三路同源
               （实时帧/历史行/sync 事件 note_kind + 旧数据前缀兜底）。
               compaction_start = 进行中动画徽标（竖条流动，不落盘）——用户
               一眼看出「在解决问题」；完成回执/assistant 到场即被扫除换装。
               静态注记折叠单行截断，点击展开全文。 -->
          <div
            v-if="isCompactNote(msg)"
            class="compact-note"
            :class="{ running: isCompactNoteRunning(msg), expanded: expandedCompactNotes.has(msg) }"
            :title="isCompactNoteRunning(msg) ? undefined : msg.content"
            @click="!isCompactNoteRunning(msg) && toggleCompactNote(msg)"
          >
            <template v-if="isCompactNoteRunning(msg)">
              <span class="compact-note-bars" aria-hidden="true"><i></i><i></i><i></i><i></i></span>
              <span class="compact-note-label">{{ compactNoteLabel(msg) }}</span>
              <!-- 已压缩时长（2026-11-09 用户需求）：徽标文字末尾实时计时 -->
              <span class="compact-note-timer">{{ compactElapsedLabel() }}</span>
            </template>
            <template v-else>
              <span class="compact-note-glyph" aria-hidden="true">🗜️</span>
              <span class="compact-note-label">{{ compactNoteLabel(msg) }}</span>
            </template>
          </div>
          <!-- 限流进度徽标（2026-11-20）：429 重试进度（后端 note_kind=
               rate_limit，role=system 投影，瞬态不落盘）渲染为压缩徽标同族
               折叠小徽标 + 倒计时（帧 wait 秒起本地递减，归零「重试中…」，
               新进度帧重置）。终局回复到场扫除。 -->
          <div
            v-else-if="isRateLimitNote(msg)"
            class="compact-note rate-limit-note"
            :title="msg.content"
          >
            <span class="compact-note-glyph" aria-hidden="true">⏳</span>
            <span class="compact-note-label">{{ compactNoteLabel(msg) }}</span>
            <span class="compact-note-timer">{{ rateLimitTailLabel(msg) }}</span>
          </div>
          <!-- 忙碌回执徽标（2026-11-20 插话打断感修复）：⚡ 插话已接收 /
               ⏳ 排队 / ⏳ /compact /clear 忽略 / ⏳ 派发忽略——后端
               note_kind=busy_receipt，role=system 投影，瞬态不落盘。徽标化
               后完成语义分支不触发（busy/停止按钮存活），终局回复到场
               统一扫除（单条 AI 回复消化插话+原任务）。静态灰系折叠
               徽标，无倒计时（title 带全文）。 -->
          <div
            v-else-if="isBusyReceiptNote(msg)"
            class="compact-note busy-receipt-note"
            :title="msg.content"
          >
            <span class="compact-note-glyph" aria-hidden="true">{{ msg.content.startsWith('⚡') ? '⚡' : '⏳' }}</span>
            <span class="compact-note-label">{{ compactNoteLabel(msg).replace(/^[⚡⏳]\s*/, '') }}</span>
          </div>
          <!-- 系统通告注记徽标（2026-11-21 幻影通告根治）：busy 期间 stash 的
               系统通告（后台任务完成/events/durable loop/审批续行）在轮边界
               合并注入的注记（note_kind=bg_notice，role=system 投影 + system
               行落盘占行锚）。压缩注记同族折叠小徽标，点击展开全文。 -->
          <div
            v-else-if="isBgNoticeNote(msg)"
            class="compact-note"
            :class="{ expanded: expandedCompactNotes.has(msg) }"
            :title="msg.content"
            @click="toggleCompactNote(msg)"
          >
            <span class="compact-note-glyph" aria-hidden="true">🔔</span>
            <span class="compact-note-label">{{ compactNoteLabel(msg).replace(/^🔔\s*/, '') }}</span>
          </div>
          <!-- 回退注记条（2026-12-31 toast 持久对位面）：rewind/redo 机体提交
               成功后后端落盘 note_kind=rewind system 行，随历史重载/回退后
               resync/撤销回退后 resync 三路自然到场，刷新一致。常显细条
               （不折叠——折叠就失去「长久可见」的存在意义），多行文本原样
               展示（恢复/删除明细逐行），左侧绿系竖条呼应回退成功 toast。
               撤销回退时后端把本行随回退区间一并截掉。 -->
          <div v-else-if="isRewindNote(msg)" class="rewind-note" :title="msg.content">
            <span class="rewind-note-glyph" aria-hidden="true">↩</span>
            <span class="rewind-note-text">{{ msg.content }}</span>
          </div>
          <!-- 内部注入行通知条（2026-11-16 系统注入消息渲染成用户气泡 BUG；
               2026-11-21 msg_class A2 kind-aware）：role=user 的内部注入行
               （Notice 通告四族 + Instruction 指令四族 + 旧章兼容行）渲染
               折叠单行徽标条，明确区分于真人发言——内部消息永不渲染成用户
               气泡（A2 拍板 MUST）。Notice = 虚线通知条 / Instruction =
               实线指令徽标行（family 变体类）；kind 图标+类别词查表，未知
               slug 优雅兜底 ⚙。点击展开全文（与压缩注记徽标同款
               expandedCompactNotes 复用）。 -->
          <div
            v-else-if="isSystemNotice(msg)"
            class="system-notice"
            :class="[systemNoticeFamily(msg), { expanded: expandedCompactNotes.has(msg) }]"
            :title="msg.content"
            @click="toggleCompactNote(msg)"
          >
            <span class="system-notice-glyph" aria-hidden="true">{{ systemNoticeGlyph(msg) }}</span>
            <span class="system-notice-tag">{{ systemNoticeLabel(msg) }}</span>
            <span class="system-notice-text">{{ msg.content }}</span>
          </div>
          <div v-else class="message-bubble">
            <div v-if="msg.role === 'assistant'" class="markdown-body" v-html="getRenderedHtml(msg)"></div>
            <!-- 长用户消息折叠（2026-11-20）：超阈值默认 max-height 截断 +
                 底部渐隐（mask-image），「展开全文/收起」按钮切换。短消息
                 按钮不渲染（isLongUserMessage false），渲染零变化。 -->
            <template v-else>
              <div class="message-text" :class="{ 'user-collapsed': isUserMessageCollapsed(msg) }">{{ msg.content }}</div>
              <button
                v-if="isLongUserMessage(msg)"
                type="button"
                class="msg-collapse-toggle"
                @click="toggleUserMessage(msg)"
              >{{ isUserMessageCollapsed(msg) ? '展开全文' : '收起' }}</button>
            </template>
            <span v-if="msg.imageCount" class="msg-image-chip" title="消息附带图片">📷 {{ msg.imageCount }}</span>
          </div>
          <!-- N5: 本 turn 的交付物卡片（present_files 登记，「该看什么」产物
               指引；实时 push + 历史映射双路挂载，与 file_changes 变更映射
               并列不重叠）。路径只读展示（引用不落字节）。 -->
          <div v-if="msg.deliverables && msg.deliverables.length" class="deliverables">
            <div class="deliverables-header">📦 交付物 · {{ msg.deliverables.length }}</div>
            <div class="deliverables-list">
              <div
                v-for="(d, di) in msg.deliverables"
                :key="di"
                class="deliverable-item"
                :title="d.path"
              >
                <span class="deliverable-title">{{ d.title || deliverableFileName(d.path) }}</span>
                <span v-if="d.note" class="deliverable-note">{{ d.note }}</span>
                <span class="deliverable-path">
                  {{ d.path }}
                  <!-- 2026-11-18 交付物定位链接：fs.reveal（文件管理器打开
                       所在目录并选中该文件；explorer /select + 前台看门）。
                       与右键菜单 revealLinkDir 同函数——路径按会话根解析
                       （项目会话落项目目录），相对/绝对后端解析阶梯同源。 -->
                  <a
                    class="deliverable-open"
                    href="#"
                    title="在文件管理器中打开所在目录并选中该文件"
                    @click.prevent="revealLinkDir(d.path)"
                  >📂 打开所在目录</a>
                </span>
              </div>
            </div>
          </div>
          <div class="message-time">
            <span>{{ formatTime(msg.timestamp) }}</span>
            <span v-if="msg.role === 'assistant' && modelBadge(msg.model)" class="model-badge">{{ modelBadge(msg.model) }}</span>
            <!-- 集群续行归属（2026-09-23）：干活的是远端 worker 节点——徽章与
                 模型徽章并列（模型徽章说的是转述文本由哪个主节点模型生成）。
                 复用 model-badge 低对比基调 + 降不透明度区分。 -->
            <span v-if="msg.role === 'assistant' && msg.sourceNode" class="model-badge node-badge">节点 {{ msg.sourceNode }}</span>
            <!-- 2027-01-01 待送达徽标（半开连接吞消息修复）：sendRaw 返回
                 false（断线/认证窗口入队）时给乐观行打的诚实标记——消息
                 进了前端队列尚未到达服务器，重连后送达。认领盖章（seq 落
                 行）或行被撤回后自然消失。 -->
            <span v-if="msg.pendingDelivery && msg.seq === undefined" class="badge pending-delivery-badge">⏳ 待送达</span>
            <!-- E2: 并发回执徽章（排队/插话），紧跟模型徽章。
                 用 .badge 基类不用 .model-badge——后者源码序靠后会盖掉徽章配色。 -->
            <span v-if="concurrencyBadge(msg)" class="badge concurrency-badge" :class="concurrencyBadge(msg)!.cls">{{ concurrencyBadge(msg)!.label }}</span>
            <!-- 2026-11-12 会话分叉入口（PLAN 234）：回退按钮组收编为「⋯」
                 三点菜单（rewind 项语义/确认护栏零变化 + assistant 行
                 「从此分叉」直达 fork）。菜单本体 Teleport to body
                 （fixed 定位不受消息气泡 overflow 裁剪影响）；与全局右键
                 菜单互斥单开。 -->
            <span v-if="rewindActions(msg).length" class="msg-actions">
              <button
                class="msg-menu-trigger"
                :class="{ active: msgMenuFor === msg.rowIndex }"
                title="更多操作"
                @click.stop="toggleMsgMenu(msg, $event)"
              >
                ⋯
              </button>
              <Teleport to="body">
                <template v-if="msgMenuFor === msg.rowIndex">
                  <div
                    class="msg-menu-overlay"
                    @click="closeMsgMenu"
                    @wheel.passive="closeMsgMenu"
                    @contextmenu.prevent="closeMsgMenu"
                  />
                  <div
                    class="msg-menu"
                    :style="{ left: msgMenuPos.x + 'px', top: msgMenuPos.y + 'px' }"
                    @contextmenu.prevent="closeMsgMenu"
                  >
                    <button
                      v-for="a in msgMenuActions(msg)"
                      :key="a.label"
                      class="msg-menu-item"
                      :title="a.title"
                      :disabled="rewinding || a.disabled"
                      @click="runMsgMenuAction(a)"
                    >
                      <svg class="msg-menu-icon" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path :d="a.icon" /></svg>
                      <span class="msg-menu-label">{{ a.label }}</span>
                    </button>
                  </div>
                </template>
              </Teleport>
            </span>
          </div>
        </div>
      </div>

      <!-- Typing indicator -->
      <!-- pendingTurn：切页恢复的「处理中」占位——历史尾部悬空 user 行时复用
           同款 typing-indicator（AI 仍在处理，assistant 行落盘后自动补上）。
           2026-10-30：过程可见面 = WorkTimelineBlock live 态（实时 push 与
           work_current 恢复共用 pendingWork 缓冲；新内容到达 grown 事件贴底）。
           A4（2026-11-19 头像语义）：整行是过程视图（进行中的工作），无头像
           ——头像只属于答案，assistant 回复行落地时才出现。
           B2：workRestoring = 切回恢复期（work_current 回包落地前）占位行也
           可见，内部渲染「恢复中」骨架，不裸等。 -->
      <div
        v-if="streaming || pendingTurn || chatStore.pendingWork || chatStore.liveThinking || chatStore.pendingDeliverables.length || chatStore.workRestoring"
        class="message assistant process-live"
      >
        <div class="message-content">
          <!-- live 态时间线：执行中展开实时滚动；回复落地时随缓冲 flush
               卸载，由落地消息上的折叠块接棒。live-thinking = B3 流式思考
               增量卡（边想边长出来；轮发布后折叠进 rounds，本卡让位）。 -->
          <WorkTimelineBlock
            v-if="chatStore.pendingWork"
            :work="chatStore.pendingWork"
            :live-thinking="chatStore.liveThinking"
            :steer-live-text="chatStore.steerLiveText"
            live
            @grown="scrollToBottomIfNear()"
          />
          <!-- B2（2026-11-19 切换恢复整改）：恢复期骨架——work_current 快照
               采纳前的空白窗不裸等；快照一旦采纳即让位（v-else-if 挂在
               WorkTimelineBlock 的 v-if 上）。null 盲区（后端查无快照）不解
               骨架，轮询下一拍继续；停轮（回复到场/死轮清算）统一收口复位。 -->
          <div v-else-if="chatStore.workRestoring" class="work-restoring">
            <span class="typing-indicator"><span></span><span></span><span></span></span>
            <span class="work-restoring-text">正在恢复过程视图…</span>
          </div>
          <!-- N5: 登记已到、回复帧未到的交付物（push 先于回复帧的窗口期
               实时可见；回复落地时 flush 挂载，与 toolCards 同语义）。 -->
          <div v-if="chatStore.pendingDeliverables.length" class="deliverables">
            <div class="deliverables-header">📦 交付物 · {{ chatStore.pendingDeliverables.length }}</div>
            <div class="deliverables-list">
              <div
                v-for="(d, di) in chatStore.pendingDeliverables"
                :key="di"
                class="deliverable-item"
                :title="d.path"
              >
                <span class="deliverable-title">{{ d.title || deliverableFileName(d.path) }}</span>
                <span v-if="d.note" class="deliverable-note">{{ d.note }}</span>
                <span class="deliverable-path">
                  {{ d.path }}
                  <a
                    class="deliverable-open"
                    href="#"
                    title="在文件管理器中打开所在目录并选中该文件"
                    @click.prevent="revealLinkDir(d.path)"
                  >📂 打开所在目录</a>
                </span>
              </div>
            </div>
          </div>
          <div v-if="streaming || pendingTurn" class="message-bubble">
            <!-- BUG 2026-09-21 ①：pendingTurn（切回会话）时限流重试实时态
                 可见——文案与实时帧同口径；无快照（非限流/查询不可用）退化为
                 转圈。streaming（本地发送）不显示——重试进度已有实时帧。 -->
            <template v-if="pendingTurn && retryStatus">
              <div class="retry-status-text">
                <!-- label 按真类（上游限流/上游过载，2026-10-13）；旧后端无 label 字段回落「上游限流」。
                     等待秒数 = retrySecs 本地秒级递减（2026-11-17 倒计时滚动，基准每拍由后端 remaining_secs 重置）。 -->
                ⏳ {{ retryStatus.label || '上游限流' }}（{{ retryStatus.model }}），第 {{ retryStatus.retry }}/{{ retryStatus.max_retries }} 次重试，等待 {{ retrySecs }} 秒…
              </div>
            </template>
            <div class="typing-indicator"><span></span><span></span><span></span></div>
          </div>
        </div>
      </div>

    </div>

    <!-- 回到底部浮钮（2026-11-09 滚动批）：放弃跟随时浮在可视区底缘（DSH
         ui-chat 同语义），点击平滑回底；徽标 = 离底期间落下的新消息数（回底
         即清零）。
         2026-11-25 拽底循环修复：浮钮从滚动容器内部迁出（sticky → wrap 层
         absolute 悬浮）——旧位置下 follow 翻转的 v-if 插拔本身是滚动容器的
         childList 突变，喂给 useStickToBottom 的 MutationObserver → stick()
         把上滚用户拽回底部（自触发循环，实机帧级 trace 实锤，见 BUG 文档）。
         观察子树从此只含内容节点，UI 状态 chrome 不再参与贴底判定。 -->
    <div v-if="!chatFollow" class="back-to-bottom-wrap">
      <button class="back-to-bottom" type="button" title="回到底部" @click="scrollToBottomSmooth()">
        <span v-if="unreadBelow > 0" class="btt-unread">{{ unreadBelow > 99 ? '99+' : unreadBelow }}</span>
        <span class="btt-arrow">↓</span>
      </button>
    </div>
    </div>

    <!-- Toolbar（2026-11-19 九键全迁：有 ChatView 资源窗注入面（resourcesCtl
         在场）时工具栏整个不渲染——九键搬进资源窗对应分节（会话工具/放行
         开关/语音），竖向空间还给消息流；standalone chat / workflow 挂载面
         无资源窗，工具栏保留原样。launcher 启动器模式不渲染——首屏只留
         品牌 + 输入盒；归模板管而非皮肤 CSS display:none：scoped display:flex
         与 :where 基线同特异性且后加载会赢回，2026-09-26 案例） -->
    <div v-if="!resourcesCtl && !launcherMode" class="voice-toolbar">
      <!-- 单行兜底（2026-11-19 九键全迁后本工具栏只在无资源窗挂载面出现）：
           9 键（构建/插队｜放行三开关｜语音四键）~820px 单行放得下；
           flex-wrap 兜底更窄列（项目会话）。 -->
      <button
        v-if="isDefaultChat"
        class="voice-btn mode-btn"
        :class="{ 'mode-plan': chatStore.agentMode === 'plan' }"
        :title="chatStore.agentMode === 'plan'
          ? '计划模式：文件修改类工具已停用（plans/ 目录写入放行）。点击切回构建模式（/build）'
          : '构建模式：全量工具。点击切换到计划模式（/plan），AI 只读代码出计划'"
        @click="toggleAgentMode"
      >
        <span class="mode-mark">{{ chatStore.agentMode === 'plan' ? '📋' : '🛠' }}</span>
        {{ chatStore.agentMode === 'plan' ? '计划' : '构建' }}
      </button>
      <!-- G3 思考强度下拉 / L4 分享 / 委派三键已迁资源窗「会话工具」分节
           （2026-11-19 拆分迁移：低频配置键不再占输入框近邻；状态单例
           useComposerTools 共享，弹窗渲染仍在文件尾部） -->
      <button
        v-if="steerEnabled"
        class="voice-btn steer-btn"
        title="一键插队：给输入加 ⚡ 标记，agent 忙碌时立即送达当前轮"
        @click="prefixSteer"
      >
        <span class="steer-mark">⚡</span>
        插队
      </button>
      <!-- 历史重发（/history 同款浮层）：检查本会话用户历史消息，
           填入输入框修改后发送或按原文直接重发 -->
      <button
        class="voice-btn history-btn"
        :disabled="!effectiveSid"
        title="历史重发：检查本会话用户历史消息，选中可编辑重发（/history）"
        @click="showHistoryPicker = true"
      >
        🕘 历史重发
      </button>
      <!-- Full Access 放行开关（2026-09-20 用户裁决；运行时态，
           Agent 重启后自动关闭）——与设置页【编辑器】TAB 同一状态 -->
      <button
        v-if="isDefaultChat"
        class="voice-btn editor-full-btn"
        :class="{ active: fullAccess }"
        :disabled="!editorAvailable"
        title="Full Access（运行时开关，重启失效）：项目目录内文件操作全放行；项目目录外读/执行/网络/系统放行；项目外写删仍需审批；自毁硬拦不被绕过"
        @click="toggleFullAccess"
      >
        ⚡ Full Access
      </button>
      <button
        v-if="isDefaultChat"
        class="voice-btn editor-ext-btn"
        :class="{ active: externalWrite }"
        :disabled="!fullAccess"
        title="外部写删放行（依赖 Full Access）：项目目录外的写入/删除也放行。两开关全开 = 真·全放（真沙盒仍兜底）"
        @click="toggleExternalWrite"
      >
        外部写删
      </button>
      <!-- 会话级全部放行（2026-10-24 长任务无人值守计划）：作用域是当前
           会话（持久 sidecar，重启自动恢复），所有安全审批卡自动放行；
           硬拒绝与急停不受影响 -->
      <button
        v-if="isDefaultChat"
        class="voice-btn session-allow-btn"
        :class="{ active: sessionAllowActive }"
        :disabled="!sessionAllowAvailable || !effectiveSid"
        title="会话全部放行（本会话持久）：本会话所有安全审批自动放行（含高危）；硬拒绝与急停不受影响；长任务无人值守用，用完记得关"
        @click="toggleSessionAllow"
      >
        🔓 全部放行
      </button>
      <button
        class="voice-btn"
        :class="{ active: voiceDictation }"
        :disabled="!sttReady"
        :title="sttReady ? '听写：说话内容追加到输入框' : '请先在语音通道页启用 STT 引擎'"
        @click="toggleDictation"
      >
        <svg class="voice-btn-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
          <path d="M17 3a2.85 2.83 0 1 1 4 4L7.5 20.5 2 22l1.5-5.5Z"/>
          <path d="m15 5 4 4"/>
          <rect x="3" y="13" width="7" height="8" rx="1"/>
        </svg>
        听写
      </button>
      <button
        class="voice-btn"
        :class="{ active: voiceDialogue }"
        :disabled="!sttReady"
        :title="sttReady ? '语音对话：说话后自动发送给 AI' : '请先在语音通道页启用 STT 引擎'"
        @click="toggleDialogue(effectiveSid || undefined)"
      >
        <svg class="voice-btn-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
          <path d="M12 2a3 3 0 0 0-3 3v7a3 3 0 0 0 6 0V5a3 3 0 0 0-3-3Z"/>
          <path d="M19 10v2a7 7 0 0 1-14 0v-2"/>
          <line x1="12" x2="12" y1="19" y2="22"/>
        </svg>
        语音对话
      </button>
      <button
        class="voice-btn"
        :class="{ active: voicePlayback }"
        :disabled="!ttsReady"
        :title="ttsReady ? '语音播放：AI 回复自动朗读' : '请先在语音通道页启用 TTS 引擎'"
        @click="togglePlayback"
      >
        <svg class="voice-btn-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
          <polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5"/>
          <path d="M15.54 8.46a5 5 0 0 1 0 7.07"/>
          <path d="M19.07 4.93a10 10 0 0 1 0 14.14"/>
        </svg>
        语音播放
      </button>
      <button
        v-if="isDefaultChat"
        class="voice-btn"
        :class="{ active: voiceRealtime }"
        :disabled="!sttReady || !ttsReady"
        :title="sttReady && ttsReady ? '实时语音：语音对话中后端接力播放回复（TTS）、说话即打断（需 AEC）。流式识别/口播清洗等子开关见语音通道页「实时语音」小节，热生效无需重启' : '请先在语音通道页启用语音识别与语音合成引擎（实时语音依赖 STT + TTS 双引擎）'"
        @click="toggleRealtime"
      >
        <svg class="voice-btn-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
          <path d="M13 2 3 14h9l-1 8 10-12h-9l1-8z"/>
        </svg>
        实时语音
      </button>
    </div>

    <!-- U7 inbox visibility: queued/steer chip + steer input hint -->
    <div v-if="streaming && queuedTotal > 0" class="queue-chip" :class="{ full: queueFull }">
      ⏳ agent 处理中，已排队 {{ queuedTotal }} 条（其中插队 {{ inboxStatus?.next_step ?? 0 }}）<template v-if="queueFull"> · 队列已满</template>
    </div>
    <!-- P4（能力扩展 WS8）：queue_status 徽标——steer/followUp 分队列计数
         （数据源 chat.queue_status；任一队列非空且 agent 处理中时显示）。 -->
    <div v-if="streaming && hasQueued" class="queue-badge">
      <span v-if="steerCount > 0" class="qb-steer" title="插队（steer）队列条数——下一轮 LLM 调用前注入当前轮">⚡插队 {{ steerCount }}</span>
      <span v-if="followUpCount > 0" class="qb-followup" title="排队（followUp）队列条数——当前轮结束后依次处理">⏭排队 {{ followUpCount }}</span>
    </div>
    <!-- BUG-3（2026-10-23）：失败待续状态条——错误轮后任务状态可见 + 一键从断点继续 -->
    <div v-if="lastTurnFailed" class="failed-strip">
      <span class="failed-text">⚠ 上一轮异常中止，任务未完成（上文正文已保留，可直接继续）</span>
      <button class="failed-continue-btn" title="发送继续指令，从断点接着做" @click="continueFailedTurn">▶ 从断点继续</button>
    </div>
    <!-- BUG-20261217-018：撤销回退条——回退成功（redoable）后亮起；redo 栈
         无深度查询面，条按会话粘滞、空栈点击由后端诚实报错承接 -->
    <div v-if="isDefaultChat && redoAvailable" class="redo-strip">
      <span class="redo-text">↩ 最近一次回退可撤销（对话与文件将恢复到回退前）</span>
      <button class="redo-btn" title="撤销最近一次消息级回退（sessions.redo）" :disabled="rewinding" @click="doRedoRewind">↩ 撤销回退</button>
    </div>
    <!-- F1: 计划模式常驻条（工具栏可折叠，安全相关状态需要始终可见） -->
    <div v-if="isDefaultChat && chatStore.agentMode === 'plan'" class="plan-strip">
      📋 计划模式：文件修改类工具已停用（plans/ 目录写入放行）— 点击{{ resourcesCtl ? '右侧资源窗「构建/计划」' : '上方徽标' }}或发送 /build 切回
    </div>
    <!-- Full Access 放行常驻条（安全相关状态始终可见，plan-strip 同款） -->
    <div v-if="fullAccess" class="editor-strip">
      <template v-if="externalWrite">⚡ Full Access + 外部写删：全放行中（exec 由真沙盒兜底；自毁硬拦仍生效）— 点击{{ resourcesCtl ? '右侧资源窗「放行开关」' : '上方按钮' }}或设置页【编辑器】关闭</template>
      <template v-else>⚡ Full Access：项目内全放行 + 项目外读/执行/网络/系统放行（项目外写删仍审批）— Agent 重启后自动关闭</template>
    </div>
    <!-- 会话级全部放行常驻条（无人值守时安全状态必须始终可见） -->
    <div v-if="sessionAllowActive" class="editor-strip session-allow-strip">
      🔓 全部放行中（本会话）：已自动批准 {{ allowAllBySession[effectiveSid ?? '']?.count ?? 0 }} 条 — 硬拒绝与急停不受影响；长任务跑完请在{{ resourcesCtl ? '右侧资源窗「放行开关」' : '上方按钮' }}关闭
    </div>
    <!-- 语音激活常驻条（2026-11-19 九键全迁：语音开关住资源窗后，工具栏
         不在场的挂载面靠这条看见「语音还开着」——所有激活形态并列表述） -->
    <div v-if="voiceDictation || voiceDialogue || voicePlayback || voiceRealtime" class="editor-strip voice-strip">
      🎙 语音激活：{{ [
        voiceDictation ? '听写' : null,
        voiceDialogue ? '语音对话' : null,
        voicePlayback ? '语音播放' : null,
        voiceRealtime ? '实时语音' : null,
      ].filter(Boolean).join(' / ') }} —— 开关在{{ resourcesCtl ? '右侧资源窗「语音」分节' : '上方工具栏' }}
    </div>
    <div v-if="showSteerHint" class="steer-hint">
      ⚡ 将以插队（steer）模式发送，立即送达当前轮
    </div>

    <!-- 子代理活动胶囊（2026-11-06 胶囊化改造，D1c 挂载点从 turn 级瞬态块
         迁至 composer strip lane——live 容器只放 live 数据，终态行归消息流
         WorkTimelineBlock；后台 spawn 在轮次结束后仍持续可见）。 -->
    <SubagentDrawer :session-sid="effectiveSid || ''" />

    <!-- M5+B4: 会话级 context 构成条（2026-11-09 展示面设计定稿 §7：左固定
         文案框 + 右全宽进度条；条 100% = 窗口、竖线 = 压缩线；文案框 hover
         弹 §7.2 文字明细；turn 完成即刷 + 30s 兜底） -->
    <div v-if="isDefaultChat && ctxPct !== null" class="usage-strip">
      <template v-if="ctxBreakdown">
        <span
          class="usage-text"
          :class="{ hot: usageHot, over: usageOver }"
          @mouseenter="usageTipEnter"
          @mouseleave="usageTipLeave"
        >
          <span v-if="ctxAnchor" class="usage-anchor-mark">{{ anchorMark }}</span
          >{{ ctxPct }}% context<template v-if="sessCost !== null && sessCost > 0">
            · <span class="usage-cost">{{ fmtCost(sessCost) }}</span></template
          ><span v-if="usageOverLimit" class="usage-over-limit">超限</span>
          <span v-if="usageTipShow" class="usage-tip">
            <!-- 行首段色块：与构成条段色一一对应（复用 usage-seg-* 背景类，
                 配色单一真相源；chip 不带基类 .usage-seg，不吃缝隙/高度规则） -->
            <span v-for="row in usageTipRows" :key="row.key" class="usage-tip-row">
              <button
                type="button"
                class="usage-tip-chip"
                :class="`usage-seg-${row.key}`"
                :title="`查看${row.label}全文`"
                @click="openPromptSegment(row.key)"
              ></button>
              <span class="usage-tip-label">{{ row.label }}</span>
              <span class="usage-tip-val">{{ row.val }}</span>
              <span class="usage-tip-bar">{{ row.bar }}</span>
            </span>
            <span class="usage-tip-sep"></span>
            <span class="usage-tip-row usage-tip-head">
              <span>{{ usageTipHead }}</span>
              <span class="usage-anchor-mark">{{ anchorMark }}</span>
            </span>
            <span class="usage-tip-row usage-tip-win">{{ usageTipWindow }}</span>
          </span>
        </span>
        <span class="usage-bar" :class="{ compacting: compactionRunning }">
          <span
            v-for="seg in usageSegments"
            :key="seg.key"
            class="usage-seg"
            :class="`usage-seg-${seg.key}`"
            :style="{ width: seg.pct + '%' }"
          />
          <!-- 空闲段（设计定稿 §7.1 第五段 · 空闲）：低对比铺满剩余 -->
          <span class="usage-seg usage-seg-free" :style="{ width: freeSegPct + '%' }" />
          <!-- 压缩点竖线（trigger 在窗口刻度上的位置） -->
          <span
            v-if="ctxTriggerPct !== null"
            class="usage-trigger-line"
            :style="{ left: ctxTriggerPct + '%' }"
          />
        </span>
      </template>
      <template v-else>
        <!-- 旧后端/无 breakdown：M5 原样回落（pct_trigger 优先文案徽标） -->
        <span class="usage-ctx" :class="{ hot: ctxPct >= 80 }"
          ><span v-if="ctxAnchor" class="usage-anchor-mark">{{ anchorMark }}</span
          >{{ ctxPct }}% context</span
        >
        <template v-if="sessCost !== null && sessCost > 0"> · <span class="usage-cost">{{ fmtCost(sessCost) }}</span></template>
      </template>
    </div>

    <!-- Input -->
    <div
      class="chat-input-area"
      :class="{ 'drag-over': dragOver }"
      @dragover="onDragOver"
      @dragleave="onDragLeave"
      @drop="onDrop"
    >
      <!-- T8 多模态：待发送图片附件 chips -->
      <div v-if="pendingImages.length || uploadingImages > 0" class="attach-chips">
        <span v-for="(p, i) in pendingImages" :key="p.id" class="attach-chip" :title="p.path">
          🖼 {{ p.name }}
          <button class="attach-chip-x" title="移除" @click="removePendingImage(i)">×</button>
        </span>
        <span v-if="uploadingImages > 0" class="attach-chip uploading">
          <span class="spinner" style="width:12px;height:12px;border-width:2px;"></span>
          上传中…
        </span>
      </div>
      <!-- I4: 折叠粘贴 chips（点击展开预览原文；发送时占位符还原为全文） -->
      <div v-if="activePasteIds.length" class="paste-chips">
        <span
          v-for="id in activePasteIds"
          :key="id"
          class="paste-chip"
          :class="{ open: expandedPastes.has(id) }"
          :title="expandedPastes.has(id) ? '点击收起' : '点击展开查看粘贴内容'"
          @click="togglePasteExpand(id)"
        >
          📋 Pasted {{ pasteSizeLabel(pastedTexts.get(id) ?? '') }} #{{ id }}
        </span>
      </div>
      <template v-for="id in activePasteIds" :key="'pv-' + id">
        <pre v-if="expandedPastes.has(id)" class="paste-preview">{{ pastedTexts.get(id) }}</pre>
      </template>
      <!-- slash 命令补全菜单 -->
      <div v-if="slashOpen" class="slash-menu">
        <div
          v-for="(c, i) in slashItems"
          :key="c.name"
          class="slash-item"
          :class="{ active: i === slashIndex }"
          @mousedown.prevent="applySlashCommand(c)"
          @mouseenter="slashIndex = i"
        >
          <span class="slash-item-name">/{{ c.name }}</span>
          <span class="slash-item-desc">{{ c.description }}</span>
          <span v-if="c.argument_hint" class="slash-item-hint">{{ c.argument_hint }}</span>
        </div>
      </div>
      <!-- @文件引用补全菜单（I2）：复用 slash-menu 样式 -->
      <div v-if="atOpen" class="slash-menu">
        <div
          v-for="(p, i) in atItems"
          :key="p"
          class="slash-item"
          :class="{ active: i === atIndex }"
          @mousedown.prevent="applyAtCompletion(p)"
          @mouseenter="atIndex = i"
        >
          <span class="slash-item-name">{{ p }}</span>
          <span v-if="atTruncated && i === atItems.length - 1" class="slash-item-hint">更多未列出…</span>
        </div>
      </div>
      <button
        class="attach-btn"
        title="附带图片（也可粘贴或拖拽进来）"
        :disabled="streaming && !canQueueWhileBusy"
        @click="pickImages"
      >
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" width="18" height="18">
          <path d="m21.44 11.05-9.19 9.19a6 6 0 0 1-8.49-8.49l8.57-8.57A4 4 0 1 1 18 8.84l-8.59 8.57a2 2 0 0 1-2.83-2.83l8.49-8.48"/>
        </svg>
      </button>
      <input
        ref="imageFileInput"
        type="file"
        accept="image/png,image/jpeg,image/webp,image/gif"
        multiple
        hidden
        @change="onImageFilesChosen"
      >
      <textarea
        ref="chatInput"
        :placeholder="props.placeholderOverride || '输入消息... (Ctrl+Enter 发送)'"
        rows="1"
        v-model="chatStore.input"
        @keydown="handleKeydown"
        @input="handleInput"
        @paste="onPaste"
        :disabled="streaming && !canQueueWhileBusy"
      ></textarea>
      <!-- P4（能力扩展 WS8）：发送三态选择器（默认立即）。queue/steer 模式
           才有意义（reject 模式 busy 发送直接被拒）；插队选项仅 steer 模式
           放出（queue 模式下 `!` 会被后端当普通消息排队，不提供假插队）。
           2026-11-24 三键迁移资源窗：注入面在场（resourcesCtl）时选择器
           让位资源窗「发送方式」卡（九键全迁同款门控），standalone chat
           页无注入面保留原 UI。 -->
      <div
        v-if="isDefaultChat && queueEnabled && !resourcesCtl"
        class="send-mode-sel"
        role="radiogroup"
        aria-label="发送方式"
      >
        <button
          class="sm-opt"
          :class="{ active: sendMode === 'now' }"
          type="button"
          :title="nowTitle"
          @click="sendMode = 'now'"
        >{{ nowLabel }}</button>
        <button
          v-if="steerOptionAvailable"
          class="sm-opt sm-steer"
          :class="{ active: sendMode === 'steer' }"
          type="button"
          title="插队（steer）：发送时自动加 ⚡ 标记，agent 处理中时立即送达当前轮（工具间隙即中断剩余工具）"
          @click="sendMode = 'steer'"
        >⚡插队</button>
        <button
          class="sm-opt sm-queue"
          :class="{ active: sendMode === 'queue' }"
          type="button"
          title="排队（followUp）：发送时剥掉插队标记（⚡/!），agent 处理中时在本轮结束后处理"
          @click="sendMode = 'queue'"
        >⏭排队</button>
      </div>
      <!-- 2026-11-24 三键迁移资源窗：资源窗收起时，非默认发送方式以只读
           小徽标留守输入框旁（状态可见性不依赖资源窗展开；展开态不渲染
           ——真值面归资源窗「发送方式」卡）；点击重开资源窗修改。 -->
      <button
        v-if="sendModeBadgeVisible"
        class="send-mode-badge"
        type="button"
        :title="sendMode === 'steer'
          ? '当前发送方式：插队（发送时自动加 ⚡ 标记，agent 忙碌时立即送达当前轮）。点击打开会话资源窗修改'
          : '当前发送方式：排队（发送时剥掉插队标记，agent 忙碌时在本轮结束后处理）。点击打开会话资源窗修改'"
        @click="openResourcesPanel"
      >{{ sendModeBadgeLabel }}</button>
      <!-- 批 2 第二轮横扫补齐（2026-11-20）：刷新/切走切回的恢复态（悬空
           user 行占位轮询）此前不亮停止按钮——注入轮在该形态下同样只能干等。
           pendingTurn 态并入亮起条件即可：stopGeneration 按 session_id 路由
           agent.cancel 本就与 busy 无关；取消受理/完成/estop 三收口走既有
           帧链（Done assistant 帧 → receive 分支 detectPendingTurn 即停轮）。
           不置 busy 的原因：恢复态置位后 detectPendingTurn 幂等重入会落
           streaming 分支撤掉恢复轮询，busy 状态机三处清算都得跟着补——
           v-if 扩条件是零纠缠等价解。watchdog 本职场景（回复已落盘帧丢失）
           尾部是 assistant，不进 pendingTurn，不受影响。 -->
      <button v-if="(streaming || pendingTurn) && showStopButton" class="btn btn-stop" :disabled="stoppingForCurrent" @click="stopGeneration" :title="stoppingForCurrent ? '停止中…（等待当前步骤到检查点）' : '停止生成'">
        <svg viewBox="0 0 24 24" fill="currentColor" width="16" height="16">
          <rect x="6" y="6" width="12" height="12" rx="2"/>
        </svg>
      </button>
      <button v-if="!streaming || canQueueWhileBusy" class="btn btn-primary" @click="sendMessage()" :disabled="(!chatStore.input.trim() && !pendingImages.length) || uploadingImages > 0">
        发送
      </button>
      <span v-else-if="!showStopButton" class="btn btn-primary btn-disabled-workflow" title="工作流执行中，无法中断">
        执行中...
      </span>
      <!-- 皮肤 sidebar 槽自带会话历史（结构皮肤），此开关无意义；
           CSS-only 包 / 无皮肤时正常显示 -->
      <button
        v-if="!skinHasSlot('sidebar')"
        class="toolbar-toggle"
        :class="{ active: sessionStore.showSidebar }"
        @click="sessionStore.toggleSidebar()"
        :title="sessionStore.showSidebar ? '隐藏会话列表' : '显示会话列表'"
      >
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" width="18" height="18">
          <rect x="3" y="4" width="18" height="16" rx="2" />
          <line x1="9" y1="4" x2="9" y2="20" />
        </svg>
      </button>
      <!-- 提案 C（2026-11-19）：原【收起工具栏】按钮改为【打开/收起资源窗】
           ——单行工具栏无折叠语义，这个位置的开关给了资源窗（状态机在
           ChatView，经 RESOURCES_PANEL_CTL 注入；无 ChatView 挂载面不渲染） -->
      <button
        v-if="resourcesCtl"
        class="toolbar-toggle"
        :class="{ active: resourcesCtl.open.value }"
        @click="resourcesCtl.toggle()"
        :title="resourcesCtl.open.value ? '收起资源窗' : '打开资源窗'"
      >
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
          <rect x="3" y="4" width="18" height="16" rx="2" />
          <line x1="15" y1="4" x2="15" y2="20" />
        </svg>
      </button>
    </div>
    </template>
    <!-- L4 会话分享弹窗 -->
    <ShareModal
      v-if="showShare && effectiveSid"
      :session-id="effectiveSid"
      @close="showShare = false"
    />
    <!-- 角色目录与客户端委派（2026-09-28）：委派弹窗 -->
    <DelegateDialog
      v-if="showDelegate && effectiveSid"
      :session-id="effectiveSid"
      @done="onDelegateDone"
      @close="showDelegate = false"
    />
    <!-- 历史重发浮层（/history、资源窗「会话工具」、旧工具栏三入口） -->
    <HistoryPickerModal
      v-if="showHistoryPicker && effectiveSid"
      :session-id="effectiveSid"
      @close="showHistoryPicker = false"
      @fill="onPickerFill"
      @send="onPickerSend"
    />
  </div>
</template>

<style scoped>
/* ===== 2026-11-09 滚动/焦点/选择批 ===== */

/* 消息区包裹层（2026-11-25 拽底循环修复）：浮钮的 relative 定位上下文；
   flex 纵列 + min-height:0 让 .chat-messages 的 flex:1 + overflow-y:auto
   滚动语义与迁移前完全一致。 */
.chat-messages-wrap {
  position: relative;
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
}

/* 回到底部浮钮：absolute 悬浮在包裹层（滚动容器之外）底缘——放弃跟随时
   浮在可视区底缘（DSH ui-chat 同语义）。
   2026-11-25 拽底循环修复：从滚动容器内部（sticky 零高度包裹）迁出——
   旧位置下 follow 翻转的 v-if 插拔是滚动容器 childList 突变，喂给
   useStickToBottom 的 MutationObserver → stick() 形成自触发拽底循环
   （上滚净位移零、视图钉死在底部）。迁出后观察子树只含内容节点。 */
.back-to-bottom-wrap {
  position: absolute;
  bottom: 16px;
  left: 0;
  right: 0;
  display: flex;
  justify-content: center;
  z-index: 6;
  pointer-events: none;
}
.back-to-bottom {
  pointer-events: auto;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 6px 16px;
  border: 1px solid var(--border);
  border-radius: var(--radius-full);
  background: var(--surface);
  color: var(--text-secondary);
  font-size: var(--text-xs);
  cursor: pointer;
  box-shadow: 0 2px 8px rgba(0, 0, 0, 0.18);
}
.back-to-bottom:hover {
  color: var(--text);
  border-color: var(--border-light);
}
.btt-unread {
  min-width: 18px;
  height: 18px;
  padding: 0 5px;
  border-radius: var(--radius-full);
  background: var(--accent);
  color: #ffffff;
  font-size: var(--text-xs);
  line-height: 18px;
  text-align: center;
  font-weight: 600;
}
.btt-arrow {
  font-size: var(--text-sm);
  line-height: 1;
}

/* 时间行与徽章是 chrome 元素——拖选复制正文不应混入时间戳/徽标文本。 */
.chat-messages .message-time,
.chat-messages .msg-image-chip {
  user-select: none;
}

/* 浏览器原生滚动锚定交给 useStickToBottom 统一裁决（前插历史走
   scrollHeight delta 补偿，跟随时走 MutationObserver 贴底），避免双份
   补偿互相打架。 */
.chat-messages {
  overflow-anchor: none;
}

/* L6++：项目 chip（欢迎语上方；弱化徽标，不做高亮以免与消息气泡争焦点） */
.project-chip {
  display: inline-block;
  font-size: var(--text-xs);
  color: var(--text-secondary);
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 10px;
  padding: 1px 8px;
  margin-bottom: 6px;
}
/* U7 inbox visibility */
.queue-chip {
  padding: 4px 12px;
  font-size: var(--text-xs);
  color: var(--text-secondary);
  background: var(--surface);
  border-top: 1px solid var(--border);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.queue-chip.full {
  color: #dc3545;
}
/* P4（能力扩展 WS8）：发送区三态选择器（立即 / ⚡插队 / ⏭排队）——
   attach-btn/voice-btn 同款词汇：细边框胶囊 + xs 字号 + active 反色。 */
.send-mode-sel {
  display: inline-flex;
  align-items: center;
  gap: 2px;
  align-self: flex-end;
  padding: 2px;
  border: 1px solid var(--border);
  border-radius: var(--radius-md);
  background: var(--bg-primary);
}
.sm-opt {
  padding: 8px 10px;
  font-size: var(--text-xs);
  border: none;
  border-radius: calc(var(--radius-md) - 2px);
  background: transparent;
  color: var(--text-secondary);
  cursor: pointer;
  transition: all 0.15s;
  white-space: nowrap;
  line-height: 1;
}
.sm-opt:hover:not(.active):not(:disabled) {
  color: var(--accent);
}
.sm-opt.active {
  background: var(--accent);
  color: #fff;
}
.sm-opt:disabled {
  opacity: 0.4;
  cursor: not-allowed;
}
/* 2026-11-24 三键迁移资源窗：输入框旁只读小徽标（资源窗收起时的发送方式
   可见性）——sm-opt 同族视觉（xs 字号胶囊），非 active 态弱化呈现 + hover
   提示可点开资源窗。 */
.send-mode-badge {
  align-self: flex-end;
  padding: 4px 8px;
  font-size: var(--text-xs);
  border: 1px solid var(--border);
  border-radius: var(--radius-md);
  background: var(--bg-primary);
  color: var(--text-secondary);
  cursor: pointer;
  white-space: nowrap;
  line-height: 1.2;
  transition: all 0.15s;
}
.send-mode-badge:hover {
  color: var(--accent);
  border-color: var(--accent);
}
/* P4：queue_status 徽标——queue-chip 同款条形布局，双队列分段着色
   （steer 用 accent 与 steer-btn 呼应，followUp 用次级文本色）。 */
.queue-badge {
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 4px 12px;
  font-size: var(--text-xs);
  background: var(--surface);
  border-top: 1px solid var(--border);
  white-space: nowrap;
  overflow: hidden;
}
.queue-badge .qb-steer {
  color: var(--accent);
}
.queue-badge .qb-followup {
  color: var(--text-secondary);
}
/* F1: plan/build 模式徽标 + 计划模式常驻条 */
.mode-btn.mode-plan {
  color: #e6a23c;
  border-color: #e6a23c;
}
.plan-strip {
  padding: 4px 12px;
  font-size: var(--text-xs);
  color: #e6a23c;
  background: var(--surface);
  border-top: 1px solid var(--border);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
/* Full Access 放行常驻条（安全相关状态始终可见，plan-strip 同款） */
.editor-strip {
  padding: 4px 12px;
  font-size: var(--text-xs);
  color: #e6a23c;
  background: var(--surface);
  border-top: 1px solid var(--border);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
/* 会话级全部放行常驻条（无人值守安全可见性；绿色=放行态辨识色） */
.session-allow-strip {
  color: #67c23a;
}
/* BUG-3（2026-10-23）：失败待续状态条（plan-strip 同款布局，错误色） */
.failed-strip {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 4px 12px;
  font-size: var(--text-xs);
  color: #f56c6c;
  background: var(--surface);
  border-top: 1px solid var(--border);
}
.failed-strip .failed-text {
  flex: 1;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.failed-strip .failed-continue-btn {
  flex-shrink: 0;
  padding: 2px 10px;
  font-size: var(--text-xs);
  color: #f56c6c;
  background: transparent;
  border: 1px solid #f56c6c;
  border-radius: 4px;
  cursor: pointer;
}
.failed-strip .failed-continue-btn:hover {
  color: #fff;
  background: #f56c6c;
}
/* BUG-20261217-018：撤销回退条（failed-strip 同款布局，中性色） */
.redo-strip {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 4px 12px;
  font-size: var(--text-xs);
  color: var(--text-secondary, #909399);
  background: var(--surface);
  border-top: 1px solid var(--border);
}
.redo-strip .redo-text {
  flex: 1;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.redo-strip .redo-btn {
  flex-shrink: 0;
  padding: 2px 10px;
  font-size: var(--text-xs);
  color: var(--text-secondary, #909399);
  background: transparent;
  border: 1px solid var(--border);
  border-radius: 4px;
  cursor: pointer;
}
.redo-strip .redo-btn:hover:not(:disabled) {
  color: var(--text-primary, #e5eaf3);
  border-color: var(--text-secondary, #909399);
}
.redo-strip .redo-btn:disabled {
  opacity: 0.5;
  cursor: not-allowed;
}
/* M5: 会话级 context/cost 常驻条 */
/* B4（2026-11-09 设计定稿 §7）：一行 = 左固定文案框 + 右全宽进度条。 */
.usage-strip {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 4px 12px;
  font-size: var(--text-xs);
  color: var(--text-muted);
  background: var(--surface);
  border-top: 1px solid var(--border);
  white-space: nowrap;
}
/* 左侧固定文案框（hover 弹明细）；警示/越线变色 */
.usage-text {
  position: relative;
  flex-shrink: 0;
  cursor: default;
}
.usage-text.hot {
  color: #e6a23c;
}
.usage-text.over {
  color: #f56c6c;
  font-weight: 600;
}
.usage-over-limit {
  margin-left: 4px;
  padding: 0 4px;
  border-radius: 3px;
  color: #f56c6c;
  background: rgba(245, 108, 108, 0.14);
  font-weight: 600;
}
/* §7.2 hover 明细弹层（挂文案框，向上弹） */
.usage-tip {
  position: absolute;
  bottom: calc(100% + 8px);
  left: 0;
  z-index: 30;
  display: flex;
  flex-direction: column;
  gap: 3px;
  min-width: 250px;
  padding: 8px 10px;
  background: var(--surface-hover);
  border: 1px solid var(--border);
  border-radius: 6px;
  box-shadow: 0 4px 16px rgba(0, 0, 0, 0.25);
  white-space: nowrap;
  cursor: default;
}
.usage-tip-row {
  display: flex;
  align-items: center;
  gap: 8px;
}
/* 行首段色块：8×8 圆角方块（可点按钮，提示词内容可视化 2026-11-13）——
   背景由复用的 usage-seg-* 类提供（配色单一真相源）；button 形态的
   reset（边框/内边距清零）+ hover 提亮 + pointer 光标。 */
.usage-tip-chip {
  width: 10px;
  height: 10px;
  padding: 0;
  border: none;
  border-radius: 2px;
  flex-shrink: 0;
  cursor: pointer;
  transition: filter 0.15s ease;
}
.usage-tip-chip:hover {
  filter: brightness(1.35);
}
.usage-tip-label {
  width: 56px;
  color: var(--text-secondary);
}
.usage-tip-val {
  min-width: 86px;
  text-align: right;
  font-variant-numeric: tabular-nums;
}
.usage-tip-bar {
  color: var(--accent);
  letter-spacing: -1px;
}
.usage-tip-sep {
  border-top: 1px solid var(--border);
  margin: 3px 0;
}
.usage-tip-head {
  color: var(--text-secondary);
}
.usage-tip-win {
  color: var(--text-muted);
}
/* 右侧全宽进度条：100% = 窗口总长（设计定稿 §7.1）；实心横条体感
   （2026-11-09 用户拍板调粗）。段间 2px 表面缝隙（stacked bar 规范的
   secondary encoding——CVD 弱对靠缝隙+tooltip 文字标注兜底）。 */
.usage-bar {
  position: relative;
  flex: 1;
  min-width: 0;
  display: flex;
  height: 12px;
  border-radius: 4px;
  overflow: hidden;
  background: var(--border);
}
/* 压缩进行中特效（2026-11-09 用户点名）：usage 条上叠一层 --info 流光，
   自左向右循环扫过（1.1s/轮）；compaction_start 实时帧在场才挂 .compacting，
   ✓ 回执扫除后恢复静态。overflow:hidden 裁掉扫入扫出，循环无缝。 */
.usage-bar.compacting::after {
  content: '';
  position: absolute;
  top: 0;
  bottom: 0;
  left: 0;
  width: 40%;
  background: linear-gradient(
    90deg,
    transparent 0%,
    color-mix(in srgb, var(--info) 60%, transparent) 50%,
    transparent 100%
  );
  transform: translateX(-100%);
  animation: usage-strip-sweep 1.1s linear infinite;
  pointer-events: none;
}
@keyframes usage-strip-sweep {
  from { transform: translateX(-100%); }
  to { transform: translateX(250%); }
}
.usage-seg {
  height: 100%;
  transition: width 300ms ease;
}
/* 缝隙用右缘描边（box 内容宽自动吸收，段总宽恒 100% 不溢出）；
   末段（空闲）不带缝。 */
.usage-seg + .usage-seg {
  border-left: 2px solid var(--bg);
}
/* 段配色（usage-seg-{system,tools,mcp,skill,memory,summary,history,free}）
   在 styles/prompt-segments.css（全局，单一真相源——独立查看器页共用）。 */
.usage-trigger-line {
  position: absolute;
  top: 0;
  bottom: 0;
  width: 2px;
  margin-left: -1px;
  background: #f56c6c;
  opacity: 0.85;
}
.usage-anchor-mark {
  margin-right: 2px;
}
/* 旧后端回落（无 breakdown）：M5 文案徽标原样 */
.usage-strip .usage-ctx.hot {
  color: #e6a23c;
}
.steer-hint {
  padding: 4px 12px;
  font-size: var(--text-xs);
  color: var(--accent);
  background: var(--surface);
  border-top: 1px solid var(--border);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.steer-btn {
  border-color: var(--accent);
  color: var(--accent);
}
.steer-mark {
  font-weight: 700;
}
.voice-toolbar {
  /* 单行工具栏（2026-11-19「三行变一行」）：拆分迁移后 9 键单行 ~820px，
     944 主列放得下——竖向空间还给消息流（承诺兑现）。flex-wrap 兜底更窄
     列（项目会话窄容器）。 */
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
  padding: 6px 12px;
  background: var(--surface);
  min-height: 36px;
}
.voice-btn {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 6px 12px;
  font-size: 13px;
  border: 1px solid var(--border);
  border-radius: 6px;
  background: var(--bg-primary);
  color: var(--text-secondary);
  cursor: pointer;
  transition: all 0.15s;
  white-space: nowrap;
  line-height: 1;
}
.voice-btn-icon {
  width: 16px;
  height: 16px;
  flex-shrink: 0;
}
.voice-btn:hover:not(:disabled) {
  border-color: var(--accent);
  color: var(--accent);
}
.voice-btn.active {
  background: var(--accent);
  color: #fff;
  border-color: var(--accent);
}
.voice-btn:disabled {
  opacity: 0.4;
  cursor: not-allowed;
}
.toolbar-toggle {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  padding: 0.5rem 1rem;
  font-size: 0.8125rem;
  font-weight: 500;
  font-family: var(--font-sans);
  line-height: 1.5;
  border: 1px solid var(--accent);
  border-radius: var(--radius-md);
  background: transparent;
  color: var(--text-muted);
  cursor: pointer;
  transition: all 0.15s;
  flex-shrink: 0;
}
.toolbar-toggle svg {
  width: 18px;
  height: 18px;
}
.toolbar-toggle:hover {
  background: var(--accent-muted);
}
.toolbar-toggle.active {
  border-color: var(--accent);
  color: var(--accent);
}
.btn-stop {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  padding: 0.5rem 1rem;
  font-size: 0.8125rem;
  font-weight: 500;
  font-family: var(--font-sans);
  line-height: 1.5;
  border: 1px solid #dc3545;
  border-radius: var(--radius-md);
  background: #dc3545;
  color: #fff;
  cursor: pointer;
  transition: all 0.15s;
  flex-shrink: 0;
}
.btn-stop:hover {
  background: #c82333;
  border-color: #c82333;
}
/* F2 停止中过渡态：置灰防重复点击（disabled 属性驱动）。 */
.btn-stop:disabled {
  opacity: 0.55;
  cursor: wait;
  background: #c82333;
  border-color: #c82333;
}
.btn-stop svg {
  display: block;
}
.btn-disabled-workflow {
  opacity: 0.6;
  cursor: not-allowed;
  pointer-events: none;
}

/* slash 菜单锚定：chat-input-area 全局样式无定位，本组件内补 relative。 */
.chat-input-area {
  position: relative;
}

/* T8 多模态：拖拽高亮 + 附件 chips + 📎 按钮 */
.chat-input-area.drag-over {
  outline: 2px dashed var(--accent);
  outline-offset: -2px;
}
.attach-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  align-self: flex-end;
  padding: 0 10px;
  height: 38px;
  border: 1px solid var(--border);
  border-radius: var(--radius-md);
  background: var(--bg-primary);
  color: var(--text-secondary);
  cursor: pointer;
  transition: all 0.15s;
  flex-shrink: 0;
}
.attach-btn:hover:not(:disabled) {
  border-color: var(--accent);
  color: var(--accent);
}
.attach-btn:disabled {
  opacity: 0.4;
  cursor: not-allowed;
}
.attach-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  padding: 6px 12px 0;
}
.attach-chip {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  max-width: 220px;
  padding: 3px 8px;
  font-size: var(--text-xs);
  border: 1px solid var(--border);
  border-radius: 999px;
  background: var(--surface);
  color: var(--text-secondary);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.attach-chip.uploading {
  color: var(--text-muted);
}
.attach-chip-x {
  border: none;
  background: none;
  color: var(--text-muted);
  font-size: 14px;
  line-height: 1;
  cursor: pointer;
  padding: 0 2px;
}
.attach-chip-x:hover {
  color: #dc3545;
}
/* I4: 折叠粘贴 chips + 展开预览 */
.paste-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  padding: 6px 12px 0;
}
.paste-chip {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 3px 8px;
  font-size: var(--text-xs);
  border: 1px solid var(--border);
  border-radius: 999px;
  background: var(--surface);
  color: var(--text-secondary);
  cursor: pointer;
  white-space: nowrap;
}
.paste-chip:hover,
.paste-chip.open {
  color: var(--text);
  border-color: var(--text-muted);
}
.paste-preview {
  margin: 6px 12px 0;
  padding: 8px 10px;
  max-height: 200px;
  overflow: auto;
  font-size: var(--text-xs);
  line-height: 1.5;
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 6px;
  white-space: pre-wrap;
  word-break: break-word;
  color: var(--text-secondary);
}
.msg-image-chip {
  display: inline-block;
  margin-top: 4px;
  padding: 1px 8px;
  font-size: var(--text-xs);
  border-radius: 999px;
  background: rgba(255, 255, 255, 0.12);
  color: inherit;
  opacity: 0.85;
}

/* E2: 并发回执徽章（时间行内，弱化不抢内容） */
.concurrency-badge {
  padding: 0 8px;
  font-size: var(--text-xs);
  line-height: 1.5;
  opacity: 0.9;
}

/* ===== 待送达徽标（2027-01-01 半开连接吞消息修复）=====
   消息进了前端队列尚未到达服务器（断线发送）——琥珀小胶囊挂在用户
   气泡时间行，送达（认领盖章/行撤回）即消失。配色随既有 warning 族
   （--warning-bg/--warning，主题变量单一来源）。 */
.pending-delivery-badge {
  padding: 0 8px;
  font-size: var(--text-xs);
  line-height: 1.5;
  background: var(--warning-bg);
  color: var(--warning);
  box-shadow: inset 0 0 0 1px var(--warning);
  border-radius: 999px;
  opacity: 0.9;
}

/* ===== 压缩注记徽标（2026-11-09 徽标化）=====
   压缩过程注记 = 与工具调用同族的折叠小徽标（--info 蓝系胶囊，颜色与旧
   system 条同族），不再渲染蓝底长文。折叠态单行截断，点击展开全文；
   compaction_start（进行中，不落盘）= 主题色竖条流动动画，用户一眼看出
   「在解决问题」。 */
.compact-note {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  /* 折叠态小徽标形态（2026-11-09 实测修正）：长注记不撑满全宽——
     560px 封顶（短文本自然收缩），展开态放开回 100% 看全文。 */
  max-width: min(560px, 100%);
  margin: 2px 0;
  padding: 3px 10px;
  border-radius: 999px;
  background: var(--info-bg);
  color: var(--info);
  font-size: var(--text-xs);
  line-height: 1.5;
  cursor: pointer;
  user-select: none;
}
.compact-note:hover {
  filter: brightness(1.15);
}
.compact-note.running {
  cursor: default;
}
.compact-note.running:hover {
  filter: none;
}
.compact-note-glyph {
  flex: none;
  font-size: 12px;
}
.compact-note-label {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  min-width: 0;
}
/* 已压缩时长（2026-11-09）：文字末尾实时计时片段，等宽数字防跳动 */
.compact-note-timer {
  flex: none;
  opacity: 0.75;
  font-variant-numeric: tabular-nums;
}
.compact-note.expanded .compact-note-label {
  white-space: normal;
  overflow: visible;
  text-overflow: clip;
  word-break: break-all;
}
.compact-note.expanded {
  max-width: 100%;
}
.compact-note-bars {
  display: inline-flex;
  align-items: flex-end;
  gap: 3px;
  height: 16px;
  flex: none;
}
.compact-note-bars i {
  width: 5px;
  border-radius: 1.5px;
  background: var(--info);
  opacity: 0.4;
  transform-origin: bottom;
  animation: compact-bar-flow 1.2s ease-in-out infinite;
}

/* 限流进度徽标（2026-11-20）：压缩徽标同族形态，警示黄系（上游限流是
   需要等待的异常态，区别于压缩的 --info 蓝系）。默认不可点（无展开态，
   title 已带全文）。 */
.compact-note.rate-limit-note {
  background: var(--warning-bg, rgba(234, 179, 8, 0.15));
  color: var(--warning, #eab308);
  cursor: default;
}
.compact-note.rate-limit-note:hover {
  filter: none;
}

/* 忙碌回执徽标（2026-11-20 插话打断感修复）：压缩徽标同族形态，中性
   灰系（过程反馈：⚡ 插话已接收 / ⏳ 排队中——不是异常警示也不是发言）。
   静态无倒计时，终局回复到场即被扫除。 */
.compact-note.busy-receipt-note {
  background: var(--bg-tertiary);
  color: var(--text-muted);
  cursor: default;
}
.compact-note.busy-receipt-note:hover {
  filter: none;
}

/* 回退注记条（2026-12-31 toast 持久对位面）：note_kind=rewind system 行
   常显细条——多行文本原样展示（恢复/删除明细逐行，white-space: pre-line），
   左侧绿系竖条 + 绿底呼应回退成功 toast（这是成功回执的持久形态，不是
   折叠过程徽标）。全文常显无展开交互；文本可选（用户要的就是能看的信息
   面）。 */
.rewind-note {
  display: flex;
  align-items: flex-start;
  gap: 6px;
  max-width: min(720px, 100%);
  margin: 2px 0;
  padding: 5px 10px;
  border-radius: 8px;
  border-left: 3px solid var(--success);
  background: var(--success-bg);
  color: var(--text-muted);
  font-size: var(--text-xs);
  line-height: 1.6;
  white-space: pre-line;
  word-break: break-all;
  user-select: text;
}
.rewind-note-glyph {
  flex: none;
  font-size: 12px;
}
.rewind-note-text {
  min-width: 0;
}

/* ===== 内部注入行通知条（2026-11-16 系统注入消息渲染成用户气泡 BUG；
   2026-11-21 msg_class A2 kind-aware）=====
   role=user 的内部注入行（Notice 通告四族 + Instruction 指令四族 + 旧章
   兼容行）渲染为折叠单行徽标条，内部消息永不渲染成用户气泡（A2 拍板
   MUST）。中性灰调（区别于压缩注记的 --info 蓝系与用户气泡）——一眼区分
   「系统说的」与「我说的」。折叠态单行截断，点击展开全文（与压缩注记
   同款 expandedCompactNotes）。 */
.system-notice {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  max-width: min(560px, 100%);
  margin: 2px 0;
  padding: 3px 10px;
  border-radius: 999px;
  background: var(--bg-tertiary);
  color: var(--text-muted);
  border: 1px dashed var(--border-color);
  font-size: var(--text-xs);
  line-height: 1.5;
  cursor: pointer;
  user-select: none;
}
.system-notice:hover {
  filter: brightness(1.15);
}
/* A2 形态族（msg_class 单轨 §10-5）：Instruction 指令徽标行 = 实线描边
   + 提亮一档的文字色，与 Notice 通知条（虚线中性灰）一眼区分——指令行
   重定向下一轮工作，通告条只是告知。 */
.system-notice.instruction {
  border-style: solid;
  color: var(--text-secondary, var(--text-muted));
}
.system-notice-glyph {
  flex: none;
  font-size: 12px;
}
.system-notice-tag {
  flex: none;
  font-weight: 600;
}
.system-notice-text {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  min-width: 0;
  opacity: 0.85;
}
.system-notice.expanded .system-notice-text {
  white-space: normal;
  overflow: visible;
  text-overflow: clip;
  word-break: break-all;
}
.system-notice.expanded {
  max-width: 100%;
}
.compact-note-bars i:nth-child(1) { height: 8px; animation-delay: 0s; }
.compact-note-bars i:nth-child(2) { height: 13px; animation-delay: 0.15s; }
.compact-note-bars i:nth-child(3) { height: 16px; animation-delay: 0.3s; }
.compact-note-bars i:nth-child(4) { height: 11px; animation-delay: 0.45s; }
@keyframes compact-bar-flow {
  0%, 100% { opacity: 0.35; transform: scaleY(0.6); }
  50% { opacity: 1; transform: scaleY(1); }
}
/* v2 加醒目件（2026-11-09 用户实测「看不到特效」）：胶囊底部全宽流光条——
   亮段自左向右循环扫过，1.1s 一轮；这是「一眼可见」的主动效，竖条呼吸退为辅助。 */
.compact-note.running {
  position: relative;
  overflow: hidden;
  padding-bottom: 5px;
}
.compact-note.running::after {
  content: '';
  position: absolute;
  left: 10px;
  right: 10px;
  bottom: 1px;
  height: 2px;
  border-radius: 1px;
  background: linear-gradient(
    90deg,
    transparent 0%,
    var(--info) 35%,
    var(--info) 65%,
    transparent 100%
  );
  background-size: 45% 100%;
  background-repeat: no-repeat;
  animation: compact-strip-sweep 1.1s linear infinite;
}
@keyframes compact-strip-sweep {
  from { background-position: -60% 0; }
  to { background-position: 160% 0; }
}
/* 2026-11-09：刻意不设 prefers-reduced-motion 守卫——本徽标是「正在解决问题」
   的瞬态状态指示（用户点名要求一眼可辨），不是装饰性动效；系统关动画时
   照常播放（否则徽标退化为静态蓝字，状态不可辨）。 */

/* M6: 消息级回退入口（时间行内，hover 显现不抢视觉）。2026-11-12 起按钮
   组收编为「⋯」菜单（.msg-menu-* 全局样式见文件尾非 scoped 块），本壳仅
   保留 hover 显现语义。 */
.msg-actions {
  display: inline-flex;
  gap: 6px;
  margin-left: 8px;
  opacity: 0;
  transition: opacity 0.12s ease;
}
.message:hover .msg-actions {
  opacity: 1;
}

/* 2026-10-30：旧 tool-cards、tool-group、round-text 系样式随模板拆除——
   过程折叠块样式已随 WorkTimelineBlock.vue 组件内聚（scoped）。 */

/* BUG 2026-09-21 ①：占位区限流重试进度文案（pendingTurn 态，切回会话后
   与实时帧同口径的过程可见面）。 */
.retry-status-text {
  color: var(--text-muted);
  font-size: var(--text-sm, 13px);
  line-height: 1.5;
  margin-bottom: 6px;
}

/* slash 命令补全菜单（2026-08-29） */
.slash-menu {
  position: absolute;
  bottom: 100%;
  left: 12px;
  right: 12px;
  max-height: 240px;
  overflow-y: auto;
  background: var(--bg-primary);
  border: 1px solid var(--border);
  border-radius: var(--radius-md);
  box-shadow: 0 4px 16px rgba(0, 0, 0, 0.15);
  z-index: 50;
}
.slash-item {
  display: flex;
  gap: var(--space-2);
  align-items: baseline;
  padding: var(--space-2) var(--space-3);
  cursor: pointer;
  font-size: var(--text-sm);
}
.slash-item.active {
  background: var(--bg-hover, rgba(59, 130, 246, 0.1));
}
.slash-item-name {
  font-family: var(--font-mono);
  font-weight: 600;
  color: var(--text-primary);
  white-space: nowrap;
}
.slash-item-desc {
  flex: 1;
  color: var(--text-secondary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.slash-item-hint {
  color: var(--text-muted);
  font-size: var(--text-xs);
  font-family: var(--font-mono);
  white-space: nowrap;
}
</style>

<!-- 2026-11-12「⋯」消息菜单：菜单本体 Teleport to body，脱离 scoped
     作用域 → 全局类名 + 非 scoped 块（ContextMenu.vue 同款形态）。 -->
<style>
.msg-menu-trigger {
  padding: 0 7px;
  font-size: var(--text-xs);
  line-height: 1.6;
  color: var(--text-muted);
  background: transparent;
  border: 1px solid var(--border);
  border-radius: 999px;
  cursor: pointer;
}
.msg-menu-trigger:hover,
.msg-menu-trigger.active {
  color: var(--text-primary, inherit);
  background: var(--bg-elev, rgba(128, 128, 128, 0.1));
}
.msg-menu-overlay {
  position: fixed;
  inset: 0;
  z-index: 2100;
  background: transparent;
}
.msg-menu {
  position: fixed;
  z-index: 2101;
  min-width: 168px;
  padding: 4px;
  background: var(--surface, #fff);
  border: 1px solid var(--border, #ddd);
  border-radius: 6px;
  box-shadow: 0 4px 16px rgba(0, 0, 0, 0.14);
  display: flex;
  flex-direction: column;
}
.msg-menu-item {
  border: none;
  background: none;
  text-align: left;
  padding: 6px 12px;
  font-size: 13px;
  color: var(--text-primary, inherit);
  cursor: pointer;
  border-radius: 4px;
  white-space: nowrap;
  display: flex;
  align-items: center;
  gap: 8px;
}
/* 16px 固定图标槽 + 8px 间距：文字起点恒定（与侧栏菜单同款对齐纪律）。 */
.msg-menu-icon {
  flex: 0 0 16px;
}
.msg-menu-item:disabled .msg-menu-icon {
  opacity: 0.45;
}
.msg-menu-item:hover:not(:disabled) {
  background: var(--bg-primary, rgba(0, 0, 0, 0.05));
}
.msg-menu-item:disabled {
  opacity: 0.5;
  cursor: wait;
}
</style>
