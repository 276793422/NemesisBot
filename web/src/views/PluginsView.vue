<script setup lang="ts">
import { ref, computed, onMounted } from 'vue'
import { useWSAPI } from '../composables/useWSAPI'
import { useToast } from '../composables/useToast'

// 插件页（2026-09-29 三 Tab 重构）：异质插件体系各自成 Tab，不再单页混装。
// - WASM 插件（默认 Tab，主角）：沙盒化组件插件管理面 + 「是什么/怎么做」
//   引导 + 开发包（devkit）一键下载。2026-10-22 加载纪律反转：安装 ≠ 加载——
//   装完默认不加载，开关（config.plugin.wasm.json 记录位）决定装载与否。
//   2026-11-01 面板 LLM 总闸开关（wasm.panel_llm.get/set；总闸 × manifest
//   x-llm 声明双闸，缺省关——用户在此打开，不改 config 文件）。
// - 本地插件库：C-ABI 动态库（plugin_onnx/plugin_ui），只读探测总览。
//   P0.7 起含纯轨插件面（目录自动发现 plugin_<name> 库文件：已装载条目开关 +
//   签名徽标 + 信任按钮；未装载文件文件名条目 + 开关）。
// - 管线插件：T2 三段化（pre/around/post）进程内插件，启停即时生效。
// 编译期子系统 feature 状态已迁「关于」页「构建形态」tab（system.features）。

interface PluginEntry {
  id: string
  label: string
  used_by: string
  found: boolean
  filename: string
  path?: string
  capabilities?: string[]
  detail?: any
  /** 用户开关（config.plugin.native.json；缺省 = true）。 */
  enabled: boolean
  /** 开关即时生效（false = 重启 gateway 后生效）。 */
  immediate_effect: boolean
  /** 签名策略状态（mode=enforced 且 state!=Valid 时装载被拦；warn=放行示警；
   * dormant=策略关闭）。 */
  signature?: { mode: string; state: string | null; detail: string }
}

interface UnrecognizedLibrary {
  name: string
  path: string
}

/** 纯轨已装载条目（plugins.list → pure_plugins.loaded；装载期缓存信息投影）。 */
interface PureLoadedEntry {
  id: string
  prefix: string
  tools: string[]
  path: string
  enabled: boolean
  immediate_effect: boolean
  signature: { mode: string; state: string | null; detail: string; valid: boolean }
  /** 运行期信任位（per-boot 内存态；签名 Valid 的插件不消费此位）。 */
  trusted?: boolean
}

/** 纯轨未装载文件条目（文件名形态——不执行代码不猜名）。 */
interface PureUnloadedEntry {
  id: string
  filename: string
  /** absent = 无用户意志（缺省不装载）；off = 显式停用；on = 待重启装载。 */
  switch_state: 'absent' | 'off' | 'on'
}

interface PipelinePlugin {
  name: string
  scope: string | null
  enabled: boolean
  description: string
}

interface WasmPluginRow {
  slug: string
  name?: string
  version: string
  /** 未装载行（lockfile 有记录载荷缺席 / manifest 解析失败）= null。 */
  kind: string | null
  trust: string
  /** 开关记录位（config.plugin.wasm.json；缺省 false = 不加载）。 */
  enabled: boolean
  /** 注册表在场 = 运行态已装载。 */
  loaded: boolean
  wasm_sha256?: string
  min_tier?: string
  /** 接管声明（内置工具名清单；空 = 无。前端徽标数据源）。 */
  takes_over?: string[]
  egress?: string[]
  x_secret?: string[]
  /** 面板 LLM 声明位（manifest [permissions] x-llm；与总闸双闸，缺省关）。 */
  x_llm?: boolean
  tool?: { name: string; description: string; operation_type: string; min_tier: string } | null
  signed_by?: string
  /** 安装来源标记（lockfile origin）：`bootstrap:<源名>` = agent 自举装；null = 手动/手拷（不显示徽标）。 */
  origin?: string | null
  /** 未装载原因注记（manifest 解析失败 / 载荷目录缺失）。 */
  error?: string
}

interface WasmConfigData {
  slug: string
  enabled: boolean
  entries: Record<string, string>
  schema_keys: string[]
  /** schema 明细（键 → 描述 + 可选缺省；旧网关缺此字段 → 回落 schema_keys）。 */
  schema?: { key: string; desc: string; default: string | null }[]
  secret_keys: string[]
}

interface WasmLogLine {
  ts_ms: number
  level: string
  message: string
}

interface DevkitInfo {
  path: string
  dir: string
  size: number
  files: number
}

const { request } = useWSAPI()
const toast = useToast()

// 前端同步裁剪（customize 流程）：VITE_FEATURE_PLUGINS_WASM=false 时整个
// WASM Tab 隐藏（构建期 tree-shake 由路由级门控承担；页内 Tab 用运行时常量）。
const wasmFeatureEnabled = import.meta.env.VITE_FEATURE_PLUGINS_WASM !== 'false'

const activeTab = ref(wasmFeatureEnabled ? 'wasm' : 'native')

const plugins = ref<PluginEntry[]>([])
const pipelinePlugins = ref<PipelinePlugin[]>([])
const unrecognizedLibraries = ref<UnrecognizedLibrary[]>([])
const pureLoaded = ref<PureLoadedEntry[]>([])
const pureUnloaded = ref<PureUnloadedEntry[]>([])
const loading = ref(true)

const wasmPlugins = ref<WasmPluginRow[]>([])
const wasmAvailable = ref<boolean | null>(null) // null = 未探测
const wasmInstallDir = ref('')
const wasmAllowUnsigned = ref(false)
const wasmInstalling = ref(false)
const wasmExpanded = ref<string>('') // 展开详情的 slug（config/logs 二选一切换）
const wasmDetailTab = ref<'config' | 'logs'>('config')
const wasmConfig = ref<WasmConfigData | null>(null)
const wasmLogs = ref<WasmLogLine[]>([])
const wasmLogDropped = ref(0)

// 面板 LLM 总闸（2026-11-01 决策 C）：声明 x-llm 的插件可调模型补全。
// null = 状态读取失败（旧网关无此命令）→ 开关块隐藏，不装样子。
const panelLlm = ref<{ enabled: boolean; plugins: { slug: string }[] } | null>(null)

