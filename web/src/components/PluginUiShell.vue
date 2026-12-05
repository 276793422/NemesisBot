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
//   iframe 加载后发 `npui-ready` → shell 调 WSAPI `plugins.ui.ticket`
//   （Dashboard 会话）→ postMessage `npui-ticket` 回 iframe → iframe
//   POST /api/plugins/{p}/ui/exchange 兑换作用域凭据（60s 一次性票据）。
//   握手由 iframe 发起（防票据早于页面就绪丢失）；postMessage 用同源
//   origin（非 '*'）+ source 校验。
import { computed, onBeforeUnmount, onMounted, ref } from 'vue'
import { useWSAPI } from '../composables/useWSAPI'

interface UiSection {
  id: string
  label: string
  icon: string
  group: string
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
  //（插件换版重载后 URL 变化，浏览器缓存天然失效）。
  return `/plugins/${encodeURIComponent(props.plugin)}/ui/index.html?v=${v}#/${encodeURIComponent(id)}`
}

function select(id: string) {
  if (!manifest.value || id === active.value) return
  active.value = id
  // 分区切换 = iframe 重载（每分区独立页面加载——v1 形态，页面间无共享
  // 运行时是插件侧职责边界的一部分）。
  iframeSrc.value = sectionUrl(id)
}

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
    iframeSrc.value = sectionUrl(entry.id)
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
    <!-- 加载中 / 不在册 / 查询失败 三态（空态上移 shell 层——机制通用，
         消费者页面不再各自实现这三态） -->
    <div v-if="loading" class="pui-empty"><span class="muted">查询插件 UI 清单…</span></div>

    <div v-else-if="notRegistered" class="pui-empty">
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
            </button>
          </div>
        </nav>
      </aside>
      <div class="pui-frame-host">
        <iframe
          v-if="iframeSrc"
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

.pui-frame-host { flex: 1; min-width: 0; display: flex; }
.pui-frame { flex: 1; border: none; background: var(--surface); }
.mono { font-family: var(--font-mono); }
</style>
