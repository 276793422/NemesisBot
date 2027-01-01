import { ref, onUnmounted } from 'vue'
import { handleWSResponse, failAllPendingRequests } from './wsResponseHandler'
import { initWSAPI } from './useWSAPI'
import { wsUrl as buildBaseWsUrl, apiUrl } from '../lib/appBase'
import { buildAuthFrame as buildAuthFrameShared } from '../lib/wsAuthFrame'

export type WSStatus = 'connecting' | 'connected' | 'disconnected'

export const wsStatus = ref<WSStatus>('disconnected')

let ws: WebSocket | null = null
let token: string | null = null
let reconnectDelay = 1000
const maxReconnectDelay = 30000
const messageQueue: string[] = []
let manualClose = false
let heartbeatInterval: ReturnType<typeof setInterval> | null = null
// W2（2026-09-23）：重连定时器句柄——disconnect() 必须能取消已排程的
// 重连，否则显式断开后定时器仍触发 connect()，连接“死而复生”。
let reconnectTimer: ReturnType<typeof setTimeout> | null = null

// BUG-20261121-005 半开连接检测：heartbeat ping 有配套 pong（后端
// handle_system_module 对 heartbeat.ping 回 {system,heartbeat,pong} 帧），
// 此前端从不消费 pong——休眠唤醒/网络切换后的半开 TCP 下 send() 静默进
// 内核缓冲，status 恒 connected，chat.send 永久无响应（带 reqId 的 WSAPI
// 30s 超时报错，chat.send 这类 message 帧只能干等）。ping 后一个完整
// 心跳周期（30s）未见 pong → 判半开，主动断开走重连循环。
let pendingPing = false

// S26 首帧认证：连接建立后必须先发 auth 文本帧（凭据在帧体，不进 URL
// ——代理/访问日志泄漏面），服务端回 auth_ok 后业务会话才开始；auth_err
// = 凭据被拒（同旧 401/1008 语义：不重连）。authenticated 只对当前
// socket 成立，断线即复位；未认证窗口内 sendRaw 的业务帧入队，auth_ok
// 后统一 flush（先发业务帧会被服务端按 auth 失败计数）。
let authenticated = false

// Auth 帧附加字段（standalone workflow-chat 页：`workflow_chat=<index>` +
// `pwd`）。S26 起从 URL query 迁入 auth 帧体；跨重连保持（同旧
// extraQueryParams 语义）。
let extraAuthParams: Record<string, string> = {}

// Multi-handler support (replaces single onMessageCallback)
type MessageHandler = (data: any) => void
const messageHandlers: MessageHandler[] = []

function buildWSUrl(): string {
  if (window.__DASHBOARD_BACKEND__) {
    // desktop（wry）形态：注入的绝对 backend 地址，不经桥子路径。
    return 'ws://' + window.__DASHBOARD_BACKEND__ + '/ws'
  }
  // 经桥远程访问时加 `/d/<node_id>` 前缀（appBase 读 <base> 标签；直连为空）。
  return buildBaseWsUrl('/ws')
}

/// S26 auth 帧构造消费共享单一真相源（lib/wsAuthFrame.ts；本模块只保留
/// extraAuthParams 状态的传递）。
function buildAuthFrame(): string {
  return buildAuthFrameShared(token, extraAuthParams)
}

function flushQueue() {
  // 逐条 peek→send→shift（2027-01-01 二轮复查加固）：旧写法先 shift 后
  // 检查 OPEN，socket 恰好断开时队头消息被静默丢弃；send 中途抛异常
  // （同 tick 内 socket 关闭）同样丢消息。异常/非 OPEN 都原地留队，等
  // 下次 auth_ok 再 flush。
  while (messageQueue.length > 0) {
    const json = messageQueue[0]
    if (!ws || ws.readyState !== WebSocket.OPEN) break
    try {
      ws.send(json)
      messageQueue.shift()
    } catch {
      break
    }
  }
}

function startHeartbeat() {
  stopHeartbeat()
  heartbeatInterval = setInterval(() => {
    if (ws && ws.readyState === WebSocket.OPEN) {
      if (pendingPing) {
        // BUG-20261121-005 半开臂：上个周期的 ping 没等到 pong → 判半开。
        // W7 纪律：先摘模块状态再 close——FakeWS/真浏览器 close() 触发的
        // 迟到 onclose 被 ws !== sock 守卫拦住，不会重复走断线路径。
        const dead = ws
        ws = null
        stopHeartbeat()
        notifyStatus('disconnected')
        // BUG-20261201-156：半开臂同为自动断线路径——已发出请求的响应随
        // 半开连接丢失，清账（排队的幸免，flush 语义不变）。
        failAllPendingRequests('connection lost: websocket disconnected', { sentOnly: true })
        try { dead.close() } catch {}
        reconnect()
        return
      }
      pendingPing = true
      ws.send(JSON.stringify({
        type: 'system',
        module: 'heartbeat',
        cmd: 'ping',
        data: {},
        timestamp: new Date().toISOString(),
      }))
    }
  }, 30000)
}

