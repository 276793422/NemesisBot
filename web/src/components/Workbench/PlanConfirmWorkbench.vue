<script setup lang="ts">
// 方案确认工作台（requirement-dev 批 2 强人工闸）：
// 审阅架构专家起草的 docs/plan.md，支持在线编辑验收标准与方案正文后冻结确认，
// 或人工打回（按意见返工 / 推倒重来，均不限次数），或放弃归档项目。
// 强人工闸约束：永不超时自动跳过、不支持静音（不提供「别再问我」按钮）。
import { computed, ref, watch } from 'vue'
import { parsePayload } from './registry'

const props = defineProps<{
  data: any
  pending: boolean
  canMute: boolean
}>()
const emit = defineEmits<{ respond: [req: { action: string; payload?: any; label?: string }] }>()

const payload = computed(() => parsePayload(props.data?.touchpoint?.payload))
const round = computed(() => Number(payload.value.round || 1))
const rejectCount = computed(() => Number(payload.value.reject_count || 0))
const parseFallback = computed(() => Boolean(payload.value.parse_fallback))
const warning = computed(() => String(payload.value.warning || ''))
const planDocPath = computed(() => String(payload.value.plan_doc_path || 'docs/plan.md'))
const summary = computed(() => String(payload.value.summary || ''))
const architecture = computed(() => String(payload.value.architecture || ''))
const goals = computed<string[]>(() => (Array.isArray(payload.value.goals) ? payload.value.goals : []))
const modules = computed<string[]>(() => (Array.isArray(payload.value.modules) ? payload.value.modules : []))
const risks = computed<string[]>(() => (Array.isArray(payload.value.risks) ? payload.value.risks : []))
const packageScript = computed(() =>
  typeof payload.value.package_script === 'string' ? payload.value.package_script : '',
)
// 机器初评注记（后端初评臂三态随卡：None = 初评未执行诚实降级不渲染）。
// 语气按结论头 emoji 分档：❌ FAIL / ⚠️ UNSURE / ✅ PASS。
const preliminary = computed(() => String(payload.value.preliminary_review || ''))
const prelClass = computed(() => {
  if (preliminary.value.includes('❌')) return 'wb-prel-fail'
  if (preliminary.value.includes('⚠️')) return 'wb-prel-unsure'
  return 'wb-prel-pass'
})

// 可编辑冻结验收标准与方案正文（加载载荷变化时同步初始值）。
const editedAc = ref('')
const editedPlanMd = ref('')
const originalPlanMd = ref('')
const editingPlanMd = ref(false)

watch(
  payload,
  (p) => {
    const acList = Array.isArray(p?.acceptance_criteria) ? p.acceptance_criteria : []
    editedAc.value = acList.map((s: string) => `- ${String(s).replace(/^[-*•]\s*/, '')}`).join('\n')
    originalPlanMd.value = String(p?.plan_markdown || '')
    editedPlanMd.value = originalPlanMd.value
  },
  { immediate: true },
)

// 驳回面板：两种打回模式（人工打回不限次，无机器预算死路）——
// reject = 按意见返工（关闭本轮起草子单、另建新子单按意见重做，意见随新任务书下发）；
// reject_scratch = 推倒重来（全新设计）。
type RejectMode = 'reject' | 'reject_scratch'
const rejectOpen = ref(false)
const rejectMode = ref<RejectMode>('reject')
const rejectReason = ref('')
const rejectErr = ref('')

function openReject(mode: RejectMode) {
  rejectOpen.value = true
  rejectMode.value = mode
  rejectErr.value = ''
}

function submitConfirm() {
  const reqPayload: Record<string, string> = {}
  const acTrim = editedAc.value.trim()
  if (acTrim) reqPayload.acceptance_criteria = acTrim
  // BUG-20261226-020：修订过的正文随卡上送（与编辑/预览态无关），未动原文不重送。
  const mdTrim = editedPlanMd.value.trim()
  if (mdTrim && mdTrim !== originalPlanMd.value.trim()) {
    reqPayload.plan_markdown = mdTrim
  }
  emit('respond', {
    action: 'confirm',
    payload: reqPayload,
    label: '确认方案并冻结验收标准',
  })
}

