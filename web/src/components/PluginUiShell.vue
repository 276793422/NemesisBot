<script setup lang="ts">
// 通用插件 UI shell（P0.6 插件 UI 通用服务面）：manifest 驱动竖导航 +
// iframe 宿主 + 一次性票据桥。
//
// 机制 100% 通用——本组件不认识任何具体插件；消费者（通用插件页
// PluginUiView）传插件注册名实例化。框架只画导航并承载页面，页面本体归
// 插件（v2 契约单 DLL 内嵌资源，np_ui_manifest 定分区结构 /
// np_ui_resource 出页面）。
//
// 票据桥时序（后端契约见 nemesis_web::plugins_ui 模块头）：
//   ① 装载前 shell（Dashboard 会话）领一枚票据代为兑换，只为把插件作用域
//      cookie 预植进浏览器 cookie jar（见 plantScopeCookie——页面资源是带
//      不了自定义头的导航/子资源请求，闸只认这个 cookie）
//   ② iframe 加载后发 `npui-ready` → shell 调 WSAPI `plugins.ui.ticket`
//      （Dashboard 会话）→ postMessage `npui-ticket` 回 iframe → iframe
//      POST /api/plugins/{p}/ui/exchange 兑换作用域凭据（60s 一次性票据）。
//   握手由 iframe 发起（防票据早于页面就绪丢失）；postMessage 用同源
//   origin（非 '*'）+ source 校验。
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useWSAPI } from '../composables/useWSAPI'
import { useTheme } from '../composables/useTheme'
import { authedFetch } from '../lib/authFetch'

interface UiSection {
  id: string
  label: string
  icon: string
  group: string
  /** 导航角标短标记（空 = 无徽标；灰置分区批次注记）。 */
  badge: string
  entry: boolean
}
interface UiPluginSummary {
  plugin: string
  title: string
  version: string
  sections: UiSection[]
}

const props = defineProps<{ plugin: string }>()

const { request } = useWSAPI()
// 主题一致性（私有插件 UI 框架拍板的官方通道）：插件页拿不到宿主 CSS 变量，
// 主题经 `?theme=` 查询参数随分区 URL 下发；运行中切主题 = iframe 按当前
// 分区重载（分区态本就无共享运行时，重载无代价）。插件侧自会 fallback 到
// 系统偏好——旧插件不认这个参数也不受影响。
const { theme } = useTheme()

const loading = ref(true)
const loadError = ref('')
const notRegistered = ref(false)
const manifest = ref<UiPluginSummary | null>(null)
const active = ref('')
const iframeSrc = ref('')
const frameEl = ref<HTMLIFrameElement | null>(null)

// 竖导航分组模型：group 空段 = 无组头直挂；组序 = 分区首现序（后端
// parse_ui_manifest 只查重 id / entry 唯一，组结构是纯展示层推导）。
const navGroups = computed<{ group: string; items: UiSection[] }[]>(() => {
  const out: { group: string; items: UiSection[] }[] = []
  for (const s of manifest.value?.sections ?? []) {
    const last = out[out.length - 1]
    if (s.group && last && last.group === s.group) last.items.push(s)
    else out.push({ group: s.group, items: [s] })
  }
  return out
})

function sectionUrl(id: string): string {
  const m = manifest.value
  if (!m) return 'about:blank'
  const v = encodeURIComponent(m.version)
  // hash 承载分区 id（插件页面自行消费）；?v= 版本参数 = 资源缓存 bust
  //（插件换版重载后 URL 变化，浏览器缓存天然失效）；?theme= = 宿主主题
  // 下发（插件页自管配色一致性）。
  return `/plugins/${encodeURIComponent(props.plugin)}/ui/index.html?v=${v}&theme=${encodeURIComponent(theme.value)}#/${encodeURIComponent(id)}`
}

// 首屏引导（作用域 cookie 预植）。iframe 文档与页面子资源是浏览器导航 /
// <link> / <script> 请求，**带不了自定义头**——正式态资源闸只认 dashboard
// token 头或本插件作用域 cookie，而 cookie 是 HttpOnly、只能由票据兑换
// 下发（兑换又要页面 JS 先跑起来）。先有鸡先有蛋在此解：iframe 装载之前
// 由 Dashboard 会话领一枚票据代为兑换，只取响应的 Set-Cookie（同源共享
// cookie jar，Path 限本插件 UI 子树）；凭据本体丢弃不用——页面自己的凭据
// 仍走页面发起的握手（npui-ready → 新票据 → 页面自己兑换），父页面不经手
// 页面凭据的边界不变。失败不阻断装载：引导态（auth_token 空）资源闸本就
// 放行，正式态失败则 iframe 如实呈现服务端拒绝。
async function plantScopeCookie(): Promise<boolean> {
  try {
    const out = (await request('plugins.ui', 'ticket', { plugin: props.plugin })) as {
      ticket?: string
    }
    if (!out?.ticket) return false
    const resp = await authedFetch(`/api/plugins/${encodeURIComponent(props.plugin)}/ui/exchange`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ ticket: out.ticket }),
    })
    return resp.ok
  } catch {
    return false
  }
}

