<script setup lang="ts">
/**
 * 「代码开发」页 TAB 1：本机开发环境工具链盘点（2026-12-13 dev_env 批）。
 *
 * 数据面：WSAPI coding.dev_env.* 六命令（get/scan/save_override/upsert_custom/
 * delete_custom/set_inject），后端返回合并视图 EffectiveDevEnvView（探测快照 ∪
 * 用户覆盖 ∪ 自定义工具），同一渲染真相源 `rendered_preview` 即 Agent 上下文
 * 注入段。前端不自行拼装 Agent 视图——预览弹窗直显后端 rendered_preview。
 *
 * 状态语义（ EffectiveSource × path_valid × enabled）：
 *  - 就绪（绿）：enabled + 非 missing + path_valid → 会注入 Agent；
 *  - 路径失效（红）：有路径但盘上锚点消失 → 网关重启时自动重探修正，或在此
 *    手动改路径；仍注入视角之外（is_agent_ready=false 不进 Agent 段）；
 *  - 未检测（灰）：无扫描快照或未找到；
 *  - 已停用：用户关闭开关，不告知 Agent。
 *
 * 写操作全部返回最新视图整体替换（后端持文件锁落盘），前端零本地合并逻辑。
 */
import { computed, onMounted, ref } from 'vue'
import { useWSAPI } from '../../composables/useWSAPI'
import { useToast } from '../../composables/useToast'

const { request } = useWSAPI()
const toast = useToast()

// --- 后端契约镜像（nemesis-config::dev_env 序列化形态） ---------------------
interface DetectedInstance {
  instance_id: string
  label: string
  version?: string
  install_path: string
  init_script?: string
  anchor_path?: string
  has_cpp_tools: boolean
  workloads: string[]
}
interface EffectiveToolView {
  id: string
  name: string
  category: string
  category_label: string
  description: string
  builtin: boolean
  multi_instance: boolean
  source: 'detected' | 'user' | 'custom' | 'missing'
  path?: string
  version?: string
  in_path: boolean
  init_script?: string
  extra_info?: string
  note?: string
  enabled: boolean
  path_valid: boolean
  has_override: boolean
  /** wire 契约：空实例列表时后端 skip 序列化（键缺席）——恒用 `?? []` 兜底 */
  instances?: DetectedInstance[]
  selected_instance?: string
  auto_fixed_note?: string
  detected_path?: string
}
interface DevEnvView {
  platform: string
  scanned_at?: string
  inject_enabled: boolean
  ready_count: number
  total_count: number
  invalid_count: number
  items: EffectiveToolView[]
  rendered_preview?: string
}

const view = ref<DevEnvView | null>(null)
const loading = ref(true)
const scanning = ref(false)

// 分类固定展示序（与后端 sort_order 同构；后端 items 已按分类排序，这里
// 只是分组时保持顺序的键表）。
const CATEGORY_ORDER = ['compilers', 'build', 'languages', 'mobile_sdk', 'debug_sys', 'other']

const grouped = computed(() => {
  const items = view.value?.items ?? []
  return CATEGORY_ORDER.map((key, idx) => {
    const cat = items.filter(t => t.category === key)
    return { key, order: idx, label: cat[0]?.category_label ?? key, items: cat }
  }).filter(g => g.items.length > 0)
})

function isInvalid(t: EffectiveToolView): boolean {
  return t.source !== 'missing' && !t.path_valid
}

function statusOf(t: EffectiveToolView): { cls: string; text: string } {
  if (t.source === 'missing') return { cls: 'st-missing', text: '未检测' }
  if (!t.path_valid) return { cls: 'st-invalid', text: '路径失效' }
  if (!t.enabled) return { cls: 'st-disabled', text: '已停用' }
  return { cls: 'st-ready', text: '就绪' }
}

