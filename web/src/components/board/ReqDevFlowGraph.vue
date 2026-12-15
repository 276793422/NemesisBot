<script setup lang="ts">
import { computed } from 'vue'
import { reqDevStepRows, reqDevSegments, type ReqDevStepMeta } from './boardMeta'

// 需求开发（requirement-dev）八步完整依赖图（2026-12-14 批 3 用户拍板）：
// 紧凑步骤条是「扁平一行分段」，容易让人误读成并行——本组件给层级依赖
// 呈现：竖排串联 + 每步依赖来源 + 循环回流注记（步骤 2 机器初评循环、
// 步骤 5 修复单循环、步骤 6/7 失败回流 5）。整条链无并行：段内串行、段间
// 串行。步骤状态投影与紧凑条同源（boardMeta.reqDevStepRows）。

const props = defineProps<{
  /** 项目编排子阶段（ProjectPhase 字符串，空串=未进入八步流程）。 */
  phase: string
  /** 项目状态（ProjectStatus 字符串）。 */
  status: string
  /** 该项目修复单循环轮次（origin_type=req_fix 计数，与后端同口径）。 */
  fixRounds: number
}>()

type FlowRow = ReqDevStepMeta & { state: 'passed' | 'current' | 'pending' | 'skipped' }

const segments = computed(() => reqDevSegments(reqDevStepRows(props.phase, props.status)))

function glyph(s: FlowRow): string {
  if (s.state === 'passed') return '✓'
  if (s.state === 'current') return '▶'
  if (s.state === 'skipped') return '⤼'
  return '○'
}

/** 每步依赖来源描述（流程事实；编号固定 1..=8）。 */
function depText(no: number): string {
  switch (no) {
    case 1:
      return '入口：项目创建后自动进入'
    case 2:
      return '依赖 步骤1；方案初评未过自动重做（预算内），通过后才挂人工确认卡'
    case 3:
      return '依赖 步骤2（方案人工确认后）'
    case 4:
      return '依赖 步骤3'
    case 5:
      return '依赖 步骤4；验证/集成失败或人工打回时派修复单回到此步'
    case 6:
      return '依赖 步骤5；失败派修复单回流 步骤5'
    case 7:
      return '依赖 步骤6；失败派修复单回流 步骤5'
    case 8:
      return '依赖 步骤7；人工验收通过才收口'
    default:
      return ''
  }
}

/** 循环注记（仅循环环节显示；N>0 时带实测轮次）。 */
function loopNote(s: FlowRow): string {
  if (s.no === 2) return '⟳ 机器初评循环：初评未过自动重做，人工驳回清零重计'
  if (s.no === 5)
    return props.fixRounds > 0
      ? `⟳ 修复循环：当前已循环 ${props.fixRounds} 轮（修复单计数）`
      : '⟳ 修复循环：失败/打回时回到此步重做'
  return ''
}

const stateLabel: Record<FlowRow['state'], string> = {
  passed: '已完成',
  current: '进行中',
  pending: '未开始',
  skipped: '人工收口跳过',
}
</script>

<template>
  <div class="flow-graph" data-test="reqdev-flow-graph">
    <div v-for="seg in segments" :key="seg.label" class="fg-seg">
      <div class="fg-seg-label">{{ seg.label }}</div>
      <div
        v-for="s in seg.steps"
        :key="s.no"
        class="fg-node"
        :class="'fg-' + s.state"
        :data-test="'reqdev-flow-step-' + s.no"
      >
        <span class="fg-dot" aria-hidden="true">{{ glyph(s) }}</span>
        <div class="fg-body">
          <div class="fg-head">
            <strong>{{ s.no }}. {{ s.name }}</strong>
            <span v-if="s.instant" class="fg-tag">瞬时</span>
            <span v-if="s.manualGate" class="fg-tag fg-gate">🔒 人工闸</span>
            <span v-if="s.loop" class="fg-tag fg-loop">⟳ 循环</span>
            <span v-if="s.state !== 'pending'" class="fg-state">{{ stateLabel[s.state] }}</span>
          </div>
          <div class="fg-dep">{{ depText(s.no) }}</div>
          <div v-if="loopNote(s)" class="fg-loopnote" data-test="reqdev-flow-loopnote">{{ loopNote(s) }}</div>
        </div>
      </div>
    </div>
    <div class="fg-footer">
      整条链无并行：段内串行、段间串行；虚线以下不回流——每步完成即向前推进。
    </div>
  </div>
</template>

<style scoped>
.flow-graph {
  font-size: var(--text-sm);
}
.fg-seg {
  position: relative;
  padding-left: var(--space-2);
  margin-bottom: var(--space-3);
}
.fg-seg-label {
  font-weight: 600;
  color: var(--text-secondary, var(--text-muted));
  margin-bottom: var(--space-1);
  font-size: var(--text-xs);
}
.fg-node {
  position: relative;
  display: flex;
  gap: var(--space-2);
  padding: var(--space-1) 0;
}
/* 竖线连接（串联依赖可视化）：节点圆点左侧一条贯通竖线。 */
.fg-node::before {
  content: '';
  position: absolute;
  left: 11px;
  top: 0;
  bottom: 0;
  width: 2px;
  background: var(--border);
}
.fg-seg .fg-node:first-of-type::before {
  top: 50%;
}
.fg-seg .fg-node:last-of-type::before {
  bottom: 50%;
}
.fg-dot {
  position: relative;
  z-index: 1;
  flex: none;
  width: 24px;
  height: 24px;
  border-radius: 50%;
  border: 1px solid var(--border);
  background: var(--bg-secondary, transparent);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  font-size: var(--text-xs);
  color: var(--text-muted);
}
.fg-passed .fg-dot {
  color: var(--success);
  border-color: var(--success);
}
.fg-current .fg-dot {
  color: var(--info);
  border-color: var(--info);
  background: var(--info-bg, rgba(59, 130, 246, 0.12));
}
.fg-skipped .fg-dot {
  color: var(--text-muted);
  border-style: dashed;
  opacity: 0.75;
}
.fg-body {
  min-width: 0;
}
.fg-head {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  flex-wrap: wrap;
}
.fg-current .fg-head strong {
  color: var(--info);
}
.fg-passed .fg-head strong {
  color: var(--success);
}
.fg-tag {
  border: 1px solid var(--border);
  border-radius: 999px;
  padding: 0 var(--space-1);
  font-size: var(--text-xs);
  color: var(--text-muted);
  white-space: nowrap;
}
.fg-tag.fg-gate {
  color: var(--warning);
  border-color: var(--warning);
}
.fg-tag.fg-loop {
  color: var(--info);
  border-color: var(--info);
}
.fg-state {
  font-size: var(--text-xs);
  color: var(--text-muted);
}
.fg-dep {
  color: var(--text-muted);
  font-size: var(--text-xs);
  margin-top: 2px;
}
.fg-loopnote {
  color: var(--info);
  font-size: var(--text-xs);
  margin-top: 2px;
}
.fg-footer {
  margin-top: var(--space-2);
  color: var(--text-muted);
  font-size: var(--text-xs);
}
</style>
