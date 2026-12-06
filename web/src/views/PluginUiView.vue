<script setup lang="ts">
// 通用插件 UI 页（P0.7 基建通用化 Batch 3）：任意带 UI 面的原生插件
// （v2 契约 np_ui_manifest / np_ui_resource 双导出）经 `/plugins-ui/:plugin`
// 路由进入本页——页面本体归插件（契约 UI 面），本页只装配通用 shell
// （PluginUiShell——机制 100% 通用，不认识任何具体插件）。
//
// 侧栏「插件」动态组（Sidebar 按 plugins.ui.list 生成）是本页的常规入口；
// 直接改 URL 到未装载插件名也是合法入口（诚实空态）。路由参数变化时
// 重新装载（同一组件实例被复用，watch 而非只靠 onMounted）。
//
// 状态分层：
// - 运行时缺席（DLL 缺席/开关停用/装载失败）：中央空态卡呈现后端精确
//   原因（plugins.native.status 的 Err hint）+ 检查清单，绝不假成功；
// - 在场：插件带 UI 面 → PluginUiShell（竖导航 + iframe + 票据桥）+
//   底部运行态条（折叠信息卡）；插件未带 UI 面（v1 契约 DLL）→ 原样
//   呈现装载信息卡 + 插件自报运行态。
import { ref, computed, watch, onMounted } from 'vue'
import { useRoute } from 'vue-router'
import { useWSAPI } from '../composables/useWSAPI'
import PluginUiShell from '../components/PluginUiShell.vue'

const route = useRoute()
const plugin = computed(() => String(route.params.plugin ?? ''))

interface PluginStatus {
  loaded: boolean
  hint?: string
  name?: string
  prefix?: string
  abi_version?: number
  path?: string
  tools?: string[]
  plugin_status?: Record<string, unknown>
  status_error?: string
}

interface UiEntry {
  plugin: string
  title?: string
}

const { request } = useWSAPI()

const status = ref<PluginStatus | null>(null)
const uiEntry = ref<UiEntry | null>(null)
const loading = ref(false)
const statusOpen = ref(false)

async function load() {
  if (!plugin.value) return
  loading.value = true
  statusOpen.value = false
  try {
    status.value = await request('plugins.native', 'status', { plugin: plugin.value })
  } catch {
    // 传输层失败（网关不可达等）——同样落空态；hint 缺省走通用文案
    status.value = { loaded: false }
  }
  try {
    const out = (await request('plugins.ui', 'list')) as { plugins: UiEntry[] }
    uiEntry.value = out.plugins.find((p: UiEntry) => p.plugin === plugin.value) ?? null
  } catch {
    uiEntry.value = null
  }
  loading.value = false
}

watch(plugin, load)
onMounted(load)
</script>

