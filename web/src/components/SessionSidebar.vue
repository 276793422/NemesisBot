<script setup lang="ts">
/**
 * Session sidebar — conversation list for the Dashboard chat page.
 * Reads/writes `useSessionStore`; selecting a row flips `currentId`,
 * which ChatPanel watches to reset + reload that conversation's history.
 * UI conventions follow `components/logs/SessionList.vue` (selected highlight,
 * relative time, first-message-as-title).
 *
 * 2026-09-08 三块布局改版：顶部功能按钮区（新建对话 + 功能按钮，2026-11-10
 * 扩为两行：行1 定时/Skills/MCP/命令、行2 批量/导入/工作区）→ 中部项目区
 *（项目=目录节点，组头折叠/计数/就地新建/溢出菜单）
 * → 底部对话区（纯用户↔AI 会话）→ 末尾「已移除」灰组。会话行的全部操作
 * 收进 hover 显现的「⋯」菜单（替代旧的 6 个常驻按钮）；项目行菜单含
 * 打开目录（projects.open_dir，后端只放行注册表已知路径）。
 *
 * 2026-12-20：「⋯」菜单浮层化 + 图标规整（根因与验收数字见交付报告）——
 * 菜单 Teleport 到 body 固定定位（旧实现挂在滚动列表的行内：底部行被裁、
 * 暂停/已移除行被邻行盖住），菜单项数据驱动 + 固定 16px 图标位。
 *
 * L6++（2026-09-08）：对话/项目双分组。分组纯视图属性（会话行渲染与
 * 交互逻辑单源复用，组只是聚合键）：对话组=无 projectId；项目组=按
 * projectId 聚合；孤儿组=projectId 在注册表已不存在的会话 → 隐式
 * 「已移除」灰组（纯前端派生，零后端状态：可浏览/可删，不可新建——
 * 发送由后端诚实报错）。归属不可变投影：会话行没有「移动到别的项目」操作。
 */
import { onMounted, onUnmounted, computed, nextTick, ref, watch } from 'vue'
import { useRouter } from 'vue-router'
import { useSessionStore } from '../stores/session'
import { useChatStore } from '../stores/chat'
import { useToast } from '../composables/useToast'
import { useWSAPI } from '../composables/useWSAPI'
import { useChatApi } from '../composables/useChatApi'
import { useFileTreePanel } from '../composables/useFileTreePanel'
// D10（2026-11-15 浏览器接管）：点名面板开合入口（纯点名器在 ChatView 左列；
// 管理/配置/审计归执行单元页【浏览器】TAB）。feature gate 同 ChatView。
import { useBrowserPanel } from '../composables/useBrowserPanel'
// SB（2026-09-17）：订阅 `session.created`（会话 jsonl 首行落盘）→ force
// 刷新列表——修「零会话发消息隐式创建的会话不进侧栏，须手动刷新」。
import { on as onSSE, off as offSSE } from '../composables/useSSE'
import { MENU_ICON } from '../utils/sessionMenu'
// M5 (2026-09-05): 会话用量小字（sessions.list 回填的 tokens/cost）——
// 格式化与 ChatPanel 常驻条共用同一 helper。
import { fmtUsageLine as usage } from '../composables/useUsageFormat'
// 对话生成（AI workflow generator，2026-09-22）：wf_edit 会话只在工作流页
// 「对话生成」TAB 使用——登记表识别 + 主侧栏三处过滤，不在聊天侧栏出现。
import { makeWfEditHiddenPredicate } from '../composables/wfEditSessions'
import ForkSessionModal from './ForkSessionModal.vue'
import ProjectCreateModal from './ProjectCreateModal.vue'
// L22（2026-11-03 session PR 最小形态）：变更对比弹窗复用 M3 会话变更面板
// （file_changes 聚合 + 逐文件 sessions.file_diff unified diff 渲染）。
import SessionChangesPanel from './logs/SessionChangesPanel.vue'
import type { SessionEntry } from '../composables/useChatApi'
// WS9/P17（2026-09-26）：谱系树重排（组内子会话紧跟父会话 + 缩进深度）
// 与弹窗「谱系」节祖先链行——纯视图工具，真相源在后端 meta。
import { lineageChainLines } from '../utils/sessionLineage'
// 分组/排序/pin 派生单一真相源（2026-11-18 focus 皮肤抽取）：原生侧栏与
// 皮肤投影共用同一模块级状态（pin×2 + 排序键，localStorage 持久），任何
// 一侧变更两侧同步重算。本组件只保留视图态（折叠/展开/菜单/弹窗）。
import {
  deriveSessionGroups,
  ARCHIVE_GROUP_KEY,
  cycleSort,
  sessionTitle as title,
  sessionSort,
  SORT_LABELS,
  isPinned,
  togglePin as pinSession,
  unpinIfDeleted,
  isProjectPinned,
  toggleProjectPin as pinProject,
  unpinProjectIfRemoved,
  type DerivedGroupRow as GroupRow,
  type LineageRow,
} from '../utils/sessionGrouping'
// 「⋯」浮层菜单落点（纯函数，视口坐标；下方放不下向上翻 + 贴视口收口）。
import { placeAnchoredMenu, type MenuAnchor } from '../utils/anchoredMenu'

const sessionStore = useSessionStore()
const chatStore = useChatStore()
const toast = useToast()
const router = useRouter()
const { openProjectDir, snooze, unsnooze, detach, importSession } = useChatApi()
const { request } = useWSAPI()

// 服务端绑定权威面（2026-10-19 修复）：`wf_agentgen:*` 绑定命中的存活
// 会话一律视为工作流编辑会话。隐藏判定与 localStorage 登记取**并集**——
// 本地登记富信息（target 名）但换端口/换浏览器/清站点数据会失忆；
// 服务端绑定表（sessions.list 回带 bindings）跟会话列表同源，不丢。
// 2026-11-18：判定工厂抽至 wfEditSessions.ts（皮肤投影同源共用）。
const isWfEditSession = makeWfEditHiddenPredicate(sessionStore)
const fileTree = useFileTreePanel()
const browserPanel = useBrowserPanel()
// 浏览器接管 feature gate（`!== 'false'` = 默认包含，同 router 门控惯例）。
const browserEnabled = import.meta.env.VITE_FEATURE_BROWSER !== 'false'

// ---------------------------------------------------------------------------
// 顶部功能区（2026-11-10 两行布局）：新建对话 + 行1 定时/Skills/MCP/命令 +
// 行2 批量/导入/工作区（文件树开合开关）。fn-btn flex:1 各行均分不溢出。
// ---------------------------------------------------------------------------

async function newChat() {
  const sid = await sessionStore.create()
  if (!sid) toast.error('新建会话失败')
}

function gotoPage(path: string) {
  router.push(path)
}

// ---------------------------------------------------------------------------
// 会话 pin / 排序键 / 项目置顶 / 双分组派生 → utils/sessionGrouping.ts
// （2026-11-18 focus 皮肤抽取：原生侧栏与皮肤投影共用的单一真相源，
// 模块级状态 + localStorage 持久；任何一侧变更两侧同步重算）。
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// L6++：双分组派生。项目区（按注册表聚合，每个注册项目一个组头，含空
// 项目）/ 对话区（无 projectId）/ 孤儿组（注册表已无此 pid 的残留绑定
// ——「已移除」灰组，删完全部会话后自然消失）。展示顺序：项目在上、
// 对话在下、孤儿垫底。
// ---------------------------------------------------------------------------
// ---------------------------------------------------------------------------
// L6++ 双分组 / WS9-P17 谱系树派生 → utils/sessionGrouping.ts deriveSessionGroups
// （单一真相源；侧栏只补视图态：chatSessions 空态判定 + 折叠/展开）。
// ---------------------------------------------------------------------------
const displayGroups = computed<GroupRow[]>(() =>
  deriveSessionGroups(sessionStore.sessions, sessionStore.projects, isWfEditSession),
)

/** 对话区空态判定（模板 :1147）。 */
const chatSessions = computed(
  () => displayGroups.value.find(g => g.key === '__chat')?.items ?? [],
)

// 组折叠：localStorage 持久（F-14 重启恢复）。
const COLLAPSE_KEY = 'nb_collapsed_projects'

function loadCollapsed(): Set<string> {
  try {
    const raw = JSON.parse(localStorage.getItem(COLLAPSE_KEY) || '[]')
    return new Set(Array.isArray(raw) ? raw.filter((x: unknown) => typeof x === 'string') : [])
  } catch {
    return new Set()
  }
}

const collapsed = ref<Set<string>>(loadCollapsed())

function persistCollapsed() {
  localStorage.setItem(COLLAPSE_KEY, JSON.stringify([...collapsed.value]))
}

function isCollapsed(key: string): boolean {
  // 归档组（B38）默认折叠：展开是显式动作。集合语义对归档组取反
  // （存「已展开」），toggleCollapse 主体不动、两侧语义自然互反。
  if (key === ARCHIVE_GROUP_KEY) return !collapsed.value.has(key)
  return collapsed.value.has(key)
}

function toggleCollapse(key: string) {
  if (collapsed.value.has(key)) {
    collapsed.value.delete(key)
  } else {
    collapsed.value.add(key)
  }
  collapsed.value = new Set(collapsed.value)
  persistCollapsed()
}

// ---------------------------------------------------------------------------
// C（2026-09-08 验收轮）：组内会话折叠展示。每组默认只渲染前
// SHOW_MORE_CAP 条（sortSessions 已置顶优先，pinned 天然占先），尾部
// 「显示更多 (N)」展开 / 收起。纯视图状态（不持久化，重启回默认收拢），
// expandedGroups 按组 key 记忆（含 __chat / __orphan）。
// ---------------------------------------------------------------------------
const SHOW_MORE_CAP = 8
const expandedGroups = ref<Set<string>>(new Set())

function isExpanded(key: string): boolean {
  return expandedGroups.value.has(key)
}

function toggleExpanded(key: string) {
  const next = new Set(expandedGroups.value)
  if (next.has(key)) {
    next.delete(key)
  } else {
    next.add(key)
  }
  expandedGroups.value = next
}

/** 组内可见行：未展开时截前 SHOW_MORE_CAP 条（计数用 grp.items 全量）。 */
function visibleItems(grp: GroupRow): LineageRow[] {
  return isExpanded(grp.key) ? grp.items : grp.items.slice(0, SHOW_MORE_CAP)
}

