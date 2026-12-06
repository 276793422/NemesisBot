<script setup lang="ts">
import { computed, reactive } from 'vue'
import {
  useApprovals,
  type ApprovalRequest,
  type RemoteApprovalRequest,
} from '../composables/useApprovals'

/**
 * M7（devtool-upgrade 阶段 5）：安全审批卡（模态）。
 *
 * auditor "ask" 规则命中 → SSE `approval-requested` → 本组件弹出模态，
 * 展示操作/目标/风险/理由 + 倒计时；批准/拒绝/总是允许经 WSAPI
 * `approval.respond` 送回 WebApprovalManager（超时服务端自动拒绝）。
 * F3：「总是允许」按钮仅在 pattern 适用时显示（有 pattern 且层级安全门
 * 通过 = 非 CRITICAL，或 CRITICAL 但 exec 类——与后端 rule_permitted_for
 * 同语义；真值判定在后端，这里只是 UX 镜像），并回显将记住的 pattern。
 * F6：拒绝可携带备注（输入框 → respond note → auditor 拼进拒绝消息回灌
 * 给模型，帮它下一轮纠正）；裁决广播 `approval-resolved` 到达时 composable
 * 统一摘卡（竞速败方窗口无感关闭）。
 * 并行批审批聚合（BUG-A 第三层，2026-11-05）：带 batch_id 的卡按批聚成
 * 一张卡（N 项清单 + 全部拒绝/全部批准/全部总是允许，一次裁决整批——
 * WSAPI `approval.respond_batch`）；无 batch_id 的卡保持原单卡渲染不变。
 * 挂载于 AppLayout 根层 —— 任意页面都能响应，与 ToastContainer 同层。
 *
 * M5（2026-10-10 集群无人值守硬化）：远程审批分区——worker 节点的 ABAC
 * ask 经 master 注册表代理出现在同一模态（SSE `approval-remote-*` +
 * `approval.remote_list` 兜底）。裁决经 `approval.remote_respond` RPC 下发
 * worker 本地 pending；**无「总是允许」**（后端 always 钉死 false——规则
 * 记忆只允许 worker 本地 Dashboard 显式批准落盘）。卡片带「节点」徽标，
 * 复用本地卡样式。
 *
 * #40 任务粒度授权（2026-12-05）：本地卡多一枚「🧷 本任务内允许」——
 * 「总是允许」写全局规则（此后所有会话同类操作免问），本钮只把规则记在
 * **当前任务会话**内（后端 scope 从条目 session_key 派生，会话删除 /
 * 集群任务终态自动摘）。闸与「总是允许」同源（canAlways）再叠加「卡带
 * 会话键」——无会话键的卡后端会降级成全局规则，这里不显示本钮，防
 * 「以为只对本任务生效却写成全局」的误导。批卡同理（批内每项都可记
 * 且都带会话键才显示）。远程卡两钮皆无（M5 不变）。
 */

const { pendingApprovals, pendingRemoteApprovals, now, respondTo, respondBatch, respondRemoteTo } =
  useApprovals()

const visible = computed(
  () => pendingApprovals.length > 0 || pendingRemoteApprovals.length > 0,
)

/** 并行批审批聚合（BUG-A 第三层）：本地卡按批号分组（保序）。batch_id
 * 在场 = 批组（渲染一张批卡）；缺省 = 单卡组（key 含 request_id，组内恒
 * 一项）。分组是纯派生——任一卡被裁决/超时摘除后组自动收缩，全空组消亡。 */
interface ApprovalGroup {
  key: string
  batchId: string | null
  items: ApprovalRequest[]
}

const groups = computed<ApprovalGroup[]>(() => {
  const order: ApprovalGroup[] = []
  const byKey = new Map<string, ApprovalGroup>()
  for (const req of pendingApprovals) {
    const key = req.batch_id ? `batch:${req.batch_id}` : `solo:${req.request_id}`
    let g = byKey.get(key)
    if (!g) {
      g = { key, batchId: req.batch_id ?? null, items: [] }
      byKey.set(key, g)
      order.push(g)
    }
    g.items.push(req)
  }
  return order
})

/** F6: 每张卡的拒绝备注草稿（request_id → 输入内容；批准路径忽略）。
 * 本地/远程共用一张表（request_id 全局唯一）。 */
const noteDrafts = reactive<Record<string, string>>({})

