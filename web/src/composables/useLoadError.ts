import { ref, computed } from 'vue'

// BUG-20261218-006：读失败 = 显式错误态（rejection 原因归一成可展示字符串）。
export function errMsg(reason: unknown): string {
  if (reason == null || reason === '') return '未知错误'
  if (typeof reason === 'string') return reason
  if (reason instanceof Error) return reason.message
  const e = reason as { message?: unknown }
  if (typeof e.message === 'string' && e.message) return e.message
  try {
    return JSON.stringify(reason)
  } catch {
    return String(reason)
  }
}

// BUG-20261218-006：读不到现状就不许改——run() 失败落 errMsg 返回 undefined、成功才清错（重试在飞期间保持错误态）。
export function useLoadError() {
  const error = ref('')
  const failed = computed(() => error.value !== '')
  async function run<T>(fn: () => Promise<T>): Promise<T | undefined> {
    try {
      const result = await fn()
      error.value = ''
      return result
    } catch (e) {
      error.value = errMsg(e)
      return undefined
    }
  }
  function clear() {
    error.value = ''
  }
  return { error, failed, run, clear }
}
