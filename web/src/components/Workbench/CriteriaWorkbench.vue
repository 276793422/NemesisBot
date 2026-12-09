<script setup lang="ts">
// 标准确认工作台（标准有效性闸批 3）：宿主环境不可达验收标准 + AI 超范围
// 扩展的人工裁决卡。载荷形态（后端 criteria payload）：
// {origin:"prd_review"|"plan_confirm", gaps:string[],
//  expansions?:{feature,reason}[], intercepted?:"auto_accept"|"suggest_manual",
//  plan_id?}。
// 情况 1（gaps 非空）：用户原话明确要求但本机做不到的标准——确认 = 接受
// 缺口继续（带缺口注记收货）；返工 = 让 worker 改写标准。
// 情况 2（expansions 非空）：AI 超出用户原话范围的扩展——确认 = 接受扩展
// 按计划干；砍掉扩展 = 只按用户原话范围重新拆解（超时默认动作同此）。
import { computed, ref } from 'vue'
import { parsePayload } from './registry'

const props = defineProps<{
  /** workbench.get 返回（touchpoint + issue + default_action…）。 */
  data: any
  /** 触点是否 pending（false = 超时已默认收口，操作条隐藏）。 */
  pending: boolean
  /** 散单（无项目归属）不能静音——后端诚实报错，前端先一步禁用。 */
  canMute: boolean
}>()
const emit = defineEmits<{ respond: [req: { action: string; payload?: any; label?: string }] }>()

const payload = computed(() => parsePayload(props.data?.touchpoint?.payload))
const origin = computed(() => String(payload.value.origin || ''))
const isPrdReview = computed(() => origin.value === 'prd_review')
const isPlanConfirm = computed(() => origin.value === 'plan_confirm')
const gaps = computed(() => (Array.isArray(payload.value.gaps) ? payload.value.gaps : []))
const expansions = computed(() =>
  Array.isArray(payload.value.expansions) ? payload.value.expansions : [],
)
const intercepted = computed(() => String(payload.value.intercepted || ''))
const interceptedLabel = computed(() =>
  intercepted.value === 'auto_accept'
    ? '机器原将自动收货（auto_accept）'
    : intercepted.value === 'suggest_manual'
      ? '机器原将转人工（suggest_manual）'
      : '',
)

// 超时默认动作提示（镜像后端 payload 派生：扩展非空 = 砍掉扩展，否则接受缺口）。
const defaultActionLabel = computed(() =>
  expansions.value.length > 0 ? '超时将砍掉扩展、只按用户原话范围重新拆解' : '超时将接受缺口继续',
)

// 返工面板（粘性条上方展开）
const vetoOpen = ref(false)
const vetoReason = ref('')
const vetoErr = ref('')

function openVeto() {
  vetoOpen.value = true
  vetoErr.value = ''
}
function submitVeto() {
  const reason = vetoReason.value.trim()
  if (!reason) {
    vetoErr.value = '返工必须给出原因（写明哪条标准不对、期望改成什么）'
    return
  }
  vetoErr.value = ''
  emit('respond', { action: 'rework_local', payload: { reason }, label: '标准返工' })
  vetoOpen.value = false
  vetoReason.value = ''
}
</script>

