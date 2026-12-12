import { onUnmounted } from 'vue'
import { apiUrl } from '../lib/appBase'
import { currentAuthToken } from './useWebSocket'

type EventHandler = (data: any) => void

// S26（2026-12-02）：EventSource → fetch 流式 SSE。
// EventSource 无法携带自定义头，而 query token 载体已随 S26 从服务端 REST
// 面整体移除（`?token=` 零语义，唯一残留下场是 401）——必须改 fetch-based：
// X-Auth-Token 头带凭据 + 自维护 Last-Event-ID + 手动重连循环（EventSource
// 原生的自动重连 / 自动 Last-Event-ID 两件套就地复刻）。readyState 语义与
// EventSource 常量对齐（0 CONNECTING / 1 OPEN / 2 CLOSED），消费方
// （EventStream 轮询 rs === 1）无感。非 200 / MIME 不符 = fail-fast CLOSED
// （EventSource 对非 200 的既见行为，2026-10-18 事故注释在案）：不自动重试，
// 凭据就位后 auth.ts 的 connectEvents() 重建。

interface SseConn {
  state: 0 | 1 | 2
  abort: AbortController
}

let conn: SseConn | null = null
let retryDelay = 1000
const maxRetryDelay = 30000

// L2 seq 补拉：服务端 SSE 帧带 `id: <seq>`，重连时以 Last-Event-ID 头声明
// 游标（EventSource 原生行为的手动复刻）。模块级持久——手动 connectEvents()
// 重建也携带（seq 去重在订阅方，EventStream pendingDuringLoad 已有）；游标
// 滑出服务端重放窗口时服务端发 resync 兜底。
let lastEventId = ''

const eventHandlers: Record<string, EventHandler[]> = {}

// L2（devtool-upgrade 阶段 6）：'resync' = 服务端提示缺口已滑出重放窗口
// （或网关重启 seq 重置），订阅方应全量刷新兜底。
// SB（2026-09-17）：'session.created' = 会话 jsonl 首行落盘（隐式物化），
// 侧栏订阅后 force 刷新列表（修「首条消息隐式创建的会话不进侧栏」）。
// P8（2026-09-21）：'chat.activity' = 某会话 chat_event_log 落了新帧
//（chat 行或工具事件），全局广播 {session_id, seq}——其他标签/端据此
// 感知落后并全量刷新（本端 WS 实时帧先行，seq 游标短路零开销）。
// P30（WS14）：'canvas.open' = agent 终答检出合法 ```canvas 块（Canvas
// 面板渲染，iframe sandbox + 严格 CSP，v1 无网络）。
// L10（2026-10-13）：'provider_stream_event' = provider 流式输出增量帧
//（ephemeral：无 id 不参与补拉——断线窗口内的流不可回放，Logs Dashboard
// 实时页 ProviderStreamPanel 消费）。
// B11（2026-10-18 snooze）：'session.updated' = 会话暂停标记变更
//（snooze/unsnooze/到期 sweeper 唤醒都会广播）——侧栏据此刷新灰显。
// L9（2026-10-21 自更新按钮流）：'selfupdate-progress' = 更新包下载进度
//（ephemeral：无 id 不参与补拉——回放旧进度值无意义），侧栏三态按钮消费。
// 2026-10-24 补登记：'voice-setup' = 语音环境安装进度（后端 voice.rs 安装
// 链 hub.publish 播报 starting/cancelled/complete/error）——此前白名单
// 漏登记，EventSource 从不为该 type 挂 listener，VoiceTab 的订阅收不到
// 帧（订阅存在 + 后端发布存在 + 白名单缺席 = 实时进度静默失效）。
// M2（2026-10-27）：'system-alert' = 系统级降级告警（磁盘水位升档
// disk_watermark + 关键写失败聚合 degraded_write），AppLayout 告警条消费。
// 2026-11-13：'expert-degraded' = 专家无匹配自动降级（spawn 点名不存在/
// 停用 + degrade 策略 + notify 开），AppLayout toast 消费（voice-setup
// 同款白名单坑——后端发布 + composable 订阅都在，白名单缺席 = 静默失效）。
// 2026-11-15：'browser_event' = 浏览器接管编排操作事件（spawn/attach/
// release/close/detect，agent_build.rs sink → EventHub），执行单元【浏览器】
// TAB 日志子页签实时并入 + 列表卡即时刷新（AI 动作路走 tool_event 不在此）。
// 2026-11-20：'security_alert'/'security_alert_digest' = #53 安全事件流
//（alert hub SSE 出口 + gateway digest 泵），AppLayout 安全告警条消费
//（voice-setup/expert-degraded 三度同款白名单坑）。
// 2026-11-21：'mailbox.updated' / 'mail.sent' = 邮箱事件族（SMTP 落信 →
// 插件 notify_mail_in → post_agent.rs publish_global_event 广播；发信回执
// 走 mail.sent toast）。MailboxView 订阅 + 后端发布都在而白名单缺席 = 落信
// 不实时刷新 + 回执 toast 永不出现（voice-setup/expert-degraded 后第三例
// 白名单坑；SSE 是 mailbox 唯一实时传输，无 WS push 兜底）。
// 2026-12-03：'tiangong_event' = 天工知识库生成事件族（task_started/
// phase_changed/status_changed/file_done/file_gap/finished/failed，
// tiangong_gateway 泵 → EventHub），TiangongView【生成任务】TAB 实时刷新
//（四度同款白名单坑：后端 publish + 前端订阅都在，白名单缺席 = 任务页
// 永不更新且无任何报错）。
// 2026-12-10：'session_busy' = 会话忙/闲翻转（会话列表实时状态显示，
// admission 转移函数发布 → web pump EventHub），SessionSidebar 🟢 徽标
// 消费（五度同款白名单坑；SSE 是该事件唯一传输——chat_id 恒空串无定向
// 房间，无 WS push 兜底）。
// S26 注：白名单语义不变——不在名单的 type 不分发（旧 EventSource 只为
// 名单内 type 挂 listener，等价面）。
const EVENT_TYPES = ['log', 'status', 'security-alert', 'scanner-progress', 'cluster-event', 'heartbeat', 'memory-setup', 'board-changed', 'usage-changed', 'approval-requested', 'approval-resolved', 'approval-remote-requested', 'approval-remote-resolved', 'question-asked', 'question-resolved', 'credential-requested', 'credential-resolved', 'board.plan_started', 'board.plan_ready', 'board.plan_failed', 'resync', 'session.created', 'session.updated', 'editor-mode', 'chat.activity', 'canvas.open', 'provider_stream_event', 'selfupdate-progress', 'voice-setup', 'system-alert', 'expert-degraded', 'browser_event', 'security_alert', 'security_alert_digest', 'mailbox.updated', 'mail.sent', 'tiangong_event', 'session_busy']

