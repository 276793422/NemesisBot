import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach } from 'vitest'

// BUG-20261129-039 回归锁：log-event seq = (boot_unix_ms << 20) + counter
// ≈ 1.9e18，远超 JS Number.MAX_SAFE_INTEGER（2^53 ≈ 9.0e15）。double 在
// 该量级 ulp=256，相邻 seq（逐 1 递增）经 JSON.parse 碰撞为同一个 number
// ——旧实现 maxSeqSeen 用 number 去重（seq <= maxSeqSeen → drop），真机
// 量级下每个 256 窗口只放行 1 帧，~255/256 的 live 日志被当「重复」静默
// 丢弃。修复 = seq 以字符串过线（后端 /api/logs + SSE 桥均 to_string），
// 前端 normalizeSeq 归一 + cmpSeq（位数优先字典序）精确比较。
//
// 用例：
// 1. 字符串 seq（修复后线格式）：真机量级下同 256 窗口 300 连发全数显示；
// 2. 字符串 seq 去重仍生效：迟到/重放旧 seq 帧不入列；
// 3. number 形态容忍（兼容旧线格式/模拟数据）：小值照常去重工作。

const sseHandlers = new Map<string, (data?: unknown) => void>()
vi.mock('../../../composables/useSSE', () => ({
  on: vi.fn((type: string, handler: (data?: unknown) => void) => {
    sseHandlers.set(type, handler)
  }),
  off: vi.fn((type: string) => {
    sseHandlers.delete(type)
  }),
  connectEvents: vi.fn(),
  sseReadyState: vi.fn(() => 1),
}))

const fetchCalls: string[] = []
// 每次调用的响应页（按调用序消费；耗尽后重复最后一页）
let historyPages: Array<Array<Record<string, unknown>>> = []
const authedFetchMock = vi.fn((...args: any[]) => {
  fetchCalls.push(String(args[0]))
  const idx = Math.min(fetchCalls.length - 1, historyPages.length - 1)
  const page = historyPages[idx] ?? []
  return Promise.resolve({
    ok: true,
    json: () => Promise.resolve({ entries: page }),
  })
})
vi.mock('../../../lib/authFetch', () => ({
  authedFetch: (...args: any[]) => authedFetchMock(...args),
}))

import EventStream from '../EventStream.vue'

// 十进制数字串 +1（纯字符串算术——seq 域超出 number 精确域，测试也不借道）
function addOne(dec: string): string {
  const a = dec.split('')
  let i = a.length - 1
  while (i >= 0 && a[i] === '9') {
    a[i] = '0'
    i--
  }
  if (i < 0) a.unshift('1')
  else a[i] = String(Number(a[i]) + 1)
  return a.join('')
}

function strEntry(seq: string, message: string) {
  return {
    seq,
    level: 'INFO',
    source: 'general',
    component: 'test_comp',
    message,
    timestamp: '2026-11-29T00:00:00+08:00',
    file: '',
    line: 0,
    fields: {},
  }
}

function numEntry(seq: number, message: string) {
  return { ...strEntry(String(seq), message), seq }
}

function fire(type: string, data?: unknown) {
  const h = sseHandlers.get(type)
  if (!h) throw new Error(`no SSE handler registered for ${type}`)
  h(data)
}

beforeEach(() => {
  sseHandlers.clear()
  fetchCalls.length = 0
  historyPages = []
  authedFetchMock.mockClear()
  authedFetchMock.mockImplementation((...args: any[]) => {
    fetchCalls.push(String(args[0]))
    const idx = Math.min(fetchCalls.length - 1, historyPages.length - 1)
    const page = historyPages[idx] ?? []
    return Promise.resolve({
      ok: true,
      json: () => Promise.resolve({ entries: page }),
    })
  })
})