function deny(req: ApprovalRequest) {
  const note = (noteDrafts[req.request_id] ?? '').trim()
  respondTo(req.request_id, false, false, note || undefined)
  delete noteDrafts[req.request_id]
}

// --- 并行批聚合卡（BUG-A 第三层）辅助 ------------------------------------

const RISK_ORDER = ['LOW', 'MEDIUM', 'HIGH', 'CRITICAL']

/** 批卡风险徽标 = 批内最高风险。 */
function maxRisk(items: ApprovalRequest[]): string {
  let best = 'LOW'
  for (const it of items) {
    const lvl = it.risk_level.toUpperCase()
    if (RISK_ORDER.indexOf(lvl) > RISK_ORDER.indexOf(best)) best = lvl
  }
  return best
}

/** 批卡倒计时 = 批内最早到期（先超时的项先自动拒绝，倒计时诚实反映）。 */
function batchExpires(items: ApprovalRequest[]): number {
  return Math.min(...items.map(i => i.expiresAt))
}

/** 「全部总是允许」UX 镜像：仅当批内每一项都可记规则时显示。 */
function batchCanAlways(items: ApprovalRequest[]): boolean {
  return items.every(canAlways)
}

/** #40「全部本任务内允许」UX 镜像：批内每一项都可记规则**且带会话键**
 * （作用域逐卡从自身 session_key 派生——任一项无会话键即整钮隐藏，
 * 防该项被后端降级成全局规则）。 */
function batchCanAllowInTask(items: ApprovalRequest[]): boolean {
  return items.every(canAllowInTask)
}

/** 回显将写入的 pattern 去重清单（同批不同 pattern 时逐项落规则）。 */
function batchPatterns(items: ApprovalRequest[]): string[] {
  return [...new Set(items.filter(canAlways).map(i => i.pattern as string))]
}

function denyBatch(g: ApprovalGroup) {
  if (!g.batchId) return
  const key = `batch:${g.batchId}`
  const note = (noteDrafts[key] ?? '').trim()
  respondBatch(g.batchId, false, false, note || undefined)
  delete noteDrafts[key]
}

function approveBatch(g: ApprovalGroup, always = false, taskScope = false) {
  if (!g.batchId) return
  respondBatch(g.batchId, true, always, undefined, taskScope)
}

/** M5：远程拒绝（备注随裁决 RPC 下发 worker）。 */
function denyRemote(req: RemoteApprovalRequest) {
  const note = (noteDrafts[req.request_id] ?? '').trim()
  respondRemoteTo(req.request_id, false, note || undefined)
  delete noteDrafts[req.request_id]
}

function remaining(expiresAt: number): number {
  return Math.max(0, Math.ceil((expiresAt - now.value) / 1000))
}

const RISK_LABELS: Record<string, string> = {
  LOW: '低风险',
  MEDIUM: '中风险',
  HIGH: '高风险',
  CRITICAL: '严重',
}

function riskLabel(level: string): string {
  return RISK_LABELS[level.toUpperCase()] ?? level
}

function riskBadgeClass(level: string): string {
  switch (level.toUpperCase()) {
    case 'CRITICAL':
    case 'HIGH':
      return 'badge badge-error'
    case 'MEDIUM':
      return 'badge badge-warning'
    default:
      return 'badge'
  }
}

/** 层级安全门 UX 镜像（后端 rule_permitted_for 同语义）：CRITICAL 只有
 * exec 类操作可记忆；pattern 空 = 后端派生不了规则，一律隐藏按钮。
 * credential_use（凭据闸直卡）不可记忆——后端 save_always_rule 同步跳过
 * （ABCD 批 D 死信收敛 2026-11-23）：合成 op 无消费者匹配，存了永不生效；
 * 凭据卡的免卡走 vault 页「凭据免打扰」开关或域绑定（config.vault_domain）。 */
function canAlways(req: ApprovalRequest): boolean {
  if (!req.pattern) return false
  if (req.operation.toLowerCase() === 'credential_use') return false
  if (req.risk_level.toUpperCase() !== 'CRITICAL') return true
  const op = req.operation.toLowerCase()
  return op === 'process_exec' || op === 'process_spawn'
}

/** #40「本任务内允许」UX 镜像：在「总是允许」闸之上再要求卡带会话键
 * ——任务内规则挂在会话键上，无会话键的卡后端会降级成全局规则（无会话
 * 可挂），这里不显示本钮，杜绝「以为只对本任务生效却写成全局」。 */