// ---------------------------------------------------------------------------
// 溢出菜单（单开互斥）：项目组头菜单 + 会话行菜单共用一个开槽。
//
// 2026-12-20 改造（图标参差 + 两处点不到）：
//  · 菜单是 Teleport 到 body 的固定定位浮层（仓内先例：ChatPanel 消息菜单
//    / ContextMenu）。旧实现是滚动列表内行里的 absolute 子元素——列表底部
//    行的菜单被列表容器裁掉下半截；暂停行/已移除行 opacity<1 自成层叠上下
//    文，菜单被下一行盖住，点「会话信息」落到下一行会话。浮层不随行裁切、
//    不受祖先层叠上下文影响；下方放不下时向上翻（placeAnchoredMenu）。
//  · 菜单项数据驱动、图标位固定 16px（24×24 线性描边 SVG 单 path，与主导
//    航 Sidebar.vue 同款风格，随文字色）。旧图标是按钮文字首字符（Unicode
//    字符宽 6~16.5px 不等），九项文字八个起点。
// 收起口径（刻意区别于先例的「透明覆盖层吞点击」）：菜单外按下 = 收起且
// 该次点击照常生效（点另一行 = 收起 + 选中，与改造前一致）；Esc 收起并把
// 焦点还给触发钮；列表滚动 / 视口缩放 / 目标行从列表消失 = 收起。
// ---------------------------------------------------------------------------
type MenuRef = { kind: 'group' | 'row'; key: string } | null
/** 菜单项。run = 本组件既有动作（动作首行自带 closeMenus——关菜单单一归口）。 */
type MenuItem = { key: string; label: string; icon: string; danger?: boolean; run: () => void }

// 菜单图标单一真相源在 src/utils/sessionMenu.ts（ChatPanel 消息菜单共用）。


const menu = ref<MenuRef>(null)
/** Teleport 出去的菜单根（量实测尺寸 + 判定「菜单内」按下/滚动）。 */
const menuEl = ref<HTMLElement | null>(null)
/** 落点（视口坐标 px）。null = 尚未量尺——菜单先隐藏，量完落位再显（不闪跳）。 */
const menuPos = ref<{ left: number; top: number } | null>(null)
/** 打开时的锚点 = 触发钮所在行/组头：元素（列表刷新后跟着行重新落位）+
 *  矩形快照（元素已离开文档时兜底）；触发钮（Esc 收起后还焦点）。 */
let menuAnchorEl: Element | null = null
let menuAnchorRect: MenuAnchor | null = null
let menuTrigger: HTMLElement | null = null

function findGroupHeader(key: string) {
  return displayGroups.value.find(g => g.key === key)?.header ?? null
}

/** 菜单动作取的是与模板同一份行对象（displayGroups 派生；列表刷新自动跟随）。 */
function findRow(id: string): LineageRow | null {
  for (const g of displayGroups.value) {
    const hit = g.items.find(s => s.id === id)
    if (hit) return hit
  }
  return null
}

/** 当前开槽对应的菜单项（目标行/组头已不在列表 → 空 → 自动收起）。 */
const menuItems = computed<MenuItem[]>(() => {
  const m = menu.value
  if (!m) return []
  if (m.kind === 'group') {
    const header = findGroupHeader(m.key)
    if (!header) return []
    const pinned = isProjectPinned(m.key)
    return [
      ...(header.available
        ? [{ key: 'new', label: '新建会话', icon: MENU_ICON.plus, run: () => newChatIn(m.key) }]
        : []),
      { key: 'open-dir', label: '打开目录', icon: MENU_ICON.folderOpen, run: () => openDir(m.key) },
      { key: 'rename', label: '重命名', icon: MENU_ICON.pencil, run: () => startRename(m.key, header.name) },
      {
        key: 'pin',
        label: pinned ? '取消置顶' : '置顶项目',
        icon: pinned ? MENU_ICON.pinOff : MENU_ICON.pin,
        run: () => toggleProjectPin(m.key),
      },
      {
        key: 'remove',
        label: '移除项目',
        icon: MENU_ICON.folderMinus,
        danger: true,
        run: () => removeProject(m.key, header.name),
      },
      {
        key: 'remove-all',
        label: '移除并删除会话',
        icon: MENU_ICON.folderX,
        danger: true,
        run: () => removeProject(m.key, header.name, true),
      },
    ]
  }
  const s = findRow(m.key)
  if (!s) return []
  const pinned = isPinned(s.id)
  // B11（2026-10-18 snooze）：暂停/恢复互斥入口
  const snoozeItem: MenuItem = isSnoozed(s)
    ? { key: 'unsnooze', label: '取消暂停', icon: MENU_ICON.play, run: () => unsnoozeSession(s) }
    : { key: 'snooze', label: '暂停会话', icon: MENU_ICON.clock, run: () => snoozeSession(s) }
  return [
    { key: 'info', label: '会话信息', icon: MENU_ICON.info, run: () => showInfo(s) },
    {
      key: 'pin',
      label: pinned ? '取消置顶' : '置顶',
      icon: pinned ? MENU_ICON.pinOff : MENU_ICON.pin,
      run: () => togglePin(s.id),
    },
    snoozeItem,
    { key: 'rename', label: '重命名', icon: MENU_ICON.pencil, run: () => renameSession(s) },
    { key: 'fork', label: '创建分支', icon: MENU_ICON.fork, run: () => forkSession(s) },
    // L22（2026-11-03 session PR 最小形态）：变更文件清单 + 逐文件 diff 对比
    { key: 'compare', label: '变更对比', icon: MENU_ICON.compare, run: () => openChanges(s) },
    // detach（2026-10-20）：仅分支会话显示——脱离后与父会话平级
    ...(s.parent
      ? [{ key: 'detach', label: '脱离父分支', icon: MENU_ICON.scissors, run: () => detachSession(s) }]
      : []),
    { key: 'clear', label: '清空消息', icon: MENU_ICON.eraser, run: () => clearSession(s) },
    { key: 'export', label: '导出', icon: MENU_ICON.download, run: () => exportSession(s) },
    { key: 'delete', label: '删除会话', icon: MENU_ICON.trash, danger: true, run: () => del(s.id) },
  ]
})

/** 量菜单实测尺寸定落点（菜单 DOM 出来之后才有尺寸）。 */
function positionMenu() {
  const el = menuEl.value
  if (!el) return
  const rect = menuAnchorEl?.isConnected ? menuAnchorEl.getBoundingClientRect() : menuAnchorRect
  if (!rect) return
  menuPos.value = placeAnchoredMenu(
    rect,
    { width: el.offsetWidth, height: el.offsetHeight },
    { width: window.innerWidth, height: window.innerHeight },
  )
}

/** 菜单内焦点移动（↑/↓ 环绕；焦点不在菜单项上时落首项/末项）。 */
function focusMenuItem(step: number) {
  const items = Array.from(menuEl.value?.querySelectorAll<HTMLElement>('.session-menu-item') ?? [])
  if (items.length === 0) return
  const i = items.indexOf(document.activeElement as HTMLElement)
  items[i < 0 ? (step > 0 ? 0 : items.length - 1) : (i + step + items.length) % items.length]?.focus()
}

async function openMenu(next: { kind: 'group' | 'row'; key: string }, e?: Event) {
  closeMenus()
  // 锚点 = 触发钮所在行/组头（落点与改造前行内菜单一致：右缘贴行右缘、
  // 上缘贴行下缘）；取不到（无事件对象）退回触发钮自身。
  const trigger = e?.currentTarget instanceof HTMLElement ? e.currentTarget : null
  menuAnchorEl = trigger?.closest(next.kind === 'group' ? '.group-header' : '.session-item') ?? trigger
  menuAnchorRect = menuAnchorEl?.getBoundingClientRect() ?? null
  menuTrigger = trigger
  menu.value = next
  // 菜单 DOM 出来才有实测尺寸——量完定落点（此前 menuPos 为 null，菜单隐藏）。
  await nextTick()
  const cur = menu.value
  if (!cur || cur.kind !== next.kind || cur.key !== next.key) return
  positionMenu()
  // 键盘打开（click.detail===0）：焦点进首项——浮层在 body 末尾，Tab 序不再
  // 紧跟触发钮；↑/↓ 在菜单内移动（focusMenuItem）。
  // 菜单可见性由 menuPos 驱动、Vue 异步 patch——真实浏览器对 visibility:hidden
  // 的元素 focus() 是 no-op（jsdom 不查可见性），所以再等一拍等样式落盘再聚焦。
  if (e instanceof MouseEvent && e.detail === 0) {
    await nextTick()
    // ref 包装后 menu.value 读出的是 reactive 代理——不能按对象同一性比较（恒不等，
    // 键盘聚焦永远走不到），按 kind/key 比对。
    const cur = menu.value
    if (!cur || cur.kind !== next.kind || cur.key !== next.key) return
    focusMenuItem(1)
  }
}

function toggleGroupMenu(key: string, e?: Event) {
  if (menu.value?.kind === 'group' && menu.value.key === key) closeMenus()
  else void openMenu({ kind: 'group', key }, e)
}

function toggleRowMenu(id: string, e?: Event) {
  if (menu.value?.kind === 'row' && menu.value.key === id) closeMenus()
  else void openMenu({ kind: 'row', key: id }, e)
}

function closeMenus() {
  menu.value = null
  menuPos.value = null
  menuAnchorEl = null
  menuAnchorRect = null
  menuTrigger = null
}

/** 浮层定位：量尺前（首帧）隐藏在 (0,0)，量完落位再显。 */
const menuStyle = computed(() =>
  menuPos.value
    ? { left: `${menuPos.value.left}px`, top: `${menuPos.value.top}px` }
    : { left: 0, top: 0, visibility: 'hidden' as const },
)

// 目标行/组头从列表消失（删除/移除项目）→ 菜单自动收起；列表刷新（SSE
// 增量）后行可能挪位 → 跟着行重新落位（改造前菜单在行内，天然跟随）。
watch(menuItems, async (items) => {
  if (!menu.value) return
  if (items.length === 0) {
    closeMenus()
    return
  }
  await nextTick()
  if (menu.value) positionMenu()
})

