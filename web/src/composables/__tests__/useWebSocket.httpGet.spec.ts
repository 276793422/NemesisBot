// S26 回归钉（2026-12-02）：httpGet 的凭据载体 = X-Auth-Token 请求头。
// query token 退役后这里是 REST 取数的头载体单点（projection 状态栏等消费），
// 取值链内存优先 + localStorage 兜底（与 useSSE 同口径——浏览器手动登录
// 路径的预连接取数也要能过闸）。URL 恒净。

import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'

let fetchCalls: Array<{ url: string; headers: Record<string, string> }>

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

beforeEach(() => {
  vi.resetModules()
  fetchCalls = []
  vi.stubGlobal(
    'fetch',
    (async (url: unknown, init?: RequestInit) => {
      fetchCalls.push({ url: String(url), headers: (init?.headers ?? {}) as Record<string, string> })
      return {
        ok: true,
        status: 200,
        json: async () => ({}),
        url: String(url),
        headers: (init?.headers ?? {}) as Record<string, string>,
      }
    }) as unknown as typeof fetch,
  )
  vi.stubGlobal('WebSocket', FakeWebSocket as unknown as typeof WebSocket)
  localStorage.clear()
})

afterEach(() => {
  vi.unstubAllGlobals()
})

describe('useWebSocket.httpGet 头载体（query token 退役回归钉）', () => {
  it('connect 注入内存 token → X-Auth-Token 头带该值，URL 无 query', async () => {
    const mod = await import('../useWebSocket')
    mod.connect(null, 'tok-h1')
    await mod.httpGet('/api/status')

    expect(fetchCalls[0].url).toBe('http://test.local/api/status')
    expect(fetchCalls[0].headers['X-Auth-Token']).toBe('tok-h1')
    expect(fetchCalls[0].url).not.toContain('token=')
  })

  it('无 token 无 localStorage → 无凭据头（引导态既有形态）', async () => {
    const mod = await import('../useWebSocket')
    await mod.httpGet('/api/status')
    expect(fetchCalls[0].headers['X-Auth-Token']).toBeUndefined()
  })

  it('localStorage 兜底（浏览器手动登录路径的预连接取数能过闸）', async () => {
    const mod = await import('../useWebSocket')
    localStorage.setItem('nemesisbot_auth_token', 'tok-local')
    await mod.httpGet('/api/status')
    expect(fetchCalls[0].headers['X-Auth-Token']).toBe('tok-local')
  })

  it('内存 token 优先于 localStorage 残留（token 轮换后不取旧值）', async () => {
    const mod = await import('../useWebSocket')
    localStorage.setItem('nemesisbot_auth_token', 'stale-local')
    mod.connect(null, 'tok-new')
    await mod.httpGet('/api/status')
    expect(fetchCalls[0].headers['X-Auth-Token']).toBe('tok-new')
  })

  it('!ok 抛 HTTP 状态（消费方 catch 兜底语义不变）', async () => {
    const mod = await import('../useWebSocket')
    vi.stubGlobal(
      'fetch',
      (async () => ({ ok: false, status: 401, json: async () => ({}) })) as unknown as typeof fetch,
    )
    await expect(mod.httpGet('/api/status')).rejects.toThrow('HTTP 401')
  })
})