function canAllowInTask(req: ApprovalRequest): boolean {
  return canAlways(req) && !!req.session_key
}

/** #40：单卡「🧷 本任务内允许」= always + task_scope 双旗标（后端
 * task_scope 胜 → 规则 scope = 本卡会话键）。 */
function allowInTask(req: ApprovalRequest) {
  respondTo(req.request_id, true, true, undefined, true)
}

/** L07（2026-11-01）：预览按行拆分（CRLF 容错）——逐行渲染供行首染色。 */
function previewLines(text: string): string[] {
  return text.replace(/\r\n/g, '\n').split('\n')
}

/** L07：diff 行首染色（+增/-删/@@hunk/文件头）；text 形态不染色。
 * `+++`/`---` 文件头行以 +/- 开头但不是变更行，归 meta 灰。 */
function previewLineClass(line: string, format?: 'diff' | 'text'): string {
  if (format !== 'diff') return 'pv-plain'
  if (line.startsWith('+++') || line.startsWith('---')) return 'pv-meta'
  if (line.startsWith('+')) return 'pv-add'
  if (line.startsWith('-')) return 'pv-del'
  if (line.startsWith('@@')) return 'pv-hunk'
  return 'pv-plain'
}
</script>

<template>
  <div v-if="visible" class="modal-backdrop approval-backdrop">
    <div v-for="g in groups" :key="g.key" class="modal approval-modal">
      <!-- 并行批聚合卡（BUG-A 第三层，2026-11-05）：同批 N 项一张卡，
           一次裁决整批（respond_batch）；倒计时取批内最早到期，风险徽标
           取批内最高。单项也有批号时仍走批卡（同批只剩一项语义一致）。 -->
      <div v-if="g.batchId" class="approval-card batch" :class="maxRisk(g.items).toLowerCase()">
        <div class="approval-header">
          <h3 style="margin: 0;">
            🔐 安全审批
            <span class="approval-batch-count">并行批 · {{ g.items.length }} 项</span>
          </h3>
          <span :class="riskBadgeClass(maxRisk(g.items))">{{ riskLabel(maxRisk(g.items)) }}</span>
        </div>

        <div class="approval-body">
          <div v-for="req in g.items" :key="req.request_id" class="approval-batch-item">
            <div class="approval-batch-item-head">
              <code class="approval-value">{{ req.operation }}</code>
              <code class="approval-value approval-target">{{ req.target }}</code>
              <span :class="riskBadgeClass(req.risk_level)">{{ riskLabel(req.risk_level) }}</span>
            </div>
            <div v-if="req.reason" class="approval-batch-item-reason">{{ req.reason }}</div>
            <!-- L07 预览折叠：批内逐项预览（diff 染色同单卡），默认收起防
                 N 项 × 大 diff 撑爆卡片。快照非授权面——批准的仍是操作。 -->
            <details v-if="req.preview" class="approval-batch-item-preview">
              <summary>{{ req.preview_format === 'diff' ? '变更预览' : '操作预览' }}</summary>
              <div class="approval-preview-body">
                <div
                  v-for="(line, i) in previewLines(req.preview)"
                  :key="i"
                  :class="previewLineClass(line, req.preview_format)"
                >{{ line.length ? line : ' ' }}</div>
              </div>
            </details>
          </div>
          <!-- F3 镜像：批内全部可记规则才显示（后端逐项落规则，失败 warn
               不 fail——整批复决已送达优先）。 -->
          <div v-if="batchCanAlways(g.items)" class="approval-row approval-always-scope">
            <span class="approval-label">记住</span>
            <code class="approval-value approval-target">{{ batchPatterns(g.items).join('；') }}</code>
          </div>
          <!-- #40 作用域说明：两枚记忆钮并存时点明差别（窄作用域在前）。 -->
          <div v-if="batchCanAllowInTask(g.items)" class="approval-scope-hint">
            「总是允许」= 全局规则；「本任务内允许」= 仅当前任务会话，任务结束自动清除
          </div>
          <!-- F6：整批拒绝备注（可选）——随裁决送达，auditor 逐卡拼进拒绝消息。 -->
          <input
            v-model="noteDrafts[`batch:${g.batchId}`]"
            class="input approval-note-input"
            type="text"
            maxlength="500"
            placeholder="拒绝备注（可选，将告知模型原因）"
            @keydown.enter.prevent="denyBatch(g)"
          />
        </div>

        <div class="approval-footer">
          <span class="approval-countdown">
            ⏱ {{ remaining(batchExpires(g.items)) }}s 后自动拒绝
          </span>
          <div class="approval-actions">
            <button class="btn btn-danger" @click="denyBatch(g)">全部拒绝</button>
            <button
              v-if="batchCanAllowInTask(g.items)"
              class="btn approval-btn-task"
              data-test="approval-batch-allow-in-task"
              title="批准整批，各项规则只在当前任务会话内记住（任务结束或会话删除后自动清除）"
              @click="approveBatch(g, true, true)"
            >
              🧷 全部本任务内允许
            </button>
            <button
              v-if="batchCanAlways(g.items)"
              class="btn"
              title="批准整批，并记住各项 pattern（同类操作不再询问）"
              @click="approveBatch(g, true)"
            >
              全部总是允许
            </button>
            <button class="btn btn-success" @click="approveBatch(g)">全部批准</button>
          </div>
        </div>
      </div>

      <!-- 单卡（串行路径 / 无批号）：原单卡渲染不变 -->
      <template v-else>
        <div
          v-for="req in g.items"
          :key="req.request_id"
          class="approval-card"
          :class="req.risk_level.toLowerCase()"
        >
          <div class="approval-header">
            <h3 style="margin: 0;">🔐 安全审批</h3>
            <span :class="riskBadgeClass(req.risk_level)">{{ riskLabel(req.risk_level) }}</span>
          </div>

          <div class="approval-body">
            <div class="approval-row">
              <span class="approval-label">操作</span>
              <code class="approval-value">{{ req.operation }}</code>
            </div>
            <div class="approval-row">
              <span class="approval-label">目标</span>
              <code class="approval-value approval-target">{{ req.target }}</code>
            </div>
            <div v-if="req.reason" class="approval-row">
              <span class="approval-label">理由</span>
              <span class="approval-value">{{ req.reason }}</span>
            </div>
            <!-- BUG-20261031-254：授权卡自解释三字段（感知层 §5 合同项，后端
                 approval_card_fields 派生、SSE 与 approval.pending 两路载荷都
                 带）——此前 FE 全链丢弃。why 在 reason 非空时恒等于 reason，
                 只在与理由不同（reason 空 → 风险级回落文案）时显示，防重复；
                 impact/reject_note 非空即显示（对齐 IM 通道审批卡同源三行）。 -->
            <div v-if="req.why && req.why !== req.reason" class="approval-row">
              <span class="approval-label">为什么</span>
              <span class="approval-value">{{ req.why }}</span>
            </div>
            <div v-if="req.impact" class="approval-row">
              <span class="approval-label">影响</span>
              <span class="approval-value">{{ req.impact }}</span>
            </div>
            <div v-if="req.reject_note" class="approval-row approval-reject-note">
              <span class="approval-label">拒绝后果</span>
              <span class="approval-value">{{ req.reject_note }}</span>
            </div>
            <!-- F3：总是允许前的确认串回显——用户看到的就是将写入规则的 pattern。 -->
            <div v-if="canAlways(req)" class="approval-row approval-always-scope">
              <span class="approval-label">记住</span>
              <code class="approval-value approval-target">{{ req.pattern }}</code>
            </div>
            <!-- #40 作用域说明：两枚记忆钮并存时点明差别。 -->
            <div v-if="canAllowInTask(req)" class="approval-scope-hint">
              「总是允许」= 全局规则；「本任务内允许」= 仅当前任务会话，任务结束自动清除
            </div>
            <!-- L07（2026-11-01）：操作预览快照（unified diff 染色 / 命令现场）。
                 快照非授权面——批准的仍是操作本身；后端保证截断（64KB）。 -->
            <div v-if="req.preview" class="approval-preview">
              <div class="approval-preview-title">
                {{ req.preview_format === 'diff' ? '变更预览（即将写入的内容）' : '操作预览' }}
              </div>
              <div class="approval-preview-body">
                <div
                  v-for="(line, i) in previewLines(req.preview)"
                  :key="i"
                  :class="previewLineClass(line, req.preview_format)"
                >{{ line.length ? line : ' ' }}</div>
              </div>
            </div>
            <!-- F6：拒绝备注（可选）——回灌给模型帮它下一轮纠正。 -->
            <input
              v-model="noteDrafts[req.request_id]"
              class="input approval-note-input"
              type="text"
              maxlength="500"
              placeholder="拒绝备注（可选，将告知模型原因）"
              @keydown.enter.prevent="deny(req)"
            />
          </div>

          <div class="approval-footer">
            <span class="approval-countdown">⏱ {{ remaining(req.expiresAt) }}s 后自动拒绝</span>
            <div class="approval-actions">
              <button class="btn btn-danger" @click="deny(req)">拒绝</button>
              <button
                v-if="canAllowInTask(req)"
                class="btn approval-btn-task"
                data-test="approval-allow-in-task"
                title="批准本次，并只在当前任务会话内记住该规则（任务结束或会话删除后自动清除）"
                @click="allowInTask(req)"
              >
                🧷 本任务内允许
              </button>
              <button
                v-if="canAlways(req)"
                class="btn"
                title="批准本次，并记住该 pattern（同类操作不再询问）"
                @click="respondTo(req.request_id, true, true)"
              >
                总是允许
              </button>
              <button class="btn btn-success" @click="respondTo(req.request_id, true)">批准</button>
            </div>
          </div>
        </div>
      </template>
    </div>

    <!-- M5：远程审批分区（worker ask 经 master 代理）——无「总是允许」，
         拒绝备注随裁决下发；「节点」徽标区分来源。 -->
    <div
      v-for="req in pendingRemoteApprovals"
      :key="req.request_id"
      class="modal approval-modal"
    >
      <div class="approval-card remote" :class="req.risk_level.toLowerCase()">
        <div class="approval-header">
          <h3 style="margin: 0;">
            🌐 远程审批
            <span class="approval-remote-node" :title="`ask 发起节点：${req.worker}`">
              节点：{{ req.worker }}
            </span>
          </h3>
          <span :class="riskBadgeClass(req.risk_level)">{{ riskLabel(req.risk_level) }}</span>
        </div>

        <div class="approval-body">
          <div class="approval-row">
            <span class="approval-label">操作</span>
            <code class="approval-value">{{ req.operation }}</code>
          </div>
          <div class="approval-row">
            <span class="approval-label">目标</span>
            <code class="approval-value approval-target">{{ req.target }}</code>
          </div>
          <div v-if="req.reason" class="approval-row">
            <span class="approval-label">理由</span>
            <span class="approval-value">{{ req.reason }}</span>
          </div>
          <div class="approval-row">
            <span class="approval-label">编号</span>
            <code class="approval-value">{{ req.short_id }}</code>
            <span v-if="req.issue_number" class="approval-remote-issue">
              （看板 #{{ req.issue_number }}）
            </span>
          </div>
          <input
            v-model="noteDrafts[req.request_id]"
            class="input approval-note-input"
            type="text"
            maxlength="500"
            placeholder="拒绝备注（可选，将告知该节点模型原因）"
            @keydown.enter.prevent="denyRemote(req)"
          />
        </div>

        <div class="approval-footer">
          <span class="approval-countdown">⏱ {{ remaining(req.expiresAt) }}s 后自动拒绝</span>
          <div class="approval-actions">
            <button class="btn btn-danger" @click="denyRemote(req)">拒绝</button>
            <button
              class="btn btn-success"
              title="批准并经 RPC 下发该节点（远程批复不记忆规则）"
              @click="respondRemoteTo(req.request_id, true)"
            >
              批准
            </button>
          </div>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
