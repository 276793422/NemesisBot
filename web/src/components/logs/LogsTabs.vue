<script setup lang="ts">
defineProps<{
  modelValue: string
  counts: Record<string, number>
}>()

const emit = defineEmits<{
  (e: 'update:modelValue', tab: string): void
}>()

// feature 门控（customize 前端同步裁剪惯例，与 router/index.ts / Sidebar 同源：
// VITE_FEATURE_<KEY> === 'false' = 后端裁掉，tab 一并隐藏；缺省 = 开）。
// BUG-20261202-007：此前 search/audit/chain/ledger 四 tab 无门控——minimal-iot
// 等裁剪构建（history-search/security/connectors=false）下 WSAPI 命令未编译，
// 点进即报「命令不存在」。
const env = import.meta.env
const tabs = [
  { id: 'events',   label: '实时事件流', icon: '📡' },
  { id: 'sessions', label: '会话浏览器', icon: '💬' },
  // 会话回收站（2026-10-30）：sessions.delete 默认落站，90 天 TTL，可恢复。
  // 后端 chat_trash 恒编译（不挂 history-search 门），tab 恒在。
  { id: 'trash',    label: '回收站',    icon: '🗑️' },
  ...(env.VITE_FEATURE_HISTORY_SEARCH !== 'false'
    ? [{ id: 'search',   label: '会话检索', icon: '🔍' }]
    : []),
  ...(env.VITE_FEATURE_SECURITY !== 'false'
    ? [
        { id: 'audit',  label: '安全审计', icon: '🔒' },
        { id: 'chain',  label: '审计链',   icon: '🔗' },
      ]
    : []),
  // 行动账本（2026-10-14 AI 原生行动代理）：connectors.receipts 只读视图。
  ...(env.VITE_FEATURE_CONNECTORS !== 'false'
    ? [{ id: 'ledger',   label: '行动账本', icon: '📒' }]
    : []),
]
</script>

<template>
  <div class="tabs">
    <button
      v-for="tab in tabs"
      :key="tab.id"
      class="tab"
      :class="{ active: modelValue === tab.id }"
      @click="emit('update:modelValue', tab.id)"
    >
      <span class="tab-icon">{{ tab.icon }}</span>
      <span class="tab-label">{{ tab.label }}</span>
      <span v-if="counts[tab.id]" class="tab-count">{{ counts[tab.id] }}</span>
    </button>
  </div>
</template>

<style scoped>
/* 走全局 .tabs / .tab 的下划线风格；padding 由父容器 .page-body 提供 */

.tab-icon {
  margin-right: var(--space-1);
  opacity: 0.55;
  font-size: var(--text-sm);
  transition: opacity var(--duration-fast);
}

.tab:hover .tab-icon {
  opacity: 0.85;
}

.tab.active .tab-icon {
  opacity: 1;
}

.tab-count {
  margin-left: var(--space-2);
  font-size: var(--text-xs);
  color: var(--text-muted);
  font-weight: 400;
  font-variant-numeric: tabular-nums;
}

.tab.active .tab-count {
  color: var(--accent);
  font-weight: 500;
}
</style>