const scannedAtLocal = computed(() => {
  const raw = view.value?.scanned_at
  if (!raw) return ''
  const d = new Date(raw)
  return Number.isNaN(d.getTime()) ? raw : d.toLocaleString()
})

async function load() {
  try {
    view.value = await request('coding', 'dev_env.get')
  } catch (e: any) {
    toast.error('加载开发环境盘点失败: ' + (e?.message || e))
  }
  loading.value = false
}

// 全量并发探测（后端单飞锁；每条命令 2s 超时封顶，整体秒级到十秒级）。
async function rescan() {
  if (scanning.value) return
  scanning.value = true
  try {
    view.value = await request('coding', 'dev_env.scan', {}, 120000)
    toast.success('扫描完成')
  } catch (e: any) {
    toast.error('扫描失败: ' + (e?.message || e))
  }
  scanning.value = false
}

async function toggleInject(ev: Event) {
  const enabled = (ev.target as HTMLInputElement).checked
  try {
    view.value = await request('coding', 'dev_env.set_inject', { enabled })
    toast.success(enabled ? '已开启 Agent 上下文注入（下一轮对话热生效）' : '已关闭 Agent 上下文注入')
  } catch (e: any) {
    toast.error('切换注入开关失败: ' + (e?.message || e))
    // 回滚 UI 到后端真相
    await load()
  }
}

// --- 内置工具覆盖编辑弹窗 ----------------------------------------------------
const overrideTarget = ref<EffectiveToolView | null>(null)
const overrideForm = ref({ path: '', init_script: '', preferred_instance: '', note: '', enabled: true })
const overrideSaving = ref(false)

function openOverride(t: EffectiveToolView) {
  overrideTarget.value = t
  overrideForm.value = {
    path: t.path ?? '',
    init_script: t.init_script ?? '',
    preferred_instance: t.selected_instance ?? '',
    note: t.note ?? '',
    enabled: t.enabled,
  }
}

async function saveOverride(clear = false) {
  const t = overrideTarget.value
  if (!t) return
  overrideSaving.value = true
  try {
    if (clear) {
      view.value = await request('coding', 'dev_env.save_override', { id: t.id, clear_override: true })
      toast.success(`已清除「${t.name}」的用户覆盖`)
    } else {
      const f = overrideForm.value
      view.value = await request('coding', 'dev_env.save_override', {
        id: t.id,
        path: f.path.trim() || null,
        init_script: f.init_script.trim() || null,
        preferred_instance: f.preferred_instance || null,
        note: f.note.trim() || null,
        enabled: f.enabled,
      })
      toast.success('已保存（下一轮对话热生效）')
    }
    overrideTarget.value = null
  } catch (e: any) {
    toast.error('保存失败: ' + (e?.message || e))
  }
  overrideSaving.value = false
}

// --- 自定义工具弹窗 ----------------------------------------------------------
const CATEGORY_OPTIONS = [
  { value: 'other', label: '其他' },
  { value: 'compilers', label: 'C/C++ 与原生工具链' },
  { value: 'build', label: '构建与包管理' },
  { value: 'languages', label: '编程语言运行时' },
  { value: 'mobile_sdk', label: '移动与跨端 SDK' },
  { value: 'debug_sys', label: '调试与系统工具' },
]
const customModalOpen = ref(false)
const customEditingId = ref('') // 空 = 新增
const customForm = ref({ id: '', name: '', category: 'other', path: '', init_script: '', version: '', note: '', enabled: true })
const customSaving = ref(false)

function openCustomCreate() {
  customEditingId.value = ''
  customForm.value = { id: '', name: '', category: 'other', path: '', init_script: '', version: '', note: '', enabled: true }
  customModalOpen.value = true
}

function openCustomEdit(t: EffectiveToolView) {
  customEditingId.value = t.id
  customForm.value = {
    id: t.id,
    name: t.name,
    category: t.category,
    path: t.path ?? '',
    init_script: t.init_script ?? '',
    version: t.version ?? '',
    note: t.note ?? '',
    enabled: t.enabled,
  }
  customModalOpen.value = true
}

