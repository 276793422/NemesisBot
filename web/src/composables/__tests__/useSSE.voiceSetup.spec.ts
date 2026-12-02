import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'

// voice-setup 事件登记回归锁（2026-10-24 契约漂移修复）。
//
// 根因链：后端 voice.rs 安装链 hub.publish("voice-setup", …) 实时播报
// starting/cancelled/complete/error → VoiceTab sseOn('voice-setup', …)
// 订阅 → 但 useSSE 的 EVENT_TYPES 白名单漏登记该 type → 连接层从未为它挂
// 分发 → 安装期间（下载可达分钟级）进度横幅全程哑掉，只剩初始静态文案
//（完成/失败仅靠请求返回后的 toast 兜底）。
//
// 本 spec 钉住行为链：sse.on('voice-setup') 注册 → connectEvents → 事件帧
// 到达 → handler 收到。白名单若再漏登记，分发不可达，本用例红。
//
// S26（2026-12-02）：连接层 EventSource → fetch 流式，打桩对象换 fetch
//（FakeSseBody 推帧）。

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

let bodies: FakeSseBody[] = []

vi.mock('../lib/appBase', () => ({
  apiUrl: (p: string) => `http://test.local${p}`,
}))

async function until(cond: () => boolean, ms = 2000) {
  const deadline = Date.now() + ms
  while (!cond()) {
    if (Date.now() > deadline) throw new Error('condition not met within timeout')
    await new Promise((r) => setTimeout(r, 10))
  }
}

beforeEach(() => {
  vi.resetModules()
  bodies = []
  vi.stubGlobal(
    'fetch',
    (async () => {
      const b = new FakeSseBody()
      bodies.push(b)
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

describe('useSSE voice-setup 事件登记（白名单漏登记回归锁）', () => {
  it('voice-setup 帧可达已注册 handler（安装进度链路通）', async () => {
    const sse = await import('../useSSE')
    const seen: unknown[] = []
    sse.on('voice-setup', (d) => seen.push(d))

    sse.connectEvents()
    await until(() => bodies.length >= 1)

    bodies[0].push('event: voice-setup\ndata: {"phase":"setup","status":"starting","message":"开始安装语音环境..."}\n\n')
    bodies[0].push('event: voice-setup\ndata: {"phase":"setup","status":"complete","message":"语音环境安装完成"}\n\n')
    await until(() => seen.length >= 2)
    expect((seen[0] as { status?: string }).status).toBe('starting')
    expect((seen[1] as { status?: string }).status).toBe('complete')
  })

  it("off('voice-setup') 后帧不再可达（退订对称）", async () => {
    const sse = await import('../useSSE')
    const seen: unknown[] = []
    const handler = (d: unknown) => seen.push(d)
    sse.on('voice-setup', handler)
    sse.off('voice-setup', handler)

    sse.connectEvents()
    await until(() => bodies.length >= 1)
    bodies[0].push('event: voice-setup\ndata: {"status":"starting"}\n\n')
    await new Promise((r) => setTimeout(r, 50))
    expect(seen).toHaveLength(0)
  })
})
