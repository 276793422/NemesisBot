<script setup lang="ts">
// 勾陈系统页（P0.6 起收缩为通用插件 UI shell 实例，`gouchen` feature /
// VITE_FEATURE_GOUCHEN 门控）：页面本体归插件（v2 契约 UI 面），本页只
// 装配通用 shell（PluginUiShell——机制 100% 通用，不认识具体插件）。
//
// 状态分层（三层语义与邮箱页同构）：
// - 编译态（gouchen feature 裁掉）：整页不存在（router/侧栏同闸）；
// - 运行时缺席（DLL 缺席/名册关/装载失败）：中央空态卡呈现后端 hint
//   （装载臂精确原因）+ 检查清单，绝不假成功；
// - 在场：插件带 UI 面 → PluginUiShell（竖导航 + iframe + 票据桥）+
//   底部运行态条（P0.5 信息卡折叠保留）；插件未带 UI 面（旧 v1 契约
//   DLL）→ 原样呈现装载信息卡 + 插件自报运行态。
import { ref, onMounted } from 'vue'
import { useWSAPI } from '../composables/useWSAPI'
import PluginUiShell from '../components/PluginUiShell.vue'

const GOUCHEN_PLUGIN = 'plugin_gouchen'

interface GouchenStatus {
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
}

const { request } = useWSAPI()

const status = ref<GouchenStatus | null>(null)
const uiEntry = ref<UiEntry | null>(null)
const loading = ref(false)
const statusOpen = ref(false)

async function load() {
  loading.value = true
  try {
    status.value = await request('gouchen', 'status')
  } catch {
    // 传输层失败（网关不可达等）——同样落空态；hint 缺省走通用文案
    status.value = { loaded: false }
  }
  try {
    const out = (await request('plugins.ui', 'list')) as { plugins: UiEntry[] }
    uiEntry.value = out.plugins.find((p: UiEntry) => p.plugin === GOUCHEN_PLUGIN) ?? null
  } catch {
    uiEntry.value = null
  }
  loading.value = false
}

onMounted(load)
</script>

<template>
  <div class="page gouchen-page">
    <div class="page-header">
      <h1>勾陈系统</h1>
      <div class="header-actions">
        <button class="btn" :disabled="loading" @click="load">↻ 刷新</button>
      </div>
    </div>

    <!-- 未装载空态卡（运行时缺席层）：hint 来自后端装载臂/探针的精确原因 -->
    <div v-if="status && !status.loaded" class="gouchen-empty">
      <div class="empty-icon">✦</div>
      <h2>勾陈未装载</h2>
      <p class="empty-hint">{{ status.hint || 'plugin_gouchen DLL 缺席、插件名册未启用或装载失败——见网关启动日志。' }}</p>
      <ul class="empty-checklist">
        <li>确认 <code>plugins/plugin_gouchen.dll</code>（exe 旁 plugins/ 目录）存在</li>
        <li>本构建需带 <code>gouchen</code> feature（非默认——单独构建/分发形态）</li>
        <li>插件名册 <code>config.plugin.native.json</code> 未将 plugin_gouchen 关闭（缺文件 = 默认启用）</li>
        <li>DLL / 名册 / feature 变更需重启网关生效</li>
      </ul>
      <div class="empty-actions">
        <button class="btn primary" @click="load">↻ 重试</button>
      </div>
    </div>

    <!-- 在场 + 带 UI 面：通用 shell（竖导航 + iframe + 票据桥）+ 底部运行态条 -->
    <template v-else-if="status && status.loaded && uiEntry">
      <div class="shell-host">
        <PluginUiShell :plugin="GOUCHEN_PLUGIN" />
      </div>
      <div class="status-strip">
        <button class="strip-toggle" @click="statusOpen = !statusOpen">
          <span class="strip-caret">{{ statusOpen ? '▾' : '▸' }}</span>
          勾陈运行态（{{ status.name }} · ABI v{{ status.abi_version }} · {{ status.tools?.length ?? 0 }} 工具）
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

    <!-- 在场但未带 UI 面（v1 契约 DLL）：原样呈现 P0.5 信息面 -->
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
           （竖导航 + iframe + 票据桥）——本形态 = 插件 DLL 还是 v1 契约 -->
      <div class="placeholder-note">
        当前 plugin_gouchen 未带 UI 面（v2 契约 np_ui_manifest / np_ui_resource 双导出缺席）——
        重新构建并部署新版 DLL 后，操作台 / 现场件面板等页面将经通用服务面自动装配。
      </div>
    </template>

    <div v-else class="muted pad">加载中…</div>
  </div>
</template>

<style scoped>
/* 主题 token 全走 theme.css 真相源（--accent/--text/--border/--surface 族）
   ——不引用 --nb-*（皮肤自定义名）；亮色主题自动跟随。 */
.gouchen-page { display: flex; flex-direction: column; gap: 12px; height: 100%; overflow-y: auto; }
.page-header { display: flex; align-items: center; justify-content: space-between; }
.header-actions { display: flex; gap: 8px; }

.gouchen-empty { border: 1px dashed var(--border); border-radius: 10px; padding: 40px 24px; display: flex; flex-direction: column; align-items: center; gap: 10px; text-align: center; margin-top: var(--space-2); }
.gouchen-empty .empty-icon { font-size: 42px; opacity: .45; }
.gouchen-empty h2 { margin: 0; font-size: 17px; color: var(--text-secondary); }
.gouchen-empty .empty-hint { margin: 0; font-size: var(--text-sm); color: var(--text-muted); max-width: 560px; }
.gouchen-empty .empty-checklist { margin: 6px 0 2px; padding: 0; list-style: none; text-align: left; font-size: var(--text-sm); color: var(--text-muted); display: flex; flex-direction: column; gap: 6px; max-width: 560px; }
.gouchen-empty .empty-checklist code { font-size: var(--text-xs); color: var(--accent); word-break: break-all; }
.gouchen-empty .empty-actions { display: flex; gap: var(--space-2); }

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