/** 菜单外按下 = 收起。不吞点击：该次点击照常生效。菜单内、触发钮自身的
 *  按下不算（触发钮走 toggle：再点一次收起 / 点另一个换目标）。 */
function onDocPointerDown(e: Event) {
  if (!menu.value) return
  const t = e.target
  if (!(t instanceof Node)) return
  if (menuEl.value?.contains(t)) return
  if (t instanceof Element && t.closest('.row-more, .group-more')) return
  closeMenus()
}

/** 列表滚动 = 收起（浮层 fixed 不随行走；菜单自身内部滚动不算）。 */
function onDocScroll(e: Event) {
  if (!menu.value) return
  const t = e.target
  if (t instanceof Node && menuEl.value?.contains(t)) return
  closeMenus()
}

function onMenuKeydown(e: KeyboardEvent) {
  if (e.key !== 'Escape' || !menu.value) return
  // Esc 先关最上层的菜单，不再往下传（弹窗等的 Esc 处理留到下一次按键）。
  e.stopPropagation()
  const t = menuTrigger
  closeMenus()
  t?.focus()
}

// 模块级 pinSession/pinProject 只管状态；关菜单是组件 UI 副作用，留在
// 组件侧（旧行为：菜单动作先 closeMenus——单开互斥纪律，置顶后行序变化，
// 菜单开着会吃掉下一次行菜单的 toggle）。
function togglePin(id: string) {
  closeMenus()
  pinSession(id)
}

function toggleProjectPin(key: string) {
  closeMenus()
  pinProject(key)
}

// 组头行内重命名。
const renaming = ref<string | null>(null)
const renameBuf = ref('')

function startRename(key: string, currentName: string) {
  closeMenus()
  renaming.value = key
  renameBuf.value = currentName
}

async function commitRename() {
  const key = renaming.value
  const name = renameBuf.value.trim()
  renaming.value = null
  if (!key || !name || key.startsWith('__')) return
  try {
    await sessionStore.renameProject(key, name)
  } catch (e: any) {
    toast.error(typeof e === 'string' ? e : e?.message || '重命名失败')
  }
}

/** F10：移除项目——两个危险位（新④ / v3 批次 5）。默认「移除项目」仅
 *  解除分组，确认文案钉死「仅解除分组，不删除会话与项目目录内的任何文
 *  件」；「移除并删除会话」把名下会话逐个级联软删进回收站（可恢复），
 *  确认文案如实写明删除语义；部分失败 toast 留盘清单（落灰组可复查）。 */
async function removeProject(key: string, name: string, deleteSessions = false) {
  closeMenus()
  const msg = deleteSessions
    ? `移除项目「${name}」并删除其全部会话？会话将移入回收站（可恢复）；项目目录内的其他文件不受影响。`
    : `移除项目「${name}」？仅解除分组，不删除会话与项目目录内的任何文件。`
  if (!confirm(msg)) return
  try {
    const r = await sessionStore.removeProject(key, deleteSessions)
    unpinProjectIfRemoved(key)
    if (deleteSessions) {
      if (r.failedCount > 0) {
        toast.error(`移除完成，但 ${r.failedCount} 个会话删除失败（留在盘上，已落「已移除」灰组）`)
      } else {
        toast.success('已解除分组；名下会话已移入回收站（可恢复）')
      }
    }
  } catch (e: any) {
    toast.error(typeof e === 'string' ? e : e?.message || '移除失败')
  }
}

/** 在系统文件管理器中打开项目目录（后端只放行注册表已知路径）。 */
async function openDir(key: string) {
  closeMenus()
  try {
    await openProjectDir(key)
  } catch (e: any) {
    toast.error(typeof e === 'string' ? e : e?.message || '打开目录失败')
  }
}

// 新建项目 modal（F1）。＋按钮恒 = 新建项目（2026-12-10 用户裁决：分叉语义
// 归资源窗「＋项目」——项目会话里加放行目录走资源窗，侧栏不再劫持创建入口，
// 否则项目会话里无法新建另一个项目）。
const showProjectModal = ref(false)

// ── projects.max 就近编辑（批次 3 配置页补全）：项目区标题条上的数字
// 输入，撞上限报错处即可调；config.set_field 写 config.json projects.max，
// 热生效于下次新建判定（typed round-trip，无需重启）。null = 读取失败隐藏。──
const projectMax = ref<number | null>(null)

async function loadProjectMax() {
  try {
    const cfg = await request('config', 'get')
    projectMax.value = cfg?.projects?.max ?? 4
  } catch {
    projectMax.value = null
  }
}

async function saveProjectMax() {
  const v = projectMax.value
  if (v == null || !Number.isFinite(v) || v < 1) {
    projectMax.value = 4
    return
  }
  try {
    await request('config', 'set_field', { path: 'projects.max', value: Math.floor(v) })
  } catch (e: any) {
    toast.error('项目上限保存失败: ' + e)
    await loadProjectMax()
  }
}

const currentId = computed(() => sessionStore.currentId)
// P3-1: fork dialog state (null = closed).
const forkTarget = ref<{ id: string; title: string } | null>(null)

onMounted(async () => {
  // 「⋯」浮层菜单的收起监听（与 onUnmounted 对称；先注册再 await——await
  // 期间组件可能已卸载，注册必须先于任何让出点）。捕获阶段：行内触发钮
  // 自带 @click.stop，冒泡阶段到不了 document。
  document.addEventListener('pointerdown', onDocPointerDown, true)
  document.addEventListener('scroll', onDocScroll, true)
  window.addEventListener('keydown', onMenuKeydown, true)
  window.addEventListener('resize', closeMenus)
  // Refresh the list when the sidebar opens (5s cache in fetchList).
  // Auto-select of the default session is handled in ChatView (always
  // mounted) — NOT here, because this onMounted only fires when the sidebar
  // opens, too late for the initial dashboard load.
  await sessionStore.fetchList()
  // L6++：项目注册表（组头数据源；失败静默退化，见 store 注释）。
  await sessionStore.fetchProjects()
  void loadProjectMax()
  // SB（2026-09-17）：会话物化事件 → force 刷新（绕过 5s 缓存——事件就是
  // 「列表已过期」的信号）。事件丢失由 ChatPanel 的 receive 帧兜底补拉。
  onSSE('session.created', onSessionCreated)
  // B11（2026-10-18 snooze）：暂停标记变更（snooze/unsnooze/到期 sweeper
  // 唤醒）→ force 刷新——灰显与 ⏰ 徽标跟随列表数据。
  onSSE('session.updated', onSessionCreated)
  // （2026-12-10 会话列表实时状态显示）：忙/闲增量事件 + 列表装载后
  // 快照重播种（基线；SSE 断线窗口漏掉的翻转由下次重播种自愈）。
  onSSE('session_busy', onSessionBusy)
  onSSE('resync', onResyncSeed)
  void seedBusySnapshot()
})

function onSessionCreated(_data: any) {
  void sessionStore.fetchList(true).then(() => seedBusySnapshot())
}

function onSessionBusy(data: any) {
  if (data?.session_id) chatStore.setServerBusy(data.session_id, !!data.busy)
}

/** L2 resync（断线重连补齐提示）：忙/闲状态重播种（消息面重拉归
 *  ChatPanel 的 onSSEResync）。 */
function onResyncSeed(_data: any) {
  void seedBusySnapshot()
}

/** sessions.status 批量快照重播种：只传当前列表已知 sid（后端不扫
 *  jsonl——热路径纪律）。loop 缺席/断线静默——事件面 + 下次重播种兜底。 */
async function seedBusySnapshot() {
  const ids = sessionStore.sessions.map((s: SessionEntry) => s.id).filter(Boolean)
  if (!ids.length) return
  // BUG-20261211-015：记录请求发送时刻序号，回包应用时跳过此后到达过
  // 事件的条目——陈旧快照不得压过更新的事件值（徽标永久卡忙防线）。
  const seqAtSend = chatStore.serverBusyEventSeq
  try {
    const res = await request('sessions', 'status', { session_ids: ids })
    if (res?.statuses) chatStore.seedServerBusy(res.statuses, seqAtSend)
  } catch {
    // 静默：无 loop 引擎 / 请求超时——不做显示层告警
  }
}

onUnmounted(() => {
  document.removeEventListener('pointerdown', onDocPointerDown, true)
  document.removeEventListener('scroll', onDocScroll, true)
  window.removeEventListener('keydown', onMenuKeydown, true)
  window.removeEventListener('resize', closeMenus)
  offSSE('session.created', onSessionCreated)
  offSSE('session.updated', onSessionCreated)
  offSSE('session_busy', onSessionBusy)
  offSSE('resync', onResyncSeed)
})

function select(id: string) {
  sessionStore.switchTo(id)
}

/** F2/F5：项目组内就地新建会话——创建时唯一表达归属的时刻（此后上行
 *  只带 session_id，归属由服务端裁决）。不可用组不渲染入口。 */
async function newChatIn(projectId: string) {
  closeMenus()
  const sid = await sessionStore.create(undefined, projectId)
  if (!sid) toast.error('新建会话失败')
}

async function del(id: string) {
  closeMenus()
  // 2026-10-30：默认移入回收站（90 天 TTL，日志页可恢复），不再是硬删除。
  if (!confirm('删除这个会话？将移入回收站，90 天后自动清除；可在 日志 → 回收站 恢复。')) return
  // 失败反馈 + pin 只在真删成功后清（BUG-20261106-029 横向）：store.remove
  // 内部吞错返回布尔，旧实现在 await 前就 unpin（删除失败 pin 白丢）且
  // 忽略返回值（失败零反馈）。对齐同文件 batchDeleteSelected 的 ok 判定。
  const ok = await sessionStore.remove(id)
  if (!ok) {
    toast.error('删除会话失败')
    return
  }
  unpinIfDeleted(id)
}

async function renameSession(s: { id: string; title?: string; firstMessage: string }) {
  closeMenus()
  const name = prompt('会话名称', s.title || s.firstMessage || '')
  if (name === null) return
  const trimmed = name.trim()
  if (!trimmed) return
  // store.rename 吞错返回布尔（同 remove 契约）；失败必须出声（BUG-20261106-029
  // 横向——store 注释「caller may surface a toast」而旧 caller 不 surface）。
  const ok = await sessionStore.rename(s.id, trimmed)
  if (!ok) toast.error('重命名失败')
}