// devkit 下载（wasm.devkit_download）：zip 落 workspace/wasm-plugin-devkit/，
// 解包 devkit/；已存在默认拒绝，勾「覆盖」重下。
const devkitBusy = ref(false)
const devkitInfo = ref<DevkitInfo | null>(null)
const devkitOverwrite = ref(false)

const tabs = computed(() => {
  const t = [{ id: 'native', label: '本地插件库' }, { id: 'pipeline', label: '管线插件' }]
  // 说明 = WASM 是什么/怎么开发（2026-10-23 从 wasm 页签移出，wasm 页只留列表）
  if (!wasmFeatureEnabled) return t
  return [{ id: 'wasm', label: 'WASM 插件' }, ...t, { id: 'guide', label: '说明' }]
})

function humanSize(n: number): string {
  if (n >= 1024 * 1024) return (n / (1024 * 1024)).toFixed(1) + ' MB'
  if (n >= 1024) return (n / 1024).toFixed(1) + ' KB'
  return n + ' B'
}

async function loadPlugins() {
  loading.value = true
  try {
    const data = await request('plugins', 'list')
    plugins.value = data?.plugins || []
    pipelinePlugins.value = data?.pipeline_plugins || []
    unrecognizedLibraries.value = data?.unrecognized_libraries || []
    pureLoaded.value = data?.pure_plugins?.loaded || []
    pureUnloaded.value = data?.pure_plugins?.unloaded || []
  } catch (e: any) {
    toast.error('加载插件状态失败: ' + e)
  }
  loading.value = false
}

/** 原生插件开关（长期记忆 config.plugin.native.json）。即时生效型当场刷新语义提示，
 * 重启生效型明确告知「重启后生效」。 */
async function toggleNative(p: PluginEntry) {
  const target = !p.enabled
  try {
    const data = await request('plugins', 'native_set_enabled', { id: p.id, enabled: target })
    p.enabled = data?.enabled ?? target
    toast.success(
      `${p.label} 已${p.enabled ? '启用' : '停用'}${data?.note ? '（' + data.note + '）' : ''}`
    )
  } catch (e: any) {
    toast.error('开关写入失败: ' + e)
  }
}

/** 签名徽标文案与配色。enforced=拦截面（红）；warn=放行但如实示警（橙）；
 * dormant=策略关闭（灰）。 */
function signatureBadge(p: PluginEntry): { text: string; color: string } {
  const sig = p.signature
  if (!sig || sig.mode !== 'enforced') {
    if (sig && sig.mode === 'warn') {
      if (sig.state === 'Valid') return { text: '已验签', color: 'var(--success)' }
      return { text: '未验签（warn 放行）', color: 'var(--warning)' }
    }
    return { text: '签名策略休眠', color: 'var(--text-muted)' }
  }
  if (sig.state === 'Valid') return { text: '已验签', color: 'var(--success)' }
  if (sig.state) return { text: `签名拦截：${sig.state}`, color: 'var(--danger)' }
  return { text: '未验签', color: 'var(--warning)' }
}

/** 纯轨签名徽标：装载期裁定（Valid=静默信自声明；其余=信任阶梯接管）。 */
function pureSignatureBadge(p: PureLoadedEntry): { text: string; color: string } {
  const sig = p.signature
  if (sig?.valid) return { text: '已验签（自声明可信）', color: 'var(--success)' }
  if (sig?.state === 'Abnormal') return { text: '签名异常（逐笔安全管线）', color: 'var(--warning)' }
  return { text: '无密码学背书（逐笔安全管线）', color: 'var(--text-muted)' }
}

/** 纯轨插件信任位切换（plugins.native.trust；per-boot 内存态——重启后重做
 * 信任决策。签名 Valid 的插件恒静默信，不出信任按钮）。 */
async function togglePureTrust(p: PureLoadedEntry) {
  const target = !p.trusted
  try {
    await request('plugins.native', 'trust', { plugin: p.id, trusted: target })
    p.trusted = target
    toast.success(
      target
        ? `${p.prefix} 已信任（本次启动内自声明静默采信）`
        : `${p.prefix} 已撤销信任（工具调用逐笔过安全管线）`
    )
    // 撤销信任后刷新（信任位是后端内存态，本地同步即可，无需整页重载）
  } catch (e: any) {
    toast.error('信任切换失败: ' + e)
  }
}

/** 纯轨已装载条目开关（同 native_set_enabled 双轨键；重启生效）。 */
async function togglePureLoaded(p: PureLoadedEntry) {
  const target = !p.enabled
  try {
    const data = await request('plugins', 'native_set_enabled', { id: p.id, enabled: target })
    p.enabled = data?.enabled ?? target
    toast.success(`${p.prefix} 已${p.enabled ? '启用' : '停用'}（重启 gateway 后生效）`)
  } catch (e: any) {
    toast.error('开关写入失败: ' + e)
  }
}

/** 纯轨未装载文件开关（absent/off → on 写 true；on → off 写 false）。
 * 缺省态「无用户意志」被显式意志覆盖后长期记忆。 */
async function togglePureUnloaded(u: PureUnloadedEntry) {
  const target = u.switch_state !== 'on'
  try {
    const data = await request('plugins', 'native_set_enabled', { id: u.id, enabled: target })
    u.switch_state = data?.enabled ? 'on' : 'off'
    toast.success(
      target ? `${u.filename} 已启用（重启 gateway 后装载）` : `${u.filename} 已停用`
    )
  } catch (e: any) {
    toast.error('开关写入失败: ' + e)
  }
}

async function togglePipeline(p: PipelinePlugin) {
  try {
    const data = await request('plugins', 'set_metrics_enabled', { enabled: !p.enabled })
    p.enabled = data?.enabled ?? !p.enabled
    toast.success(`管线插件 ${p.name} 已${p.enabled ? '启用' : '停用'}`)
  } catch (e: any) {
    toast.error('切换失败: ' + e)
  }
}

