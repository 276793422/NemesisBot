<script setup lang="ts">
// 人工验收工作台（requirement-dev 批 3 双层验收强人工闸）：
// 本地 LLM 自动验收通过后，由人做完整人工验收（拍板：自动验收 PASS 之后
// 才由人做完整人工验收）。支持验收通过（项目收口）/打回重新开发（回步骤 5，
// 人工主导不限次）/打回重新处理（回步骤 6 重跑出包与集成验证）/放弃项目。
// 强人工闸约束：永不超时自动跳过、不支持静音（不提供「别再问我」按钮）。
import { computed, ref } from 'vue'
import { parsePayload } from './registry'

const props = defineProps<{
  data: any
  pending: boolean
  canMute: boolean
}>()
const emit = defineEmits<{ respond: [req: { action: string; payload?: any; label?: string }] }>()

const payload = computed(() => parsePayload(props.data?.touchpoint?.payload))
const projectName = computed(() => String(payload.value.project_name || ''))
const autoReviewNote = computed(() => String(payload.value.auto_review_note || ''))
const acceptanceCriteria = computed(() => String(payload.value.acceptance_criteria || ''))
const planDocPath = computed(() => String(payload.value.plan_doc_path || 'docs/plan.md'))
const warning = computed(() => String(payload.value.warning || ''))

// 打回面板：两种模式（人工打回不限次，拍板「直到通过」）——
// rework_dev = 重新开发（回步骤 5 建修复单，意见随任务书下发）；
// rework_process = 重新处理（回步骤 6 重跑出包与集成验证）。
type ReworkMode = 'rework_dev' | 'rework_process'
const reworkOpen = ref(false)
const reworkMode = ref<ReworkMode>('rework_dev')
const reworkReason = ref('')
const reworkErr = ref('')

function openRework(mode: ReworkMode) {
  reworkOpen.value = true
  reworkMode.value = mode
  reworkErr.value = ''
}

function submitRework() {
  const reason = reworkReason.value.trim()
  if (!reason) {
    reworkErr.value =
      reworkMode.value === 'rework_dev'
        ? '打回重新开发必须写明打回意见（要修什么、怎么验证），供开发参考修正'
        : '打回重新处理必须写明处理要求（哪段流程需要怎么重做）'
    return
  }
  reworkErr.value = ''
  emit('respond', {
    action: reworkMode.value,
    payload: { reason },
    label: reworkMode.value === 'rework_dev' ? '打回——重新开发' : '打回——重新处理',
  })
  reworkOpen.value = false
  reworkReason.value = ''
}

function submitConfirm() {
  emit('respond', { action: 'confirm', label: '验收通过——项目收口' })
}

function submitCancel() {
  emit('respond', {
    action: 'cancel',
    payload: { reason: '人工在验收工作台放弃项目' },
    label: '放弃并归档项目',
  })
}
</script>