/* 模态壳复用全局 .modal-backdrop / .modal；这里只补审批卡专属的
   布局细节（全局 .approval-card 家族在 components.css 已有基线）。 */
.approval-backdrop {
  display: flex;
  align-items: center;
  justify-content: center;
}

.approval-modal {
  width: min(520px, calc(100vw - 32px));
  padding: 0;
  background: transparent;
  border: none;
  box-shadow: none;
}

.approval-card {
  margin-bottom: 0;
}

.approval-body {
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
  margin-bottom: var(--space-3);
}

.approval-row {
  display: flex;
  gap: var(--space-2);
  align-items: baseline;
}

/* 标签列按最长标签「拒绝后果」定宽（4em）：此前 width:3em 装不下四字
   标签，尾字折行成孤字（真链路截图自检抓出）；min-width 保各行值列对齐。 */
.approval-label {
  flex-shrink: 0;
  min-width: 4em;
  font-size: var(--text-xs);
  color: var(--text-muted);
}

.approval-value {
  font-size: var(--text-sm);
  word-break: break-all;
}

.approval-target {
  font-family: var(--font-mono);
}

.approval-always-scope {
  padding-top: var(--space-1);
  border-top: 1px dashed var(--border);
}

/* BUG-20261031-254：拒绝后果说明（固定口径文案）——弱化降调，不与
   操作/目标等事实字段抢视觉权重。 */