async function loadWasm() {
  try {
    const data = await request('plugins', 'wasm.list')
    wasmPlugins.value = data?.plugins || []
    wasmAvailable.value = true
  } catch {
    wasmAvailable.value = false
    return
  }
  // 面板 LLM 总闸状态（独立 try/catch：旧网关无此命令时隐藏开关块，
  // 不影响插件列表本身）。
  try {
    const d = await request('plugins', 'wasm.panel_llm.get')
    panelLlm.value = {
      enabled: d?.enabled === true,
      plugins: Array.isArray(d?.plugins) ? d.plugins : [],
    }
  } catch {
    panelLlm.value = null
  }
}

/** 面板 LLM 总闸切换（wasm.panel_llm.set，热生效 + 重启保持）。 */
async function togglePanelLlm() {
  if (!panelLlm.value) return
  const target = !panelLlm.value.enabled
  try {
    const data = await request('plugins', 'wasm.panel_llm.set', { enabled: target })
    panelLlm.value.enabled = data?.enabled ?? target
    toast.success(
      target
        ? '面板 LLM 已开启：声明 x-llm 的插件可调用模型补全（优先 agents.small_model，未配置则回落主模型）'
        : '面板 LLM 已关闭：插件补全请求将被拒绝'
    )
  } catch (e: any) {
    toast.error('面板 LLM 开关写入失败: ' + e)
  }
}

async function downloadDevkit() {
  devkitBusy.value = true
  try {
    const data = await request('plugins', 'wasm.devkit_download', { overwrite: devkitOverwrite.value })
    devkitInfo.value = data
    devkitOverwrite.value = false
    toast.success('开发包已下载并解包，按引导三步即可编译出可安装插件')
  } catch (e: any) {
    toast.error('开发包下载失败: ' + e)
  }
  devkitBusy.value = false
}

async function wasmInstall() {
  // 函数内 busy 闸（BUG-20261127-014 同族横向排查补修）：输入框 @keyup.enter
  // 直调绕过按钮 :disabled——在飞时连按 Enter 并发双发请求。
  if (wasmInstalling.value) return
  const dir = wasmInstallDir.value.trim()
  if (!dir) {
    toast.error('请填写插件源目录（含 plugin.toml）')
    return
  }
  wasmInstalling.value = true
  try {
    const data = await request('plugins', 'wasm.install', {
      source_dir: dir,
      allow_unsigned: wasmAllowUnsigned.value,
    })
    if (data?.loaded) {
      toast.success(`插件 ${data?.plugin?.slug || dir} 安装完成（开关原开，已热装载新版）`)
    } else {
      toast.success(`插件 ${data?.plugin?.slug || dir} 已安装（默认不加载——打开插件开关即启用）`)
    }
    wasmInstallDir.value = ''
    await loadWasm()
  } catch (e: any) {
    toast.error('安装失败: ' + e)
  }
  wasmInstalling.value = false
}

async function wasmToggle(p: WasmPluginRow) {
  try {
    await request('plugins', p.enabled ? 'wasm.disable' : 'wasm.enable', { slug: p.slug })
    toast.success(`插件 ${p.slug} 已${p.enabled ? '停止加载' : '加载'}`)
    // 开关同时决定 loaded（disable=真摘除 / enable=装配），本地乐观翻位
    // 不够——按后端真相重拉。
    await loadWasm()
  } catch (e: any) {
    toast.error('切换失败: ' + e)
  }
}

async function wasmUninstall(p: WasmPluginRow) {
  if (!confirm(`卸载插件 ${p.slug}？（载荷删除，数据目录保留）`)) return
  try {
    await request('plugins', 'wasm.uninstall', { slug: p.slug })
    toast.success(`插件 ${p.slug} 已卸载`)
    if (wasmExpanded.value === p.slug) wasmExpanded.value = ''
    await loadWasm()
  } catch (e: any) {
    toast.error('卸载失败: ' + e)
  }
}

async function wasmShowDetail(p: WasmPluginRow, tab: 'config' | 'logs') {
  if (wasmExpanded.value === p.slug && wasmDetailTab.value === tab) {
    wasmExpanded.value = ''
    return
  }
  wasmExpanded.value = p.slug
  wasmDetailTab.value = tab
  if (tab === 'config') {
    wasmConfig.value = null
    try {
      wasmConfig.value = await request('plugins', 'wasm.config.get', { slug: p.slug })
    } catch (e: any) {
      toast.error('读取配置失败: ' + e)
    }
  } else {
    wasmLogs.value = []
    try {
      const data = await request('plugins', 'wasm.logs', { slug: p.slug })
      wasmLogs.value = data?.lines || []
      wasmLogDropped.value = data?.dropped || 0
    } catch (e: any) {
      toast.error('读取日志失败: ' + e)
    }
  }
}

async function wasmConfigSave(slug: string, key: string, value: string) {
  try {
    await request('plugins', 'wasm.config.set', { slug, key, value })
    toast.success(`配置 ${key} 已保存（下次调用生效）`)
    wasmConfig.value = await request('plugins', 'wasm.config.get', { slug })
  } catch (e: any) {
    toast.error('保存失败: ' + e)
  }
}

async function wasmConfigRemove(slug: string, key: string) {
  try {
    await request('plugins', 'wasm.config.set', { slug, key, remove: true })
    toast.success(`配置 ${key} 已清除`)
    wasmConfig.value = await request('plugins', 'wasm.config.get', { slug })
  } catch (e: any) {
    toast.error('清除失败: ' + e)
  }
}

function wasmTrustClass(trust: string): string {
  if (trust === 'trusted') return 'plugin-badge--ok'
  if (trust === 'review-recommended' || trust === 'review-required') return 'plugin-badge--warn'
  return 'plugin-badge--off'
}

/** 加载态徽标：●已加载 / ○未加载（开关开着未装载属于重启窗口，行内注记说明）。 */
function wasmLoadBadge(p: WasmPluginRow): { dot: string; color: string; text: string; badge: string } {
  if (p.loaded) return { dot: '●', color: 'var(--success)', text: '已加载', badge: 'plugin-badge--ok' }
  return { dot: '○', color: 'var(--text-muted)', text: '未加载', badge: 'plugin-badge--off' }
}

// ── WASM 子系统总闸（批次 3 配置页补全）：config.json 的 plugins.wasm.enabled，
// runtime_enabled 每次调用现读 = 真热生效；null = 读取失败隐藏开关。──
const wasmGate = ref<boolean | null>(null)

