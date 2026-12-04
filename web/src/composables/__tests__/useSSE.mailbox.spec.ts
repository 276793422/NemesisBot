import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'

// mailbox 事件族登记回归锁（2026-11-21 契约漂移修复，BUG-20261121-019）。
//
// 根因链：SMTP 落信 → 插件 notify_mail_in → post_agent.rs
// publish_global_event("mailbox.updated", …) 广播；发信回执走
// publish_global_event("mail.sent", …)（toast 提示 message_id）。
// MailboxView onSSE('mailbox.updated'/'mail.sent') 订阅都在，但 useSSE 的
// EVENT_TYPES 白名单漏登记这两个 type → 连接层从未为它们挂分发 → 落信列表
// 不实时刷新、回执 toast 永不出现（SSE 是 mailbox 唯一实时传输，无 WS push
// 兜底；voice-setup/expert-degraded 后第三例同族白名单坑）。
//
// 本 spec 钉住行为链：sse.on(type) 注册 → connectEvents → 事件帧到达 →
// handler 收到。白名单若再漏登记，分发不可达，本用例红。另钉白名单等价面：
// 名单外 type 不分发（旧 EventSource 只为名单内 type 挂 listener）。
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

describe('useSSE mailbox 事件族登记（白名单漏登记回归锁）', () => {
  it("mailbox.updated 帧可达已注册 handler（落信实时刷新链路通）", async () => {
    const sse = await import('../useSSE')
    const seen: unknown[] = []
    sse.on('mailbox.updated', (d) => seen.push(d))

    sse.connectEvents()
    await until(() => bodies.length >= 1)

    bodies[0].push('event: mailbox.updated\ndata: {"reason":"notify_mail_in","mailbox":"inbox"}\n\n')
    bodies[0].push('event: mailbox.updated\ndata: {"reason":"notify_mail_in","mailbox":"inbox"}\n\n')
    await until(() => seen.length >= 2)
    expect((seen[0] as { mailbox?: string }).mailbox).toBe('inbox')
  })

  it("mail.sent 帧可达已注册 handler（发信回执 toast 链路通）", async () => {
    const sse = await import('../useSSE')
    const seen: unknown[] = []
    sse.on('mail.sent', (d) => seen.push(d))

    sse.connectEvents()
    await until(() => bodies.length >= 1)
    bodies[0].push('event: mail.sent\ndata: {"message_id":"m-1","to":"a@b.c"}\n\n')
    await until(() => seen.length >= 1)
    expect((seen[0] as { message_id?: string }).message_id).toBe('m-1')
  })

  it('两类型退订对称（off 后帧不再可达）', async () => {
    const sse = await import('../useSSE')
    const seen: unknown[] = []
    const h1 = (d: unknown) => seen.push(d)
    const h2 = (d: unknown) => seen.push(d)
    sse.on('mailbox.updated', h1)
    sse.on('mail.sent', h2)
    sse.off('mailbox.updated', h1)
    sse.off('mail.sent', h2)

    sse.connectEvents()
    await until(() => bodies.length >= 1)
    bodies[0].push('event: mailbox.updated\ndata: {}\n\n')
    bodies[0].push('event: mail.sent\ndata: {}\n\n')
    await new Promise((r) => setTimeout(r, 50))
    expect(seen).toHaveLength(0)
  })

  it('白名单外 type 不分发（旧 EventSource 只为名单内 type 挂 listener 的等价面）', async () => {
    const sse = await import('../useSSE')
    const seen: unknown[] = []
    sse.on('totally-unknown-type', (d) => seen.push(d))

    sse.connectEvents()
    await until(() => bodies.length >= 1)
    bodies[0].push('event: totally-unknown-type\ndata: {"x":1}\n\n')
    await new Promise((r) => setTimeout(r, 50))
    expect(seen).toHaveLength(0)
  })
})
