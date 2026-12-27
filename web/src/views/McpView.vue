<script setup lang="ts">
import { ref, computed, onMounted, nextTick } from 'vue'
import { useWSAPI } from '../composables/useWSAPI'
import { useToast } from '../composables/useToast'
import { safeExternalUrl } from '../utils/url'

const { request } = useWSAPI()
const toast = useToast()

interface McpServer {
  name: string
  transport_type: string
  url: string
  description: string
  headers: string[]
  args: string[]
  env: string[]
  timeout: number
  provider_name: string
  provider_url: string
  tags: string[]
}

const servers = ref<McpServer[]>([])
const enabled = ref(false)
const loading = ref(true)
const showAddDialog = ref(false)
const activeTab = ref('servers')
const showDetailDialog = ref(false)
const editingServer = ref<string | null>(null)
const detailServer = ref<McpServer | null>(null)
const confirmDeleteName = ref('')
// #14 MCP 装前扫描：命中时的确认放行卡片（RequireConfirm Ok 载荷 →
// 用户确认 → 同 payload + confirm_scan_risk:true 重发；取消 = 留在表单
// 可改定义——定义任一字节变化 = 新指纹 = 重新扫描）。
const scanFindings = ref<{ name: string; findings: string[] } | null>(null)
const scanBoxEl = ref<HTMLElement | null>(null)

const TRANSPORT_TYPES = [
  { id: 'stdio', name: 'STDIO', desc: '本地命令行进程' },
  { id: 'http', name: 'HTTP', desc: 'HTTP POST 接口' },
  // sse 选项已摘除（2026-10-15）：运行时 transport 分派不支持 SSE，
  // 提供必败选项只会把用户引进「探测能通、挂载即报错」的死胡同；
  // runtime 支持 SSE 后再随 CLI 一并暴露。
]

const defaultForm = () => ({
  name: '',
  transport_type: 'stdio',
  url: '',
  description: '',
  headersText: '',
  argsText: '',
  envText: '',
  timeout: 30,
  provider_name: '',
  provider_url: '',
  tagsText: '',
})
const form = ref(defaultForm())

const isStdio = computed(() => form.value.transport_type === 'stdio')

async function loadStatus() {
  try {
    const data = await request('mcp', 'status')
    enabled.value = data?.enabled || false
  } catch { /* ignore */ }
}

async function loadServers() {
  try {
    const data = await request('mcp', 'servers')
    servers.value = data?.servers || []
  } catch (e: any) {
    toast.error('加载失败: ' + e)
  }
  loading.value = false
}

function openAdd() {
  editingServer.value = null
  form.value = defaultForm()
  scanFindings.value = null
  showAddDialog.value = true
}

function openEdit(s: McpServer) {
  editingServer.value = s.name
  scanFindings.value = null
  form.value = {
    name: s.name,
    transport_type: s.transport_type || 'stdio',
    url: s.url || '',
    description: s.description || '',
    headersText: (s.headers || []).join('\n'),
    argsText: (s.args || []).join(' '),
    envText: (s.env || []).join('\n'),
    timeout: s.timeout || 30,
    provider_name: s.provider_name || '',
    provider_url: s.provider_url || '',
    tagsText: (s.tags || []).join(', '),
  }
  showAddDialog.value = true
}

function showDetail(s: McpServer) {
  detailServer.value = s
  showDetailDialog.value = true
}