async function saveCustom() {
  customSaving.value = true
  try {
    const f = customForm.value
    view.value = await request('coding', 'dev_env.upsert_custom', {
      id: f.id.trim(),
      name: f.name,
      category: f.category,
      path: f.path,
      init_script: f.init_script.trim() || null,
      version: f.version.trim() || null,
      note: f.note.trim() || null,
      enabled: f.enabled,
    })
    toast.success(customEditingId.value ? '自定义工具已更新' : '自定义工具已添加')
    customModalOpen.value = false
  } catch (e: any) {
    toast.error('保存失败: ' + (e?.message || e))
  }
  customSaving.value = false
}

async function deleteCustom(t: EffectiveToolView) {
  if (!confirm(`删除自定义工具「${t.name}」（${t.id}）？`)) return
  try {
    view.value = await request('coding', 'dev_env.delete_custom', { id: t.id })
    toast.success('已删除')
  } catch (e: any) {
    toast.error('删除失败: ' + (e?.message || e))
  }
}

// --- 多实例首选切换（如多个 Visual Studio 并存） -----------------------------
async function pickInstance(t: EffectiveToolView, instanceId: string) {
  try {
    view.value = await request('coding', 'dev_env.save_override', {
      id: t.id,
      preferred_instance: instanceId,
    })
    toast.success(`「${t.name}」首选实例已切换`)
  } catch (e: any) {
    toast.error('切换首选实例失败: ' + (e?.message || e))
  }
}

// --- Agent 视图预览 ----------------------------------------------------------
const previewOpen = ref(false)
const previewText = computed(() => view.value?.rendered_preview || '')

onMounted(load)
</script>