function submitReject() {
  const reason = rejectReason.value.trim()
  if (rejectMode.value === 'reject' && !reason) {
    rejectErr.value = '按意见返工必须说明具体修改意见，供架构师参考修正'
    return
  }
  rejectErr.value = ''
  if (rejectMode.value === 'reject') {
    emit('respond', { action: 'reject', payload: { reason }, label: '驳回——按意见返工' })
  } else {
    emit('respond', {
      action: 'reject_scratch',
      payload: { reason },
      label: '驳回——推倒重来',
    })
  }
  rejectOpen.value = false
  rejectReason.value = ''
}

function submitCancel() {
  emit('respond', {
    action: 'cancel',
    payload: { reason: '人工在方案确认工作台放弃项目' },
    label: '放弃并归档项目',
  })
}
</script>

<template>
  <div>
    <!-- 强人工闸声明条 -->
    <div class="wb-card wb-strong-gate" data-test="plan-confirm-strong-gate">
      <strong>🔒 强人工闸 · 方案确认（第 {{ round }} 轮）</strong>
      <p class="wb-hint" style="margin-top: var(--space-1); margin-bottom: 0;">
        需求开发流程在方案确认前不会发起任务拆解，本卡永不超时自动跳过、不可静音。
        方案文件：<code>{{ planDocPath }}</code> · 累计人工驳回 {{ rejectCount }} 次（打回不限次）。
      </p>
    </div>

    <!-- 告警条：解析兜底 / 落盘告警 -->
    <div v-if="warning || parseFallback" class="wb-card wb-warn" data-test="plan-confirm-warning">
      <div v-if="parseFallback">
        <strong>⚠️ 本轮交付未能解析出结构化方案：</strong>以下内容由宽松兜底提取，请人工核对后编辑确认或打回。
      </div>
      <div v-if="warning" style="margin-top: var(--space-1);">{{ warning }}</div>
    </div>

    <!-- 机器初评注记（初评臂三态随卡；人工确认仍是最终裁决） -->
    <div v-if="preliminary" :class="['wb-card', prelClass]" data-test="plan-confirm-preliminary">
      <h3>🤖 机器初评意见（自动预筛 · 不替代人工确认）</h3>
      <pre class="wb-pre">{{ preliminary }}</pre>
    </div>

    <!-- 方案摘要与核心目标 -->
    <div v-if="summary || goals.length > 0" class="wb-card" data-test="plan-confirm-summary">
      <h3>📋 方案摘要</h3>
      <p v-if="summary" class="wb-text">{{ summary }}</p>
      <template v-if="goals.length > 0">
        <h4>核心目标</h4>
        <ul class="wb-list">
          <li v-for="(g, i) in goals" :key="i">{{ g }}</li>
        </ul>
      </template>
    </div>

    <!-- 架构设计与模块规划 -->
    <div v-if="architecture || modules.length > 0" class="wb-card" data-test="plan-confirm-architecture">
      <h3>🏗️ 架构与模块规划</h3>
      <p v-if="architecture" class="wb-pre">{{ architecture }}</p>
      <template v-if="modules.length > 0">
        <h4>顶层子任务模块（两级任务树）</h4>
        <ol class="wb-list">
          <li v-for="(m, i) in modules" :key="i">{{ m }}</li>
        </ol>
      </template>
    </div>

    <!-- 打包脚本与风险 -->
    <div v-if="packageScript || risks.length > 0" class="wb-card">
      <template v-if="packageScript">
        <h3>📦 拟定打包脚本（步骤 6/8 验证构建自动优先执行）</h3>
        <pre class="wb-code"><code>{{ packageScript }}</code></pre>
      </template>
      <template v-if="risks.length > 0">
        <h3 style="margin-top: var(--space-3);">⚠️ 风险与约束</h3>
        <ul class="wb-list">
          <li v-for="(r, i) in risks" :key="i">{{ r }}</li>
        </ul>
      </template>
    </div>

    <!-- 拟冻结验收标准（支持确认前人工编辑） -->
    <div class="wb-card" data-test="plan-confirm-ac">
      <h3>✅ 拟冻结验收标准（确认后写入项目并冻结）</h3>
      <p class="wb-hint">可在确认前直接增删改验收条目（一行一条）；确认后将作为两级拆解与集成验证的权威基准。</p>
      <textarea
        v-model="editedAc"
        class="form-textarea"
        rows="5"
        :disabled="!pending"
        placeholder="- 每行一条可核验的验收标准"
        data-test="plan-confirm-ac-input"
      ></textarea>
    </div>

    <!-- 完整方案正文 docs/plan.md（可切换编辑） -->
    <div class="wb-card" data-test="plan-confirm-markdown">
      <div style="display: flex; align-items: center; justify-content: space-between; margin-bottom: var(--space-2);">
        <h3 style="margin: 0;">📄 完整方案正文（{{ planDocPath }}）</h3>
        <button
          v-if="pending"
          class="btn btn-sm"
          data-test="plan-confirm-toggle-md"
          @click="editingPlanMd = !editingPlanMd"
        >{{ editingPlanMd ? '预览原文' : '编辑方案正文' }}</button>
      </div>
      <textarea
        v-if="editingPlanMd && pending"
        v-model="editedPlanMd"
        class="form-textarea"
        rows="12"
        data-test="plan-confirm-md-input"
      ></textarea>
      <pre v-else class="wb-code wb-md-preview">{{ editedPlanMd || '（暂无正文）' }}</pre>
    </div>

    <!-- 驳回面板（双模式：按意见返工 / 推倒重来） -->
    <div v-if="pending && rejectOpen" class="wb-reject-panel" data-test="plan-confirm-reject-panel">
      <h4>↩️ 打回本轮方案（人工打回不限次）</h4>
      <div class="wb-reject-modes">
        <label :class="['wb-mode', rejectMode === 'reject' ? 'wb-mode-active' : '']">
          <input
            type="radio"
            value="reject"
            :checked="rejectMode === 'reject'"
            data-test="plan-confirm-mode-reject"
            @change="openReject('reject')"
          />
          按意见返工——原单重派，架构师按意见修正
        </label>
        <label :class="['wb-mode', rejectMode === 'reject_scratch' ? 'wb-mode-active' : '']">
          <input
            type="radio"
            value="reject_scratch"
            :checked="rejectMode === 'reject_scratch'"
            data-test="plan-confirm-mode-scratch"
            @change="openReject('reject_scratch')"
          />
          推倒重来——关闭本轮，全新设计
        </label>
      </div>
      <div class="form-group">
        <label class="form-label">{{ rejectMode === 'reject' ? '修改意见（必填）' : '否决原因（建议填写，帮新方案避开旧否决点）' }}</label>
        <textarea
          v-model="rejectReason"
          class="form-textarea"
          rows="3"
          :placeholder="rejectMode === 'reject'
            ? '写明方案哪里不合适、架构或验收标准需要如何调整'
            : '例：整体架构方向不对——单机脚本方案无法支撑后续多端扩展'"
          data-test="plan-confirm-reject-reason"
        ></textarea>
        <p v-if="rejectErr" class="wb-err">{{ rejectErr }}</p>
      </div>
      <div class="wb-reject-actions">
        <button class="btn btn-primary btn-sm" data-test="plan-confirm-reject-submit" @click="submitReject">
          {{ rejectMode === 'reject' ? '提交——按意见返工' : '提交——推倒重来' }}
        </button>
        <button class="btn btn-sm" @click="rejectOpen = false">取消</button>
      </div>
    </div>

    <!-- 粘性操作条（仅 pending；无静音按钮） -->
    <div v-if="pending" class="wb-sticky" data-test="plan-confirm-actions">
      <button
        class="btn btn-primary"
        data-test="plan-confirm-approve"
        title="确认方案并冻结验收标准，项目进入拆解阶段"
        @click="submitConfirm"
      >✅ 确认并冻结方案</button>
      <button
        v-if="!rejectOpen"
        class="btn"
        data-test="plan-confirm-reject"
        title="打回本轮方案：按意见返工（原单重派）或推倒重来（全新设计），不限次数"
        @click="openReject('reject')"
      >↩️ 打回</button>
      <button
        class="btn btn-danger"
        data-test="plan-confirm-cancel"
        title="放弃本需求开发项目（pending_confirm → archived）"
        @click="submitCancel"
      >✕ 放弃项目</button>
      <span class="wb-default-hint muted">强人工闸 · 永不超时</span>
    </div>
  </div>