async function saveServer(confirmRisk = false) {
  if (!form.value.name || !form.value.url) {
    toast.warn('请填写名称和 URL/命令')
    return
  }
  const payload: any = {
    name: form.value.name,
    transport_type: form.value.transport_type,
    url: form.value.url,
    description: form.value.description,
    timeout: form.value.timeout,
    provider_name: form.value.provider_name,
    provider_url: form.value.provider_url,
  }
  if (isStdio.value) {
    payload.args = form.value.argsText ? form.value.argsText.split(/\s+/).filter(Boolean) : []
    payload.env = form.value.envText ? form.value.envText.split('\n').map((l: string) => l.trim()).filter(Boolean) : []
  } else {
    payload.headers = form.value.headersText ? form.value.headersText.split('\n').map((l: string) => l.trim()).filter(Boolean) : []
  }
  if (form.value.tagsText) {
    payload.tags = form.value.tagsText.split(',').map((t: string) => t.trim()).filter(Boolean)
  }
  if (confirmRisk) {
    payload.confirm_scan_risk = true
  }

  try {
    let data: any
    if (editingServer.value) {
      data = await request('mcp', 'server.update', payload)
    } else {
      data = await request('mcp', 'server.add', payload)
    }
    // 装前扫描命中（安全档位非强制）：后端 Ok 载荷要求人工确认。
    if (data && data.require_confirm) {
      scanFindings.value = { name: data.name || form.value.name, findings: Array.isArray(data.findings) ? data.findings : [] }
      // 卡片在表单折叠线下方——滚入视口（用户直接看到命中详情与放行按钮）
      void nextTick(() => scanBoxEl.value?.scrollIntoView({ behavior: 'smooth', block: 'center' }))
      return
    }
    scanFindings.value = null
    if (editingServer.value) {
      toast.success('已更新')
    } else if (data && data.restart_required) {
      // BUG-20261228-083：接入同步翻开了主开关（config.json mcp.enabled）——
      // 运行中的网关启动时未装配 MCP，重启后才挂载。
      toast.warn('已添加；MCP 总开关已开启，重启网关后生效')
    } else {
      toast.success('已添加')
    }
    showAddDialog.value = false
    // BUG-20261228-083：接入即启用——徽标随开关翻转重读（此前只在挂载时
    // 读一次 status，接入后停在陈旧「未启用」）；更新不翻开关，只刷列表。
    await Promise.all([editingServer.value ? Promise.resolve() : loadStatus(), loadServers()])
  } catch (e: any) {
    // 强制档位硬拒（命中不可确认放行）= Err 分支，toast 展示拒绝原因。
    toast.error((editingServer.value ? '更新' : '添加') + '失败: ' + e)
  }
}

async function deleteServer(name: string) {
  try {
    await request('mcp', 'server.delete', { name })
    toast.success('已删除')
    confirmDeleteName.value = ''
    showDetailDialog.value = false
    await loadServers()
  } catch (e: any) {
    toast.error('删除失败: ' + e)
  }
}

function transportBadge(type: string) {
  switch (type) {
    case 'http': return 'badge-success'
    case 'sse': return 'badge-warning'
    default: return 'badge-info'
  }
}

function transportColor(type: string) {
  switch (type) {
    case 'http': return 'var(--success)'
    case 'sse': return 'var(--warning)'
    default: return 'var(--info)'
  }
}

onMounted(async () => {
  await Promise.all([loadStatus(), loadServers()])
})
</script>