<template>
  <div class="dev-env" data-test="dev-env-tab">
    <div v-if="loading" style="text-align: center; padding: var(--space-8);">
      <div class="spinner spinner-lg" style="margin: 0 auto;"></div>
    </div>

    <template v-if="!loading && view">
      <!-- 顶部：统计 + 注入开关 + 扫描 -->
      <div class="card">
        <div class="dev-env-summary">
          <div class="summary-stats">
            <span class="badge" :class="view.ready_count > 0 ? 'badge-success' : 'badge-neutral'" data-test="dev-env-ready-badge">
              {{ view.ready_count }}/{{ view.total_count }} 可注入
            </span>
            <span v-if="view.invalid_count > 0" class="badge badge-error" data-test="dev-env-invalid-badge">
              {{ view.invalid_count }} 项路径失效
            </span>
            <span v-if="view.scanned_at" class="muted">上次扫描：{{ scannedAtLocal }}</span>
            <span v-else class="badge badge-neutral">尚未扫描——点「重新扫描」盘点本机工具链</span>
            <span class="muted">平台：{{ view.platform }}</span>
          </div>
          <div class="summary-actions">
            <label class="inject-toggle">
              <input type="checkbox" data-test="dev-env-inject-toggle" :checked="view.inject_enabled" @change="toggleInject">
              <span>注入 Agent 上下文</span>
            </label>
            <button class="btn btn-sm btn-secondary" data-test="dev-env-preview" @click="previewOpen = true">预览 Agent 视图</button>
            <button class="btn btn-sm primary" data-test="dev-env-scan" :disabled="scanning" @click="rescan">
              {{ scanning ? '扫描中…' : '重新扫描' }}
            </button>
          </div>
        </div>
        <p class="form-hint">
          盘点结果注入 Agent 上下文（模型据此定位本机编译器/构建工具/SDK，含不在 PATH 的绝对路径与激活脚本）。
          网关每次重启会校验全部锚点：存在则复用快照（零探测），失效则自动重探修正；你手动指定的路径同样受锚点校验。
          路径失效项不会注入 Agent，修正后自动恢复。
        </p>
      </div>

      <!-- 分类分组列表 -->
      <div v-for="g in grouped" :key="g.key" class="card">
        <div class="card-header">
          <h3>{{ g.label }}</h3>
        </div>
        <div class="tool-list">
          <div
            v-for="t in g.items"
            :key="t.id"
            class="tool-row"
            :class="{ 'tool-row-invalid': isInvalid(t) }"
            :data-test="`dev-env-item-${t.id}`"
          >
            <div class="tool-main">
              <span class="badge status-badge" :class="statusOf(t).cls">{{ statusOf(t).text }}</span>
              <span class="tool-name">{{ t.name }}</span>
              <span v-if="t.version" class="tool-version">{{ t.version }}</span>
              <span v-if="t.source === 'user'" class="badge badge-info">用户指定</span>
              <span v-if="t.builtin && t.has_override" class="badge badge-neutral">已覆盖</span>
              <span v-if="!t.in_path && t.path" class="badge badge-neutral" title="不在 PATH，Agent 将使用绝对路径">不在 PATH</span>
              <span v-if="t.init_script" class="badge badge-neutral" :title="t.init_script">需激活脚本</span>
            </div>
            <div v-if="t.path" class="tool-path" :title="t.path">
              <code>{{ t.path }}</code>
            </div>
            <div v-if="t.extra_info" class="tool-extra">{{ t.extra_info }}</div>
            <div v-if="t.note" class="tool-note">备注：{{ t.note }}</div>
            <div v-if="t.auto_fixed_note" class="tool-autofix">⚙ {{ t.auto_fixed_note }}</div>
            <div v-if="isInvalid(t)" class="tool-invalid-hint">
              路径在盘上已不存在——网关重启时会自动重探修正；也可「编辑」手动指定新路径。
            </div>
            <div v-if="t.multi_instance && (t.instances ?? []).length > 1" class="tool-instances">
              <div class="instances-label">检测到 {{ (t.instances ?? []).length }} 个实例，点选首选：</div>
              <label v-for="inst in t.instances ?? []" :key="inst.instance_id" class="instance-row">
                <input
                  type="radio"
                  :name="`inst-${t.id}`"
                  :checked="(t.selected_instance ?? '') === inst.instance_id || (!t.selected_instance && inst === (t.instances ?? [])[0])"
                  @change="pickInstance(t, inst.instance_id)"
                >
                <span>{{ inst.label }}</span>
                <span v-if="inst.version" class="muted">{{ inst.version }}</span>
                <span v-if="inst.has_cpp_tools" class="badge badge-success" title="包含 C/C++ 编译工具集">C++</span>
                <span class="muted instance-path" :title="inst.install_path">{{ inst.install_path }}</span>
              </label>
            </div>
            <div class="tool-actions">
              <button v-if="t.builtin" class="btn btn-sm btn-secondary" :data-test="`dev-env-edit-${t.id}`" @click="openOverride(t)">编辑</button>
              <template v-else>
                <button class="btn btn-sm btn-secondary" @click="openCustomEdit(t)">编辑</button>
                <button class="btn btn-sm btn-danger" @click="deleteCustom(t)">删除</button>
              </template>
            </div>
          </div>
        </div>
      </div>

      <!-- 自定义工具入口 -->
      <div class="card custom-card">
        <button class="btn btn-secondary" data-test="dev-env-add-custom" @click="openCustomCreate">＋ 添加自定义工具</button>
        <span class="muted" style="margin-left: var(--space-3);">本机未覆盖到的工具（Keil/IAR/交叉链/内部脚本…）手动登记后同样注入 Agent。</span>
      </div>
    </template>

    <!-- 内置工具覆盖编辑弹窗 -->
    <div v-if="overrideTarget" class="modal-backdrop" @click.self="overrideTarget = null">
      <div class="modal">
        <div class="modal-header">
          <h3>编辑覆盖 — {{ overrideTarget.name }}</h3>
          <button class="close-btn" @click="overrideTarget = null">×</button>
        </div>
        <div class="modal-body">
          <p class="form-hint">
            用户覆盖优先于自动探测。清空路径 = 恢复自动探测接管；
            若探测锚点失效（上方红色），此处手动指定可立即修复。
          </p>
          <div v-if="overrideTarget.detected_path" class="form-group">
            <label class="form-label">自动探测结果</label>
            <code class="muted" style="word-break: break-all;">{{ overrideTarget.detected_path }}</code>
          </div>
          <div class="form-group">
            <label class="form-label">路径（可执行文件或根目录）</label>
            <input class="form-input" v-model="overrideForm.path" :data-test="`override-path-${overrideTarget.id}`"
              placeholder="留空 = 恢复自动探测" @keyup.enter="saveOverride()">
          </div>
          <div class="form-group">
            <label class="form-label">激活脚本（如 vcvars64.bat；可选）</label>
            <input class="form-input" v-model="overrideForm.init_script" placeholder="留空 = 跟随探测结果">
          </div>
          <div v-if="overrideTarget.multi_instance && (overrideTarget.instances ?? []).length > 1" class="form-group">
            <label class="form-label">首选实例</label>
            <select class="form-select" v-model="overrideForm.preferred_instance">
              <option value="">自动（含 C++ 工具集且最新者优先）</option>
              <option v-for="inst in overrideTarget.instances ?? []" :key="inst.instance_id" :value="inst.instance_id">
                {{ inst.label }}{{ inst.version ? ` (${inst.version})` : '' }}
              </option>
            </select>
          </div>
          <div class="form-group">
            <label class="form-label">备注（给 Agent 的提示，可选）</label>
            <input class="form-input" v-model="overrideForm.note" placeholder="如「用这个旧版本编译老固件」">
          </div>
          <div class="form-group form-group-row">
            <label class="form-label">向 Agent 告知此工具</label>
            <label class="toggle-switch">
              <input type="checkbox" v-model="overrideForm.enabled">
              <span class="toggle-slider"></span>
            </label>
          </div>
        </div>
        <div class="modal-footer">
          <button v-if="overrideTarget.has_override" class="btn btn-danger" :disabled="overrideSaving" @click="saveOverride(true)">清除覆盖</button>
          <span style="flex: 1;"></span>
          <button class="btn" @click="overrideTarget = null">取消</button>
          <button class="btn primary" :disabled="overrideSaving" data-test="override-save" @click="saveOverride()">
            {{ overrideSaving ? '保存中…' : '保存' }}
          </button>
        </div>
      </div>
    </div>

    <!-- 自定义工具编辑弹窗 -->
    <div v-if="customModalOpen" class="modal-backdrop" @click.self="customModalOpen = false">
      <div class="modal">
        <div class="modal-header">
          <h3>{{ customEditingId ? '编辑自定义工具' : '添加自定义工具' }}</h3>
          <button class="close-btn" @click="customModalOpen = false">×</button>
        </div>
        <div class="modal-body">
          <div class="form-group">
            <label class="form-label">ID *（小写字母/数字/_/-，唯一）</label>
            <input class="form-input" v-model="customForm.id" data-test="custom-id" :disabled="!!customEditingId"
              placeholder="如 keil-mdk 或 my-flash-script">
          </div>
          <div class="form-group">
            <label class="form-label">名称 *</label>
            <input class="form-input" v-model="customForm.name" data-test="custom-name" placeholder="如 Keil MDK" @keyup.enter="saveCustom">
          </div>
          <div class="form-group">
            <label class="form-label">分类</label>
            <select class="form-select" v-model="customForm.category" data-test="custom-category">
              <option v-for="c in CATEGORY_OPTIONS" :key="c.value" :value="c.value">{{ c.label }}</option>
            </select>
          </div>
          <div class="form-group">
            <label class="form-label">路径 *（可执行文件或根目录）</label>
            <input class="form-input" v-model="customForm.path" data-test="custom-path"
              placeholder="如 D:\Keil_v5\UV4\UV4.exe" @keyup.enter="saveCustom">
          </div>
          <div class="form-group">
            <label class="form-label">激活脚本（可选）</label>
            <input class="form-input" v-model="customForm.init_script" placeholder="调用前需要先执行的环境脚本">
          </div>
          <div class="form-group">
            <label class="form-label">版本（可选）</label>
            <input class="form-input" v-model="customForm.version" placeholder="如 V5.38">
          </div>
          <div class="form-group">
            <label class="form-label">备注（给 Agent 的提示，可选）</label>
            <input class="form-input" v-model="customForm.note" placeholder="如「命令行编译用 UV4 -b 工程名.uvprojx」">
          </div>
          <div class="form-group form-group-row">
            <label class="form-label">向 Agent 告知此工具</label>
            <label class="toggle-switch">
              <input type="checkbox" v-model="customForm.enabled">
              <span class="toggle-slider"></span>
            </label>
          </div>
        </div>
        <div class="modal-footer">
          <button class="btn" @click="customModalOpen = false">取消</button>
          <button class="btn primary" :disabled="customSaving" data-test="custom-save" @click="saveCustom">
            {{ customSaving ? '保存中…' : '保存' }}
          </button>
        </div>
      </div>
    </div>

    <!-- Agent 视图预览弹窗 -->
    <div v-if="previewOpen" class="modal-backdrop" @click.self="previewOpen = false">
      <div class="modal modal-wide">
        <div class="modal-header">
          <h3>Agent 视图预览（每轮对话注入的快照段）</h3>
          <button class="close-btn" @click="previewOpen = false">×</button>
        </div>
        <div class="modal-body">
          <p class="form-hint">与注入内容逐字节一致（4096 字符上限内）；空 = 无可注入项或注入开关已关。</p>
          <pre class="preview-pre" data-test="dev-env-preview-pre">{{ previewText || '（当前无可注入内容）' }}</pre>
        </div>
        <div class="modal-footer">
          <button class="btn primary" @click="previewOpen = false">关闭</button>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.dev-env {
  display: flex;
  flex-direction: column;
  gap: var(--space-4);
}
.dev-env-summary {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-3);
  flex-wrap: wrap;
  padding: var(--space-3) var(--space-4) 0;
}
.summary-stats {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  flex-wrap: wrap;
}
.summary-actions {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  flex-wrap: wrap;
}
.inject-toggle {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  font-size: var(--text-sm);
  cursor: pointer;
}
.inject-toggle input {
  width: 16px;
  height: 16px;
  cursor: pointer;
}
.tool-list {
  display: flex;
  flex-direction: column;
}
.tool-row {
  display: flex;
  flex-direction: column;
  gap: var(--space-1);
  padding: var(--space-3) var(--space-4);
  border-bottom: 1px solid var(--border, rgba(128, 128, 128, 0.15));
}
.tool-row:last-child {
  border-bottom: none;
}
.tool-row-invalid {
  background: var(--danger-bg, rgba(220, 53, 69, 0.07));
}
.tool-main {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  flex-wrap: wrap;
}
.tool-name {
  font-weight: 600;
  font-size: var(--text-sm);
}
.tool-version {
  font-size: var(--text-xs);
  color: var(--text-secondary, #888);
}
.tool-path code {
  font-size: var(--text-xs);
  word-break: break-all;
}
.tool-extra,
.tool-note,
.tool-autofix,
.tool-invalid-hint {
  font-size: var(--text-xs);
  color: var(--text-secondary, #888);
}
.tool-invalid-hint {
  color: var(--danger, #dc3545);
}
.tool-autofix {
  color: var(--warning, #b8860b);
}
.tool-instances {
  margin-top: var(--space-1);
  padding: var(--space-2);
  border: 1px dashed var(--border, rgba(128, 128, 128, 0.3));
  border-radius: 6px;
  display: flex;
  flex-direction: column;
  gap: var(--space-1);
}
.instances-label {
  font-size: var(--text-xs);
  color: var(--text-secondary, #888);
}
.instance-row {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  font-size: var(--text-xs);
  cursor: pointer;
  flex-wrap: wrap;
}
.instance-row input {
  cursor: pointer;
}
.instance-path {
  word-break: break-all;
}
.tool-actions {
  display: flex;
  gap: var(--space-2);
  margin-top: var(--space-1);
}
.status-badge.st-ready {
  background: var(--success-bg, rgba(25, 135, 84, 0.15));
  color: var(--success, #198754);
}
.status-badge.st-invalid {
  background: var(--danger-bg, rgba(220, 53, 69, 0.15));
  color: var(--danger, #dc3545);
}
.status-badge.st-missing {
  background: var(--bg-inset, rgba(128, 128, 128, 0.12));
  color: var(--text-secondary, #888);
}
.status-badge.st-disabled {
  background: var(--bg-inset, rgba(128, 128, 128, 0.12));
  color: var(--text-secondary, #888);
}
.custom-card {
  display: flex;
  align-items: center;
  padding: var(--space-3) var(--space-4);
}
.modal-backdrop {
  position: fixed;
  inset: 0;
  background: rgba(0, 0, 0, 0.45);
  display: flex;
  align-items: center;
  justify-content: center;
  z-index: 1000;
}
.modal {
  background: var(--surface, #fff);
  border-radius: 10px;
  width: min(560px, 92vw);
  max-height: 86vh;
  display: flex;
  flex-direction: column;
  box-shadow: 0 10px 40px rgba(0, 0, 0, 0.25);
}
.modal-wide {
  width: min(860px, 94vw);
}
.modal-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: var(--space-3) var(--space-4);
  border-bottom: 1px solid var(--border, rgba(128, 128, 128, 0.15));
}
.modal-header h3 {
  margin: 0;
  font-size: var(--text-base);
}
.close-btn {
  background: none;
  border: none;
  font-size: 20px;
  cursor: pointer;
  color: var(--text-secondary, #888);
  line-height: 1;
}
.modal-body {
  padding: var(--space-4);
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: var(--space-3);
}
.modal-footer {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  padding: var(--space-3) var(--space-4);
  border-top: 1px solid var(--border, rgba(128, 128, 128, 0.15));
}
.form-group {
  display: flex;
  flex-direction: column;
  gap: var(--space-1);
}
.form-group-row {
  flex-direction: row;
  align-items: center;
  justify-content: space-between;
}
.preview-pre {
  margin: 0;
  padding: var(--space-3);
  background: var(--bg-inset, rgba(128, 128, 128, 0.08));
  border-radius: 6px;
  font-size: var(--text-xs);
  line-height: 1.5;
  white-space: pre-wrap;
  word-break: break-all;
  max-height: 56vh;
  overflow-y: auto;
}
.toggle-switch {
  position: relative;
  display: inline-block;
  width: 40px;
  height: 22px;
}
.toggle-switch input {
  opacity: 0;
  width: 0;
  height: 0;
}
.toggle-slider {
  position: absolute;
  cursor: pointer;
  inset: 0;
  background: var(--bg-inset, #ccc);
  border-radius: 22px;
  transition: 0.2s;
}
.toggle-slider::after {
  content: '';
  position: absolute;
  height: 16px;
  width: 16px;
  left: 3px;
  bottom: 3px;
  background: white;
  border-radius: 50%;
  transition: 0.2s;
}
.toggle-switch input:checked + .toggle-slider {
  background: var(--accent, #4a90e2);
}
.toggle-switch input:checked + .toggle-slider::after {
  transform: translateX(18px);
}
</style>