async function clearSession(s: { id: string; title?: string; firstMessage: string }) {
  closeMenus()
  if (!confirm(`清空「${s.title || s.firstMessage || s.id}」的所有消息？会话保留，历史清空。`)) return
  const ok = await sessionStore.clear(s.id)
  if (!ok) toast.error('清空失败')
}

async function exportSession(s: { id: string; title?: string; firstMessage: string }) {
  closeMenus()
  try {
    const resp = await sessionStore.exportSession(s.id)
    const blob = new Blob([JSON.stringify(resp.messages, null, 2)], { type: 'application/json' })
    const url = URL.createObjectURL(blob)
    const a = document.createElement('a')
    a.href = url
    a.download = `session-${s.id}.json`
    a.click()
    URL.revokeObjectURL(url)
  } catch {
    toast.error('导出失败')
  }
}

/** P3-1: open the fork dialog for this session. */
function forkSession(s: { id: string; title?: string; firstMessage: string }) {
  closeMenus()
  forkTarget.value = { id: s.id, title: s.title || s.firstMessage || s.id.slice(0, 8) }
}

/** P3-1: fork done — refresh the list (force, the new session bypasses the
 *  5s cache) and switch to the new session. */
async function onForked(newSessionId: string) {
  forkTarget.value = null
  await sessionStore.fetchList(true)
  sessionStore.switchTo(newSessionId)
}

/** P2（2026-09-11）：未送达徽标文案——无未读返回 null（不渲染），
 *  超过 9 显示 9+。集中一处，模板免 undefined 收窄问题。 */
function undeliveredBadge(s: { undelivered?: number }): string | null {
  const n = s.undelivered ?? 0
  if (n <= 0) return null
  return n > 9 ? '9+' : String(n)
}

/** L22（2026-11-03 snooze 排队）：暂停期排队徽标文案——无排队返回 null
 *  （后端只在 >0 时投影 pendingCount）。 */
function pendingBadge(s: { pendingCount?: number }): string | null {
  const n = s.pendingCount ?? 0
  if (n <= 0) return null
  return n > 9 ? '9+' : String(n)
}

// ---------------------------------------------------------------------------
// L22（2026-11-03）：跨设备移动（导入）+ session PR（变更对比弹窗）
// ---------------------------------------------------------------------------

/** 导入会话：文件选择器读导出 JSON（裸消息数组或 {messages:[...]} 两种
 *  形态都收——后者兼容本侧栏「📥 导出」的下载产物）。session_id 缺省 =
 *  服务端生成 uuid；目标已存在 = 后端诚实拒绝（导入不覆盖）。 */
const importInput = ref<HTMLInputElement | null>(null)

function triggerImport() {
  closeMenus()
  importInput.value?.click()
}

async function onImportFile(e: Event) {
  const input = e.target as HTMLInputElement
  const file = input.files?.[0]
  input.value = '' // 复位——允许重复选同一文件
  if (!file) return
  let messages: unknown[]
  try {
    const parsed = JSON.parse(await file.text())
    if (Array.isArray(parsed)) messages = parsed
    else if (Array.isArray(parsed?.messages)) messages = parsed.messages
    else {
      toast.error('文件格式不对：应为导出的消息数组或 { messages: [...] }')
      return
    }
  } catch {
    toast.error('文件不是合法 JSON')
    return
  }
  try {
    const out = await importSession({ messages })
    toast.success(`已导入会话（${out.imported} 条消息）`)
    await sessionStore.fetchList(true)
  } catch (e: any) {
    toast.error(typeof e === 'string' ? e : e?.message || '导入失败')
  }
}

/** 变更对比弹窗（session PR 最小形态）：拉全量消息行（file_changes 随行），
 *  交给 SessionChangesPanel 聚合 + 逐文件 file_diff。 */
const prSession = ref<{ id: string; name: string } | null>(null)
const prMessages = ref<unknown[]>([])
const prLoading = ref(false)

function openChanges(s: SessionEntry) {
  closeMenus()
  // 在飞围栏（BUG-20261106-029）：stale 导出响应不得写别人（或新开）的弹窗
  // ——旧实现 then 无条件覆盖 prMessages（关 A 开 B 后 A 晚到 → B 弹窗显 A
  // 的 file_changes）、catch 无条件关 prSession（A 晚败 → 正在看的 B 弹窗
  // 被强制关掉）。围栏=响应到达时 prSession 仍是本会话。
  const sid = s.id
  prSession.value = { id: sid, name: title(s) }
  prMessages.value = []
  prLoading.value = true
  sessionStore
    .exportSession(sid)
    .then((resp) => {
      if (prSession.value?.id !== sid) return
      prMessages.value = resp.messages ?? []
    })
    .catch(() => {
      if (prSession.value?.id !== sid) return
      toast.error('加载会话消息失败')
      prSession.value = null
    })
    .finally(() => {
      if (prSession.value?.id === sid) prLoading.value = false
    })
}

/** 弹窗内有无变更（零变更给诚实空态——面板自身 v-if 也会隐藏）。 */
const hasPrChanges = computed(
  () =>
    Array.isArray(prMessages.value) &&
    prMessages.value.some((m: any) => Array.isArray(m?.file_changes) && m.file_changes.length > 0),
)

// ---------------------------------------------------------------------------
// B11（2026-10-18 snooze）：会话暂停——UI 标记 + 到期自动唤醒（后端 sweeper
// 摘标记 + 注入恢复 system 行）。期间消息照常处理；snoozedUntil 在未来 =
// 暂停中（列表回填的旧标记若已过期但 sweeper 尚未跑，按未暂停渲染——
// 唤醒是后端的职责，前端不自作主张摘标记）。
// ---------------------------------------------------------------------------

/** 暂停中判定：snoozedUntil 存在且在未来。 */
function isSnoozed(s: Pick<SessionEntry, 'snoozedUntil'>): boolean {
  if (!s.snoozedUntil) return false
  const due = new Date(s.snoozedUntil)
  return !isNaN(due.getTime()) && due.getTime() > Date.now()
}

/** 暂停徽标 tooltip（灰显行 title 复用）：剩余时长 + 备注。 */
function snoozeTip(s: SessionEntry): string {
  const due = new Date(s.snoozedUntil || '')
  const mins = Math.max(0, Math.round((due.getTime() - Date.now()) / 60000))
  const remain = mins >= 60 ? `${Math.floor(mins / 60)} 小时 ${mins % 60} 分` : `${mins} 分钟`
  return `已暂停（${remain}后自动恢复）${s.snoozeNote ? ` · ${s.snoozeNote}` : ''}`
}

/** 暂停会话：prompt 输入时长（30m / 2h / 1d / 纯分钟数 / RFC3339）。
 *  相对形态在前端折算成相对秒数（后端只认 秒数/RFC3339）。 */
async function snoozeSession(s: SessionEntry) {
  closeMenus()
  const raw = prompt(
    '暂停这个会话到什么时候？（如 30m / 2h / 1d / 90 分钟；到期自动恢复，期间消息照常处理）',
    '2h',
  )
  if (raw === null) return
  const input = raw.trim()
  if (!input) return
  let until: string
  const rel = input.match(/^(\d+)\s*(分(?:钟)?|h|小时|d|天)?$/i)
  if (rel) {
    const n = parseInt(rel[1], 10)
    const unit = (rel[2] || 'm').toLowerCase()
    // 中文单位显式等值匹配（'小时' 不以 'h' 开头、'天' 不以 'd' 开头——
    // startsWith 会把它们错落到分钟档）。
    const mult =
      unit === 'h' || unit === '小时' ? 3600 : unit === 'd' || unit === '天' ? 86400 : 60
    const secs = n * mult
    if (secs <= 0) {
      toast.error('时长必须为正数')
      return
    }
    until = String(secs)
  } else {
    // 非相对形态 → 按 RFC3339 透传（后端校验过去时刻）。
    const d = new Date(input)
    if (isNaN(d.getTime()) || d.getTime() <= Date.now()) {
      toast.error('无法识别的时长或时刻（示例：30m / 2h / 1d / 90 分钟）')
      return
    }
    until = d.toISOString()
  }
  try {
    await snooze(s.id, until)
    toast.success(`已暂停「${title(s)}」`)
    await sessionStore.fetchList(true)
  } catch (e: any) {
    toast.error(typeof e === 'string' ? e : e?.message || '暂停失败')
  }
}

/** 取消暂停（立即恢复）。幂等——标记已被 sweeper 摘除时也回成功。 */
async function unsnoozeSession(s: SessionEntry) {
  closeMenus()
  try {
    await unsnooze(s.id)
    toast.success(`「${title(s)}」已恢复`)
    await sessionStore.fetchList(true)
  } catch (e: any) {
    toast.error(typeof e === 'string' ? e : e?.message || '恢复失败')
  }
}

/** detach（2026-10-20）：脱离父分支——清血缘 meta，与会话的父会话平级
 *  独立（子分支跟随脱离，整棵子树独立）。不可逆；消息内容不受影响。 */
async function detachSession(s: SessionEntry) {
  closeMenus()
  const ok = confirm(
    `脱离父分支：「${title(s)}」将变成与父会话平级的独立会话。\n\n` +
      `· 不可恢复（血缘关联不会保留）\n` +
      `· 它下面的子分支会一并脱离\n` +
      `· 消息内容不受影响\n\n确定脱离？`,
  )
  if (!ok) return
  try {
    await detach(s.id)
    toast.success(`「${title(s)}」已脱离父分支`)
    await sessionStore.fetchList(true)
  } catch (e: any) {
    toast.error(typeof e === 'string' ? e : e?.message || '脱离失败')
  }
}

// ---------------------------------------------------------------------------
// 批量管理（2026-10-30 回收站）：多选模式——顶部功能区「☑ 批量」进入，
// 行点击改为勾选/取消（不再切换会话），底部浮动工具条 全选 / 删除所选(N) /
// 取消。删除 = 逐条顺序调 sessions.delete（默认移入回收站；每条过各自的
// history gate），单条失败不中断批次，完成后刷新 + toast 汇总（决策③：
// 批量删除 = 批量进回收站，真删除去 日志 → 回收站）。
// ---------------------------------------------------------------------------
const batchMode = ref(false)
const batchSelected = ref<Set<string>>(new Set())
const batchBusy = ref(false)