.approval-reject-note .approval-value {
  font-size: var(--text-xs);
  color: var(--text-muted);
}

.approval-note-input {
  width: 100%;
  margin-top: var(--space-1);
  font-size: var(--text-sm);
}

/* L07（2026-11-01）：操作预览区——等宽 + diff 行首染色；超长内部滚动
   （后端 64KB 截断兜底，这里限高保证卡片不被撑爆）。 */
.approval-preview {
  margin-top: var(--space-1);
  border: 1px solid var(--border);
  border-radius: 6px;
  overflow: hidden;
}

.approval-preview-title {
  padding: 4px 8px;
  font-size: var(--text-xs);
  color: var(--text-muted);
  background: var(--bg-secondary);
  border-bottom: 1px solid var(--border);
}

.approval-preview-body {
  max-height: 240px;
  overflow: auto;
  font-family: var(--font-mono);
  font-size: var(--text-xs);
  line-height: 1.5;
}

.approval-preview-body div {
  padding: 0 8px;
  white-space: pre-wrap;
  word-break: break-all;
}

.pv-add {
  color: var(--success);
  background: var(--success-bg);
}

.pv-del {
  color: var(--error);
  background: var(--error-bg);
}

.pv-hunk,
.pv-meta {
  color: var(--text-muted);
  font-weight: 600;
}

