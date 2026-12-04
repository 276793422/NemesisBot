// S26 回归钉（2026-12-02）：SSE 凭据载体从 URL query 迁到 X-Auth-Token 请求头。
//
// 旧形态：EventSource 无法携带自定义头，F1（2026-09-22 REST 统一鉴权）被迫
// 借 `?token=` query 载体；S26 起服务端 REST 面 query token 整体退役（零语义，
// 唯一下场 401），SSE 端点改 fetch-based —— X-Auth-Token 头带凭据（与
// httpGet 同源：useWebSocket 模块级 token，connect() 注入），localStorage
// 兜底浏览器手动登录路径。
//
// 事故背景（F1 跟进，2026-10-18）：autoLogin 认证链（插件窗口
// __DASHBOARD_TOKEN__ 注入 / URL hash token / 桌面 runtime 事件）曾从不写
// localStorage，SSE 只读 localStorage → 注入会话不带凭据 → REST 统一鉴权下
// 恒 401 → Logs 页「正在连接 SSE…」永挂（「WS 连上、SSE 401」现场指纹）。
// 内存优先 + localStorage 兜底的取值链沿用，本 spec 继续钉住。
//
// 另钉：401 fail-fast（EventSource 对非 200 的既见行为——不自动重试，
// readyState CLOSED）+ connectEvents() 重建可恢复（auth login 后同款路径）。

import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'

type FetchCall = { url: string; headers: Record<string, string> }

let fetchCalls: FetchCall[] = []
let responder: (call: FetchCall, attempt: number) => unknown

function fakeResponse(opts: { ok?: boolean; status?: number; contentType?: string } = {}) {
  // body 永不产出、永不关闭——挂住读循环，测试结束时 afterEach abort 收尾
  return {
    ok: opts.ok ?? true,
    status: opts.status ?? 200,
    headers: {
      get: (k: string) =>
        k.toLowerCase() === 'content-type' ? (opts.contentType ?? 'text/event-stream') : null,
    },
    body: new ReadableStream({ start() {} }),
  }
}

class FakeWebSocket {
  static instances: FakeWebSocket[] = []
  url: string
  readyState = 0
  onopen: ((ev?: unknown) => void) | null = null
  onclose: ((ev?: unknown) => void) | null = null
  onerror: ((ev?: unknown) => void) | null = null
  onmessage: ((ev?: unknown) => void) | null = null
  constructor(url: string) {
    this.url = url
    FakeWebSocket.instances.push(this)
  }
  send() {}
  close() {}
}

vi.mock('../../lib/appBase', () => ({
  apiUrl: (p: string) => `http://test.local${p}`,
  wsUrl: (p: string) => `ws://test.local${p}`,
}))
vi.mock('../../wsResponseHandler', () => ({ handleWSResponse: () => false, failAllPendingRequests: () => {} }))
vi.mock('../../useWSAPI', () => ({ initWSAPI: () => {} }))

async function until(cond: () => boolean, ms = 2000) {
  const deadline = Date.now() + ms
  while (!cond()) {
    if (Date.now() > deadline) throw new Error('condition not met within timeout')
    await new Promise((r) => setTimeout(r, 10))
  }
}

beforeEach(() => {
  vi.resetModules()
  fetchCalls = []
  responder = () => fakeResponse()
  vi.stubGlobal(
    'fetch',
    (async (url: unknown, init?: RequestInit) => {
      const call = { url: String(url), headers: (init?.headers ?? {}) as Record<string, string> }
      fetchCalls.push(call)
      return responder(call, fetchCalls.length)
    }) as unknown as typeof fetch,
  )
  vi.stubGlobal('WebSocket', FakeWebSocket as unknown as typeof WebSocket)
  localStorage.clear()
})

afterEach(async () => {
  const sse = await import('../useSSE')
  sse.disconnectEvents()
  vi.unstubAllGlobals()
})

describe('useSSE 凭据载体（query → 请求头，autoLogin 注入会话回归钉）', () => {
  it('connect 先注入内存 token（autoLogin 链序）→ 请求头带 X-Auth-Token，URL 零凭据', async () => {
    const ws = await import('../useWebSocket')
    const sse = await import('../useSSE')

    ws.connect(null, 'tok-abc') // auth.ts autoLogin：connect(null, testToken) 先于 connectEvents()
    sse.connectEvents()
    await until(() => fetchCalls.length >= 1)

    expect(fetchCalls[0].url).toBe('http://test.local/api/events/stream')
    expect(fetchCalls[0].headers['X-Auth-Token']).toBe('tok-abc')
    expect(fetchCalls[0].url).not.toContain('token=')
  })

  it('无 token 引导态：无凭据头、无 Last-Event-ID、URL 不带参数（对照：修复前 401 死循环形态）', async () => {
    const sse = await import('../useSSE')

    sse.connectEvents()
    await until(() => fetchCalls.length >= 1)

    expect(fetchCalls[0].url).toBe('http://test.local/api/events/stream')
    expect(fetchCalls[0].headers['X-Auth-Token']).toBeUndefined()
    expect(fetchCalls[0].headers['Last-Event-ID']).toBeUndefined()
  })

  it('内存 token 优先于 localStorage 残留（换号/登出残留不盖会话令牌）', async () => {
    const ws = await import('../useWebSocket')
    const sse = await import('../useSSE')

    localStorage.setItem('nemesisbot_auth_token', 'stale-local')
    ws.connect(null, 'tok-new')
    sse.connectEvents()
    await until(() => fetchCalls.length >= 1)

    expect(fetchCalls[0].headers['X-Auth-Token']).toBe('tok-new')
    expect(fetchCalls[0].url).not.toContain('stale-local')
  })

  it('localStorage 兜底（浏览器手动登录路径既有行为不变）', async () => {
    const sse = await import('../useSSE')

    localStorage.setItem('nemesisbot_auth_token', 'tok-local')
    sse.connectEvents()
    await until(() => fetchCalls.length >= 1)

    expect(fetchCalls[0].headers['X-Auth-Token']).toBe('tok-local')
  })

  it('token 保留字符原样进头（头载体不经 URL 编码——旧 ?token= 形态是 a%20b%26c%3Dd）', async () => {
    const ws = await import('../useWebSocket')
    const sse = await import('../useSSE')

    ws.connect(null, 'a b&c=d')
    sse.connectEvents()
    await until(() => fetchCalls.length >= 1)

    expect(fetchCalls[0].headers['X-Auth-Token']).toBe('a b&c=d')
  })

  it('401 fail-fast：不自动重试（fetch 恒 1 次）、readyState CLOSED；connectEvents 重建可恢复', async () => {
    responder = () => fakeResponse({ ok: false, status: 401, contentType: 'text/plain' })
    const sse = await import('../useSSE')

    sse.connectEvents()
    await until(() => fetchCalls.length >= 1)
    // 若实现错成自动重试，这段等待会长出第二次调用
    await new Promise((r) => setTimeout(r, 150))
    expect(fetchCalls.length).toBe(1)
    expect(sse.sseReadyState()).toBe(2)

    responder = () => fakeResponse() // 凭据就位（auth login 后的同款重建路径）
    sse.connectEvents()
    await until(() => fetchCalls.length >= 2)
    expect(sse.sseReadyState()).toBe(1)
  })
})