function dispatch(eventType: string, data: any) {
  const handlers = eventHandlers[eventType] || []
  handlers.forEach(h => h(data))
}

export function connectEvents() {
  if (conn) {
    // 已有连接 — CLOSED（fail-fast 或异常终态）时重置重建，其余幂等返回
    if (conn.state === 2) {
      conn = null
    } else {
      return
    }
  }

  conn = { state: 0, abort: new AbortController() }
  void runLoop(conn)
}

async function runLoop(c: SseConn) {
  while (!c.abort.signal.aborted) {
    try {
      // 凭据每次尝试现取（与 httpGet 同源：useWebSocket 模块级 token +
      // localStorage 兜底浏览器手动登录路径）。
      const stored = currentAuthToken() || localStorage.getItem('nemesisbot_auth_token')
      const headers: Record<string, string> = { Accept: 'text/event-stream' }
      if (lastEventId) headers['Last-Event-ID'] = lastEventId
      if (stored) headers['X-Auth-Token'] = stored

      const res = await fetch(apiUrl('/api/events/stream'), {
        headers,
        signal: c.abort.signal,
      })
      if (!res.ok || !res.body || !(res.headers.get('content-type') || '').includes('text/event-stream')) {
        console.warn('[NemesisAPI] SSE rejected (HTTP ' + res.status + '), fail-fast until next connectEvents()')
        c.state = 2
        return
      }

      c.state = 1
      retryDelay = 1000
      console.log('[NemesisAPI] SSE connected')
      // board-changed 是 fire-and-forget 通知（无 id/seq，不参与服务端重放）：
      // 断线窗口内的事件永久丢失，board 面板会停在旧数据直到下一次无关
      // 写入（实证 2026-10-15：gateway 重启后派发链全程列表冻结）。连接
      // 成功（含重连）即补发一次本地合成事件，各面板静默换新兜底——与 L2
      // resync 同思路，只是该事件本身无游标可补拉。
      dispatch('board-changed', { ts: new Date().toISOString(), reconnect: true })

      // 读流：跨 chunk 缓冲 + SSE 帧切分（帧 = 空行分隔）
      const reader = res.body.getReader()
      const decoder = new TextDecoder()
      let buf = ''
      for (;;) {
        const { done, value } = await reader.read()
        if (done) break
        buf += decoder.decode(value, { stream: true })
        for (;;) {
          const frame = nextSseFrame(buf)
          if (!frame) break
          buf = frame.rest
          handleSseFrame(frame.text)
        }
      }
      buf += decoder.decode()
      const tail = nextSseFrame(buf)
      if (tail) handleSseFrame(tail.text)
      // 流结束（网关重启/代理掐断）→ CONNECTING + 退避重连（EventSource
      // 原生自动重连语义）
    } catch (e) {
      if (c.abort.signal.aborted) return
      console.warn('[NemesisAPI] SSE error, will retry', e)
    }
    if (c.abort.signal.aborted) return
    c.state = 0
    await new Promise<void>((resolve) => {
      // 正常超时路径也要摘 abort listener（code-review finding：{once:true}
      // 只管触发时自动移除，未触发的 listener 会随重连迭代在 signal 上累积）。
      const onAbort = () => {
        clearTimeout(t)
        resolve()
      }
      const t = setTimeout(() => {
        c.abort.signal.removeEventListener('abort', onAbort)
        resolve()
      }, retryDelay)
      c.abort.signal.addEventListener('abort', onAbort, { once: true })
    })
    retryDelay = Math.min(retryDelay * 2, maxRetryDelay)
  }
}