function toggleBatchMode() {
  closeMenus()
  batchMode.value = !batchMode.value
  batchSelected.value = new Set()
}

function toggleBatchSelect(id: string) {
  const next = new Set(batchSelected.value)
  if (next.has(id)) {
    next.delete(id)
  } else {
    next.add(id)
  }
  batchSelected.value = next
}

/** 全选本组（组头按钮；对话组=对话区全部，含孤儿组独立全选）。 */
function batchSelectGroup(grp: GroupRow) {
  const next = new Set(batchSelected.value)
  for (const s of grp.items) next.add(s.id)
  batchSelected.value = next
}

function batchSelectAll() {
  const next = new Set<string>()
  for (const grp of displayGroups.value) {
    for (const s of grp.items) next.add(s.id)
  }
  batchSelected.value = next
}

async function batchDeleteSelected() {
  const ids = [...batchSelected.value]
  if (ids.length === 0) return
  if (!confirm(`将 ${ids.length} 个会话移入回收站，90 天后自动清除；可在 日志 → 回收站 恢复。`)) return
  batchBusy.value = true
  const failed: string[] = []
  try {
    // 逐条顺序（无批量 WSAPI；每条各自过 history gate 与 cron 级联）。
    // source=batch：回收站条目来源徽标「批量删除」的依据（2026-10-30
    // 浏览器 E2E T4 根修——此前批量删除误记单个删除）。
    for (const id of ids) {
      const ok = await sessionStore.remove(id, 'batch')
      if (ok) unpinIfDeleted(id)
      else failed.push(id)
    }
  } finally {
    batchBusy.value = false
    batchSelected.value = new Set()
    batchMode.value = false
    await sessionStore.fetchList(true)
  }
  if (failed.length > 0) {
    toast.error(`删除完成：成功 ${ids.length - failed.length} 个，失败 ${failed.length} 个（${failed.join('、')}）`)
  } else {
    toast.success(`已将 ${ids.length} 个会话移入回收站`)
  }
}

// ---------------------------------------------------------------------------
// 会话信息（行菜单）：sessions.list 已回填的静态信息只读展示——归属/
// 时间/消息数/用量/模型/fork 血缘。零额外请求（消息数即 list 的
// messageCount；逐轮明细在 Dashboard 日志视图）。
// ---------------------------------------------------------------------------

const infoSession = ref<SessionEntry | null>(null)

function showInfo(s: SessionEntry) {
  closeMenus()
  infoSession.value = s
}

function projectOf(s: SessionEntry): string {
  if (!s.projectId) return '对话'
  return sessionStore.projects.find(p => p.id === s.projectId)?.name ?? '已移除'
}

function fmtTime(ts?: string): string {
  if (!ts) return '—'
  const d = new Date(ts)
  return isNaN(d.getTime()) ? ts : d.toLocaleString('zh-CN', { hour12: false })
}

function fmtTokens(n?: number): string {
  return n == null ? '—' : n.toLocaleString('zh-CN')
}

function fmtCost(c?: number): string {
  return c == null ? '—' : `$${c.toFixed(4)}`
}

// ---------------------------------------------------------------------------
// E4 (2026-09-05): fork 血缘标记（sessions.list 回填 parent/parentTitle/
// forkedAtTurn）。父会话在列表里 → 可点击跳转；不在（已删/异源会话）→
// 纯文本标记不误导。
// ---------------------------------------------------------------------------

type ForkRef = { id: string; title?: string; firstMessage: string; parent?: string; parentTitle?: string; forkedAtTurn?: number }

/** 父会话 sid（`agent:main:session:{sid}` → `{sid}`；异形 key 原样返回）。 */
function parentSid(s: ForkRef): string {
  return s.parent?.replace(/^agent:main:session:/, '') ?? ''
}

function parentInList(s: ForkRef): boolean {
  return !!s.parent && sessionStore.sessions.some(x => x.id === parentSid(s))
}

function forkLabel(s: ForkRef): string {
  const base = s.parentTitle || parentSid(s)
  return s.forkedAtTurn ? `分叉自「${base}」· 第 ${s.forkedAtTurn} 轮` : `分叉自「${base}」`
}

function goParent(s: ForkRef) {
  if (!parentInList(s)) return
  sessionStore.switchTo(parentSid(s))
}

function relTime(ts: string): string {
  if (!ts) return ''
  const d = new Date(ts)
  const diff = (Date.now() - d.getTime()) / 1000
  if (diff < 60) return '刚刚'
  if (diff < 3600) return `${Math.floor(diff / 60)} 分钟前`
  if (diff < 86400) return `${Math.floor(diff / 3600)} 小时前`
  return d.toLocaleDateString('zh-CN')
}
</script>

