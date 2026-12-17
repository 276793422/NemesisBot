<script setup lang="ts">
// BUG-20261218-006：读失败错误行 + 重试（错误行常驻到重试成功为止，期间编辑面不重开）。
defineProps<{
  /** 非空 = 渲染错误行（读取失败的归一文案） */
  error: string
  /** 错误行前缀（读取面名称 + WSAPI 命令，如「安全配置读取失败（security.config.get）」） */
  label: string
  /** data-test 锚点；重试按钮 = `${testId}-retry` */
  testId: string
}>()

defineEmits<{ (e: 'retry'): void }>()
</script>

<template>
  <div v-if="error" class="load-notice" :data-test="testId" role="alert">
    <span class="load-notice-text">{{ label }} — {{ error }}</span>
    <button class="btn btn-sm load-notice-retry" :data-test="`${testId}-retry`" @click="$emit('retry')">重试</button>
  </div>
</template>

<style scoped>
.load-notice {
  color: var(--warning, #e5a00d);
  font-size: var(--text-sm, 13px);
  line-height: 1.55;
  display: flex;
  align-items: center;
  gap: var(--space-2);
  flex-wrap: wrap;
}
.load-notice-text {
  flex: 1;
  min-width: 200px;
  word-break: break-word;
}
</style>
