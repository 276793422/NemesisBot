<script setup lang="ts">
// 目标管理面（目标系统，2026-11-17）。
// 状态真相源 <workspace>/config/goals.json + goals/{id}.goal.md；本页是
// **人**的管理面：创建（绑定已有会话）/ 编辑目标 / 暂停 / 解锁 / 删除 /
// 查看评估台账。done 只能由评估闸判定（agent 自称完成不生效）；paused
// 只能由人置/解；blocked（预算耗尽/评估失败）走 enable 解锁。
import { ref, computed, nextTick, onMounted, onUnmounted } from 'vue'
import { useRoute } from 'vue-router'
import { useWSAPI } from '../composables/useWSAPI'
import { useToast } from '../composables/useToast'
import { useSessionStore } from '../stores/session'

const { request } = useWSAPI()
const toast = useToast()
const route = useRoute()

const loading = ref(true)
const available = ref(true)
const goals = ref<any[]>([])
const detail = ref<any | null>(null)

// 创建表单
const creating = ref(false)
const form = ref({ content: '', session_id: '', max_rounds: 256, eval_model: '' })
const creatingBusy = ref(false)

// 编辑表单（详情内）
const editing = ref(false)
const editContent = ref('')
// 轮数预算（BUG-20261217-001④：round-limit 停车的唯一调整入口——
// enable 只翻状态不碰预算，必须先在此调整再启用）
const editMaxRounds = ref(256)
const editBusy = ref(false)

let pollTimer: ReturnType<typeof setInterval> | null = null

async function load() {
  try {
    const res = await request('goals', 'list')
    available.value = true
    goals.value = res?.goals || []
    if (detail.value) {
      const hit = goals.value.find((g: any) => g.id === detail.value?.id)
      if (hit) {
        detail.value = await request('goals', 'get', { id: hit.id })
      } else {
        detail.value = null
      }
    }
  } catch {
    // goals 模块缺席（feature 裁剪 / 旧网关）→ 诚实降级
    available.value = false
  }
  loading.value = false
}

async function openDetail(id: string) {
  try {
    detail.value = await request('goals', 'get', { id })
    editing.value = false
  } catch (e: any) {
    toast.error('读取详情失败: ' + e)
  }
}

async function createGoal() {
  if (!form.value.content.trim()) { toast.error('目标内容不能为空'); return }
  if (!form.value.session_id.trim()) { toast.error('会话 ID 不能为空'); return }
  creatingBusy.value = true
  try {
    const data: any = { content: form.value.content.trim(), session_id: form.value.session_id.trim() }
    if (form.value.max_rounds > 0) data.max_rounds = form.value.max_rounds
    if (form.value.eval_model.trim()) data.eval_model = form.value.eval_model.trim()
    const res = await request('goals', 'create', data)
    toast.success(`目标 ${res?.id} 已创建`)
    creating.value = false
    form.value = { content: '', session_id: '', max_rounds: 256, eval_model: '' }
    await load()
  } catch (e: any) {
    toast.error('创建失败: ' + e)
  } finally {
    creatingBusy.value = false
  }
}

async function act(id: string, cmd: 'enable' | 'disable' | 'delete') {
  try {
    if (cmd === 'delete') {
      await request('goals', 'delete', { id })
      toast.success(`目标 ${id} 已删除`)
      if (detail.value?.id === id) detail.value = null
    } else {
      await request('goals', cmd, { id })
      toast.success(`目标 ${id} ${cmd === 'disable' ? '已暂停' : '已启用'}`)
      if (detail.value?.id === id) await openDetail(id)
    }
    await load()
  } catch (e: any) {
    toast.error('操作失败: ' + e)
  }
}

function startEdit() {
  if (!detail.value) return
  editContent.value = detail.value.content || ''
  editMaxRounds.value = Number(detail.value.max_rounds) || 0
  editing.value = true
}

async function saveEdit() {
  // 函数内 busy 闸（BUG-20261127-014 同族横向排查补修）：输入框 @keyup.enter
  // 直调绕过按钮 :disabled——在飞时连按 Enter 并发双发请求。
  if (editBusy.value) return
  if (!detail.value) return
  if (!editContent.value.trim()) { toast.error('目标内容不能为空'); return }
  const rounds = Number(editMaxRounds.value)
  if (!Number.isFinite(rounds) || rounds < 0) { toast.error('轮数预算须为非负整数（0 = 不限）'); return }
  editBusy.value = true
  try {
    await request('goals', 'update', {
      id: detail.value.id,
      content: editContent.value.trim(),
      max_rounds: Math.floor(rounds),
    })
    toast.success(`目标 ${detail.value.id} 已更新`)
    editing.value = false
    await openDetail(detail.value.id)
    await load()
  } catch (e: any) {
    toast.error('更新失败: ' + e)
  } finally {
    editBusy.value = false
  }
}