function stopHeartbeat() {
  if (heartbeatInterval) {
    clearInterval(heartbeatInterval)
    heartbeatInterval = null
  }
}

function notifyStatus(s: WSStatus) {
  wsStatus.value = s
}

function reconnect() {
  if (manualClose) return
  console.log(`[NemesisAPI] Reconnecting in ${reconnectDelay}ms...`)
  // 重排程前先清掉旧定时器（防 onclose/connect-error 双路径叠定时器）；
  // 回调内复查 manualClose——排程与触发之间可能发生显式 disconnect()。
  if (reconnectTimer !== null) clearTimeout(reconnectTimer)
  reconnectTimer = setTimeout(() => {
    reconnectTimer = null
    if (manualClose) return
    reconnectDelay = Math.min(reconnectDelay * 2, maxReconnectDelay)
    connect(null, token)
  }, reconnectDelay)
}

export function connect(
  host?: string | null,
  authToken?: string | null,
  extraParams?: Record<string, string> | null,
) {
  // Skip if already open or connecting (prevents orphaned WebSocket connections)
  if (ws && ws.readyState < WebSocket.CLOSING) {
    // 不重复开连接，但要记下最新 token——否则登录 connect 撞上在途重连
    // 时 token 赋值被跳过，重连循环永远不带 token（401 死循环）。
    if (authToken) token = authToken
    return
  }

  if (authToken) token = authToken
  if (extraParams) extraAuthParams = { ...extraParams }
  manualClose = false
  authenticated = false
  notifyStatus('connecting')

  // S26：URL 不再携带任何凭据（query 参数零语义）——认证在连接内首帧完成。
  const wsUrl = host || buildWSUrl()

  try {
    ws = new WebSocket(wsUrl)

    // W7（2026-10-14）：捕获本连接引用——守卫放行 CLOSING 态旧 socket 时
    // connect 可重入，新 socket 已赋模块变量；旧 socket 迟到的 onclose
    // 若直接清 `ws`/停心跳/报断线，会误杀新连接（sendRaw 永久入队、下次
    // connect 双活 socket 帧双发、状态假断线）。各回调只在自己仍是当前
    // 连接时才动模块状态。
    const sock = ws
    // S26：本连接 auth 被拒（auth_err）——凭据语义的失败，同旧 401/1008：
    // onclose 不重连（重连循环会拿同一把错凭据无限打转）。
    let authFailed = false

    sock.onopen = () => {
      console.log('[NemesisAPI] WebSocket connected, authenticating...')
      reconnectDelay = 1000
      pendingPing = false
      // S26 首帧认证：认证完成前保持 'connecting'——业务会话要等 auth_ok。
      sock.send(buildAuthFrame())
    }

    sock.onmessage = (event) => {
      try {
        const data = JSON.parse(event.data)

        // S26 auth 态机帧（只认当前连接的回执）。
        if (ws === sock && (data.type === 'auth_ok' || data.type === 'auth_err')) {
          if (data.type === 'auth_ok') {
            authenticated = true
            notifyStatus('connected')
            flushQueue()
            startHeartbeat()
          } else {
            authFailed = true
            console.warn('[NemesisAPI] First-frame authentication rejected')
            sock.close()
          }
          return
        }

        // BUG-20261121-005：服务端对 heartbeat.ping 回 pong 帧（无 reqId，
        // handleWSResponse 不消费）——在此解除半开嫌疑，不进 handlers 分发。
        if (data.type === 'system' && data.module === 'heartbeat' && data.cmd === 'pong') {
          pendingPing = false
          return
        }

        // 1. Handle response-type messages (useWSAPI Promise routing)
        if (handleWSResponse(data)) return

        // 2. Dispatch to all registered handlers (chat, logs, etc.)
        for (const handler of messageHandlers) {
          try {
            handler(data)
          } catch (e) {
            console.error('[NemesisAPI] Handler error:', e)
          }
        }
      } catch (e) {
        console.error('[NemesisAPI] Parse error:', e)
      }
    }

    sock.onclose = (event) => {
      console.log('[NemesisAPI] WebSocket closed:', event.code)
      // W7：被更新的连接取代后，本 socket 的关闭不再拥有模块状态。
      if (ws !== sock) return
      ws = null
      stopHeartbeat()
      pendingPing = false
      authenticated = false
      // BUG-20261201-156：断线清账（自动路径 sentOnly——排队的请求在重连
      // flush 后仍可 resolve，不误杀）。manualClose 路径 disconnect() 已
      // 全量清账，此处对空表 no-op；1008/4001/S26 auth 拒绝不重连，已发
      // 请求同样是死连接丢失，照常清账。
      failAllPendingRequests('connection lost: websocket disconnected', { sentOnly: true })

      if (!manualClose) {
        notifyStatus('disconnected')
        if (event.code !== 1008 && event.code !== 4001 && !authFailed) {
          reconnect()
        }
      }
    }

    sock.onerror = () => {
      // W7：同 onclose——旧 socket 的错误不得伪造新连接的断线状态。
      if (ws !== sock) return
      notifyStatus('disconnected')
    }
  } catch (e) {
    console.error('[NemesisAPI] Connect error:', e)
    notifyStatus('disconnected')
    reconnect()
  }
}

