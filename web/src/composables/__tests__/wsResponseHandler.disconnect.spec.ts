// BUG-20261201-156 回归钉：断线清账——挂着的 WSAPI pending 在连接死亡后
// 必须 reject，且自动断线路径不得误杀排队（未发出）的请求。
//
// 修复前：wsResponseHandler 的 pendingRequests 注册表在任何断线路径都不清
// 账——timeoutMs=0 的请求（安装类长任务：voice/sandbox/memory 安装等 11
// 个调用点）在断线后响应随死连接永久丢失，Promise 永不 settle，组件
// loading 态永久挂起（恢复=刷新页面）。这是 BUG-20261121-006（disconnect
// 清出站 messageQueue）的入站对称面。
//
// 修复后三条纪律：
// 1. 手动 disconnect()（logout/会话切换）：全量清账——队列已作废，排队
//    消息永不发出，其 pending 同为孤儿。
// 2. 自动断线（onclose / 半开臂）：仅失败已发出的（sentOnly）——排队的
//    消息在重连 onopen flushQueue 后照常送达并 resolve（006 保留的 flush
//    语义）。
// 3. timer 同步清理：清账后原超时定时器不得再触发二次 reject。
//
// S26（2026-12-02）：openFirst 补 auth_ok 派发——auth_ok 前 sendRaw 一律
// 入队（认证窗口），WSAPI 请求根本发不出去；心跳也只在 auth_ok 启动。

import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'

class FakeWebSocket {
  static instances: FakeWebSocket[] = []
  static CONNECTING = 0
  static OPEN = 1
  static CLOSING = 2
  static CLOSED = 3

  url: string
  readyState = FakeWebSocket.CONNECTING
  sent: string[] = []
  closed = false
  onopen: ((ev?: any) => void) | null = null
  onclose: ((ev?: any) => void) | null = null
  onerror: ((ev?: any) => void) | null = null
  onmessage: ((ev?: any) => void) | null = null

  constructor(url: string) {
    this.url = url
    FakeWebSocket.instances.push(this)
  }

  send(json: string) {
    this.sent.push(json)
  }

  close() {
    this.closed = true
    this.readyState = FakeWebSocket.CLOSED
    this.onclose?.({ code: 1006 })
  }

  /** 测试辅助：模拟服务端异常断开（非 1008/4001 → 触发重连路径）。 */
  simulateAbnormalClose() {
    this.readyState = FakeWebSocket.CLOSED
    this.onclose?.({ code: 1006 })
  }

  /** S26 服务端 auth_ok 帧到达（业务会话开闸 + 心跳启动）。 */
  deliverAuthOk() {
    this.onmessage?.({ data: JSON.stringify({ type: 'auth_ok' }) })
  }

  /** 测试辅助：投递服务端 WSAPI 响应帧。 */
  deliverResponse(reqId: string, data: unknown) {
    this.onmessage?.({ data: JSON.stringify({ type: 'response', reqId, data }) })
  }
}

// 真 wsResponseHandler / 真 useWSAPI / 真 useWebSocket（互相经 initWSAPI
// 接线）——被测对象就是三模块连线本身，不 mock。

import {
  connect,
  disconnect,
  wsStatus,
} from '../useWebSocket'
import { useWSAPI } from '../useWSAPI'
import { failAllPendingRequests } from '../wsResponseHandler'

const DISCONNECT_REASON = 'connection lost: websocket disconnected'

function lastSocket(): FakeWebSocket {
  return FakeWebSocket.instances[FakeWebSocket.instances.length - 1]
}

/** 从 socket 已发出的 JSON 帧里解析 WSAPI reqId（S26：跳过首部 auth 帧）。 */
function sentReqId(sock: FakeWebSocket): string {
  const frame = sock.sent
    .map((m) => JSON.parse(m))
    .find((f) => f.type === 'request')
  expect(frame?.type, '发出的帧必须是 request').toBe('request')
  return frame.reqId
}

beforeEach(() => {
  vi.useFakeTimers()
  vi.stubGlobal('WebSocket', FakeWebSocket as any)
  FakeWebSocket.instances = []
  disconnect() // 单例模块状态复位（manualClose / 定时器 / 队列 / 连接）
  failAllPendingRequests('test cleanup') // pending 注册表复位
})

afterEach(() => {
  disconnect()
  failAllPendingRequests('test cleanup')
  vi.unstubAllGlobals()
  vi.useRealTimers()
})

function openFirst(): FakeWebSocket {
  connect('ws://test/ws', 'tok')
  const sock = lastSocket()
  sock.readyState = FakeWebSocket.OPEN
  sock.onopen?.()
  sock.deliverAuthOk()
  return sock
}