function statusCls(s: string): string {
  switch (s) {
    case 'active': return 'badge-success'
    case 'paused': return 'badge-warning'
    case 'blocked': return 'badge-error'
    case 'done': return 'badge-info'
    default: return 'badge-neutral'
  }
}

function statusLabel(s: string): string {
  switch (s) {
    case 'active': return '运行中'
    case 'paused': return '已暂停'
    case 'blocked': return '已停车'
    case 'done': return '已完成'
    default: return s
  }
}

function fmtTime(ms: any): string {
  if (!ms) return '-'
  const d = new Date(Number(ms))
  if (isNaN(d.getTime())) return '-'
  return d.toLocaleString()
}

// 评估台账 verdict 值域（提案式评估闸 2027-01-01）：
// done = 完成申报核证通过（终态出口）/ reject = 申报驳回（按缺口补证据）/
// idle-pause = 空转停车 / error = 评估调用失败。
function verdictCls(v: string): string {
  switch (v) {
    case 'done': return 'badge-info'
    case 'reject': return 'badge-warning'
    case 'idle-pause': return 'badge-warning'
    case 'error': return 'badge-error'
    default: return 'badge-neutral'
  }
}

function verdictLabel(v: string): string {
  switch (v) {
    case 'done': return '核证通过'
    case 'reject': return '申报驳回'
    case 'idle-pause': return '空转停车'
    case 'error': return '评估失败'
    default: return v
  }
}

// ---------------------------------------------------------------------------
// 绑定会话选择器（2026-12-15）：goals.create 的 session_id 入参 = 裸 sid，
// 与 sessions.list 返回 id 同形态——后端零改动，前端把手输 input 换成
// 枚举选择（与 HookView 会话圈定 picker 同交互形态；goals 一对一绑定 =
// 单选版：点击条目即选中关闭，无 checkbox/清空/完成 footer）。
// ---------------------------------------------------------------------------

const sessionStore = useSessionStore()
const sessionPickOpen = ref(false)
const sessionSearch = ref('')
// 弹层坐标（Teleport + position:fixed）：同 HookView BUG-20261122-004 形态，
// 脱离 .card overflow:hidden 裁剪域，锚按钮下方展开 + 视口钳制。
let pickAnchor: HTMLElement | null = null
const pickPos = ref({ top: 0, left: 0 })
const pickRoot = ref<HTMLElement | null>(null)

async function openSessionPicker(e: MouseEvent) {
  sessionPickOpen.value = !sessionPickOpen.value
  if (!sessionPickOpen.value) return
  sessionSearch.value = ''
  pickAnchor = e.currentTarget as HTMLElement
  pickPos.value = (() => {
    const r = pickAnchor.getBoundingClientRect()
    return { top: r.bottom + 6, left: Math.max(8, Math.min(r.left, window.innerWidth - 428)) }
  })()
  // 现拉会话列表（侧栏外的页面无既有缓存；失败诚实空列表不阻塞表单）
  try {
    await sessionStore.fetchList()
    void sessionStore.fetchProjects()
  } catch { /* 列表缺席 → pickerRows 空态「无匹配会话」 */ }
  await nextTick()
  const el = pickRoot.value
  if (!el || !pickAnchor) return
  const h = el.offsetHeight
  const r = pickAnchor.getBoundingClientRect()
  let top = r.bottom + 6
  if (top + h > window.innerHeight - 8 && r.top - h - 6 > 8) {
    top = Math.max(8, r.top - h - 6)
  }
  pickPos.value = {
    top: Math.max(8, Math.min(top, Math.max(8, window.innerHeight - h - 8))),
    left: Math.max(8, Math.min(pickPos.value.left, window.innerWidth - el.offsetWidth - 8)),
  }
}