/**
 * Send a raw WS message object. Handles queuing when disconnected **或未过
 * 认证**（S26：onopen→auth_ok 窗口内业务帧会被服务端按 auth 失败计数——
 * 一律入队，auth_ok 后 flush）。
 * BUG-20261201-156：返回 true = 已即时发出（OPEN 且已认证）；false = 已
 * 入队（断线/认证窗口，重连 flush 后送达）。调用方（useWSAPI）据此给
 * pending 打 queued 标记，断线清账时幸免。
 */
export function sendRaw(msg: object): boolean {
  const payload = { ...msg, timestamp: new Date().toISOString() }
  const json = JSON.stringify(payload)
  if (ws && authenticated && ws.readyState === WebSocket.OPEN) {
    ws.send(json)
    return true
  }
  // BUG-20261213-004：显式断开（manualClose）语义不被 sendRaw 撤销——
  // logout 后残留的模块级重试链调 sendRaw 曾把 manualClose 翻回 false
  // 并用旧 token 重连（W2/BUG-20261121-006「连接复活」同族漏网面）。
  // 排队也跳过：显式断开语义下积压无 flush 时机（disconnect 已全量清账），
  // 调用方 pending 走自身超时。
  if (manualClose) return false
  messageQueue.push(json)
  connect()
  return false
}

// Initialize useWSAPI with sendRaw (breaks circular dependency)
initWSAPI(sendRaw)

/** T8 多模态：chat.send media 项——`{id}`（上传端点返回的 uploads 裸文件名）
 *  或 `{path}`（用户点名本地路径）。后端 resolve_media_ref 统一解析。 */
export interface MediaRef {
  id?: string
  path?: string
}

export function send(
  content: string,
  voicePlayback?: boolean,
  extra?: { module?: string; moduleData?: Record<string, unknown>; media?: MediaRef[] },
): boolean {
  const data: any = { content }
  if (voicePlayback) {
    data.voice_playback = true
  }
  if (extra?.media && extra.media.length > 0) {
    data.media = extra.media
  }
  if (extra?.moduleData) {
    Object.assign(data, extra.moduleData)
  }
  // 半开连接吞消息修复（2027-01-01）：透传 sendRaw 结果——true=已即时发出；
  // false=断线/认证窗口入队（重连 flush 后送达）。调用方（ChatPanel
  // sendValidated）据此打「待送达」诚实标记，不再把入队当送达。
  return sendRaw({
    type: 'message',
    module: extra?.module ?? 'chat',
    cmd: 'send',
    data,
  })
}

export function sendHistoryRequest(
  requestId: string,
  limit: number,
  beforeIndex?: number | null,
  extra?: { module?: string; moduleData?: Record<string, unknown> },
) {
  const data: any = { request_id: requestId, limit }
  if (beforeIndex != null) data.before_index = beforeIndex
  if (extra?.moduleData) {
    Object.assign(data, extra.moduleData)
  }

  sendRaw({
    type: 'message',
    module: extra?.module ?? 'chat',
    cmd: 'history_request',
    data,
  })
}