<template>
  <div class="session-sidebar">
    <!-- 顶部功能区：新建对话 + 两行按钮（行1 定时/Skills/MCP/命令；
         行2 批量/导入/工作区。fn-btn flex:1 均分，两行各自铺满不溢出） -->
    <div class="sidebar-functions">
      <button class="fn-new-chat" @click="newChat" title="新对话">＋ 新建对话</button>
      <div class="fn-row">
        <button class="fn-btn" @click="gotoPage('/tasks')" title="定时任务">⏱ 定时</button>
        <button class="fn-btn" @click="gotoPage('/skills')" title="Skills">⬡ Skills</button>
        <button class="fn-btn" @click="gotoPage('/mcp')" title="MCP 服务器管理">⇄ MCP</button>
        <button class="fn-btn" @click="gotoPage('/commands')" title="命令注册表">⌘ 命令</button>
      </div>
      <div class="fn-row">
        <!-- 批量管理（2026-10-30）：多选 + 批量进回收站 -->
        <button
          class="fn-btn"
          :class="{ on: batchMode }"
          data-test="batch-toggle"
          @click="toggleBatchMode"
          title="批量管理：多选会话，批量移入回收站"
        >☑ 批量</button>
        <!-- L22（2026-11-03 跨设备移动）：导入会话（导出 JSON 重建） -->
        <button class="fn-btn" data-test="import-toggle" @click="triggerImport" title="导入会话：选择导出的 JSON 文件重建会话">⤓ 导入</button>
        <button
          class="fn-btn"
          :class="{ on: !fileTree.collapsed.value }"
          @click="fileTree.toggle()"
          title="工作区文件树"
        >📁 工作区</button>
        <!-- D10（2026-11-15）：浏览器点名面板开合（feature gate：VITE_FEATURE_BROWSER） -->
        <button
          v-if="browserEnabled"
          class="fn-btn"
          :class="{ on: browserPanel.open.value }"
          data-test="browser-panel-toggle"
          @click="browserPanel.toggle()"
          title="浏览器点名：选工作标签页，AI 只操作被点名页"
        >🌐 浏览器</button>
        <input
          ref="importInput"
          type="file"
          accept=".json,application/json"
          style="display: none"
          @change="onImportFile"
        />
      </div>
    </div>

    <div class="session-list" @click="closeMenus">
      <!-- 项目区标题条（循环外；零项目时入口仍可达，F1） -->
      <div class="section-bar proj-section-bar">
        <span class="section-label">项目</span>
        <span class="section-spacer" />
        <!-- projects.max 就近编辑（批次 3）：热生效于下次新建判定 -->
        <label
          v-if="projectMax !== null"
          class="proj-max-edit"
          title="项目数上限（projects.max）：超过上限时新建被拒；改动即时保存，热生效于下次新建"
        >
          <input
            v-model.number="projectMax"
            type="number"
            min="1"
            max="16"
            data-test="project-max-input"
            @change="saveProjectMax"
            @click.stop
          />
        </label>
        <!-- ＋恒 = 新建项目（2026-12-10：分叉语义归资源窗「＋项目」，侧栏不劫持创建入口） -->
        <button class="project-create-btn" title="新建项目" @click="showProjectModal = true">＋</button>
      </div>
      <div v-if="sessionStore.projects.length === 0" class="section-empty">暂无项目——点「＋」注册一个目录</div>

      <template v-for="grp in displayGroups" :key="grp.key">
        <!-- 对话组前注入区块标题条（对话组无组头；⇅ 为排序循环按钮） -->
        <div v-if="grp.key === '__chat'" class="section-bar">
          <span class="section-label">对话</span>
          <span class="section-spacer" />
          <button
            v-if="batchMode"
            class="sort-toggle"
            data-test="batch-select-chat"
            @click.stop="batchSelectGroup(grp)"
            :title="`全选本组（${grp.items.length}）`"
          >全选</button>
          <button
            class="sort-toggle"
            @click.stop="cycleSort"
            :title="`会话排序：${SORT_LABELS[sessionSort]}（点击切换 最近 → 创建 → 名称）`"
          >⇅ {{ SORT_LABELS[sessionSort] }}</button>
        </div>
        <!-- 组头：折叠 / 名称 / 计数 / 就地新建 / 溢出菜单（菜单本体是文件末尾的 Teleport 浮层） -->
        <div
          v-else-if="grp.header"
          class="group-header"
          :class="{ unavailable: !grp.header.available, orphan: grp.header.orphan, 'menu-open': menu?.kind === 'group' && menu.key === grp.key }"
        >
          <span class="caret" @click.stop="toggleCollapse(grp.key)">{{ isCollapsed(grp.key) ? '▸' : '▾' }}</span>
          <template v-if="renaming === grp.key">
            <input
              v-model="renameBuf"
              class="rename-input"
              @click.stop
              @keyup.enter="commitRename"
              @blur="commitRename"
            />
          </template>
          <template v-else>
            <span class="group-icon" aria-hidden="true">📁</span>
            <span v-if="isProjectPinned(grp.key)" class="pin-flag" title="已置顶">📌</span>
            <span class="group-name" :title="grp.header.name">{{ grp.header.name }}</span>
            <span
              v-if="!grp.header.available"
              class="group-warn"
              :title="grp.header.orphan ? '项目已移除（仅解除分组，文件未删）' : '目录不可用'"
            >⚠</span>
            <span class="group-count">({{ grp.items.length }})</span>
          </template>
          <span class="group-spacer" />
          <!-- 批量模式下孤儿组也开放「全选本组」（孤儿会话同样可批量进回收站） -->
          <span v-if="!grp.header.orphan || batchMode" class="group-actions" @click.stop>
            <button
              v-if="batchMode"
              class="add-in-group"
              data-test="batch-select-group"
              @click="batchSelectGroup(grp)"
              :title="`全选本组（${grp.items.length}）`"
            >全选</button>
            <template v-if="!batchMode">
              <button
                v-if="grp.header.available"
                class="add-in-group"
                @click="newChatIn(grp.key)"
                :title="`在「${grp.header.name}」新建会话`"
              >＋</button>
              <button
                class="group-more"
                aria-haspopup="menu"
                :aria-expanded="menu?.kind === 'group' && menu.key === grp.key ? 'true' : 'false'"
                @click="toggleGroupMenu(grp.key, $event)"
                title="项目菜单"
              >⋯</button>
            </template>
          </span>
        </div>

        <!-- 会话行（对话组 / 项目组 / 孤儿组单源复用；折叠时不渲染）。
             2026-10-20 改版：组容器化——项目/孤儿组的会话体包 .group-body
             （左缩进 + 1px 垂直导轨线），对话组（无组头）不包作对照。 -->
        <div v-if="!isCollapsed(grp.key)" :class="{ 'group-body': !!grp.header }">
          <!-- 谱系缩进（2026-10-20 收敛 10px/级）；--depth 供 .session-item::before 画树杈 -->
          <div
            v-for="s in visibleItems(grp)"
            :key="s.id"
            class="session-item"
            :data-session-id="s.id"
            :class="{ active: s.id === currentId, orphaned: grp.header?.orphan, snoozed: isSnoozed(s), branched: s.lineageDepth > 0, batching: batchMode, picked: batchMode && batchSelected.has(s.id), 'menu-open': menu?.kind === 'row' && menu.key === s.id }"
            :title="isSnoozed(s) ? snoozeTip(s) : undefined"
            :style="s.lineageDepth > 0 ? { paddingLeft: `${10 + s.lineageDepth * 10}px`, '--depth': s.lineageDepth } : undefined"
            @click="batchMode ? toggleBatchSelect(s.id) : select(s.id)"
          >
            <div class="session-title">
              <!-- 批量管理（2026-10-30）：多选勾选框（行点击=勾选切换） -->
              <span
                v-if="batchMode"
                class="batch-check"
                data-test="batch-check"
              >{{ batchSelected.has(s.id) ? '☑' : '☐' }}</span>
              <!-- M6: pinned 会话标题前缀标记（置顶行的视觉识别） -->
              <span v-if="isPinned(s.id)" class="pin-flag" title="已置顶">📌</span>
              <!-- 2026-10-20：分支会话标记（⑂ 弱化色前缀，取代旧 fork-line 的 ↳ 行首） -->
              <span v-if="s.parent" class="fork-marker" title="分支会话">⑂</span>
              {{ title(s) }}
              <!-- （2026-12-10 会话列表实时状态显示）服务端忙/闲徽标：该
                   会话在任意入口（本窗口/其他窗口/后台 cron 等）有在飞
                   回合——呼吸绿点。与 ⏰/💤/🔓 徽标共存不互斥。 -->
              <span
                v-if="chatStore.isServerBusy(s.id)"
                class="busy-dot"
                title="会话进行中"
              ></span>
              <!-- B11（2026-10-18 snooze）: 暂停中徽标（行灰显 + 到期自动恢复）。 -->
              <span
                v-if="isSnoozed(s)"
                class="snooze-badge"
                :title="snoozeTip(s)"
              >⏰</span>
              <!-- L22（2026-11-03 snooze 排队）: 暂停期排队条数徽标（恢复后
                   自动投递；后端 >0 才投影）。 -->
              <span
                v-if="pendingBadge(s)"
                class="pending-badge"
                :title="`暂停期已排队 ${s.pendingCount} 条消息，恢复后自动投递`"
              >💤{{ pendingBadge(s) }}</span>
              <!-- P2（2026-09-11）: 未送达回复徽标（assistant 推送失败时后端
                   打点；点开拉取历史后清零）。 -->
              <span
                v-if="undeliveredBadge(s)"
                class="undelivered-badge"
                :title="`有未送达的回复（已落盘，打开即见）`"
              >{{ undeliveredBadge(s) }}</span>
              <!-- 会话级全部放行徽标（2026-10-24 长任务无人值守计划）：
                   该会话所有安全审批自动放行中——一眼可见的高危状态。 -->
              <span
                v-if="s.allow_all"
                class="allow-all-badge"
                title="本会话全部放行中：所有安全审批自动批准（硬拒绝与急停不受影响）"
              >🔓</span>
            </div>
            <!-- E4: fork 血缘标记（父在列表可点击跳转；不在则纯文本）。
                 ↳ 前缀已升格为标题行内 ⑂ marker（2026-10-20）。 -->
            <div
              v-if="s.parent"
              class="session-fork-line"
              :class="{ link: parentInList(s) }"
              :title="parentInList(s) ? '跳转到父会话' : '父会话不在列表中'"
              @click.stop="goParent(s)"
            >{{ forkLabel(s) }}</div>
            <!-- M5: 会话用量（tokens/cost，sessions.list 回填；无记录不占位） -->
            <div v-if="usage(s)" class="session-usage">{{ usage(s) }}</div>
            <div class="session-meta">
              <span>{{ relTime(s.lastTime || s.startTime) }}</span>
              <button
                v-if="!batchMode"
                class="row-more"
                aria-haspopup="menu"
                :aria-expanded="menu?.kind === 'row' && menu.key === s.id ? 'true' : 'false'"
                @click.stop="toggleRowMenu(s.id, $event)"
                title="会话菜单"
              >⋯</button>
            </div>
          </div>
          <!-- C：组内超出 SHOW_MORE_CAP 条时的展开/收起 footer（计数=全量-已见） -->
          <button
            v-if="grp.items.length > SHOW_MORE_CAP"
            class="show-more"
            @click.stop="toggleExpanded(grp.key)"
          >{{ isExpanded(grp.key) ? '收起' : `显示更多 (${grp.items.length - SHOW_MORE_CAP})` }}</button>
        </div>
        <!-- 对话区空态（区块内提示，替代整列表 .empty） -->
        <div
          v-if="grp.key === '__chat' && chatSessions.length === 0 && !sessionStore.listLoading"
          class="section-empty"
        >暂无会话，点上方「＋ 新建对话」开始</div>
      </template>
    </div>

    <!-- 批量管理浮动工具条（2026-10-30）：吸底常驻——全选 / 删除所选(N) / 取消 -->
    <div v-if="batchMode" class="batch-toolbar" data-test="batch-toolbar">
      <button class="batch-btn" data-test="batch-select-all" :disabled="batchBusy" @click="batchSelectAll">全选</button>
      <button
        class="batch-btn danger"
        data-test="batch-delete"
        :disabled="batchBusy || batchSelected.size === 0"
        @click="batchDeleteSelected"
      >{{ batchBusy ? '删除中…' : `删除所选(${batchSelected.size})` }}</button>
      <button class="batch-btn" data-test="batch-cancel" :disabled="batchBusy" @click="toggleBatchMode">取消</button>
    </div>

    <!-- 会话信息只读弹窗（行菜单） -->
    <div v-if="infoSession" class="modal-backdrop" @click.self="infoSession = null">
      <div class="modal-box info-box">
        <h3>会话信息</h3>
        <div class="info-grid">
          <span class="info-k">标题</span><span class="info-v">{{ title(infoSession) }}</span>
          <span class="info-k">归属</span><span class="info-v">{{ projectOf(infoSession) }}</span>
          <!-- 会话资产区（2026-11-12）：已绑定 home 的会话展示解析路径；
               未绑定（存量 lenient）后端不加字段 → 行整个不渲染。 -->
          <template v-if="infoSession.home">
            <span class="info-k">会话资产区</span>
            <span class="info-v info-home">{{ infoSession.home }}</span>
          </template>
          <span class="info-k">创建时间</span><span class="info-v">{{ fmtTime(infoSession.startTime) }}</span>
          <span class="info-k">最后活动</span><span class="info-v">{{ fmtTime(infoSession.lastTime) }}</span>
          <span class="info-k">消息数</span><span class="info-v">{{ infoSession.messageCount }}</span>
          <span class="info-k">Tokens</span><span class="info-v">{{ fmtTokens(infoSession.tokens) }}</span>
          <span class="info-k">费用</span><span class="info-v">{{ fmtCost(infoSession.cost) }}</span>
          <span class="info-k">模型</span><span class="info-v">{{ infoSession.model || '—' }}</span>
          <template v-if="infoSession.parent">
            <span class="info-k">父分支</span>
            <span class="info-v">{{ infoSession.parentTitle || parentSid(infoSession) }}<template v-if="infoSession.forkedAtTurn"> · 第 {{ infoSession.forkedAtTurn }} 轮</template><template v-if="infoSession.forkReason"> · 缘由：{{ infoSession.forkReason }}</template></span>
          </template>
          <!-- WS9/P17：谱系祖先链（根 → 父 ↳ 缩进，末行 · 当前会话）。
               无祖先（非 fork/父已删且链断）不渲染——零增量。 -->
          <template v-if="infoSession.lineage && infoSession.lineage.ancestors.length > 0">
            <span class="info-k">谱系</span>
            <span class="info-v lineage-chain">
              <span
                v-for="(ln, i) in lineageChainLines(infoSession.lineage.ancestors, title(infoSession))"
                :key="i"
                class="lineage-line"
              >{{ ln }}</span>
            </span>
          </template>
          <!-- WS9/P17：最近一次回退记录（meta.last_rewind；no-op 不写）。 -->
          <template v-if="infoSession.lastRewind">
            <span class="info-k">分支回退</span>
            <span class="info-v">第 {{ infoSession.lastRewind.at_index }} 行起截断 · 弃 {{ infoSession.lastRewind.dropped_turns }} 轮 / {{ infoSession.lastRewind.dropped_rows }} 行<template v-if="infoSession.lastRewind.ts"> · {{ fmtTime(infoSession.lastRewind.ts) }}</template></span>
          </template>
          <!-- WS9/P18：分支摘要预览（160 字符截断；全文注入走 agent 侧）。 -->
          <template v-if="infoSession.branchSummaryPreview">
            <span class="info-k">分支摘要</span>
            <span class="info-v lineage-summary">{{ infoSession.branchSummaryPreview }}</span>
          </template>
        </div>
        <div class="info-actions">
          <button class="info-close" @click="infoSession = null">关闭</button>
        </div>
      </div>
    </div>

    <!-- L22（2026-11-03）：会话变更对比弹窗（session PR 最小形态）——
         复用 SessionChangesPanel（file_changes 聚合 + 逐文件 file_diff）。 -->
    <div v-if="prSession" class="modal-backdrop" @click.self="prSession = null">
      <div class="modal-box pr-box">
        <h3>🔀 变更对比 — {{ prSession.name }}</h3>
        <div v-if="prLoading" class="pr-hint">⟳ 加载中...</div>
        <template v-else>
          <SessionChangesPanel :session="prSession.id" :messages="prMessages" />
          <div v-if="!hasPrChanges" class="pr-hint">本会话没有文件变更记录（file_changes 随 assistant 回复落盘）。</div>
        </template>
        <div class="info-actions">
          <button class="info-close" @click="prSession = null">关闭</button>
        </div>
      </div>
    </div>

    <!-- P3-1: session fork dialog -->
    <ForkSessionModal
      v-if="forkTarget"
      :session-id="forkTarget.id"
      :session-title="forkTarget.title"
      @close="forkTarget = null"
      @forked="onForked"
    />
    <!-- L6++ F1: 新建项目弹窗（＋按钮恒走此弹窗；add-dir 分叉已归资源窗，2026-12-10） -->
    <ProjectCreateModal v-if="showProjectModal" @close="showProjectModal = false" />

    <!-- 「⋯」浮层菜单（项目组头 / 会话行共用）：Teleport 到 body——脱离滚动
         容器（底部行不被裁）与行的层叠上下文（暂停/已移除行不被邻行盖）；
         落点由 placeAnchoredMenu 裁定。样式在文件末尾的非 scoped 块。 -->
    <Teleport to="body">
      <div
        v-if="menu"
        ref="menuEl"
        class="session-menu"
        role="menu"
        :style="menuStyle"
        @keydown.down.prevent="focusMenuItem(1)"
        @keydown.up.prevent="focusMenuItem(-1)"
      >
        <button
          v-for="it in menuItems"
          :key="it.key"
          class="session-menu-item"
          :class="{ danger: it.danger }"
          role="menuitem"
          type="button"
          @click="it.run()"
        >
          <span class="session-menu-icon" aria-hidden="true">
            <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path :d="it.icon" /></svg>
          </span>
          <span class="session-menu-label">{{ it.label }}</span>
        </button>
      </div>
    </Teleport>
  </div>