.pv-plain {
  color: var(--text-secondary);
}

.approval-footer {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-2);
  /* #40：四枚裁决钮 + 倒计时在 520px 卡内放不进一行——允许换行（倒计时
     独占首行、按钮区右对齐整体下沉；窄视口下按钮区自身再换行）。 */
  flex-wrap: wrap;
}

.approval-actions {
  flex-wrap: wrap;
  justify-content: flex-end;
  margin-left: auto;
}

.approval-countdown {
  font-size: var(--text-xs);
  color: var(--text-muted);
}

/* #40「本任务内允许」：虚线描边 + info 色 = 「限定范围 / 临时」的视觉
   语言，与实线的全局「总是允许」和 success「批准」区分。 */
.approval-btn-task {
  color: var(--info);
  background: var(--info-bg);
  border-style: dashed;
  border-color: var(--info);
}

.approval-scope-hint {
  font-size: var(--text-xs);
  color: var(--text-muted);
}

/* M5：远程审批卡——节点徽标（区分 ask 来源）+ 关联看板单号。 */
.approval-remote-node {
  margin-left: var(--space-2);
  padding: 2px 8px;
  font-size: var(--text-xs);
  font-weight: 600;
  color: var(--text-secondary);
  vertical-align: middle;
  background: var(--bg-secondary);
  border: 1px solid var(--border);
  border-radius: 999px;
}

.approval-remote-issue {
  font-size: var(--text-xs);
  color: var(--text-muted);
}

/* 并行批聚合卡（BUG-A 第三层）：批数徽标 + 逐项清单 + 折叠预览。 */
.approval-batch-count {
  margin-left: var(--space-2);
  padding: 2px 8px;
  font-size: var(--text-xs);
  font-weight: 600;
  color: var(--text-secondary);
  vertical-align: middle;
  background: var(--bg-secondary);
  border: 1px solid var(--border);
  border-radius: 999px;
}

.approval-batch-item {
  display: flex;
  flex-direction: column;
  gap: var(--space-1);
  padding: var(--space-2);
  border: 1px solid var(--border);
  border-radius: 6px;
}

.approval-batch-item-head {
  display: flex;
  gap: var(--space-2);
  align-items: center;
}

.approval-batch-item-head .approval-value {
  font-size: var(--text-xs);
}

.approval-batch-item-head span {
  margin-left: auto;
  flex-shrink: 0;
}

.approval-batch-item-reason {
  font-size: var(--text-xs);
  color: var(--text-muted);
  word-break: break-all;
}

.approval-batch-item-preview summary {
  font-size: var(--text-xs);
  color: var(--text-muted);
  cursor: pointer;
}

.approval-batch-item-preview .approval-preview-body {
  margin-top: var(--space-1);
}
</style>