<template>
  <div class="page pluginui-page">
    <div class="page-header">
      <!-- 页名优先 UI 清单 title（插件自报品牌，如「勾陈上宫天皇大帝系统」）
           ——注册名（plugin_gouchen）是路由身份不是展示名，只在清单缺席时兜底 -->
      <h1>{{ uiEntry?.title || (status?.loaded && status.name ? status.name : plugin) || '插件' }}</h1>
      <div class="header-actions">
        <button class="btn" :disabled="loading" @click="load">↻ 刷新</button>
      </div>
    </div>

    <!-- 未装载空态卡（运行时缺席层）：hint 来自后端装载闸的精确原因 -->
    <div v-if="status && !status.loaded" class="pluginui-empty">
      <div class="empty-icon">✦</div>
      <h2>插件未装载</h2>
      <p class="empty-hint">{{ status.hint || `plugins/ 目录中 ${plugin} 载荷缺席、开关停用或装载失败——见网关启动日志。` }}</p>
      <ul class="empty-checklist">
        <li>确认 <code>plugins/{{ plugin }}</code> 载荷（exe 旁 plugins/ 目录）存在</li>
        <li>插件开关 <code>config.plugin.native.json</code> 未将其停用（键缺席 + 签名有效 = 默认启用）</li>
        <li>载荷 / 开关变更需重启网关生效</li>
      </ul>
      <div class="empty-actions">
        <button class="btn primary" @click="load">↻ 重试</button>
      </div>
    </div>

    <!-- 在场 + 带 UI 面：通用 shell（竖导航 + iframe + 票据桥）+ 底部运行态条 -->
    <template v-else-if="status && status.loaded && uiEntry">
      <div class="shell-host">
        <PluginUiShell :plugin="plugin" />
      </div>
      <div class="status-strip">
        <button class="strip-toggle" @click="statusOpen = !statusOpen">
          <span class="strip-caret">{{ statusOpen ? '▾' : '▸' }}</span>
          插件运行态（{{ status.name }} · ABI v{{ status.abi_version }} · {{ status.tools?.length ?? 0 }} 工具）
        </button>
        <div v-if="statusOpen" class="strip-body">
          <div class="info-card">
            <div class="kv"><span class="k">注册名</span><span class="v mono">{{ status.name }}</span></div>
            <div class="kv"><span class="k">工具前缀</span><span class="v mono">{{ status.prefix }}_&lt;裸名&gt;</span></div>
            <div class="kv"><span class="k">ABI 版本</span><span class="v mono">{{ status.abi_version }}</span></div>
            <div class="kv"><span class="k">载荷路径</span><span class="v mono break">{{ status.path }}</span></div>
            <div class="kv"><span class="k">工具面</span>
              <span class="v">
                <span v-if="status.tools?.length" class="tool-chips">
                  <code v-for="t in status.tools" :key="t" class="tool-chip">{{ t }}</code>
                </span>
                <span v-else class="muted">（无工具）</span>
              </span>
            </div>
          </div>
          <div v-if="status.status_error" class="info-card warn">
            <div class="kv"><span class="k">运行态查询失败</span><span class="v">{{ status.status_error }}</span></div>
          </div>
          <div v-else-if="status.plugin_status" class="info-card">
            <div class="sec-title">插件自报运行态（np_status 透传）</div>
            <div class="kv" v-for="(val, key) in status.plugin_status" :key="key">
              <span class="k mono">{{ key }}</span><span class="v mono break">{{ JSON.stringify(val) }}</span>
            </div>
          </div>
        </div>
      </div>
    </template>

    <!-- 在场但未带 UI 面（v1 契约载荷）：原样呈现信息面 -->
    <template v-else-if="status && status.loaded">
      <div class="info-card">
        <div class="kv"><span class="k">注册名</span><span class="v mono">{{ status.name }}</span></div>
        <div class="kv"><span class="k">工具前缀</span><span class="v mono">{{ status.prefix }}_&lt;裸名&gt;</span></div>
        <div class="kv"><span class="k">ABI 版本</span><span class="v mono">{{ status.abi_version }}</span></div>
        <div class="kv"><span class="k">载荷路径</span><span class="v mono break">{{ status.path }}</span></div>
        <div class="kv"><span class="k">工具面</span>
          <span class="v">
            <span v-if="status.tools?.length" class="tool-chips">
              <code v-for="t in status.tools" :key="t" class="tool-chip">{{ t }}</code>
            </span>
            <span v-else class="muted">（无工具）</span>
          </span>
        </div>
      </div>

      <div v-if="status.status_error" class="info-card warn">
        <div class="kv"><span class="k">运行态查询失败</span><span class="v">{{ status.status_error }}</span></div>
      </div>

      <div v-else-if="status.plugin_status" class="info-card">
        <div class="sec-title">插件自报运行态（np_status 透传）</div>
        <div class="kv" v-for="(val, key) in status.plugin_status" :key="key">
          <span class="k mono">{{ key }}</span><span class="v mono break">{{ JSON.stringify(val) }}</span>
        </div>
      </div>

      <!-- 占位注记：带 UI 面（np_ui_* 双导出）的插件自动获得页面装配
           （竖导航 + iframe + 票据桥）——本形态 = 载荷还是 v1 契约 -->
      <div class="placeholder-note">
        当前 {{ plugin }} 未带 UI 面（v2 契约 np_ui_manifest / np_ui_resource 双导出缺席）——
        升级插件载荷后，插件自带页面将经通用服务面自动装配。
      </div>
    </template>

    <div v-else class="muted pad">加载中…</div>
  </div>