</template>

<style scoped>
.muted {
  color: var(--text-muted);
  font-size: var(--text-xs);
}
.wb-card {
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: var(--radius-md);
  padding: var(--space-4);
  margin-bottom: var(--space-3);
}
.wb-card h3 {
  margin: 0 0 var(--space-2);
  font-size: var(--text-base);
}
.wb-card h4 {
  margin: var(--space-3) 0 var(--space-1);
  font-size: var(--text-sm);
}
.wb-strong-gate {
  border-color: var(--info);
  background: color-mix(in srgb, var(--info) 8%, var(--surface));
}
.wb-warn {
  border-color: var(--warning);
  background: color-mix(in srgb, var(--warning) 10%, var(--surface));
  font-size: var(--text-sm);
}
.wb-prel-pass {
  border-color: var(--info);
  background: color-mix(in srgb, var(--info) 8%, var(--surface));
}
.wb-prel-unsure {
  border-color: var(--warning);
  background: color-mix(in srgb, var(--warning) 10%, var(--surface));
}
.wb-prel-fail {
  border-color: var(--error, var(--warning));
  background: color-mix(in srgb, var(--error, var(--warning)) 10%, var(--surface));
}
.wb-hint {
  margin: 0 0 var(--space-2);
  font-size: var(--text-xs);
  color: var(--text-muted);
  line-height: 1.6;
}
.wb-text {
  margin: 0;
  font-size: var(--text-sm);
  line-height: 1.7;
}
.wb-pre {
  margin: 0;
  white-space: pre-wrap;
  font-size: var(--text-sm);
  line-height: 1.7;
}
.wb-list {
  margin: 0;
  padding-left: var(--space-4);
  font-size: var(--text-sm);
  line-height: 1.7;
}
.wb-code {
  margin: 0;
  padding: var(--space-3);
  background: var(--bg-secondary, var(--surface));
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  overflow-x: auto;
  font-size: var(--text-xs);
  line-height: 1.6;
  white-space: pre-wrap;
  word-break: break-word;
}
.wb-md-preview {
  max-height: 420px;
  overflow-y: auto;
}
.wb-reject-panel {
  background: color-mix(in srgb, var(--warning) 8%, var(--surface));
  border: 1px solid var(--warning);
  border-radius: var(--radius-md);
  padding: var(--space-3) var(--space-4);
  margin-bottom: var(--space-3);
}
.wb-reject-panel h4 {
  margin: 0 0 var(--space-2);
}
.wb-reject-modes {
  display: flex;
  gap: var(--space-2);
  margin-bottom: var(--space-2);
  flex-wrap: wrap;
}
.wb-mode {
  display: inline-flex;
  align-items: center;
  gap: var(--space-1);
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  padding: var(--space-1) var(--space-3);
  font-size: var(--text-sm);
  cursor: pointer;
}
.wb-mode-active {
  border-color: var(--warning);
  background: color-mix(in srgb, var(--warning) 12%, var(--surface));
}
.wb-err {
  color: var(--error, var(--warning));
  font-size: var(--text-xs);
  margin: var(--space-1) 0 0;
}
.wb-reject-actions {
  display: flex;
  align-items: center;
  gap: var(--space-2);
}
.wb-sticky {
  position: sticky;
  bottom: 0;
  display: flex;
  align-items: center;
  gap: var(--space-2);
  padding: var(--space-3);
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: var(--radius-md);
  flex-wrap: wrap;
}
.wb-default-hint {
  margin-left: auto;
}
</style>
