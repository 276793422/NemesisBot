/**
 * WS API response handler — shared between useWebSocket and useWSAPI.
 *
 * Placed in a separate file to avoid circular dependencies:
 *   useWebSocket.ts → wsResponseHandler.ts ← useWSAPI.ts
 */

const pendingRequests = new Map<string, {
  resolve: (data: any) => void
  reject: (error: string) => void
  timer: ReturnType<typeof setTimeout> | null
  /** BUG-20261201-156：true = 请求消息在断线窗口被 sendRaw 排队（尚未
   *  发出）——自动重连 onopen flushQueue 送达后仍可正常 resolve，断线
   *  清账时必须幸免（BUG-20261121-006 保留的 flush 语义）。 */
  queued?: boolean
}>()

export const REQUEST_TIMEOUT = 30000

/**
 * Register a pending request. Called by useWSAPI.request().
 * `queued`：sendRaw 未即时发出（断线入队）时为 true。
 */
export function registerPendingRequest(
  reqId: string,
  resolve: (data: any) => void,
  reject: (error: string) => void,
  timer: ReturnType<typeof setTimeout> | null,
  queued = false,
) {
  pendingRequests.set(reqId, { resolve, reject, timer, queued })
}

/**
 * Remove a pending request (e.g., on timeout). Called by useWSAPI.request().
 */
export function removePendingRequest(reqId: string) {
  pendingRequests.delete(reqId)
}

/**
 * BUG-20261201-156：断线清账——已发出消息的响应随死连接永久丢失，手动
 * disconnect() 更连同排队消息一并作废（BUG-20261121-006 清队列的入站
 * 对称面）。挂着的 pending 必须 reject，否则 timeoutMs=0 的请求（安装类
 * 长任务）Promise 永不 settle，组件 loading 态永久挂起（恢复=刷新页面）。
 *
 * `sentOnly`（自动断线路径）：仅失败已发出的——排队的消息会在重连
 * flush 后正常送达并 resolve，不得误杀。
 */
export function failAllPendingRequests(reason: string, opts?: { sentOnly?: boolean }) {
  for (const [reqId, pending] of pendingRequests) {
    if (opts?.sentOnly && pending.queued) continue
    if (pending.timer) clearTimeout(pending.timer)
    pendingRequests.delete(reqId)
    pending.reject(reason)
  }
}

/**
 * Called by useWebSocket's onmessage when a message arrives.
 * If it's a response matching a pending request, resolves/rejects the Promise.
 * Returns true if the message was consumed (should not be dispatched further).
 */
export function handleWSResponse(data: any): boolean {
  if (data.type !== 'response' || !data.reqId) return false

  const pending = pendingRequests.get(data.reqId)
  if (!pending) return false

  if (pending.timer) clearTimeout(pending.timer)
  pendingRequests.delete(data.reqId)

  if (data.error) {
    pending.reject(data.error)
  } else {
    pending.resolve(data.data)
  }
  return true
}