</template>

<style scoped>
.session-sidebar {
  width: 260px;
  min-width: 260px;
  border-right: 1px solid var(--border);
  display: flex;
  flex-direction: column;
  background: var(--surface);
  height: 100%;
}
/* 顶部功能区 */
.sidebar-functions {
  padding: 10px;
  border-bottom: 1px solid var(--border);
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.fn-new-chat {
  width: 100%;
  padding: 8px 10px;
  font-size: 13px;
  font-weight: 600;
  border: 1px solid var(--accent);
  border-radius: 6px;
  background: transparent;
  color: var(--accent);
  cursor: pointer;
}
.fn-new-chat:hover {
  background: var(--accent-muted);
}
.fn-row {
  display: flex;
  gap: 6px;
}
.fn-btn {
  flex: 1;
  padding: 5px 4px;
  font-size: 12px;
  border: 1px solid var(--border);
  border-radius: 6px;
  background: transparent;
  color: var(--text-muted);
  cursor: pointer;
  white-space: nowrap;
}
.fn-btn:hover {
  color: var(--text);
  background: var(--bg-primary);
}
.fn-btn.on {
  color: var(--accent);
  border-color: var(--accent);
}
.session-list {
  flex: 1;
  overflow-y: auto;
  padding: 6px;
}
/* 区块标题条（项目 / 对话） */
.section-bar {
  display: flex;
  align-items: center;
  gap: 4px;
  padding: 10px 6px 4px;
  margin-top: 4px;
  font-size: 12px;
  font-weight: 600;
  color: var(--text-muted);
}
.proj-section-bar {
  border-top: none;
  margin-top: 0;
}
.section-spacer {
  flex: 1;
}
.project-create-btn {
  padding: 0 8px;
  font-size: 14px;
  line-height: 20px;
  border: none;
  background: transparent;
  color: var(--accent);
  cursor: pointer;
  border-radius: 4px;
}
.project-create-btn:hover {
  background: var(--accent-muted);
}
/* projects.max 就近编辑（批次 3）：标题条内的迷你数字输入 */
.proj-max-edit {
  display: flex;
  align-items: center;
  margin-right: 4px;
}
.proj-max-edit input {
  width: 40px;
  padding: 1px 4px;
  font-size: 11px;
  text-align: center;
  border: 1px solid var(--border-light);
  border-radius: 4px;
  background: transparent;
  color: var(--text-muted);
}
.proj-max-edit input:focus {
  color: var(--text-primary);
}
.section-empty {
  padding: 4px 8px 8px;
  color: var(--text-muted);
  font-size: 12px;
}
.session-item {
  padding: 10px;
  border-radius: 6px;
  cursor: pointer;
  margin-bottom: 4px;
  border-left: 3px solid transparent;
  position: relative;
}
/* 2026-10-20：分支行树杈连接线——从父会话缩进列垂下、钩到本行标题
 * （::before 相对 padding box 定位；--depth 由行内 style 注入，
 * left = 10px×depth 恰对齐父会话文本起点，横臂收到本行文本前 2px）。 */
.session-item.branched::before {
  content: '';
  position: absolute;
  left: calc(10px * var(--depth));
  top: 0;
  width: 8px;
  height: 15px;
  border-left: 1px solid var(--border);
  border-bottom: 1px solid var(--border);
}
.session-item:hover,
.session-item.menu-open {
  background: var(--bg-primary);
}
/* 2026-12-20：「⋯」菜单开着的行保持强调（.menu-open）——菜单是 body 上的
 * 浮层，指针移到菜单上时行的 :hover 丢了。menu-open 规则排在 .active 之前
 * （同特异度后者胜）：活动行的菜单开着时仍保持活动底色。 */
.session-item.active {
  background: var(--accent-muted);
  border-left-color: var(--accent);
}
/* L6++：孤儿组会话弱化（可浏览/可删；视觉上与活动组区分） */
.session-item.orphaned {
  opacity: 0.6;
}
/* B11（2026-10-18 snooze）：暂停中会话弱化（比孤儿略浅——状态是暂时的，
 * 到期自动恢复；hover/active 恢复全亮保证可操作）。 */
.session-item.snoozed {
  opacity: 0.55;
}
.session-item.snoozed:hover,
.session-item.snoozed.active {
  opacity: 1;
}
/* 菜单开着的暂停/已移除行同样恢复全亮（强调菜单归属的那一行） */
.session-item.orphaned.menu-open,
.session-item.snoozed.menu-open {
  opacity: 1;
}
/* 批量管理（2026-10-30）：勾选行高亮 + 勾选框 */
.session-item.batching .batch-check {
  display: inline;
}
.batch-check {
  display: none;
  margin-right: 4px;
  color: var(--accent);
  font-size: 13px;
}
.session-item.picked {
  background: var(--accent-muted);
  border-left-color: var(--accent);
}
/* 批量管理浮动工具条：吸底常驻（侧栏 flex 列尾） */
.batch-toolbar {
  display: flex;
  gap: 6px;
  padding: 8px 10px;
  border-top: 1px solid var(--border);
  background: var(--surface);
}
.batch-btn {
  flex: 1;
  padding: 6px 4px;
  font-size: 12px;
  border: 1px solid var(--border);
  border-radius: 6px;
  background: transparent;
  color: var(--text-muted);
  cursor: pointer;
  white-space: nowrap;
}
.batch-btn:hover:not(:disabled) {
  color: var(--text);
  background: var(--bg-primary);
}
.batch-btn:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}
.batch-btn.danger {
  color: #ef4444;
  border-color: rgba(239, 68, 68, 0.5);
}
.batch-btn.danger:hover:not(:disabled) {
  background: rgba(239, 68, 68, 0.1);
  color: #ef4444;
}
.session-title {
  font-size: 13px;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  margin-bottom: 4px;
  padding-right: 18px;
}
.session-usage {
  font-size: 11px;
  color: var(--text-muted);
  opacity: 0.85;
  margin-bottom: 4px;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
/* E4: fork 血缘标记（缩进 + 弱化；父在列表时 hover 下划线示可点） */
.session-fork-line {
  font-size: 11px;
  color: var(--text-muted);
  padding-left: 8px;
  margin-bottom: 4px;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.session-fork-line.link {
  cursor: pointer;
}
.session-fork-line.link:hover {
  color: var(--accent);
  text-decoration: underline;
}
.session-meta {
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 11px;
  color: var(--text-muted);
}
/* 会话行「⋯」：hover 显现（触屏/键盘可聚焦），active 行常显；菜单开着时常显
 * 并保持按下态（菜单是 body 上的浮层，指针在菜单上时行不再 :hover） */
.row-more {
  background: none;
  border: none;
  color: var(--text-muted);
  cursor: pointer;
  padding: 0 6px;
  font-size: 14px;
  line-height: 1;
  border-radius: 4px;
  opacity: 0;
}
.session-item:hover .row-more,
.session-item.active .row-more,
.session-item.menu-open .row-more,
.row-more:focus-visible {
  opacity: 1;
}
.row-more:hover,
.session-item.menu-open .row-more {
  color: var(--text);
  background: var(--accent-muted);
}
/* M6: 会话 pin——置顶标记（入口在行菜单；B 轮项目组头复用同一标记） */
.pin-flag {
  font-size: 10px;
  margin-right: 2px;
}
/* 2026-10-20：分支会话标记（标题行内弱化前缀，取代旧 fork-line 行首 ↳） */
.fork-marker {
  color: var(--text-muted);
  font-size: 11px;
  margin-right: 2px;
}
/* P2（2026-09-11）: 未送达回复徽标——标题右侧小圆点计数 */
.undelivered-badge {
  margin-left: 6px;
  min-width: 14px;
  height: 14px;
  padding: 0 4px;
  border-radius: 7px;
  background: var(--accent, #e5484d);
  color: #fff;
  font-size: 10px;
  line-height: 14px;
  font-weight: 600;
  text-align: center;
  display: inline-block;
  vertical-align: 1px;
}
/* B11（2026-10-18 snooze）: 暂停中徽标——⏰ 字符（无底色，弱化行内
 * 视觉锚点；tooltip 由行级 snoozeTip 承担） */
.snooze-badge {
  margin-left: 6px;
  font-size: 11px;
  display: inline-block;
  vertical-align: 1px;
}
/* 会话级全部放行徽标（2026-10-24）：🔓 字符（高危状态一眼可见；
 * tooltip 由行内 title 承担） */
.allow-all-badge {
  margin-left: 6px;
  font-size: 11px;
  display: inline-block;
  vertical-align: 1px;
}
/* L22（2026-11-03 snooze 排队）: 暂停期排队徽标——💤+n（弱化行内视觉
 * 锚点；tooltip 行内 title 承担；后端 >0 才投影 pendingCount） */
.pending-badge {
  margin-left: 6px;
  font-size: 11px;
  display: inline-block;
  vertical-align: 1px;
}
/* （2026-12-10 会话列表实时状态显示）服务端忙/闲徽标——呼吸绿点：
 * 该会话在任意入口有在飞回合。prefers-reduced-motion 下退化为静态点。 */
.busy-dot {
  margin-left: 6px;
  width: 8px;
  height: 8px;
  border-radius: 50%;
  background: var(--success, #2ea043);
  display: inline-block;
  vertical-align: 2px;
  animation: busy-dot-breathe 1.6s ease-in-out infinite;
}
@keyframes busy-dot-breathe {
  0%,
  100% {
    opacity: 1;
    transform: scale(1);
  }
  50% {
    opacity: 0.45;
    transform: scale(0.8);
  }
}
@media (prefers-reduced-motion: reduce) {
  .busy-dot {
    animation: none;
  }
}
/* L22（2026-11-03）：变更对比弹窗（session PR 最小形态）——面板与空态
 * 提示；modal-box/modal-backdrop/info-actions 样式复用会话信息弹窗。 */
.pr-box {
  width: 640px;
  max-width: 90vw;
  max-height: 80vh;
  overflow: auto;
}
.pr-hint {
  padding: var(--space-2, 4px) 0;
  color: var(--text-muted);
  font-size: 12px;
}
/* A：对话区排序循环按钮（⇅ + 当前档位，档位见 SORT_LABELS） */
.sort-toggle {
  background: none;
  border: none;
  color: var(--text-muted);
  font-size: 11px;
  cursor: pointer;
  padding: 1px 6px;
  border-radius: 4px;
  white-space: nowrap;
}
.sort-toggle:hover {
  color: var(--text);
  background: var(--bg-primary);
}
/* C：组内「显示更多 (N) / 收起」footer */
.show-more {
  display: block;
  width: 100%;
  margin: 2px 0 6px;
  padding: 4px 0;
  font-size: 11px;
  color: var(--text-muted);
  background: none;
  border: none;
  border-radius: 6px;
  cursor: pointer;
  text-align: center;
}
.show-more:hover {
  color: var(--text);
  background: var(--bg-primary);
}
/* 2026-10-20：组容器化——项目/孤儿组的会话体统一缩进 + 左侧 1px 垂直
 * 导轨线；对话组（无组头）不包此容器，会话行与容器外对齐作对照。 */
.group-body {
  margin-left: 7px;
  padding-left: 7px;
  border-left: 1px solid var(--border);
}
.empty {
  padding: 20px 12px;
  color: var(--text-muted);
  font-size: 13px;
  text-align: center;
}
/* L6++：组头。2026-10-20 容器化——中性背景条 + 圆角，📁 前缀图标，
 * 计数徽章化（文本仍为 (N)，grouping.spec 断言钉住）。 */
.group-header {
  display: flex;
  align-items: center;
  gap: 4px;
  padding: 6px 8px;
  margin-top: 2px;
  font-size: 12px;
  font-weight: 600;
  cursor: default;
  position: relative;
  background: var(--surface-hover);
  border-radius: 6px;
}
.group-icon {
  font-size: 12px;
  margin-right: 2px;
  line-height: 1;
}
.group-header .caret {
  cursor: pointer;
  color: var(--text-muted);
  font-size: 10px;
  width: 12px;
}
.group-header .group-name {
  min-width: 0;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.group-header.unavailable .group-name {
  color: var(--text-muted);
  text-decoration: line-through;
}
.group-header.orphan .group-name {
  color: var(--text-muted);
}
.group-warn {
  color: #e0a800;
  font-size: 11px;
}
.group-count {
  color: var(--text-muted);
  font-weight: 400;
  font-size: 11px;
  background: var(--bg-primary);
  border-radius: 8px;
  padding: 0 6px;
  margin-left: 2px;
  line-height: 16px;
}
.group-spacer {
  flex: 1;
}
.group-actions {
  display: flex;
  align-items: center;
  opacity: 0;
}
.group-header:hover .group-actions,
.group-actions:focus-within,
.group-header.menu-open .group-actions {
  opacity: 1;
}
.add-in-group {
  background: none;
  border: none;
  color: var(--accent);
  cursor: pointer;
  padding: 0 4px;
  font-size: 12px;
  line-height: 1;
}
.group-more {
  background: none;
  border: none;
  color: var(--text-muted);
  cursor: pointer;
  padding: 0 4px;
  font-size: 14px;
  line-height: 1;
  border-radius: 4px;
}
.group-more:hover,
.add-in-group:hover {
  color: var(--accent);
}
/* 菜单开着的组头：「⋯」常显并保持按下态（菜单是 body 上的浮层，指针在
 * 菜单上时组头不再 :hover） */
.group-header.menu-open .group-more {
  color: var(--accent);
  background: var(--accent-muted);
}
/* 「⋯」菜单本体（.session-menu*）Teleport 到 body，脱离 scoped 作用域——
 * 样式在文件末尾的非 scoped 块。 */
.rename-input {
  flex: 1;
  min-width: 0;
  font-size: 12px;
  padding: 2px 4px;
  border: 1px solid var(--accent);
  border-radius: 3px;
  background: var(--bg-primary);
  color: inherit;
}
/* 重命名进行中：spacer/动作钮让位，输入框占满组头（否则 flex:1 平分自由空间只剩 ~90px 宽） */
.rename-input ~ .group-spacer,
.rename-input ~ .group-actions {
  display: none;
}
/* 会话信息弹窗：遮罩用全局 .modal-backdrop（fixed 全视口+居中）。
   勿用 class="modal"——components.css 的全局 .modal 是弹窗盒子样式
   （width:90%/max-width:540px），会污染遮罩层把全视口遮罩缩成 540×720 小方块。 */
.modal-box {
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 8px;
  padding: 16px;
  min-width: 320px;
  max-width: 460px;
  max-height: 80vh;
  overflow-y: auto;
}
.modal-box h3 {
  margin: 0 0 12px;
  font-size: 14px;
}
.info-grid {
  display: grid;
  grid-template-columns: 72px 1fr;
  gap: 6px 10px;
  font-size: 12px;
}
.info-k {
  color: var(--text-muted);
}
.info-v {
  word-break: break-all;
}
/* 会话资产区路径（2026-11-12）：等宽小字（路径长、可复制语义）。 */
.info-home {
  font-family: var(--font-mono, monospace);
  font-size: 11px;
  color: var(--text-secondary);
}
/* WS9/P17：谱系祖先链（↳ 缩进行）——pre-wrap 保住行首缩进空格。 */
.lineage-chain {
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.lineage-line {
  white-space: pre-wrap;
  word-break: break-all;
}
/* WS9/P18：分支摘要预览（弱化色 + 限高，全文真相源在会话 meta）。 */
.lineage-summary {
  color: var(--text-muted);
  display: block;
  max-height: 96px;
  overflow-y: auto;
  white-space: pre-wrap;
}
.info-actions {
  margin-top: 14px;
  text-align: right;
}
.info-close {
  padding: 4px 14px;
  font-size: 12px;
  border: 1px solid var(--border);
  border-radius: 4px;
  background: transparent;
  color: inherit;
  cursor: pointer;
}
.info-close:hover {
  background: var(--bg-primary);
}
</style>

<style>
/* 「⋯」浮层菜单（2026-12-20）：Teleport 到 body——脱离 scoped 作用域，用全局
 * 类名（session-menu 命名空间，仓内无同名；先例 ChatPanel .msg-menu /
 * ContextMenu .ctx-menu 同为此写法）。规格沿用改造前的菜单：12px 字号、
 * 6px 圆角、无内边距、项高 28px；宽度 = 图标位 16 + 间距 8 + 文字 + 两侧
 * 10px（文字起点统一 34px，最长项「移除并删除会话」撑出 128px，两种菜单同宽）。 */
.session-menu {
  position: fixed;
  z-index: 2101;
  min-width: 128px;
  max-height: calc(100vh - 16px); /* = placeAnchoredMenu 的上下边距 8px×2 */
  overflow-x: hidden;
  overflow-y: auto;
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 6px;
  box-shadow: 0 4px 12px rgba(0, 0, 0, 0.25);
  color: var(--text);
}
.session-menu-item {
  display: flex;
  align-items: center;
  gap: 8px;
  width: 100%;
  padding: 6px 10px;
  border: none;
  border-radius: 0;
  background: none;
  /* 无全局 button 字体重置：显式继承 body 字体（改造前菜单项是 UA 按钮字体） */
  font-family: inherit;
  font-size: 12px;
  font-weight: 400;
  line-height: 16px;
  color: inherit;
  text-align: left;
  white-space: nowrap;
  cursor: pointer;
}
.session-menu-item:hover,
.session-menu-item:focus-visible {
  background: var(--bg-primary);
  outline: none;
}
.session-menu-item.danger:hover,
.session-menu-item.danger:focus-visible {
  color: #dc3545;
}
/* 图标位：固定 16px（改造前图标是文字首字符，宽 6~16.5px 不等） */
.session-menu-icon {
  flex: 0 0 16px;
  width: 16px;
  height: 16px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
}
.session-menu-icon svg {
  display: block;
}
.session-menu-label {
  flex: 1 1 auto;
}
</style>
