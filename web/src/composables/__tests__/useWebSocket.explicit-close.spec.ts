// BUG-20261213-004 回归钉：显式断开（disconnect→manualClose）语义不被
// sendRaw 撤销。修复前：logout 后残留的模块级重试链（useEditorMode seed
// 重试窗等）调 sendRaw → connect() 把 manualClose 翻回 false 并用旧 token
// 重开连接——W2/BUG-20261121-006「显式断开后连接死而复生」同族漏网面
// （重连定时器路径修了，sendRaw 入口没修）。修复后：manualClose 期
// sendRaw 直接返回 false——不开连接、不积压（显式断开语义下积压无
// flush 时机，disconnect 已全量清账；pending 走自身超时）。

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
    this.readyState = FakeWebSocket.CLOSED
    this.onclose?.({ code: 1006 })
  }

  /** 测试辅助：模拟服务端异常断开（非 1008/4001 → 触发重连路径）。 */
  simulateAbnormalClose() {
    this.readyState = FakeWebSocket.CLOSED
    this.onclose?.({ code: 1006 })
  }
}

vi.mock('../wsResponseHandler', () => ({ handleWSResponse: () => false, failAllPendingRequests: () => {} }))
vi.mock('../useWSAPI', () => ({ initWSAPI: () => {} }))

import { connect, disconnect, sendRaw } from '../useWebSocket'

function lastSocket(): FakeWebSocket {
  return FakeWebSocket.instances[FakeWebSocket.instances.length - 1]
}

function openAndAuth(): void {
  lastSocket().readyState = FakeWebSocket.OPEN // 真 socket 的 OPEN 异步；fake 手动置位（reconnect.spec 同款）
  lastSocket().onopen?.()
  lastSocket().onmessage?.({ data: JSON.stringify({ type: 'auth_ok' }) })
}

beforeEach(() => {
  vi.useFakeTimers()
  FakeWebSocket.instances = []
  vi.stubGlobal('WebSocket', FakeWebSocket as any)
  disconnect() // 单例模块状态复位（manualClose / 定时器 / 队列 / 连接）
})

afterEach(() => {
  disconnect()
  vi.unstubAllGlobals()
  vi.useRealTimers()
})

describe('显式断开 vs sendRaw（BUG-20261213-004）', () => {
  it('disconnect 后 sendRaw 不重开连接、不积压队列', () => {
    connect('ws://localhost')
    openAndAuth()
    expect(lastSocket().readyState).toBe(FakeWebSocket.OPEN)
    disconnect()

    const count = FakeWebSocket.instances.length
    const queued = sendRaw({ type: 'message', module: 'chat', cmd: 'send', data: { content: 'x' } })
    expect(queued).toBe(false)
    // 无新连接实例（manualClose 未被 sendRaw→connect 翻回 false）
    expect(FakeWebSocket.instances.length).toBe(count)
  })

  it('断开期丢弃的帧不随后续登录 flush 复活（旧会话状态不带入新登录周期）', () => {
    connect('ws://localhost')
    openAndAuth()
    disconnect()

    sendRaw({ type: 'message', module: 'chat', cmd: 'send', data: { content: 'stale' } })

    // 重新登录连接：auth_ok 后 flushQueue 不得带出断开期的旧帧
    connect('ws://localhost')
    openAndAuth()
    const business = lastSocket()
      .sent.filter((j) => {
        const f = JSON.parse(j) as { type?: string; cmd?: string }
        return f.type !== undefined && f.type !== 'system' && f.cmd === 'send'
      })
    expect(business).toEqual([])
  })

  it('正常断线路径的排队语义不变（未 manualClose 时 sendRaw 照旧入队+重连）', () => {
    connect('ws://localhost')
    lastSocket().simulateAbnormalClose?.()
    // 断线（非显式）后 sendRaw：照旧入队并触发重连——自动重连 flush 语义不变
    const count = FakeWebSocket.instances.length
    const queued = sendRaw({ type: 'message', module: 'chat', cmd: 'send', data: { content: 'y' } })
    expect(queued).toBe(false)
    expect(FakeWebSocket.instances.length).toBe(count + 1) // connect() 重开
    openAndAuth()
    const business = lastSocket().sent.filter((j) => (JSON.parse(j) as any).cmd === 'send')
    expect(business.length).toBe(1) // 积压帧在 auth_ok 后 flush
  })
})