// 装载一个分区：先预植 cookie，再给 iframe 赋 src（每次装载都重植——
// cookie 是会话级且随凭据 12h TTL，不依赖上次残留）。
let loadSeq = 0
async function loadSection(id: string) {
  const seq = ++loadSeq
  await plantScopeCookie()
  // 等待期间用户又切了分区/主题 → 本次作废（最后一次操作说了算）。
  if (seq !== loadSeq) return
  iframeSrc.value = sectionUrl(id)
}

function select(id: string) {
  if (!manifest.value || id === active.value) return
  active.value = id
  // 页内分区导航优先（GCUI.navigate 契约——插件页自证在场即接管本次切换：
  // 同文档 hash 导航，票据桥/作用域 WS/SSE 全程存活，切换零重载零握手重放，
  // 毫秒级完成）。页面未实现该契约（旧插件页 / iframe 尚未装载完）→ 回落
  // 整页重载（v1 行为：每分区独立页面加载，完整握手重放）。
  type GcUiWindow = Window & { GCUI?: { navigate?: (sectionId: string) => boolean } }
  const win = frameEl.value?.contentWindow as GcUiWindow | null | undefined
  if (win?.GCUI?.navigate && win.GCUI.navigate(id)) return
  void loadSection(id)
}

// 运行中切主题：按当前分区重载 iframe（新主题参数随 URL 下发）。
watch(theme, () => {
  if (manifest.value && active.value) void loadSection(active.value)
})

let ticketInFlight = false
async function sendTicket() {
  if (ticketInFlight) return
  ticketInFlight = true
  try {
    const out = await request('plugins.ui', 'ticket', { plugin: props.plugin })
    const win = frameEl.value?.contentWindow
    win?.postMessage({ type: 'npui-ticket', ticket: out.ticket }, window.location.origin)
  } catch {
    // 票据签发失败静默——iframe 内自证卡会如实显示「兑换失败」。
  } finally {
    ticketInFlight = false
  }
}

function onMessage(ev: MessageEvent) {
  const d = ev.data as { type?: string; plugin?: string } | null
  if (!d || d.type !== 'npui-ready') return
  if (ev.source !== frameEl.value?.contentWindow) return // 只认自家 iframe
  if (d.plugin && d.plugin !== props.plugin) return // 握手插件名不符忽略
  void sendTicket()
}

onMounted(async () => {
  window.addEventListener('message', onMessage)
  try {
    const out = (await request('plugins.ui', 'list')) as {
      plugins: UiPluginSummary[]
      hint?: string
    }
    manifest.value = out.plugins.find((p: UiPluginSummary) => p.plugin === props.plugin) ?? null
    if (!manifest.value) {
      notRegistered.value = true
      loadError.value =
        out.hint || `插件 ${props.plugin} 未装载或未带 UI 面（np_ui_* 双导出缺席）。`
      return
    }
    const entry = manifest.value.sections.find((s) => s.entry) ?? manifest.value.sections[0]
    active.value = entry.id
    // 首载同样先预植 cookie 再给 src（见 plantScopeCookie）。
    void loadSection(entry.id)
  } catch {
    loadError.value = 'plugins.ui.list 查询失败（网关不可达）。'
  } finally {
    loading.value = false
  }
})

onBeforeUnmount(() => window.removeEventListener('message', onMessage))
</script>

