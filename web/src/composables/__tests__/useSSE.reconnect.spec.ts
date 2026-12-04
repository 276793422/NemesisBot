import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'

// useSSE 连接生命周期（重连兜底）：board-changed 是 fire-and-forget 通知
//（无 id/seq，不参与服务端重放）——断线窗口内的事件永久丢失，board 面板
// 会停在旧数据直到下一次无关写入（实证 2026-10-15：gateway 重启后派发链
// 全程列表冻结）。修复 = 连接成功（含重连）补发一次本地合成 board-changed，
// 各面板静默换新兜底。本 spec 钉住：
// - 每次 open 都派发合成事件（载荷带 reconnect:true）；
// - 服务端真实 board-changed 照常透传（不丢原始载荷）；
// - fail-fast CLOSED 后 connectEvents 重建，新连接照常兜底；
// - 重连携带 Last-Event-ID（S26 fetch-based：EventSource 原生行为的手动复刻）。
// S26（2026-12-02）：连接层从 EventSource 迁 fetch 流式——打桩对象换成
// fetch（FakeSseBody 推帧/收流），每用例重置模块取全新单例状态。

type FetchCall = { url: string; headers: Record<string, string> }

class FakeSseBody {
  private controller: ReadableStreamDefaultController<Uint8Array> | null = null
  readonly stream: ReadableStream<Uint8Array>
  constructor() {
    this.stream = new ReadableStream<Uint8Array>({
      start: (c) => {
        this.controller = c
      },
    })
  }
  push(text: string) {
    this.controller!.enqueue(new TextEncoder().encode(text))
  }
  end() {
    try {
      this.controller!.close()
    } catch {}
  }
}

let fetchCalls: FetchCall[] = []
let bodies: FakeSseBody[] = []

vi.mock('../lib/appBase', () => ({
  apiUrl: (p: string) => `http://test.local${p}`,
}))

async function until(cond: () => boolean, ms = 5000) {
  const deadline = Date.now() + ms
  while (!cond()) {
    if (Date.now() > deadline) throw new Error('condition not met within timeout')
    await new Promise((r) => setTimeout(r, 10))
  }
}

beforeEach(() => {
  vi.resetModules()
  fetchCalls = []
  bodies = []
  vi.stubGlobal(
    'fetch',
    (async (_url: unknown, init?: RequestInit) => {
      const b = new FakeSseBody()
      bodies.push(b)
      fetchCalls.push({ url: 'http://test.local/api/events/stream', headers: (init?.headers ?? {}) as Record<string, string> })
      return {
        ok: true,
        status: 200,
        headers: { get: () => 'text/event-stream' },
        body: b.stream,
      }
    }) as unknown as typeof fetch,
  )
})

afterEach(async () => {
  const sse = await import('../useSSE')
  sse.disconnectEvents()
  vi.unstubAllGlobals()
})

describe('useSSE 重连兜底（board-changed 合成补发）', () => {
  it('每次 open（含流断后自动重连成功）都派发合成 board-changed（reconnect:true）', async () => {
    const sse = await import('../useSSE')
    const seen: unknown[] = []
    sse.on('board-changed', (d) => seen.push(d))

    sse.connectEvents()
    await until(() => sse.sseReadyState() === 1)
    expect(seen).toHaveLength(1)
    expect((seen[0] as { reconnect?: boolean }).reconnect).toBe(true)

    // 流结束（网关重启/代理掐断）→ 退避重连 → 新连接 open 再兜底一次
    bodies[0].end()
    await until(() => fetchCalls.length >= 2)
    await until(() => sse.sseReadyState() === 1)
    expect(seen).toHaveLength(2)
    expect((seen[1] as { reconnect?: boolean }).reconnect).toBe(true)
  })

  it('服务端真实 board-changed 事件照常透传，合成事件不影响原始载荷', async () => {
    const sse = await import('../useSSE')
    const seen: unknown[] = []
    sse.on('board-changed', (d) => seen.push(d))

    sse.connectEvents()
    await until(() => sse.sseReadyState() === 1)
    // open 即合成兜底（先于任何真实帧到达）
    expect(seen).toHaveLength(1)
    expect((seen[0] as { reconnect?: boolean }).reconnect).toBe(true)

    bodies[0].push('event: board-changed\ndata: {"ts":"2026-10-15T00:00:00Z"}\n\n')
    await until(() => seen.length >= 2)
    expect(seen[1]).toEqual({ ts: '2026-10-15T00:00:00Z' })

    // 合成兜底与真实事件互不干扰（流断 → 重连 → 合成补发第三次）
    bodies[0].end()
    await until(() => seen.length >= 3)
    expect((seen[2] as { reconnect?: boolean }).reconnect).toBe(true)
  })

  it('fail-fast CLOSED 后 connectEvents 重建连接，新连接照常兜底', async () => {
    const sse = await import('../useSSE')
    const seen: unknown[] = []
    sse.on('board-changed', (d) => seen.push(d))

    // 第一连接拿 401 → fail-fast CLOSED（不自动重试）
    vi.stubGlobal(
      'fetch',
      (async () => ({
        ok: false,
        status: 401,
        headers: { get: () => 'text/plain' },
        body: new ReadableStream({ start() {} }),
      })) as unknown as typeof fetch,
    )
    sse.connectEvents()
    await until(() => sse.sseReadyState() === 2)
    expect(seen).toHaveLength(0)

    // 凭据就位 → connectEvents() 重建（auth login 后同款路径）
    vi.stubGlobal(
      'fetch',
      (async () => {
        const b = new FakeSseBody()
        bodies.push(b)
        fetchCalls.push({ url: 'http://test.local/api/events/stream', headers: {} })
        return { ok: true, status: 200, headers: { get: () => 'text/event-stream' }, body: b.stream }
      }) as unknown as typeof fetch,
    )
    sse.connectEvents()
    await until(() => sse.sseReadyState() === 1)
    expect(seen).toHaveLength(1)
    expect((seen[0] as { reconnect?: boolean }).reconnect).toBe(true)
  })

  it('重连携带 Last-Event-ID（id: 帧游标跨断线续传；首连无游标）', async () => {
    const sse = await import('../useSSE')
    const seen: unknown[] = []
    sse.on('log', (d) => seen.push(d))

    sse.connectEvents()
    await until(() => sse.sseReadyState() === 1)
    expect(fetchCalls[0].headers['Last-Event-ID']).toBeUndefined()

    bodies[0].push('id: 42\nevent: log\ndata: {"m":1}\n\n')
    await until(() => seen.length >= 1)
    expect(seen[0]).toEqual({ m: 1 })

    bodies[0].end()
    await until(() => fetchCalls.length >= 2)
    expect(fetchCalls[1].headers['Last-Event-ID']).toBe('42')
  })
})