export function disconnect() {
  manualClose = true
  stopHeartbeat()
  pendingPing = false
  authenticated = false
  // W2：取消已排程的重连——manualClose 只拦回调内的老检查点，
  // 不取消的话定时器到点仍会 connect()（显式断开后连接复活）。
  if (reconnectTimer !== null) {
    clearTimeout(reconnectTimer)
    reconnectTimer = null
  }
  // BUG-20261121-006：手动 disconnect = 终结/切换语义（logout 换认证会话、
  // standalone connectChat 换 workflow 会话）。断线期间 sendRaw 积压的旧
  // 消息不得经下次 connect 的 onopen flushQueue 复活——否则 logout 前的
  // chat.send 以新认证身份突然发出（auth.ts W3「旧会话轮次状态不带入下个
  // 登录周期」的漏网面）；standalone 切索引时旧积压错位进新会话。自动重连
  // 路径不经 disconnect()，断线重连的 flush 语义不变。
  messageQueue.length = 0
  // BUG-20261201-156：入站对称面——队列作废后，挂着的 pending 全部成孤儿
  // （已发的响应随死连接丢失；未发的消息永不发出）。全量清账：timeoutMs=0
  // 的请求（安装类长任务）Promise 永不 settle、组件 loading 永久挂起的
  // 根因。全量而非 sentOnly：排队消息已随上方清队列作废，无 flush 可等。
  failAllPendingRequests('connection lost: websocket disconnected')
  if (ws) {
    ws.close()
    ws = null
  }
  notifyStatus('disconnected')
}

export function testConnection(testToken: string): Promise<boolean> {
  return new Promise((resolve) => {
    // S26：token 走 auth 帧（URL 不再带凭据）——auth_ok 才算连通（真实
    // 校验凭据，不再「握手成功即 true」）。
    const testWs = new WebSocket(buildWSUrl())
    let done = false

    const finish = (v: boolean) => {
      if (!done) {
        done = true
        try { testWs.close() } catch {}
        resolve(v)
      }
    }

    testWs.onopen = () => {
      testWs.send(buildAuthFrameShared(testToken))
    }
    testWs.onmessage = (event) => {
      try {
        const data = JSON.parse(event.data)
        if (data.type === 'auth_ok') finish(true)
        else if (data.type === 'auth_err') finish(false)
      } catch {}
    }
    testWs.onerror = () => finish(false)
    testWs.onclose = () => finish(false)
    setTimeout(() => finish(false), 5000)
  })
}

/// 会话 token 只读视图。与 httpGet 的 X-Auth-Token 同源（connect() 注入的
/// 模块级变量，单一真相）——useSSE 等无法携带自定义头的消费者复用。
export function currentAuthToken(): string | null {
  return token
}

export function httpGet<T = any>(path: string): Promise<T> {
  // X-Auth-Token 统一鉴权（lib/authFetch.ts）：本模块因循环依赖
  // （auth store → 本模块）不能引 store，但 connect() 已把同一 token
  // 存进模块级变量——单一来源，直接复用。S26（2026-12-02）：query token
  // 载体退役后这里成为 REST 取数的头载体单点——补 localStorage 兜底
  // （浏览器手动登录路径的预连接取数；内存优先取最新认证态，与 useSSE
  // 同口径），否则 WS 未连上时的调用恒裸奔 401。
  const stored = token || localStorage.getItem('nemesisbot_auth_token')
  return fetch(apiUrl(path), {
    headers: stored ? { 'X-Auth-Token': stored } : {},
  }).then(res => {
    if (!res.ok) throw new Error('HTTP ' + res.status)
    return res.json()
  })
}

/**
 * Register a message handler. Backward compatible — internally adds to
 * the multi-handler list. Multiple calls add multiple handlers.
 */
export function onMessage(cb: (data: any) => void) {
  addMessageHandler(cb)
}

/**
 * Add a message handler to the dispatch list.
 * Prevents duplicate registration of the same function reference.
 */
export function addMessageHandler(handler: MessageHandler) {
  if (!messageHandlers.includes(handler)) {
    messageHandlers.push(handler)
  }
}

/**
 * Remove a previously registered message handler.
 */
export function removeMessageHandler(handler: MessageHandler) {
  const idx = messageHandlers.indexOf(handler)
  if (idx >= 0) messageHandlers.splice(idx, 1)
}

export function useWebSocket() {
  onUnmounted(() => {
    // Don't disconnect on unmount - connection is shared
  })

  return {
    status: wsStatus,
    connect,
    send,
    sendRaw,
    sendHistoryRequest,
    disconnect,
    testConnection,
    httpGet,
    onMessage,
    addMessageHandler,
    removeMessageHandler,
  }
}