</template>

<style scoped>
/* 主题 token 全走 theme.css 真相源（--accent/--text/--border/--surface 族）
   ——不引用 --nb-*（皮肤自定义名）；亮色主题自动跟随。 */
.pluginui-page { display: flex; flex-direction: column; gap: 12px; height: 100%; overflow-y: auto; }
.page-header { display: flex; align-items: center; justify-content: space-between; }
.header-actions { display: flex; gap: 8px; }

.pluginui-empty { border: 1px dashed var(--border); border-radius: 10px; padding: 40px 24px; display: flex; flex-direction: column; align-items: center; gap: 10px; text-align: center; margin-top: var(--space-2); }
.pluginui-empty .empty-icon { font-size: 42px; opacity: .45; }
.pluginui-empty h2 { margin: 0; font-size: 17px; color: var(--text-secondary); }
.pluginui-empty .empty-hint { margin: 0; font-size: var(--text-sm); color: var(--text-muted); max-width: 560px; }
.pluginui-empty .empty-checklist { margin: 6px 0 2px; padding: 0; list-style: none; text-align: left; font-size: var(--text-sm); color: var(--text-muted); display: flex; flex-direction: column; gap: 6px; max-width: 560px; }
.pluginui-empty .empty-checklist code { font-size: var(--text-xs); color: var(--accent); word-break: break-all; }
.pluginui-empty .empty-actions { display: flex; gap: var(--space-2); }

.shell-host { flex: 1; min-height: 420px; display: flex; }

.status-strip { border: 1px solid var(--border); border-radius: var(--radius-md); overflow: hidden; }
.strip-toggle {
  width: 100%; display: flex; align-items: center; gap: 8px;
  background: transparent; border: none; color: var(--text-muted);
  font-size: var(--text-xs); padding: 8px var(--space-3); cursor: pointer;
  text-align: left;
}
.strip-toggle:hover { color: var(--text-secondary); }
.strip-caret { width: 12px; }
.strip-body { display: flex; flex-direction: column; gap: 8px; padding: var(--space-3); border-top: 1px solid var(--border); }

.info-card { border: 1px solid var(--border); border-radius: var(--radius-md); padding: var(--space-3) var(--space-4); display: flex; flex-direction: column; gap: 8px; }
.info-card.warn { border-color: color-mix(in srgb, var(--accent) 40%, var(--border)); }
.info-card .sec-title { font-size: var(--text-sm); color: var(--text-secondary); margin-bottom: 2px; }
.kv { display: flex; gap: 12px; align-items: baseline; }
.kv .k { min-width: 110px; font-size: var(--text-sm); color: var(--text-muted); flex-shrink: 0; }
.kv .v { font-size: var(--text-sm); color: var(--text-secondary); word-break: break-all; }
.mono { font-family: var(--font-mono); }
.break { word-break: break-all; }

.tool-chips { display: flex; gap: 6px; flex-wrap: wrap; }
.tool-chip { font-size: var(--text-xs); padding: 2px 8px; border: 1px solid var(--border); border-radius: 999px; color: var(--accent); }

.placeholder-note { border: 1px dashed var(--border); border-radius: var(--radius-md); padding: var(--space-3) var(--space-4); font-size: var(--text-sm); color: var(--text-muted); }
</style>