async function loadWasmGate() {
  try {
    const cfg = await request('config', 'get')
    wasmGate.value = cfg?.plugins?.wasm?.enabled !== false // 缺省 true
  } catch {
    wasmGate.value = null
  }
}

async function toggleWasmGate() {
  const target = wasmGate.value === false
  try {
    await request('config', 'set_field', { path: 'plugins.wasm.enabled', value: target })
    wasmGate.value = target
    toast.success(
      target
        ? 'WASM 插件子系统已启用：插件工具调用立即恢复（热生效）'
        : 'WASM 插件子系统已关闭：所有 WASM 插件工具调用立即被拒（热生效，插件列表仍可管理）'
    )
  } catch (e: any) {
    toast.error('总闸写入失败: ' + e)
  }
}

onMounted(() => {
  loadPlugins()
  if (wasmFeatureEnabled) {
    loadWasm()
    loadWasmGate()
  }
})
</script>

<template>
  <div class="page-plugins">
    <div class="page-header" style="display: flex; justify-content: space-between; align-items: center;">
      <h2>插件</h2>
      <button class="btn btn-sm" @click="loadPlugins" :disabled="loading">重载</button>
    </div>
    <div class="page-body">
      <div class="tabs">
        <button
          v-for="tab in tabs"
          :key="tab.id"
          class="tab"
          :class="{ active: activeTab === tab.id }"
          @click="activeTab = tab.id"
        >{{ tab.label }}</button>
      </div>

      <div v-if="loading" style="text-align: center; padding: var(--space-8);">
        <div class="spinner spinner-lg" style="margin: 0 auto;"></div>
      </div>

      <!-- ═══ Tab: WASM 插件（主角）═══ -->
      <div v-else-if="activeTab === 'wasm'" style="margin-top: var(--space-4);">
        <div v-if="wasmAvailable === false" class="card">
          <div class="card-body" style="color: var(--text-muted); font-size: var(--text-sm);">
            WASM 插件子系统未装配（未启用 plugins.wasm 或当前构建裁掉了 plugins-wasm feature）。
          </div>
        </div>
        <template v-else>
          <!-- 安装 + 已装列表（说明卡片已移【说明】页签——本页签只留插件列表） -->
          <div class="card">
            <div class="card-header"><h3>已安装（{{ wasmPlugins.length }}）</h3></div>
            <div class="card-body">
              <p style="font-size: var(--text-xs); color: var(--text-muted); margin: 0 0 var(--space-2);">
                运行目录旁 <code>plugins_wasm/</code> 子目录里的沙盒化组件插件（与本地插件库的
                <code>plugins/</code> 平级、命名区分）。安装或手工放入后<strong>默认不加载</strong>；
                每个插件用开关决定加载与否（长期记忆，重启后保持）。一个插件原则上一个功能。
              </p>
              <!-- WASM 子系统总闸（批次 3）：plugins.wasm.enabled（config.json），
                   runtime_enabled 每调用现读 = 真热生效；关闭后所有 WASM 插件
                   工具调用立即被拒，列表仍可管理。 -->
              <div v-if="wasmGate !== null" style="display: flex; align-items: center; gap: var(--space-2); padding: var(--space-2) 0; border-bottom: 1px solid var(--border-light); flex-wrap: wrap;" data-test="wasm-gate-row">
                <label class="toggle-switch" title="WASM 子系统总闸：关闭后所有 WASM 插件工具调用立即被拒（热生效）；打开即恢复">
                  <input data-test="wasm-gate-toggle" type="checkbox" :checked="wasmGate" @change="toggleWasmGate" />
                  <span class="toggle-slider"></span>
                </label>
                <span style="font-size: var(--text-sm); font-weight: 600;">WASM 子系统总闸</span>
                <span style="font-size: var(--text-xs); color: var(--text-muted);">
                  关闭后<strong>所有</strong> WASM 插件工具调用立即被拒（热生效，优先级高于下方逐插件开关与面板 LLM）；打开即恢复。
                </span>
              </div>
              <!-- 面板 LLM 总闸（2026-11-01 决策 C）：总闸 × manifest x-llm 声明双闸，
                   缺省关；此处即用户开关（热生效，不改 config 文件）。 -->
              <div v-if="panelLlm" style="display: flex; align-items: center; gap: var(--space-2); padding: var(--space-2) 0; border-bottom: 1px solid var(--border-light); margin-bottom: var(--space-3); flex-wrap: wrap;">
                <label class="toggle-switch" title="面板 LLM 总闸：打开后声明 x-llm 的插件可在流程/面板中调用模型补全（宿主代答，过安全审批与审计；热生效）">
                  <input data-test="panel-llm-toggle" type="checkbox" :checked="panelLlm.enabled" @change="togglePanelLlm" />
                  <span class="toggle-slider"></span>
                </label>
                <span style="font-size: var(--text-sm); font-weight: 600;">面板 LLM</span>
                <span style="font-size: var(--text-xs); color: var(--text-muted);">
                  声明 x-llm 的插件可经宿主调用模型补全（优先 <code>agents.small_model</code>，未配置回落主模型；热生效）。
                  已声明：{{ panelLlm.plugins.map(p => p.slug).join('、') || '（无）' }}
                </span>
              </div>
              <!-- 安装表单 -->
              <div style="display: flex; gap: var(--space-2); align-items: center; margin-bottom: var(--space-3); flex-wrap: wrap;">
                <input
                  v-model="wasmInstallDir"
                  class="form-input"
                  style="flex: 1; min-width: 260px;"
                  placeholder="插件源目录绝对路径（含 plugin.toml + wasm 载荷，如 devkit 的 dist/translate）"
                  :disabled="wasmInstalling"
                  @keyup.enter="wasmInstall"
                />
                <label style="display: flex; align-items: center; gap: 4px; font-size: var(--text-xs); color: var(--text-secondary); white-space: nowrap;">
                  <input v-model="wasmAllowUnsigned" type="checkbox" :disabled="wasmInstalling" />
                  允许无签名
                </label>
                <button class="btn btn-sm btn-primary" :disabled="wasmInstalling" @click="wasmInstall">
                  {{ wasmInstalling ? '安装中…' : '安装' }}
                </button>
              </div>
              <!-- 升级语义说明（2026-10-22 默认不加载语义）：重装同 slug 即升级，开关记录保留 -->
              <div style="color: var(--text-muted); font-size: var(--text-xs); margin-bottom: var(--space-3);">
                重新安装同 slug 的插件目录即为升级：漏斗重跑（验签/审批/校验），版本与载荷替换，<strong>插件数据目录保留</strong>；开关原开 = 热装载新版，开关关 = 只换盘上载荷，无需先卸载。
              </div>
              <!-- 插件行 -->
              <div v-if="!wasmPlugins.length" style="color: var(--text-muted); font-size: var(--text-sm);">尚未安装任何 WASM 插件——到【说明】页签可下载开发包开始，或直接把插件目录放入 plugins_wasm/</div>
              <div v-for="p in wasmPlugins" :key="p.slug" class="plugin-card" :style="{ opacity: p.enabled ? 1 : 0.6 }">
                <div style="display: flex; justify-content: space-between; align-items: center; gap: var(--space-2);">
                  <div style="display: flex; align-items: center; gap: var(--space-2); flex-wrap: wrap;">
                    <span :style="{ color: wasmLoadBadge(p).color }" style="font-size: 18px;">{{ wasmLoadBadge(p).dot }}</span>
                    <span style="font-weight: 600; font-family: var(--font-mono);">{{ p.slug }}</span>
                    <span class="plugin-badge">v{{ p.version }}</span>
                    <span v-if="p.kind" class="plugin-badge">{{ p.kind }}</span>
                    <span class="plugin-badge" :class="wasmTrustClass(p.trust)">{{ p.trust }}</span>
                    <span
                      v-if="p.origin"
                      class="plugin-badge plugin-badge--info"
                      :title="`安装来源：${p.origin}——bootstrap: 前缀 = agent 自举提案安装（含审批链）；手动安装无来源标记`"
                    >来源: {{ p.origin }}</span>
                    <span class="plugin-badge" :class="wasmLoadBadge(p).badge">{{ wasmLoadBadge(p).text }}</span>
                    <span
                      v-for="t in p.takes_over || []"
                      :key="t"
                      class="plugin-badge plugin-badge--info"
                      :title="`接管内置工具 ${t}：可用性丢失自动回内置执行体；执行失败诚实报错不回退`"
                    >接管： {{ t }}</span>
                    <span
                      v-if="p.x_llm"
                      class="plugin-badge plugin-badge--info"
                      title="声明 x-llm：面板 LLM 总闸（上方开关）开启时可经宿主调用模型补全（过安全审批与审计）"
                    >LLM</span>
                  </div>
                  <div style="display: flex; align-items: center; gap: var(--space-2);">
                    <!-- 配置：未加载也可读写（config 记录在 config.plugin.wasm.json，加载时生效） -->
                    <button class="btn btn-sm" @click="wasmShowDetail(p, 'config')">配置</button>
                    <button v-if="p.loaded" class="btn btn-sm" @click="wasmShowDetail(p, 'logs')">日志</button>
                    <!-- 加载开关恒显示：开关 = 加载意愿（未加载也显示，与 native 缺省启用相反） -->
                    <label class="toggle-switch" title="加载开关：打开即装载（重启后保持）">
                      <input type="checkbox" :checked="p.enabled" @change="wasmToggle(p)" />
                      <span class="toggle-slider"></span>
                    </label>
                    <button class="btn btn-sm btn-danger" @click="wasmUninstall(p)">卸载</button>
                  </div>
                </div>
                <div v-if="p.error" style="margin-top: var(--space-1); color: var(--danger); font-size: var(--text-xs);">{{ p.error }}</div>
                <div v-if="p.name" style="margin-top: var(--space-1); color: var(--text-secondary); font-size: var(--text-sm);">{{ p.name }}</div>
                <div style="margin-top: 2px; color: var(--text-muted); font-size: var(--text-xs);">
                  {{ p.loaded ? '已装载运行中' : p.enabled ? '开关已开，未装载——重启 gateway 后自动加载；持续未装载多为装载失败（可重装修复）' : '默认不加载——打开开关即装载' }}
                </div>
                <div v-if="p.tool" style="margin-top: var(--space-1); font-size: var(--text-xs); color: var(--text-secondary);">
                  工具 <code>{{ p.tool.name }}</code>（声明 {{ p.tool.operation_type || '未声明(按只读基线)' }}，
                  min-tier {{ p.tool.min_tier || '未设' }}）—— {{ p.tool.description }}
                </div>
                <div v-if="p.egress?.length || p.x_secret?.length" style="margin-top: var(--space-2); display: flex; gap: var(--space-1); flex-wrap: wrap;">
                  <span v-for="d in p.egress" :key="'e' + d" class="plugin-badge" style="color: var(--warning);">出站: {{ d }}</span>
                  <span v-for="s in p.x_secret" :key="'s' + s" class="plugin-badge" style="color: var(--danger);">凭据: {{ s }}</span>
                </div>
                <!-- 展开详情 -->
                <div v-if="wasmExpanded === p.slug" style="margin-top: var(--space-3); border-top: 1px solid var(--border-light); padding-top: var(--space-3);">
                  <template v-if="wasmDetailTab === 'config'">
                    <div v-if="wasmConfig">
                      <div v-if="wasmConfig.secret_keys?.length" style="font-size: var(--text-xs); color: var(--text-muted); margin-bottom: var(--space-2);">
                        凭据键（{{ wasmConfig.secret_keys.join(', ') }}）经 vault 注入，此处不显示原文。
                      </div>
                      <div v-if="!Object.keys(wasmConfig.entries).length && !wasmConfig.schema_keys?.length" style="color: var(--text-muted); font-size: var(--text-sm);">
                        该插件未声明配置键。
                      </div>
                      <div v-if="wasmConfig.schema?.length" style="font-size: var(--text-xs); color: var(--text-muted); margin-bottom: var(--space-2);">
                        值留空 = 用声明缺省；改动热生效（flow 剧本 <span v-pre style="font-family: var(--font-mono);">&#123;&#123;config.*&#125;&#125;</span> 下一轮装载即取新值）。
                      </div>
                      <div v-for="s in wasmConfig.schema?.length ? wasmConfig.schema : wasmConfig.schema_keys.map((k: string) => ({ key: k, desc: '', default: null }))" :key="s.key" style="display: flex; gap: var(--space-2); align-items: center; margin-bottom: var(--space-2);">
                        <span style="font-family: var(--font-mono); font-size: var(--text-xs); min-width: 120px;" :title="s.desc">{{ s.key }}</span>
                        <span v-if="s.desc" style="font-size: var(--text-xs); color: var(--text-muted); flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;">{{ s.desc }}</span>
                        <input
                          class="form-input"
                          :style="s.desc ? 'width: 220px;' : 'flex: 1;'"
                          :value="wasmConfig.entries[s.key] ?? ''"
                          :placeholder="s.default ? '缺省 ' + s.default : '未设置'"
                          @change="wasmConfigSave(p.slug, s.key, ($event.target as HTMLInputElement).value)"
                        />
                        <button v-if="wasmConfig.entries[s.key]" class="btn btn-sm" title="清除后回落声明缺省" @click="wasmConfigRemove(p.slug, s.key)">清除</button>
                      </div>
                    </div>
                  </template>
                  <template v-else>
                    <div v-if="wasmLogDropped > 0" style="font-size: var(--text-xs); color: var(--warning); margin-bottom: var(--space-2);">
                      已丢弃 {{ wasmLogDropped }} 条（环形缓冲满）
                    </div>
                    <div v-if="!wasmLogs.length" style="color: var(--text-muted); font-size: var(--text-sm);">暂无宿主日志</div>
                    <div v-for="(l, i) in wasmLogs" :key="i" style="font-family: var(--font-mono); font-size: var(--text-xs); padding: 1px 0; word-break: break-all;">
                      <span style="color: var(--text-muted);">{{ new Date(l.ts_ms).toLocaleTimeString() }}</span>
                      <span :style="{ color: l.level === 'error' ? 'var(--danger)' : l.level === 'warn' ? 'var(--warning)' : 'var(--text-secondary)' }">
                        [{{ l.level }}]
                      </span>
                      {{ l.message }}
                    </div>
                  </template>
                </div>
              </div>
            </div>
          </div>
        </template>
      </div>

      <!-- ═══ Tab: 本地插件库（C-ABI，目录全量 + 用户开关 + 签名状态）═══ -->
      <div v-else-if="activeTab === 'native'" style="margin-top: var(--space-4);">
        <div class="card">
          <div class="card-header"><h3>本地插件库（{{ plugins.filter(p => p.found).length }}/{{ plugins.length }} 已就绪）</h3></div>
          <div class="card-body">
            <p style="font-size: var(--text-xs); color: var(--text-muted); margin: 0 0 var(--space-2);">
              运行目录旁 <code>plugins/</code> 子目录里的原生动态库（.dll / .so），与主程序同步分发。
              每个插件可用开关决定生效与否（长期记忆，重启后仍保持）；新扩展请优先使用 WASM 插件（沙盒隔离 + 跨平台）。
            </p>
            <div v-for="p in plugins" :key="p.id" class="plugin-card" :style="{ opacity: p.enabled ? 1 : 0.55 }">
              <div style="display: flex; justify-content: space-between; align-items: center;">
                <div style="display: flex; align-items: center; gap: var(--space-2);">
                  <span :style="{ color: p.found ? 'var(--success)' : 'var(--text-muted)' }" style="font-size: 18px;">{{ p.found ? '●' : '○' }}</span>
                  <span style="font-weight: 600; font-family: var(--font-mono);">{{ p.id }}</span>
                  <span v-if="!p.enabled" class="plugin-badge plugin-badge--off">已停用</span>
                  <span v-else class="plugin-badge" :class="p.found ? 'plugin-badge--ok' : 'plugin-badge--off'">
                    {{ p.found ? '已就绪' : '未找到' }}
                  </span>
                  <span :style="{ color: signatureBadge(p).color }" style="font-size: var(--text-xs);">{{ signatureBadge(p).text }}</span>
                </div>
                <div style="display: flex; align-items: center; gap: var(--space-3);">
                  <span class="plugin-filename">{{ p.filename }}</span>
                  <label class="toggle-switch" :title="p.immediate_effect ? '开关即时生效' : '开关改动重启后生效'">
                    <input type="checkbox" :checked="p.enabled" @change="toggleNative(p)" />
                    <span class="toggle-slider"></span>
                  </label>
                </div>
              </div>
              <div style="margin-top: var(--space-1); color: var(--text-secondary); font-size: var(--text-sm);">
                {{ p.label }} —— 服务于{{ p.used_by }}
              </div>
              <div style="color: var(--text-muted); font-size: var(--text-xs); margin-top: 2px;">
                开关{{ p.immediate_effect ? '即时生效' : '改动重启后生效' }}<template v-if="p.signature && p.signature.detail"> · 签名：{{ p.signature.detail }}</template>
              </div>
              <div v-if="p.path" style="color: var(--text-muted); font-size: var(--text-xs); margin-top: 2px; word-break: break-all;">{{ p.path }}</div>
              <div v-if="p.capabilities?.length" style="margin-top: var(--space-2); display: flex; gap: var(--space-1); flex-wrap: wrap;">
                <span v-for="cap in p.capabilities" :key="cap" class="plugin-badge">{{ cap }}</span>
              </div>
              <div v-if="p.detail" style="margin-top: var(--space-2); font-size: var(--text-xs); color: var(--text-secondary);">
                <template v-if="p.detail.note">{{ p.detail.note }}</template>
                <template v-else>
                  强化记忆：{{ p.detail.enhanced_memory_enabled ? '已启用' : '未启用' }}
                  · 当前档 {{ p.detail.active_tier }}
                  · 模型 {{ p.detail.active_model || '?' }}
                  ·
                  <span :style="{ color: p.detail.model_ready ? 'var(--success)' : 'var(--danger)' }">
                    {{ p.detail.model_ready ? '模型就绪' : '模型未安装' }}
                  </span>
                  （可在「记忆」页环境准备卡安装）
                </template>
              </div>
            </div>
            <!-- 纯轨插件（P0.7 基建通用化）：目录扫描自动发现，无宿主登记。
                 已装载 = 注册表缓存信息；未装载 = 文件名条目（不猜名）。 -->
            <div v-if="pureLoaded.length || pureUnloaded.length" style="margin-top: var(--space-4);">
              <h4 style="margin: 0 0 var(--space-2); font-size: var(--text-sm);">纯轨插件（目录自动发现）</h4>
              <p style="font-size: var(--text-xs); color: var(--text-muted); margin: 0 0 var(--space-2);">
                <code>plugin_&lt;名称&gt;</code> 形态的插件库（Windows <code>plugin_&lt;名称&gt;.dll</code>；Linux/macOS
                <code>libplugin_&lt;名称&gt;.so</code> / <code>.dylib</code>）：放入 <code>plugins/</code> 目录 + 打开开关即接入（重启后装载）。
                签名验证通过的插件缺省自动装载；无签名字面背书的插件需显式开启。
              </p>
              <div v-for="p in pureLoaded" :key="p.id" class="plugin-card" :style="{ opacity: p.enabled ? 1 : 0.55 }">
                <div style="display: flex; justify-content: space-between; align-items: center;">
                  <div style="display: flex; align-items: center; gap: var(--space-2);">
                    <span style="color: var(--success); font-size: 18px;">●</span>
                    <span style="font-weight: 600; font-family: var(--font-mono);">{{ p.id }}</span>
                    <span class="plugin-badge" :class="p.enabled ? 'plugin-badge--ok' : 'plugin-badge--off'">
                      {{ p.enabled ? '已装载' : '已装载（开关已停用）' }}
                    </span>
                    <span :style="{ color: pureSignatureBadge(p).color }" style="font-size: var(--text-xs);">{{ pureSignatureBadge(p).text }}</span>
                    <span v-if="p.signature.valid !== true && p.trusted" class="plugin-badge plugin-badge--ok">已信任（本次启动）</span>
                  </div>
                  <div style="display: flex; align-items: center; gap: var(--space-3);">
                    <button
                      v-if="p.signature.valid !== true"
                      class="btn btn-sm"
                      :class="p.trusted ? '' : 'btn-primary'"
                      @click="togglePureTrust(p)"
                    >{{ p.trusted ? '撤销信任' : '信任此插件' }}</button>
                    <label class="toggle-switch" title="开关改动重启后生效">
                      <input type="checkbox" :checked="p.enabled" @change="togglePureLoaded(p)" />
                      <span class="toggle-slider"></span>
                    </label>
                  </div>
                </div>
                <div style="margin-top: var(--space-1); color: var(--text-secondary); font-size: var(--text-sm);">
                  工具前缀 <code>{{ p.prefix }}</code><template v-if="p.tools.length"> —— 工具：{{ p.tools.join(', ') }}</template><template v-else> —— 纯生命周期插件（无工具面）</template>
                </div>
                <div style="color: var(--text-muted); font-size: var(--text-xs); margin-top: 2px;">
                  开关改动重启后生效<template v-if="p.signature?.detail"> · 签名：{{ p.signature.detail }}</template>
                </div>
                <div style="color: var(--text-muted); font-size: var(--text-xs); margin-top: 2px; word-break: break-all;">{{ p.path }}</div>
              </div>
              <div v-for="u in pureUnloaded" :key="u.id" class="plugin-card" style="display: flex; justify-content: space-between; align-items: center;">
                <div>
                  <span style="font-family: var(--font-mono); font-size: var(--text-sm);">{{ u.filename }}</span>
                  <span class="plugin-badge plugin-badge--off" style="margin-left: var(--space-2);">
                    {{ u.switch_state === 'on' ? '待重启装载' : u.switch_state === 'off' ? '已停用' : '未启用（缺省不装载）' }}
                  </span>
                  <div style="color: var(--text-muted); font-size: var(--text-xs); margin-top: 2px;">未装载文件（插件身份未读取——开启开关并重启后接入）</div>
                </div>
                <label class="toggle-switch" title="开启后重启 gateway 生效">
                  <input type="checkbox" :checked="u.switch_state === 'on'" @change="togglePureUnloaded(u)" />
                  <span class="toggle-slider"></span>
                </label>
              </div>
            </div>
            <div v-if="unrecognizedLibraries.length" style="margin-top: var(--space-4);">
              <h4 style="margin: 0 0 var(--space-2); font-size: var(--text-sm);">未识别的库（只列出，不装载）</h4>
              <div v-for="u in unrecognizedLibraries" :key="u.name" class="plugin-card" style="display: flex; justify-content: space-between; align-items: center;">
                <span style="font-family: var(--font-mono); font-size: var(--text-sm);">{{ u.name }}</span>
                <span style="color: var(--text-muted); font-size: var(--text-xs); word-break: break-all; margin-left: var(--space-3);">{{ u.path }}</span>
              </div>
            </div>
          </div>
        </div>
      </div>

      <!-- ═══ Tab: 管线插件 ═══ -->
      <div v-else-if="activeTab === 'pipeline'" style="margin-top: var(--space-4);">
        <div class="card">
          <div class="card-header"><h3>管线插件</h3></div>
          <div class="card-body">
            <p style="font-size: var(--text-xs); color: var(--text-muted); margin: 0 0 var(--space-2);">
              工具管线三段化（pre / around / post）的进程内插件——启停即时生效，无泄漏（Guard 注销）。
            </p>
            <div v-if="!pipelinePlugins.length" style="color: var(--text-muted); font-size: var(--text-sm);">暂无注册的管线插件</div>
            <div v-for="p in pipelinePlugins" :key="p.name" style="display: flex; justify-content: space-between; align-items: center; padding: var(--space-2) 0;">
              <div>
                <span style="font-family: var(--font-mono); font-weight: 600; font-size: var(--text-sm);">{{ p.name }}</span>
                <span style="color: var(--text-muted); font-size: var(--text-xs); margin-left: var(--space-2);">{{ p.description }}</span>
              </div>
              <label class="toggle-switch">
                <input type="checkbox" :checked="p.enabled" @change="togglePipeline(p)" />
                <span class="toggle-slider"></span>
              </label>
            </div>
          </div>
        </div>
      </div>

      <!-- ═══ Tab: 说明（WASM 插件是什么 + 怎么开发——2026-10-23 从 WASM 页签移入，
           WASM 页签只留插件列表）═══ -->
      <div v-else-if="activeTab === 'guide'" style="margin-top: var(--space-4);">
        <!-- 是什么 -->
        <div class="card" style="margin-bottom: var(--space-4);">
          <div class="card-header"><h3>WASM 插件是什么</h3></div>
          <div class="card-body" style="font-size: var(--text-sm); color: var(--text-secondary); line-height: 1.8;">
            <p style="margin: 0 0 var(--space-2);">
              用 Rust 写成、编译为<strong>单个 <code>.wasm</code> 文件</strong>的沙盒化插件——Windows / Linux / macOS
              三平台通用，无需按平台重新编译。运行在独立隔离环境里：默认<strong>零权限</strong>，能做什么完全由清单声明、宿主逐项授予。
            </p>
            <p style="margin: 0 0 var(--space-2);">安全边界（宿主强制，插件无法自行突破）：</p>
            <ul style="margin: 0 0 var(--space-2); padding-left: var(--space-5);">
              <li>出站网络 deny-by-default：只允许清单声明的域名（如 <code>api.example.com</code>）</li>
              <li>凭据经 vault 注入：插件拿到的是解锁后的值，原文不落 guest 日志、配置页不回显</li>
              <li>燃料 / 内存 / 墙钟三重限制：失控计算会被强制中断</li>
              <li>调用宿主能力（读写文件、发请求）一律过安全 8 层管线与审计链</li>
            </ul>
            <p style="margin: 0;">
              两种插件类型：<strong>Tool</strong>（给 agent 增加一个可调用的新工具）和
              <strong>Observer</strong>（订阅 agent 事件流，如记录活动、统计）。安装走九步装配漏斗
              （清单校验 → 信任验签 → 哈希对账 → 病毒扫描 → 审批卡确认，弹出审批卡后请在聊天面板确认）。
              <strong>安装后默认不加载</strong>——在【WASM 插件】页签的列表打开插件开关才真正装载，与本地插件库的「缺省启用」相反。
            </p>
          </div>
        </div>

        <!-- 怎么做 + 开发包下载 -->
        <div class="card">
          <div class="card-header"><h3>怎么开发一个插件</h3></div>
          <div class="card-body">
            <ol style="margin: 0 0 var(--space-4); padding-left: var(--space-5); font-size: var(--text-sm); color: var(--text-secondary); line-height: 2;">
              <li>点击下方按钮下载<strong>插件开发包</strong>（解压后即是可独立编译的最小 Rust 工程示例：打包工具 + 插件 SDK + 五个示例插件，与主程序仓库无依赖）</li>
              <li>在解压目录内执行 <code>cargo run -p pack</code>——自动编译全部示例插件、计算签名哈希、生成 <code>dist/&lt;插件名&gt;/</code> 安装目录</li>
              <li>把 <code>dist/&lt;插件名&gt;</code> 目录路径填到【WASM 插件】页签的「安装」表单（或 CLI <code>nemesisbot plugin install &lt;目录&gt;</code>），审批通过即完成安装（<strong>默认不加载</strong>——回【WASM 插件】页签打开该插件开关即启用）</li>
            </ol>
            <div style="display: flex; align-items: center; gap: var(--space-3); flex-wrap: wrap;">
              <button class="btn btn-primary" :disabled="devkitBusy" @click="downloadDevkit">
                {{ devkitBusy ? '下载中…' : '📦 下载插件开发包' }}
              </button>
              <label style="display: flex; align-items: center; gap: 4px; font-size: var(--text-xs); color: var(--text-secondary);">
                <input v-model="devkitOverwrite" type="checkbox" :disabled="devkitBusy" />
                已存在时覆盖重下
              </label>
            </div>
            <div v-if="devkitInfo" style="margin-top: var(--space-3); padding: var(--space-3); border: 1px solid var(--border-light); border-radius: var(--radius-md); background: var(--bg-secondary); font-size: var(--text-xs); line-height: 1.9;">
              <div>✅ 已就绪（{{ devkitInfo.files }} 个文件，{{ humanSize(devkitInfo.size) }}）——在终端里进入下方目录执行 <code>cargo run -p pack</code>：</div>
              <div style="font-family: var(--font-mono); word-break: break-all; color: var(--text-primary);">{{ devkitInfo.dir }}</div>
              <div style="color: var(--text-muted);">压缩包留存于 {{ devkitInfo.path }}</div>
            </div>
          </div>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.plugin-card {
  padding: var(--space-3);
  border: 1px solid var(--border-light);
  border-radius: var(--radius-md);
  margin-bottom: var(--space-3);
}
.plugin-badge {
  display: inline-block;
  padding: 1px 8px;
  border-radius: var(--radius-sm);
  font-size: var(--text-xs);
  border: 1px solid var(--border-light);
  background: var(--bg-secondary);
  color: var(--text-secondary);
}
.plugin-badge--ok {
  color: var(--success);
  border-color: var(--success);
}
.plugin-badge--warn {
  color: var(--warning);
  border-color: var(--warning);
}
.plugin-badge--info {
  color: var(--info, var(--text-secondary));
  border-color: var(--info, var(--border-light));
  background: transparent;
}
.plugin-badge--off {
  color: var(--text-muted);
}
.plugin-filename {
  font-family: var(--font-mono);
  font-size: var(--text-xs);
  color: var(--text-muted);
}
/* Toggle switch（本地插件库开关；与 MemoryView 等页同款） */
.toggle-switch {
  display: inline-flex;
  align-items: center;
  gap: var(--space-2);
  cursor: pointer;
  position: relative;
}
.toggle-switch input {
  position: absolute;
  opacity: 0;
  width: 0;
  height: 0;
}
.toggle-slider {
  width: 36px;
  height: 20px;
  background: var(--border, #d1d5db);
  border-radius: 10px;
  position: relative;
  transition: background 0.2s;
  flex-shrink: 0;
}
.toggle-slider::after {
  content: '';
  position: absolute;
  width: 16px;
  height: 16px;
  background: white;
  border-radius: 50%;
  top: 2px;
  left: 2px;
  transition: transform 0.2s;
  box-shadow: 0 1px 3px rgba(0,0,0,0.15);
}
.toggle-switch input:checked + .toggle-slider {
  background: var(--accent, #3b82f6);
}
.toggle-switch input:checked + .toggle-slider::after {
  transform: translateX(16px);
}
</style>