<template>
  <div>
    <!-- 缺口清单（情况 1：用户原话要求但宿主做不到） -->
    <div v-if="gaps.length > 0" class="wb-card wb-gaps" data-test="criteria-gaps">
      <h3>⚠️ 宿主环境不可达标准 <span class="muted">{{ gaps.length }}</span></h3>
      <p class="wb-hint">以下标准来自用户原话，但本机环境做不到。确认 = 接受缺口继续；如需改写请走返工。</p>
      <ul class="wb-list">
        <li v-for="(g, i) in gaps" :key="i" data-test="criteria-gap-item">{{ g }}</li>
      </ul>
    </div>

    <!-- 扩展清单（情况 2：AI 超范围扩展） -->
    <div v-if="expansions.length > 0" class="wb-card" data-test="criteria-expansions">
      <h3>🧩 超出原话范围的扩展 <span class="muted">{{ expansions.length }}</span></h3>
      <p class="wb-hint">以下是拆解时 AI 自行补充的方向（用户原话未提及）。确认则按扩展干；砍掉则只按原话范围重新拆解。</p>
      <ul class="wb-list">
        <li v-for="(e, i) in expansions" :key="i" data-test="criteria-expansion-item">
          <strong>{{ e.feature }}</strong>
          <span v-if="e.reason" class="muted">——{{ e.reason }}</span>
        </li>
      </ul>
    </div>

    <!-- 空载荷兜底（两面都空 = 信息卡无裁决点，仍可取消/返工） -->
    <div v-if="gaps.length === 0 && expansions.length === 0" class="wb-card">
      <p class="muted">无缺口、无扩展记录（载荷为空）。</p>
    </div>

    <!-- 拦截面提示（仅 PRD 评审流） -->
    <div v-if="isPrdReview && interceptedLabel" class="wb-card">
      <p class="wb-intercepted" data-test="criteria-intercepted">🔖 本卡拦截了：{{ interceptedLabel }}</p>
    </div>

    <!-- 返工面板（粘性条上方展开，不遮正文） -->
    <div v-if="pending && vetoOpen" class="wb-veto-panel" data-test="criteria-veto-panel">
      <h4>↩️ 标准返工</h4>
      <div class="form-group">
        <label class="form-label">返工原因（必填；写明哪条标准不对、期望改成什么）</label>
        <textarea
          v-model="vetoReason"
          class="form-textarea"
          rows="3"
          placeholder="例：AC-21 防火墙断网重跑本机做不到——改为用模拟层验证离线提示"
          data-test="criteria-veto-reason"
        ></textarea>
        <p v-if="vetoErr" class="wb-veto-err">{{ vetoErr }}</p>
      </div>
      <div class="wb-veto-actions">
        <button class="btn btn-primary btn-sm" data-test="criteria-veto-submit" @click="submitVeto">提交返工</button>
        <button class="btn btn-sm" @click="vetoOpen = false">放弃</button>
        <span class="muted">返工后本卡结案，标准按原因改写后重新走流程（本卡不重挂）</span>
      </div>
    </div>

    <!-- 粘性操作条（仅 pending） -->
    <div v-if="pending" class="wb-sticky" data-test="criteria-actions">
      <button
        class="btn btn-primary"
        data-test="criteria-confirm"
        title="接受缺口/扩展继续（触点结案 confirmed）"
        @click="emit('respond', { action: 'confirm', label: '确认标准' })"
      >✅ 确认，按此继续</button>
      <button
        v-if="expansions.length > 0 && !vetoOpen"
        class="btn"
        data-test="criteria-cut"
        title="砍掉 AI 扩展，只按用户原话范围重新拆解"
        @click="emit('respond', { action: 'cut_expansions', label: '砍掉扩展' })"
      >✂️ 砍掉扩展</button>
      <button v-if="!vetoOpen" class="btn" data-test="criteria-veto" @click="openVeto">↩️ 返工</button>
      <button
        class="btn"
        data-test="criteria-mute"
        :disabled="!canMute"
        :title="canMute ? '本项目后续触点不再询问，倒计时到点按默认动作继续' : '散单（无项目归属）不支持静音'"
        @click="emit('respond', { action: 'mute', label: '别再问我' })"
      >🔇 别再问我</button>
      <button
        class="btn btn-danger"
        data-test="criteria-cancel"
        title="取消该触点（可注明原因；单据本身不受影响）"
        @click="emit('respond', { action: 'cancel', payload: { reason: '人工在工作台取消' }, label: '取消触点' })"
      >✕ 取消</button>
      <span class="wb-default-hint muted" data-test="criteria-default-hint">{{ defaultActionLabel }}</span>
    </div>
  </div>
</template>

<style scoped>
.muted {
  color: var(--text-muted);
  font-size: var(--text-xs);
  font-weight: 400;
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
.wb-gaps {
  border-color: var(--warning);
}
.wb-hint {
  margin: 0 0 var(--space-2);
  font-size: var(--text-xs);
  color: var(--text-muted);
  line-height: 1.6;
}
.wb-list {
  margin: 0;
  padding-left: var(--space-4);
  font-size: var(--text-sm);
  line-height: 1.7;
}
.wb-intercepted {
  margin: 0;
  font-size: var(--text-xs);
  color: var(--text-muted);
}
.wb-veto-panel {
  background: color-mix(in srgb, var(--warning) 8%, var(--surface));
  border: 1px solid var(--warning);
  border-radius: var(--radius-md);
  padding: var(--space-3) var(--space-4);
  margin-bottom: var(--space-3);
}
.wb-veto-panel h4 {
  margin: 0 0 var(--space-2);
}
.wb-veto-err {
  color: var(--error, var(--warning));
  font-size: var(--text-xs);
  margin: var(--space-1) 0 0;
}
.wb-veto-actions {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  flex-wrap: wrap;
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
  box-shadow: 0 -2px 8px rgba(0, 0, 0, 0.08);
  flex-wrap: wrap;
}
.wb-default-hint {
  margin-left: auto;
}
</style>