<template>
  <div>
    <!-- 强人工闸声明条 -->
    <div class="wb-card wb-strong-gate" data-test="delivery-accept-strong-gate">
      <strong>🔒 强人工闸 · 人工完整验收（双层验收终审）</strong>
      <p class="wb-hint" style="margin-top: var(--space-1); margin-bottom: 0;">
        本地自动验收已通过，但机器验收不能替代人的完整验收。项目在人工验收前不收口，
        本卡永不超时自动跳过、不可静音。项目：<code>{{ projectName }}</code>
      </p>
    </div>

    <!-- 告警条：恢复补挂注记 -->
    <div v-if="warning" class="wb-card wb-warn" data-test="delivery-accept-warning">
      {{ warning }}
    </div>

    <!-- 自动验收结论 -->
    <div class="wb-card" data-test="delivery-accept-note">
      <h3>🤖 自动验收结论</h3>
      <p class="wb-text">{{ autoReviewNote || '（自动验收通过）' }}</p>
    </div>

    <!-- 冻结验收标准（人工完整验收的权威基准） -->
    <div v-if="acceptanceCriteria" class="wb-card" data-test="delivery-accept-ac">
      <h3>✅ 冻结验收标准（步骤 2 确认时冻结，人工验收权威基准）</h3>
      <pre class="wb-pre">{{ acceptanceCriteria }}</pre>
    </div>

    <!-- 方案文件入口 -->
    <div class="wb-card">
      <h3>📄 方案文件</h3>
      <p class="wb-hint">完整方案见项目目录 <code>{{ planDocPath }}</code>；交付产物与验证记录见步骤单评论与任务档案。</p>
    </div>

    <!-- 打回面板（双模式：重新开发 / 重新处理） -->
    <div v-if="pending && reworkOpen" class="wb-reject-panel" data-test="delivery-accept-rework-panel">
      <h4>↩️ 人工验收打回（人工打回不限次）</h4>
      <div class="wb-reject-modes">
        <label :class="['wb-mode', reworkMode === 'rework_dev' ? 'wb-mode-active' : '']">
          <input
            type="radio"
            value="rework_dev"
            :checked="reworkMode === 'rework_dev'"
            data-test="delivery-accept-mode-rework-dev"
            @change="openRework('rework_dev')"
          />
          重新开发——回步骤 5 建修复单，开发按意见修正
        </label>
        <label :class="['wb-mode', reworkMode === 'rework_process' ? 'wb-mode-active' : '']">
          <input
            type="radio"
            value="rework_process"
            :checked="reworkMode === 'rework_process'"
            data-test="delivery-accept-mode-rework-process"
            @change="openRework('rework_process')"
          />
          重新处理——回步骤 6 重跑出包与集成验证
        </label>
      </div>
      <div class="form-group">
        <label class="form-label">打回{{ reworkMode === 'rework_dev' ? '意见' : '要求' }}（必填）</label>
        <textarea
          v-model="reworkReason"
          class="form-textarea"
          rows="3"
          :placeholder="reworkMode === 'rework_dev'
            ? '写明哪里不满足验收标准、需要怎么修、修完怎么验证'
            : '例：交付物缺运行说明——重跑出包把 README 与启动脚本带上'"
          data-test="delivery-accept-rework-reason"
        ></textarea>
        <p v-if="reworkErr" class="wb-err">{{ reworkErr }}</p>
      </div>
      <div class="wb-reject-actions">
        <button class="btn btn-primary btn-sm" data-test="delivery-accept-rework-submit" @click="submitRework">
          {{ reworkMode === 'rework_dev' ? '提交——重新开发' : '提交——重新处理' }}
        </button>
        <button class="btn btn-sm" @click="reworkOpen = false">取消</button>
      </div>
    </div>

    <!-- 粘性操作条（仅 pending；无静音按钮） -->
    <div v-if="pending" class="wb-sticky" data-test="delivery-accept-actions">
      <button
        class="btn btn-primary"
        data-test="delivery-accept-approve"
        title="验收通过：关闭步骤 8 单，项目收口（completed）并生成总结/档案/汇报"
        @click="submitConfirm"
      >✅ 验收通过</button>
      <button
        v-if="!reworkOpen"
        class="btn"
        data-test="delivery-accept-rework"
        title="打回：重新开发（回步骤 5）或重新处理（回步骤 6 重跑出包），不限次数"
        @click="openRework('rework_dev')"
      >↩️ 打回</button>
      <button
        class="btn btn-danger"
        data-test="delivery-accept-cancel"
        title="放弃本需求开发项目（→ archived）"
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
.wb-strong-gate {
  border-color: var(--info);
  background: color-mix(in srgb, var(--info) 8%, var(--surface));
}
.wb-warn {
  border-color: var(--warning);
  background: color-mix(in srgb, var(--warning) 10%, var(--surface));
  font-size: var(--text-sm);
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