<template>
  <div class="page-mcp">
    <div class="page-header">
      <h2>MCP 管理</h2>
      <div class="page-header-actions">
        <span class="badge" :class="enabled ? 'badge-success' : 'badge-neutral'">{{ enabled ? '已启用' : '未启用' }}</span>
      </div>
    </div>
    <div class="page-body">
      <div class="tabs">
        <button class="tab" :class="{ active: activeTab === 'servers' }" @click="activeTab = 'servers'">服务器</button>
        <button class="tab" :class="{ active: activeTab === 'shop' }" @click="activeTab = 'shop'">商城</button>
      </div>

      <!-- ==================== 服务器 TAB ==================== -->
      <div v-if="activeTab === 'servers'">
      <!-- Server cards -->
      <div v-if="loading" style="text-align: center; padding: var(--space-8);">
        <div class="spinner spinner-lg" style="margin: 0 auto;"></div>
      </div>
      <div v-if="!loading && servers.length === 0" class="empty-state">
        <h3>暂无 MCP 服务器</h3>
        <p>点击下方按钮添加第一个 MCP 服务器</p>
        <button class="btn btn-primary" style="margin-top: var(--space-3);" @click="openAdd">添加服务器</button>
      </div>
      <div v-if="!loading && servers.length > 0">
        <div style="display: grid; grid-template-columns: repeat(auto-fill, minmax(320px, 1fr)); gap: var(--space-4);">
          <div v-for="s in servers" :key="s.name" class="skill-card" style="cursor: pointer;" @click="showDetail(s)">
            <div class="skill-card-header">
              <div class="skill-name">{{ s.name }}</div>
              <span class="badge" :class="transportBadge(s.transport_type)">{{ (s.transport_type || 'stdio').toUpperCase() }}</span>
            </div>
            <div class="skill-description" style="display: -webkit-box; -webkit-line-clamp: 2; -webkit-box-orient: vertical; overflow: hidden;">
              {{ s.description || (s.transport_type === 'stdio' ? s.url + ' ' + (s.args || []).join(' ') : s.url) }}
            </div>
            <div style="display: flex; gap: var(--space-2); align-items: center; margin-top: var(--space-3);">
              <code style="font-size: var(--text-xs); color: var(--text-muted); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; flex: 1;">{{ s.url || '--' }}</code>
            </div>
            <div style="display: flex; gap: var(--space-2); align-items: center; margin-top: var(--space-2);">
              <span v-if="s.timeout" class="badge badge-neutral" style="font-size: 0.65rem;">⏱ {{ s.timeout }}s</span>
              <span v-if="s.provider_name" style="font-size: var(--text-xs); color: var(--text-muted);">{{ s.provider_name }}</span>
            </div>
            <div v-if="s.tags && s.tags.length" style="display: flex; gap: 4px; flex-wrap: wrap; margin-top: var(--space-2);">
              <span v-for="t in s.tags" :key="t" class="badge badge-neutral" style="font-size: 0.6rem;">{{ t }}</span>
            </div>
          </div>
        </div>
        <div style="margin-top: var(--space-4); text-align: center;">
          <button class="btn btn-primary" @click="openAdd">添加服务器</button>
        </div>
      </div>

      <!-- Add/Edit dialog -->
      <div v-if="showAddDialog" class="modal-backdrop" @click.self="showAddDialog = false">
        <div class="modal modal-scrollable" style="max-width: 540px;">
          <div class="modal-header">
            <h3>{{ editingServer ? '编辑' : '添加' }} MCP 服务器</h3>
            <button class="modal-close" @click="showAddDialog = false">&times;</button>
          </div>
          <div class="modal-body">
            <div class="form-group">
              <label class="form-label">名称 *</label>
              <input class="form-input" v-model="form.name" placeholder="例如: filesystem" :disabled="!!editingServer" style="width: 100%;">
            </div>
            <div class="form-group">
              <label class="form-label">类型 *</label>
              <div style="display: flex; gap: var(--space-2);">
                <button v-for="t in TRANSPORT_TYPES" :key="t.id" class="transport-btn" :class="{ active: form.transport_type === t.id }" @click="form.transport_type = t.id" :title="t.desc">{{ t.name }}</button>
              </div>
            </div>
            <div class="form-group">
              <label class="form-label">{{ isStdio ? '命令 *' : 'URL *' }}</label>
              <input class="form-input" v-model="form.url" :placeholder="isStdio ? '例如: npx' : '例如: https://mcp.example.com/api'" style="width: 100%;">
            </div>
            <div class="form-group">
              <label class="form-label">描述</label>
              <input class="form-input" v-model="form.description" placeholder="简要描述服务器用途" style="width: 100%;">
            </div>
            <div v-if="isStdio" class="form-group">
              <label class="form-label">参数（空格分隔）</label>
              <input class="form-input" v-model="form.argsText" placeholder="例如: -y @mcp/server-filesystem /path" style="width: 100%;">
            </div>
            <div v-if="isStdio" class="form-group">
              <label class="form-label">环境变量（每行一个 KEY=VALUE）</label>
              <textarea class="form-textarea" v-model="form.envText" rows="3" placeholder="API_KEY=xxx&#10;DEBUG=true" style="width: 100%;"></textarea>
            </div>
            <div v-if="!isStdio" class="form-group">
              <label class="form-label">请求头（每行一个 Key: Value）</label>
              <textarea class="form-textarea" v-model="form.headersText" rows="3" placeholder="Authorization: Bearer xxx&#10;X-Custom: value" style="width: 100%;"></textarea>
            </div>
            <div class="form-group">
              <label class="form-label">超时（秒）</label>
              <input class="form-input" type="number" v-model.number="form.timeout" min="0" style="width: 120px;">
            </div>
            <div class="form-group">
              <label class="form-label">供应商名称</label>
              <input class="form-input" v-model="form.provider_name" placeholder="例如: Anthropic" style="width: 100%;">
            </div>
            <div class="form-group">
              <label class="form-label">供应商地址</label>
              <input class="form-input" v-model="form.provider_url" placeholder="例如: https://anthropic.com" style="width: 100%;">
            </div>
            <div class="form-group">
              <label class="form-label">标签（逗号分隔）</label>
              <input class="form-input" v-model="form.tagsText" placeholder="例如: 文件系统, 本地" style="width: 100%;">
            </div>
          </div>
          <!-- #14 装前扫描命中确认卡：覆盖在表单之上（modal 内、footer 前） -->
          <div v-if="scanFindings" ref="scanBoxEl" class="scan-confirm-box">
            <div class="scan-confirm-title">⚠ 装前安全扫描命中</div>
            <ul class="scan-confirm-list">
              <li v-for="(f, i) in scanFindings.findings" :key="i">{{ f }}</li>
            </ul>
            <p class="scan-confirm-note">
              「{{ scanFindings.name }}」的定义命中可疑模式。确认放行将记录到本地 allowlist（同一定义再接入免重复确认）；安全档位为强制时无法确认放行。修改定义任意内容后保存将重新扫描。
            </p>
            <div class="scan-confirm-actions">
              <button class="btn btn-sm" @click="scanFindings = null">取消</button>
              <button class="btn btn-sm btn-danger" @click="saveServer(true)">确认放行（风险自担）</button>
            </div>
          </div>
          <div class="modal-footer">
            <button class="btn btn-sm" @click="showAddDialog = false">取消</button>
            <button class="btn btn-sm btn-primary" @click="saveServer()" :disabled="!form.name || !form.url">{{ editingServer ? '保存' : '添加' }}</button>
          </div>
        </div>
      </div>

      <!-- Detail dialog -->
      <div v-if="showDetailDialog && detailServer" class="modal-backdrop" @click.self="showDetailDialog = false">
        <div class="modal" style="max-width: 560px;">
          <div class="modal-header">
            <h3>{{ detailServer.name }}</h3>
            <button class="modal-close" @click="showDetailDialog = false">&times;</button>
          </div>
          <div class="modal-body">
            <div style="display: flex; gap: var(--space-2); align-items: center; flex-wrap: wrap; margin-bottom: var(--space-3);">
              <span class="badge" :class="transportBadge(detailServer.transport_type)">{{ (detailServer.transport_type || 'stdio').toUpperCase() }}</span>
              <span v-if="detailServer.timeout" style="font-size: var(--text-xs); color: var(--text-muted);">超时 {{ detailServer.timeout }}s</span>
            </div>
            <div v-if="detailServer.description" style="margin-bottom: var(--space-3);">
              <p>{{ detailServer.description }}</p>
            </div>
            <div style="margin-bottom: var(--space-3);">
              <div style="font-size: var(--text-xs); color: var(--text-muted); margin-bottom: 4px;">{{ detailServer.transport_type === 'stdio' ? '命令' : 'URL' }}</div>
              <code style="word-break: break-all; font-size: var(--text-sm);">{{ detailServer.url }}</code>
            </div>
            <div v-if="detailServer.args && detailServer.args.length" style="margin-bottom: var(--space-3);">
              <div style="font-size: var(--text-xs); color: var(--text-muted); margin-bottom: 4px;">参数</div>
              <code style="font-size: var(--text-sm);">{{ detailServer.args.join(' ') }}</code>
            </div>
            <div v-if="detailServer.env && detailServer.env.length" style="margin-bottom: var(--space-3);">
              <div style="font-size: var(--text-xs); color: var(--text-muted); margin-bottom: 4px;">环境变量</div>
              <code style="font-size: var(--text-xs); display: block; white-space: pre-wrap;">{{ detailServer.env.join('\n') }}</code>
            </div>
            <div v-if="detailServer.headers && detailServer.headers.length" style="margin-bottom: var(--space-3);">
              <div style="font-size: var(--text-xs); color: var(--text-muted); margin-bottom: 4px;">请求头</div>
              <code style="font-size: var(--text-xs); display: block; white-space: pre-wrap;">{{ detailServer.headers.join('\n') }}</code>
            </div>
            <div v-if="detailServer.provider_name || detailServer.provider_url" style="margin-bottom: var(--space-3);">
              <div style="font-size: var(--text-xs); color: var(--text-muted); margin-bottom: 4px;">供应商</div>
              <span>{{ detailServer.provider_name }}</span>
              <a v-if="detailServer.provider_url" :href="safeExternalUrl(detailServer.provider_url) || undefined" target="_blank" rel="noopener" style="font-size: var(--text-xs); margin-left: var(--space-2);">{{ detailServer.provider_url }}</a>
            </div>
            <div v-if="detailServer.tags && detailServer.tags.length" style="margin-bottom: var(--space-3);">
              <div style="display: flex; gap: 4px; flex-wrap: wrap;">
                <span v-for="t in detailServer.tags" :key="t" class="badge badge-neutral" style="font-size: 0.7rem;">{{ t }}</span>
              </div>
            </div>
            <div style="display: flex; gap: var(--space-2); margin-top: var(--space-4);">
              <button class="btn btn-primary" style="flex: 1;" @click="showDetailDialog = false; openEdit(detailServer!)">编辑</button>
              <template v-if="confirmDeleteName === detailServer.name">
                <span style="font-size: var(--text-xs); color: var(--error); align-self: center;">确定？</span>
                <button class="btn btn-sm btn-danger" @click="deleteServer(detailServer!.name)">确认</button>
                <button class="btn btn-sm" @click="confirmDeleteName = ''">取消</button>
              </template>
              <button v-else class="btn btn-danger" @click="confirmDeleteName = detailServer!.name">删除</button>
            </div>
          </div>
        </div>
      </div>
      </div>

      <!-- ==================== 商城 TAB ==================== -->
      <div v-if="activeTab === 'shop'">
        <div class="empty-state">
          <h3>MCP 商城</h3>
          <p>MCP 服务器商城功能即将上线，敬请期待</p>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.form-group {
  margin-bottom: var(--space-3);
}
.form-label {
  display: block;
  font-size: var(--text-sm);
  font-weight: 500;
  color: var(--text-secondary);
  margin-bottom: var(--space-1);
}
.modal-footer {
  display: flex;
  justify-content: flex-end;
  gap: var(--space-2);
  padding: var(--space-3) var(--space-4);
  border-top: 1px solid var(--border);
}
.transport-btn {
  padding: 6px 16px;
  border-radius: var(--radius-md);
  font-size: var(--text-xs);
  font-weight: 600;
  cursor: pointer;
  background: var(--surface);
  border: 1px solid var(--border);
  color: var(--text-muted);
  transition: all 0.15s;
}
.transport-btn:hover {
  border-color: var(--accent);
  color: var(--text);
}
.transport-btn.active {
  background: var(--accent);
  border-color: var(--accent);
  color: #fff;
}
/* #14 装前扫描命中确认卡 */
/* 长表单视口内滚动：确认卡滚入可见（默认 modal 可超视口，footer 沉到折叠线下） */
.modal-scrollable {
  max-height: calc(100vh - 120px);
  display: flex;
  flex-direction: column;
}
.modal-scrollable .modal-body {
  overflow-y: auto;
}
.scan-confirm-box {
  margin: 0 var(--space-4);
  padding: var(--space-3);
  border: 1px solid var(--warning, #e6a23c);
  border-radius: var(--radius-md);
  background: color-mix(in srgb, var(--warning, #e6a23c) 8%, transparent);
}
.scan-confirm-title {
  font-weight: 600;
  font-size: var(--text-sm);
  color: var(--warning, #e6a23c);
  margin-bottom: var(--space-2);
}
.scan-confirm-list {
  margin: 0 0 var(--space-2);
  padding-left: var(--space-5);
  font-size: var(--text-xs);
  color: var(--text);
}
.scan-confirm-list li {
  margin-bottom: 2px;
  word-break: break-all;
}
.scan-confirm-note {
  margin: 0 0 var(--space-2);
  font-size: var(--text-xs);
  color: var(--text-muted);
  line-height: 1.5;
}
.scan-confirm-actions {
  display: flex;
  justify-content: flex-end;
  gap: var(--space-2);
}
</style>
