import { registerPendingRequest, removePendingRequest, REQUEST_TIMEOUT } from './wsResponseHandler'
import { uuidv4 } from '../lib/uuid'

/**
 * Promise-based WS API composable.
 *
 * Sends `type: "request"` messages and resolves/rejects Promises when the
 * matching `type: "response"` arrives (correlated by `reqId`).
 */

// Lazy reference to sendRaw — set by useWebSocket during initialization
// to avoid circular dependency.
// BUG-20261201-156：返回 boolean——true = 已即时发出（OPEN socket），
// false = 断线窗口已入队（重连 flush 后送达）。pending 据此打 queued 标记，
// 断线清账时幸免（自动路径）。
let _sendRaw: ((msg: object) => boolean) | null = null

/**
 * Called by useWebSocket to provide the sendRaw function.
 * Breaks the circular dependency: useWSAPI doesn't import useWebSocket.
 */
export function initWSAPI(sendRaw: (msg: object) => boolean) {
  _sendRaw = sendRaw
}

export function useWSAPI() {
  /**
   * Send a WS API request and return a Promise that resolves with the
   * response data or rejects with an error string.
   * @param timeoutMs Timeout in ms. 0 = no timeout. Undefined = default (30s).
   */
  function request(module: string, cmd: string, data?: any, timeoutMs?: number): Promise<any> {
    return new Promise((resolve, reject) => {
      if (!_sendRaw) {
        reject('WS not initialized')
        return
      }

      // uuidv4：crypto.randomUUID 在 http://IP 非安全上下文不存在（兜底见 lib/uuid）。
      const reqId = uuidv4()
      const effectiveTimeout = timeoutMs !== undefined ? timeoutMs : REQUEST_TIMEOUT
      const timer = effectiveTimeout > 0
        ? setTimeout(() => {
            removePendingRequest(reqId)
            reject(`timeout: ${module}.${cmd}`)
          }, effectiveTimeout)
        : null

      // 先发后登记（JS 单线程，同步序列内 onmessage 不会插队）：sent=false
      // = 消息已入队（断线窗口）→ pending 打 queued 标记，断线清账幸免。
      const sent = _sendRaw({
        type: 'request',
        module,
        cmd,
        reqId,
        data: data ?? {},
      })
      registerPendingRequest(reqId, resolve, reject, timer, !sent)
    })
  }

  return { request }
}