<template>
  <div class="pui-shell">
    <!-- 加载中 / 不可用（不在册 或 清单查询失败）两态（空态上移 shell 层——
         机制通用，消费者页面不再各自实现这两态）。查询失败同样落空态卡：
         loadError 只在两个失败分支写入，此处按它在场与否裁决。 -->
    <div v-if="loading" class="pui-empty"><span class="muted">查询插件 UI 清单…</span></div>

    <div v-else-if="notRegistered || loadError" class="pui-empty">
      <div class="empty-icon">◫</div>
      <h2>插件页面不可用</h2>
      <p class="empty-hint">{{ loadError }}</p>
    </div>

    <template v-else-if="manifest">
      <aside class="pui-nav">
        <div class="pui-title" :title="manifest.plugin">
          {{ manifest.title }}
          <span class="pui-version mono">v{{ manifest.version }}</span>
        </div>
        <nav class="pui-groups">
          <div v-for="g in navGroups" :key="g.group || '_root'" class="pui-group">
            <div v-if="g.group" class="pui-group-head">{{ g.group }}</div>
            <button
              v-for="s in g.items"
              :key="s.id"
              class="pui-item"
              :class="{ active: s.id === active }"
              :title="s.label"
              @click="select(s.id)"
            >
              <span v-if="s.icon" class="pui-icon">{{ s.icon }}</span>
              <span class="pui-label">{{ s.label }}</span>
              <span v-if="s.badge" class="pui-badge">{{ s.badge }}</span>
            </button>
          </div>
        </nav>
      </aside>
      <div class="pui-frame-host">
        <!-- :key 绑 src：分区间 src 差异全在 fragment（?v=&theme= 相同）。
             本路径 = 回落装载（页面未实现 GCUI.navigate 页内契约 / 首载）：
             key 变化 = 元素整体替换，强制真实导航 + 完整握手重放。已实现
             页内导航的页面（插件自带页内导航）切换不经过这里——select() 直接改
             contentWindow.location.hash，本 iframe 元素原地不动。
             sandbox 带 allow-same-origin（2026-12-14 用户裁决 D5-A 接受
             现状）：同源是作用域 cookie 子资源装载的前置（opaque origin 下
             SameSite=Lax cookie 不随行），代价 = 插件页 JS 与 dashboard
             同源、可达全权主体——信任边界 = 插件签名 + 安装门，作用域凭据
             是纵深防御非边界（诚实声明，见 nemesis_web::plugins_ui 模块头
             信任模型注记）。 -->
        <iframe
          v-if="iframeSrc"
          :key="iframeSrc"
          ref="frameEl"
          class="pui-frame"
          :src="iframeSrc"
          sandbox="allow-scripts allow-forms allow-same-origin"
        ></iframe>
      </div>
    </template>
  </div>
</template>

<style scoped>
/* 主题 token 全走 theme.css 真相源；不引用 --nb-*。 */
.pui-shell {
  display: flex;
  /* 必须显式撑满消费者容器（shell-host 是 flex 行）：缺省 content-sizing 会
     收缩成 nav(200px) + iframe 默认宽(300px) = 500px 窄条——iframe 的
     flex:1 再正确也分不到空间（活机实测 iframe 恒 300px）。 */
  flex: 1;
  min-width: 0;
  gap: 0;
  height: 100%;
  min-height: 0;
  border: 1px solid var(--border);
  border-radius: var(--radius-md);
  overflow: hidden;
  background: var(--surface);
}

.pui-empty {
  flex: 1;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 10px;
  text-align: center;
  padding: 40px 24px;
}
.pui-empty .empty-icon { font-size: 42px; opacity: 0.45; }
.pui-empty h2 { margin: 0; font-size: 17px; color: var(--text-secondary); }
.pui-empty .empty-hint { margin: 0; font-size: var(--text-sm); color: var(--text-muted); max-width: 560px; }

.pui-nav {
  width: 200px;
  flex-shrink: 0;
  border-right: 1px solid var(--border);
  display: flex;
  flex-direction: column;
  overflow-y: auto;
}
.pui-title {
  padding: var(--space-3) var(--space-3);
  font-size: var(--text-sm);
  font-weight: 600;
  color: var(--text-secondary);
  display: flex;
  align-items: baseline;
  gap: 6px;
  border-bottom: 1px solid var(--border);
}
.pui-version { font-size: var(--text-xs); color: var(--text-muted); font-weight: 400; }

.pui-groups { display: flex; flex-direction: column; padding: 6px; gap: 2px; }
.pui-group { display: flex; flex-direction: column; gap: 2px; }
.pui-group + .pui-group { margin-top: 8px; }
.pui-group-head {
  font-size: var(--text-xs);
  color: var(--text-muted);
  padding: 2px 8px;
  text-transform: none;
}
.pui-item {
  display: flex;
  align-items: center;
  gap: 8px;
  border: none;
  background: transparent;
  color: var(--text-secondary);
  font-size: var(--text-sm);
  text-align: left;
  padding: 7px 10px;
  border-radius: var(--radius-sm, 6px);
  cursor: pointer;
}
.pui-item:hover { background: color-mix(in srgb, var(--accent) 8%, transparent); }
.pui-item.active {
  background: color-mix(in srgb, var(--accent) 14%, transparent);
  color: var(--accent);
}
.pui-icon { width: 18px; text-align: center; opacity: 0.85; }
.pui-label { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.pui-badge {
  flex: none;
  font-size: 11px;
  line-height: 1;
  padding: 2px 5px;
  border-radius: 8px;
  background: color-mix(in srgb, var(--text-dim, #999) 18%, transparent);
  color: var(--text-dim, #999);
}

.pui-frame-host { flex: 1; min-width: 0; display: flex; }
.pui-frame { flex: 1; border: none; background: var(--surface); }
.mono { font-family: var(--font-mono); }
</style>