describe('BUG-20261201-156：自动断线清账（sentOnly）', () => {
  it('已发出的 0 超时请求：断线后立即 reject（修复前永不 settle）', async () => {
    const sock = openFirst()
    const { request } = useWSAPI()
    const p = request('voice', 'install_runtime', undefined, 0)
    expect(sock.sent, 'OPEN 已认证 socket 上必须即时发出').toHaveLength(2)

    sock.simulateAbnormalClose()
    await expect(p).rejects.toBe(DISCONNECT_REASON)
  })

  it('带超时的请求：断线清账立即 reject，且超时定时器被同步清理', async () => {
    const sock = openFirst()
    const { request } = useWSAPI()
    const timersBefore = vi.getTimerCount()
    const p = request('chat', 'compact', undefined, 30_000)
    expect(vi.getTimerCount()).toBe(timersBefore + 1)
    expect(sock.sent).toHaveLength(2) // auth + request

    sock.simulateAbnormalClose()
    await expect(p).rejects.toBe(DISCONNECT_REASON)
    expect(vi.getTimerCount(), '清账必须 clearTimeout，不留超时定时器').toBe(timersBefore)
  })

  it('排队（未发出）的请求幸免：重连 flush 后照常 resolve', async () => {
    const first = openFirst()
    const { request } = useWSAPI()

    // 服务端异常断开 → 自动重连路径（不走 disconnect()）。
    first.simulateAbnormalClose()

    // 断线窗口发起请求：入队 + 触发 connect（守卫放行直接建第二个 socket）。
    const p = request('sandbox', 'install_sandboxie', undefined, 0)
    const queuedSock = lastSocket()
    expect(queuedSock.sent, '断线窗口请求必须入队不发出').toHaveLength(0)

    // 同窗口再发一个已发形态对照：不可能（无 OPEN socket）——直接验证
    // 异常断开对 queued pending 不清账：手动触发第一连接的再次 onclose
    // 已无意义（W7 守卫），用第二次 simulateAbnormalClose 幂等验证表空后
    // reject 语义。跳过——直接走重连 flush。
    await vi.advanceTimersByTimeAsync(1000)
    const second = lastSocket()
    expect(second).not.toBe(first)
    second.readyState = FakeWebSocket.OPEN
    second.onopen?.()
    // S26：onopen 只发 auth 帧，flush 等 auth_ok
    expect(second.sent.map((m) => JSON.parse(m).type)).toEqual(['auth'])
    second.deliverAuthOk()
    expect(second.sent, '重连 flush 必须冲出排队的请求').toHaveLength(2)

    const reqId = sentReqId(second)
    second.deliverResponse(reqId, { ok: 1 })
    await expect(p).resolves.toEqual({ ok: 1 })
  })

  it('半开臂（heartbeat 30s 无 pong）同为自动断线路径：已发请求立即 reject', async () => {
    const sock = openFirst()
    const { request } = useWSAPI()
    const p = request('voice', 'setup', undefined, 0)
    expect(sock.sent).toHaveLength(2) // auth + request

    // 断言先挂接（reject 发生在 advance 的定时器回调内，晚挂接会算
    // unhandled rejection）。
    const assertion = expect(p).rejects.toBe(DISCONNECT_REASON)
    // 半开链：ping 周期 1 无 pong → 周期 2 tick 判半开 → close + 清账。
    await vi.advanceTimersByTimeAsync(30_000)
    await vi.advanceTimersByTimeAsync(30_000)
    expect(sock.closed, '半开连接必须被主动 close').toBe(true)
    expect(wsStatus.value).toBe('disconnected')
    await assertion
  })
})

describe('BUG-20261201-156：手动 disconnect 全量清账（006 入站对称面）', () => {
  it('已发 + 排队两个 pending 都 reject（队列作废 → 排队消息永不发出）', async () => {
    const sock = openFirst()
    const { request } = useWSAPI()
    const sent = request('memory', 'model.install', { tier: 'embed' }, 0)
    expect(sock.sent).toHaveLength(2) // auth + request

    // 断线窗口排队的第二个请求。
    sock.simulateAbnormalClose()
    const queuedReq = request('voice', 'install_model', { model: 'stt', name: 'x' }, 0)
    expect(lastSocket().sent).toHaveLength(0)

    // 断言先挂接再触发 disconnect（两个 promise 同刻 reject，晚挂接会算
    // unhandled rejection）。
    const assertion1 = expect(sent).rejects.toBe(DISCONNECT_REASON)
    const assertion2 = expect(queuedReq).rejects.toBe(DISCONNECT_REASON)
    // 手动终结（logout 语义）——出站队列作废 + 入站全量清账。
    disconnect()
    await assertion1
    await assertion2
  })

  it('对照（BUG-20261121-006 保留）：自动路径不经 disconnect——flush 语义不变', async () => {
    const first = openFirst()
    const { request } = useWSAPI()

    first.simulateAbnormalClose()
    // 断线窗口发 chat.send（sendRaw 入队）——与 WSAPI 请求同队列。
    const queued = request('chat', 'send', { content: 'q' }, 0)

    await vi.advanceTimersByTimeAsync(1000)
    const second = lastSocket()
    second.readyState = FakeWebSocket.OPEN
    second.onopen?.()
    second.deliverAuthOk() // S26：flush 挂在 auth_ok
    // flush 后请求可被正常响应（未被断线清账误杀）。
    const reqId = sentReqId(second)
    second.deliverResponse(reqId, { done: true })
    await expect(queued).resolves.toEqual({ done: true })
  })
})