/** 候选：标题 / 首条消息 / 裸 sid 按搜索串过滤。 */
const sessionRows = computed(() => {
  const q = sessionSearch.value.trim().toLowerCase()
  const all = sessionStore.sessions
  if (!q) return all
  return all.filter(
    (s: any) =>
      (s.title ?? '').toLowerCase().includes(q) ||
      (s.firstMessage ?? '').toLowerCase().includes(q) ||
      s.id.toLowerCase().includes(q),
  )
})

/** 单选：点击条目即填入并关闭。 */
function pickSession(sid: string) {
  form.value.session_id = sid
  sessionPickOpen.value = false
}

/** 已选 sid → 显示标题（列表缺席/无标题回退裸 sid——诚实不编造）。 */
function pickedLabel(sid: string): string {
  if (!sid) return ''
  const hit = sessionStore.sessions.find((s: any) => s.id === sid)
  return hit?.title || sid
}

/** sid → 项目徽标文案（项目名；注册表缺席回退 📁，无项目 null）。 */
function projectBadgeOf(sid: string): string | null {
  const pid = sessionStore.sessions.find((s: any) => s.id === sid)?.projectId
  if (!pid) return null
  return sessionStore.projectNameOf(pid) ?? '📁'
}

onMounted(() => {
  load()
  pollTimer = setInterval(load, 5000)
  // 资源面板跳转定位（session.resources goals 行点击 → /goals?focus=<id>，
  // 2026-12-15）：直开详情面板——openDetail 自带 goals.get 请求，不依赖
  // 列表首拉完成；id 不存在时 toast 诚实报错。
  const focus = route.query.focus
  if (typeof focus === 'string' && focus) void openDetail(focus)
})
onUnmounted(() => {
  if (pollTimer) clearInterval(pollTimer)
})
</script>