describe('EventStream seq 跨语言精度（BUG-20261129-039）', () => {
  it('字符串 seq：真机量级同 256 窗口 300 连发全数显示', async () => {
    // base = 1,883,500,000,000,000,000（≈ boot_ms<<20，19 位 > 2^53）
    const base = '1883500000000000000'
    const hist = [base, addOne(base), addOne(addOne(base))].map((s, i) =>
      strEntry(s, `old-${i}`)
    )
    historyPages = [hist]
    const wrapper = mount(EventStream)
    await flushPromises()
    expect((wrapper.vm as any).entries.length).toBe(3)

    // 300 帧连发：base+3..+302 —— 真机量级下全部落在同一个 double 窗口
    // （ulp=256）。修复后逐帧精确比较，300 帧全数入列不丢帧。
    let s = hist[hist.length - 1].seq as string
    for (let k = 0; k < 300; k++) {
      s = addOne(s)
      fire('log', strEntry(s, `live-${k}`))
    }
    await flushPromises()
    const entries = (wrapper.vm as any).entries
    expect(entries.length).toBe(303)
    expect(entries[302].message).toBe('live-299')

    wrapper.unmount()
  })

  it('字符串 seq 去重仍生效：旧 seq 帧（≤ maxSeqSeen）不入列', async () => {
    const base = '1883500000000000000'
    let s = base
    const hist: Array<Record<string, unknown>> = []
    for (let i = 0; i < 5; i++) {
      hist.push(strEntry(s, `old-${i}`))
      s = addOne(s)
    }
    // hist seqs: base..base+4；maxSeqSeen = base+4
    historyPages = [hist]
    const wrapper = mount(EventStream)
    await flushPromises()
    expect((wrapper.vm as any).entries.length).toBe(5)

    fire('log', strEntry(s, 'live-next')) // base+5 → 接受
    fire('log', strEntry(addOne(base), 'replay-mid')) // base+1 < max → 丢弃
    fire('log', strEntry(hist[4].seq as string, 'replay-max')) // == max → 丢弃
    await flushPromises()
    const entries = (wrapper.vm as any).entries
    expect(entries.length).toBe(6)
    expect(entries[5].message).toBe('live-next')

    wrapper.unmount()
  })

  it('number 形态容忍：小值 seq 照常去重（兼容旧线格式/模拟数据）', async () => {
    historyPages = [[numEntry(10, 'old-10'), numEntry(11, 'old-11')]]
    const wrapper = mount(EventStream)
    await flushPromises()
    expect((wrapper.vm as any).entries.length).toBe(2)

    fire('log', numEntry(15, 'live-15'))
    fire('log', numEntry(12, 'replayed-12'))
    await flushPromises()
    const entries = (wrapper.vm as any).entries
    expect(entries.length).toBe(3)
    expect(entries[2].message).toBe('live-15')

    wrapper.unmount()
  })

  it('前导零归一：同值异形视为同一 seq，cmpSeq 无前导零前提由入口守卫（BUG-20261129-040）', async () => {
    // 修复前 normalizeSeq 放行 "0077" 原样（4 位）→ maxSeqSeen="0077"；
    // 后续真实 seq "78"（2 位、数值 78>77）被 cmpSeq 位数优先误判为旧帧
    // 丢弃——前导零输入直接打破比较器前提。修复后入口归一 "0077"→"77"，
    // "78" 正常放行；且 "007" 与 "7" 归一后同串，同值异形去重成立。
    historyPages = [[strEntry('0077', 'old-padded')]]
    const wrapper = mount(EventStream)
    await flushPromises()
    expect((wrapper.vm as any).entries.length).toBe(1)

    fire('log', strEntry('0077', 'replay-same-value-different-form')) // 同值异形 → 去重
    fire('log', strEntry('78', 'live-next')) // 数值 78 > 77 → 必须接受（修复前被误丢）
    await flushPromises()
    const entries = (wrapper.vm as any).entries
    expect(entries.length).toBe(2)
    expect(entries[1].message).toBe('live-next')

    wrapper.unmount()
  })
})