/// 从缓冲里切出下一个完整 SSE 帧（空行分隔；兼容 \n\n 与 \r\n\r\n，
/// axum SSE 用 \r\n 行尾）。无完整帧返回 null。
function nextSseFrame(buf: string): { text: string; rest: string } | null {
  const iLf = buf.indexOf('\n\n')
  const iCrLf = buf.indexOf('\r\n\r\n')
  if (iLf < 0 && iCrLf < 0) return null
  if (iCrLf >= 0 && (iLf < 0 || iCrLf < iLf)) {
    return { text: buf.slice(0, iCrLf), rest: buf.slice(iCrLf + 4) }
  }
  return { text: buf.slice(0, iLf), rest: buf.slice(iLf + 2) }
}

/// 解析单个 SSE 帧（event/data/id 行；注释行与 retry 字段忽略）并分发。
function handleSseFrame(frame: string) {
  let eventType = ''
  const dataLines: string[] = []
  for (const line of frame.split(/\r?\n/)) {
    if (!line || line.startsWith(':')) continue
    if (line.startsWith('event:')) eventType = line.slice(6).replace(/^ /, '')
    else if (line.startsWith('data:')) dataLines.push(line.slice(5).replace(/^ /, ''))
    else if (line.startsWith('id:')) lastEventId = line.slice(3).replace(/^ /, '')
    // `retry:` 忽略——退避节奏本地自管
  }
  if (!eventType || dataLines.length === 0) return
  if (!EVENT_TYPES.includes(eventType)) return
  try {
    dispatch(eventType, JSON.parse(dataLines.join('\n')))
  } catch (err) {
    console.error('[NemesisAPI] SSE parse error:', err, 'raw:', dataLines.join('\n'))
  }
}

export function disconnectEvents() {
  if (conn) {
    conn.abort.abort()
    conn = null
  }
}

/// 返回当前 SSE 连接状态：
/// - `null` — 从未调用 connectEvents（或已 disconnectEvents）
/// - 0 (CONNECTING)、1 (OPEN)、2 (CLOSED) — 与 EventSource.readyState 同义
export function sseReadyState(): number | null {
  return conn ? conn.state : null
}

export function on(eventType: string, handler: EventHandler) {
  if (!eventHandlers[eventType]) {
    eventHandlers[eventType] = []
  }
  if (!eventHandlers[eventType].includes(handler)) {
    eventHandlers[eventType].push(handler)
  }
}

export function off(eventType: string, handler?: EventHandler) {
  if (!eventHandlers[eventType]) return
  if (!handler) {
    delete eventHandlers[eventType]
    return
  }
  eventHandlers[eventType] = eventHandlers[eventType].filter(h => h !== handler)
}

export function useSSE() {
  onUnmounted(() => {
    // Don't disconnect SSE on component unmount - it's shared
  })

  return { connectEvents, disconnectEvents, on, off, sseReadyState }
}