<template>
  <div class="page-goals">
    <div class="page-header">
      <h2>目标</h2>
      <div class="page-header-actions">
        <button class="btn" data-testid="refresh-btn" @click="load">刷新</button>
        <button class="btn btn-primary" data-testid="create-btn" @click="creating = !creating">新建目标</button>
      </div>
    </div>

    <div class="page-body">
      <div class="card" style="margin-bottom: var(--space-4);">
        <div class="card-body">
          <p style="font-size: var(--text-sm); color: var(--text-secondary); margin: 0;">
            目标文件驱动的自监督循环（提案式评估闸）：agent 用 <strong>goal done</strong> 申报完成，
            评估闸只评申报——证据支持 → <strong>ACCEPT</strong>（核证通过，唯一完成出口）；不足 → <strong>REJECT</strong>（按缺口补证据后可重新申报）。
            无申报回合默认续轮不调 LLM，连续空转 3 轮自动暂停（「启用」解锁清空转计数）；
            预算耗尽或评估失败自动停车，预算耗尽需先编辑目标调整轮数预算再「启用」（直接启用会被拒绝），评估失败检查评估模型后「启用」；急停期间评估冻结。
            状态真相源 <code>workspace/config/goals.json</code> + <code>goals/*.goal.md</code>。
          </p>
        </div>
      </div>

      <div v-if="loading" style="text-align: center; padding: var(--space-8);">
        <div class="spinner spinner-lg" style="margin: 0 auto;"></div>
      </div>

      <template v-else-if="!available">
        <div class="card">
          <div class="card-body">
            <p class="empty-state" data-testid="goals-unavailable" style="margin: 0;">
              goals 子系统未装配（goals feature 未编译或网关版本较旧）——管理面不可用。
            </p>
          </div>
        </div>
      </template>

      <template v-else>
        <!-- 创建表单 -->
        <div v-if="creating" class="card" style="margin-bottom: var(--space-4);">
          <div class="card-header"><h3>新建目标</h3></div>
          <div class="card-body">
            <div style="display: grid; grid-template-columns: 1fr 1fr; gap: var(--space-3);">
              <label style="grid-column: 1 / -1;">目标内容（验收标准写具体，评估闸逐条核验）
                <textarea v-model="form.content" data-testid="create-content" rows="5" placeholder="例如：修复登录 bug&#10;验收：1) 复现步骤不再失败 2) 相关测试全绿" style="width: 100%;"></textarea>
              </label>
              <label>绑定会话（必须已存在）
                <div style="display: flex; gap: var(--space-2); align-items: center; position: relative;">
                  <button
                    class="btn goals-scope-btn"
                    :class="{ 'goals-scope-btn--picked': form.session_id }"
                    data-testid="create-session"
                    type="button"
                    @click="openSessionPicker($event)"
                  >{{ form.session_id ? pickedLabel(form.session_id) : '选择会话…' }} ▾</button>
                  <span v-if="form.session_id" style="color: var(--text-muted); font-size: var(--text-xs); font-family: var(--font-mono);">{{ form.session_id }}</span>
                </div>
              </label>
              <label>轮数预算（CONTINUE 注入轮上限，0 = 不限）
                <input v-model.number="form.max_rounds" data-testid="create-max-rounds" type="number" min="0" style="width: 100%;" />
              </label>
              <label>评估模型（留空 = 主模型；填 small = 杂务模型）
                <input v-model="form.eval_model" data-testid="create-eval-model" placeholder="small 或留空" style="width: 100%;" />
              </label>
            </div>
            <div style="margin-top: var(--space-3); display: flex; gap: var(--space-2);">
              <button class="btn btn-primary" data-testid="create-submit" :disabled="creatingBusy" @click="createGoal">创建</button>
              <button class="btn" @click="creating = false">取消</button>
            </div>
          </div>
        </div>

        <!-- 绑定会话选择器（单选，Teleport + fixed 脱卡片裁剪域；形态与
             HookView 会话圈定 picker 一致，goals 一对一绑定 = 点击即选中） -->
        <Teleport to="body">
          <div
            v-if="sessionPickOpen"
            ref="pickRoot"
            class="goals-scope-picker"
            data-testid="session-picker"
            :style="{ top: pickPos.top + 'px', left: pickPos.left + 'px' }"
          >
            <input class="form-input" style="width: 100%;" v-model="sessionSearch" placeholder="按标题 / sid 搜索会话…" />
            <div class="goals-scope-list">
              <div
                v-for="s in sessionRows"
                :key="s.id"
                class="goals-scope-item"
                :class="{ 'goals-scope-item--picked': s.id === form.session_id }"
                :data-testid="'session-option-' + s.id"
                @click="pickSession(s.id)"
              >
                <span class="goals-scope-item-title">{{ s.title || s.id }}</span>
                <span v-if="projectBadgeOf(s.id)" class="goals-scope-item-badge">{{ projectBadgeOf(s.id) }}</span>
                <span class="goals-scope-item-sid">{{ s.id }}</span>
              </div>
              <div v-if="!sessionRows.length" style="padding: var(--space-3); color: var(--text-muted); font-size: var(--text-xs);">无匹配会话——先在对话页建会话</div>
            </div>
            <div class="goals-scope-picker-footer">
              <span style="color: var(--text-muted); font-size: var(--text-xs);">点击条目即选中（goals 与会话一对一绑定）</span>
            </div>
          </div>
        </Teleport>

        <!-- 目标列表 -->
        <div class="card" style="margin-bottom: var(--space-4);">
          <div class="card-header">
            <h3>目标</h3>
            <span style="font-size: var(--text-sm); color: var(--text-secondary);">{{ goals.length }} 条</span>
          </div>
          <div class="card-body">
            <div v-if="goals.length === 0" class="empty-state" data-testid="goals-empty">
              <p>暂无目标——用「新建目标」绑定一个已有会话，agent 每回合结束会被评估闸监督推进</p>
            </div>
            <div v-else class="table-wrap">
              <table>
                <thead>
                  <tr><th>ID</th><th>状态</th><th>进度</th><th>创建者</th><th>停车原因</th><th>绑定会话</th><th>更新时间</th><th>操作</th></tr>
                </thead>
                <tbody>
                  <tr v-for="(g, idx) in goals" :key="g.id" :data-testid="'goal-row-' + idx" style="cursor: pointer;" @click="openDetail(g.id)">
                    <td style="font-family: monospace;">{{ g.id }}</td>
                    <td>
                      <span class="badge" :class="statusCls(g.status)" :data-testid="'goal-status-' + idx">{{ statusLabel(g.status) }}</span>
                      <span v-if="g.status === 'active' && g.pending_done" class="badge badge-warning" :data-testid="'pending-badge-' + idx" style="margin-left: var(--space-1);">待验收</span>
                    </td>
                    <td style="font-size: var(--text-xs); white-space: nowrap;">{{ g.rounds_used }}/{{ g.max_rounds === 0 ? '∞' : g.max_rounds }} 轮</td>
                    <td style="font-size: var(--text-xs);">{{ g.created_by === 'human' ? '人' : 'agent' }}</td>
                    <td style="font-size: var(--text-xs); max-width: 180px; word-break: break-all;">
                      <template v-if="g.blocked_message">{{ g.blocked_message }}</template>
                      <template v-else-if="g.status === 'paused' && g.pause_reason === 'idle'">空转停车（连续 {{ g.idle_rounds }} 轮无产出）</template>
                      <template v-else-if="g.status === 'paused' && g.pause_reason">{{ g.pause_reason }}</template>
                      <template v-else>-</template>
                    </td>
                    <td style="max-width: 200px; font-family: monospace; font-size: var(--text-xs); word-break: break-all;">{{ g.session_key }}</td>
                    <td style="font-size: var(--text-xs); white-space: nowrap;">{{ fmtTime(g.updated_at) }}</td>
                    <td style="white-space: nowrap;" @click.stop>
                      <button v-if="g.status === 'active'" class="btn" style="font-size: var(--text-xs);" :data-testid="'disable-' + idx" @click="act(g.id, 'disable')">暂停</button>
                      <button v-if="g.status === 'paused' || g.status === 'blocked'" class="btn" style="font-size: var(--text-xs);" :data-testid="'enable-' + idx" @click="act(g.id, 'enable')">启用</button>
                      <button class="btn" style="font-size: var(--text-xs); color: var(--color-danger, #c0392b);" :data-testid="'delete-' + idx" @click="act(g.id, 'delete')">删除</button>
                    </td>
                  </tr>
                </tbody>
              </table>
            </div>
          </div>
        </div>

        <!-- 详情 -->
        <div v-if="detail" class="card">
          <div class="card-header">
            <h3>详情 {{ detail.id }}</h3>
            <span class="badge" :class="statusCls(detail.status)">{{ statusLabel(detail.status) }}</span>
            <span v-if="detail.status === 'active' && detail.pending_done" class="badge badge-warning" data-testid="detail-pending-badge">待验收</span>
          </div>
          <div class="card-body">
            <p style="font-size: var(--text-xs); color: var(--text-secondary); margin: 0 0 var(--space-2);">
              会话 <code>{{ detail.session_key }}</code> · 创建者 {{ detail.created_by === 'human' ? '人' : 'agent' }} ·
              进度 {{ detail.rounds_used }}/{{ detail.max_rounds === 0 ? '∞' : detail.max_rounds }} 轮 ·
              评估模型 {{ detail.eval_model || '主模型' }} · 更新 {{ fmtTime(detail.updated_at) }}
              <template v-if="detail.status === 'paused' && detail.pause_reason === 'idle'"> · 空转停车（连续 {{ detail.idle_rounds }} 轮无产出）</template>
              <template v-else-if="detail.status === 'paused' && detail.pause_reason"> · 暂停原因：{{ detail.pause_reason }}</template>
            </p>
            <!-- agent 完成申报卡（提案式评估闸）：申报 ≠ 生效，核证权在评估闸 -->
            <div v-if="detail.pending_done" class="card" data-testid="pending-card" style="margin-bottom: var(--space-2); background: var(--bg-secondary, rgba(127,127,127,.06)); border-color: var(--color-warning, #f39c12);">
              <div class="card-body" style="padding: var(--space-2); font-size: var(--text-sm);">
                <strong style="color: var(--color-warning, #f39c12);">完成申报（待评估闸核证）：</strong>{{ detail.pending_done.reason }}
                <span style="color: var(--text-secondary); font-size: var(--text-xs); margin-left: var(--space-1);">（第 {{ detail.pending_done.round }} 轮申报 · {{ fmtTime(detail.pending_done.at) }}）</span>
              </div>
            </div>
            <div v-if="detail.blocked_message" class="card" style="margin-bottom: var(--space-2); background: var(--color-danger-bg, rgba(192,57,43,.08)); border-color: var(--color-danger, #c0392b);">
              <div class="card-body" style="padding: var(--space-2);">
                <strong style="color: var(--color-danger, #c0392b);">停车（{{ detail.blocked_code }}）：</strong>{{ detail.blocked_message }}
              </div>
            </div>

            <!-- 目标内容（查看/编辑） -->
            <template v-if="!editing">
              <pre v-if="detail.content" data-testid="detail-content" style="white-space: pre-wrap; font-size: var(--text-sm); background: var(--bg-secondary, rgba(127,127,127,.06)); padding: var(--space-3); border-radius: var(--radius-md, 6px); margin: 0 0 var(--space-2);">{{ detail.content }}</pre>
              <p v-else style="font-size: var(--text-sm); color: var(--text-secondary); margin: 0 0 var(--space-2);">
                ⚠ 目标文件缺失（goals/{{ detail.id }}.goal.md 被手删）——评估闸将缺料，请编辑补写或删除重建。
              </p>
              <div style="display: flex; gap: var(--space-2); margin-bottom: var(--space-3);">
                <button v-if="detail.status !== 'done'" class="btn" data-testid="edit-btn" @click="startEdit">编辑目标</button>
              </div>
            </template>
            <template v-else>
              <textarea v-model="editContent" data-testid="edit-content" rows="6" style="width: 100%; margin-bottom: var(--space-2);"></textarea>
              <label style="display: block; margin-bottom: var(--space-2); font-size: var(--text-xs); color: var(--text-secondary);">
                轮数预算（CONTINUE 注入轮上限，0 = 不限；预算耗尽停车后在此调大再「启用」）
                <input v-model.number="editMaxRounds" data-testid="edit-max-rounds" type="number" min="0" style="width: 160px;" />
              </label>
              <div style="display: flex; gap: var(--space-2); margin-bottom: var(--space-3);">
                <button class="btn btn-primary" data-testid="edit-save" :disabled="editBusy" @click="saveEdit">保存</button>
                <button class="btn" @click="editing = false">取消</button>
              </div>
            </template>

            <!-- 评估台账 -->
            <div v-if="(detail.evals || []).length > 0" style="font-size: var(--text-xs); border-top: 1px solid var(--border-color, #ddd); padding-top: var(--space-2); max-height: 260px; overflow-y: auto;">
              <div v-for="(e, i) in detail.evals" :key="i" data-testid="eval-record" style="margin-bottom: var(--space-1);">
                <span class="badge" :class="verdictCls(e.verdict)" style="margin-right: var(--space-1);">{{ verdictLabel(e.verdict) }}</span>
                第 {{ e.round }} 轮 · {{ fmtTime(e.at) }} · {{ e.model }} · {{ e.duration_ms }}ms
                <div v-if="e.gap" style="color: var(--text-secondary); margin-left: var(--space-4);">缺口：{{ e.gap }}</div>
              </div>
            </div>
            <p v-else style="font-size: var(--text-xs); color: var(--text-secondary); margin: 0;">
              暂无评估记录——绑定会话每个回合结束后评估闸会留下台账。
            </p>
          </div>
        </div>
      </template>
    </div>
  </div>
</template>

<style scoped>
/* 绑定会话选择器（形态与 HookView 会话圈定 picker 一致；单选版） */
.goals-scope-btn--picked {
  color: var(--accent);
  border-color: var(--accent);
}
.goals-scope-picker {
  position: fixed;
  z-index: var(--z-overlay);
  width: min(420px, 92vw);
  max-height: calc(100vh - 16px);
  overflow-y: auto;
  background: var(--surface);
  border: 1px solid var(--border-light);
  border-radius: var(--radius-md);
  box-shadow: var(--shadow-md);
  padding: var(--space-2);
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
}
.goals-scope-list {
  max-height: min(260px, calc(100vh - 160px));
  overflow-y: auto;
  display: flex;
  flex-direction: column;
}
.goals-scope-item {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  padding: 4px 6px;
  border-radius: var(--radius-sm);
  cursor: pointer;
  font-size: var(--text-xs);
}
.goals-scope-item:hover { background: var(--surface-hover); }
.goals-scope-item--picked { background: var(--accent-muted, rgba(59, 130, 246, 0.1)); }
.goals-scope-item-title {
  flex-shrink: 0;
  max-width: 55%;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-weight: 500;
}
.goals-scope-item-badge {
  flex-shrink: 0;
  color: var(--text-muted);
}
.goals-scope-item-sid {
  flex: 1;
  color: var(--text-muted);
  font-family: var(--font-mono);
  font-size: 10px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  text-align: right;
}
.goals-scope-picker-footer {
  display: flex;
  justify-content: space-between;
  align-items: center;
  border-top: 1px solid var(--border-light);
  padding-top: var(--space-2);
}
</style>
