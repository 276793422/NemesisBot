import { mount, flushPromises, type VueWrapper } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'

// 通用插件 UI shell（PluginUiShell）spec：manifest 驱动导航 + 装载前作用域
// cookie 预植 + 页面发起的票据握手。
//
// 背景（实机浏览器首载抓到的宿主缺陷）：插件页面文档与页面子资源
// （framework.css / framework.js）是浏览器导航 / <link> / <script> 请求，
// 带不了自定义头；正式态（auth_token 非空）资源闸只认 dashboard token 头
// 或本插件作用域 cookie，而 cookie 是 HttpOnly、只能由票据兑换下发，兑换
// 又要页面 JS 先跑起来——页面 JS 自己就在被闸的资源里。先有鸡先有蛋：
// 壳在给 iframe 赋 src 之前，用 Dashboard 会话领一枚票据代为兑换，只为让
// 响应的 Set-Cookie 落进同源 cookie jar。页面自己的凭据仍走页面发起的
// 握手（npui-ready → 新票据 → 页面自己兑换）——壳不经手页面凭据。

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
}))

const authedFetchMock = vi.fn()
vi.mock('../../lib/authFetch', () => ({
  authedFetch: (...args: any[]) => authedFetchMock(...args),
}))

import PluginUiShell from '../PluginUiShell.vue'
import { useTheme } from '../../composables/useTheme'

const PLUGIN = 'plugin_gouchen'
const MANIFEST = {
  plugin: PLUGIN,
  title: '勾陈上宫天皇大帝系统',
  version: '0.4.0',
  sections: [
    { id: 'overview', label: '总览', icon: '◎', group: '', entry: true },
    { id: 'analysis', label: '研判工作台', icon: '◇', group: '工作台', entry: false },
    { id: 'asset', label: '现场件', icon: '▣', group: '工作台', entry: false },
    { id: 'action', label: '行动面板', icon: '▶', group: '', entry: false },
    { id: 'settings', label: '设置', icon: '⚙', group: '', entry: false },
  ],
}
const LABELS = ['◎总览', '◇研判工作台', '▣现场件', '▶行动面板', '⚙设置']

let ticketSeq = 0
beforeEach(() => {
  ticketSeq = 0
  requestMock.mockReset().mockImplementation((m: string, cmd: string) => okRequest(m, cmd))
  authedFetchMock.mockReset().mockResolvedValue({ ok: true })
})

afterEach(() => {
  // useTheme 是模块级单例（跨用例存活）——归位，不外溢到后续用例。
  useTheme().setTheme('dark')
  document.body.innerHTML = ''
})

function okRequest(m: string, cmd: string, data?: any): Promise<any> {
  if (m === 'plugins.ui' && cmd === 'list') return Promise.resolve({ plugins: [MANIFEST] })
  if (m === 'plugins.ui' && cmd === 'ticket') {
    return Promise.resolve({ ticket: `t-${++ticketSeq}`, ttl_secs: 60 })
  }
  return Promise.reject(new Error(`unexpected ${m}.${cmd}`))
}

function deferred<T>() {
  let resolve!: (v: T) => void
  let reject!: (e: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

function ticketCalls(): any[] {
  return requestMock.mock.calls.filter((c) => c[0] === 'plugins.ui' && c[1] === 'ticket')
}
function exchangeBodies(): any[] {
  return authedFetchMock.mock.calls.map((c) => JSON.parse(c[1].body))
}

async function mountShell() {
  const w = mount(PluginUiShell, { props: { plugin: PLUGIN }, attachTo: document.body })
  await flushPromises()
  return w
}

function frameSrc(w: VueWrapper<any>): string {
  return w.find('iframe').attributes('src') ?? ''
}

/** 模拟 iframe 页面 postMessage 出来的 `npui-ready`（source 可指定）。 */
function postReady(source: unknown, plugin?: string) {
  const ev = new MessageEvent('message', { data: { type: 'npui-ready', plugin } })
  Object.defineProperty(ev, 'source', { value: source })
  window.dispatchEvent(ev)
}

describe('PluginUiShell 装载前作用域 cookie 预植', () => {
  it('导航角标：badge 非空分区渲染 chip，空 badge 分区不渲染', async () => {
    const badged = {
      ...MANIFEST,
      sections: [
        { id: 'web_action', label: '攻击行动', icon: '⚔', group: 'WEB', badge: '三', entry: false },
        { id: 'web_flag', label: '得分物', icon: '⚑', group: 'WEB', badge: '', entry: false },
      ],
    }
    requestMock.mockImplementation((m: string, cmd: string) => {
      if (m === 'plugins.ui' && cmd === 'list') return Promise.resolve({ plugins: [badged] })
      if (m === 'plugins.ui' && cmd === 'ticket') {
        return Promise.resolve({ ticket: `t-${++ticketSeq}`, ttl_secs: 60 })
      }
      return Promise.reject(new Error(`unexpected ${m}.${cmd}`))
    })
    const w = await mountShell()
    const items = w.findAll('.pui-item')
    expect(items).toHaveLength(2)
    expect(items[0].find('.pui-badge').text()).toBe('三')
    expect(items[1].find('.pui-badge').exists()).toBe(false)
    w.unmount()
  })

  it('首载：导航照画，但兑换完成后才给 iframe src；兑换用 Dashboard 会话领的票', async () => {
    const exch = deferred<{ ok: boolean }>()
    authedFetchMock.mockReturnValue(exch.promise)
    const w = await mountShell()
    // 清单已到、导航已画；预植未完成 → iframe 尚不存在
    expect(w.findAll('.pui-item').map((b) => b.text())).toEqual(LABELS)
    expect(w.find('.pui-item.active').text()).toBe('◎总览')
    expect(w.find('iframe').exists()).toBe(false)

    // 代兑换：本插件兑换端点 + POST 票据本体
    expect(authedFetchMock).toHaveBeenCalledTimes(1)
    const [url, init] = authedFetchMock.mock.calls[0] as [string, RequestInit]
    expect(url).toBe(`/api/plugins/${PLUGIN}/ui/exchange`)
    expect(init.method).toBe('POST')
    expect(JSON.parse(init.body as string)).toEqual({ ticket: 't-1' })

    exch.resolve({ ok: true })
    await flushPromises()
    expect(w.find('iframe').exists()).toBe(true)
    expect(frameSrc(w)).toBe(
      `/plugins/${PLUGIN}/ui/index.html?v=0.4.0&theme=dark#/overview`,
    )
    // 此刻页面握手尚未发生：全程只领过预植那一张票
    expect(ticketCalls()).toHaveLength(1)
    expect(ticketCalls()[0][2]).toEqual({ plugin: PLUGIN })
    w.unmount()
  })

  it('预植兑换非 2xx：不阻断装载（iframe 照常出现，如实呈现服务端拒绝）', async () => {
    authedFetchMock.mockResolvedValue({ ok: false })
    const w = await mountShell()
    expect(w.find('iframe').exists()).toBe(true)
    expect(frameSrc(w)).toContain('#/overview')
    w.unmount()
  })

  it('预植兑换抛异常（网络断）：不阻断装载', async () => {
    authedFetchMock.mockRejectedValue(new Error('network down'))
    const w = await mountShell()
    expect(w.find('iframe').exists()).toBe(true)
    w.unmount()
  })

  it('预植领票失败（WS 未就绪）：不阻断装载', async () => {
    requestMock.mockImplementation((m: string, cmd: string) => {
      if (cmd === 'ticket') return Promise.reject('WS not initialized')
      return okRequest(m, cmd)
    })
    const w = await mountShell()
    expect(w.find('iframe').exists()).toBe(true)
    expect(authedFetchMock).not.toHaveBeenCalled()
    w.unmount()
  })
})

describe('PluginUiShell 页面发起的票据握手', () => {
  it('iframe 发 npui-ready → 领【新】票据 postMessage 回 iframe 窗口（同源 origin）', async () => {
    const w = await mountShell()
    const win = (w.find('iframe').element as HTMLIFrameElement).contentWindow!
    const post = vi.spyOn(win, 'postMessage')
    postReady(win, PLUGIN)
    await flushPromises()

    // 第 1 张票预植用了；握手是另领的第 2 张——不复用、不省略
    expect(ticketCalls()).toHaveLength(2)
    expect(exchangeBodies()).toEqual([{ ticket: 't-1' }]) // 壳只代兑换过预植那张
    expect(post).toHaveBeenCalledTimes(1)
    expect(post.mock.calls[0][0]).toEqual({ type: 'npui-ticket', ticket: 't-2' })
    expect(post.mock.calls[0][1]).toBe(window.location.origin)
    w.unmount()
  })

  it('npui-ready 的 source 不是自家 iframe → 忽略（不领票）', async () => {
    const w = await mountShell()
    postReady(window, PLUGIN) // 顶层窗口冒充
    await flushPromises()
    expect(ticketCalls()).toHaveLength(1) // 仅预植那张
    w.unmount()
  })

  it('npui-ready 自报插件名不符 → 忽略', async () => {
    const w = await mountShell()
    const win = (w.find('iframe').element as HTMLIFrameElement).contentWindow!
    postReady(win, 'plugin_other')
    await flushPromises()
    expect(ticketCalls()).toHaveLength(1)
    w.unmount()
  })

  it('非 npui-ready 类型的消息 → 忽略', async () => {
    const w = await mountShell()
    const win = (w.find('iframe').element as HTMLIFrameElement).contentWindow!
    postReady(win, PLUGIN)
    const ev = new MessageEvent('message', { data: { type: 'npui-ticket', ticket: 'x' } })
    Object.defineProperty(ev, 'source', { value: win })
    window.dispatchEvent(ev)
    await flushPromises()
    expect(ticketCalls()).toHaveLength(2) // 预植 + 一次握手，没有第三次
    w.unmount()
  })
})

describe('PluginUiShell 分区切换 / 主题', () => {
  it('分区切换：再预植一次，再按新 hash 重载；兑换完成前旧页面留在屏上（不闪白）', async () => {
    const w = await mountShell()
    expect(frameSrc(w)).toContain('#/overview')

    const exch2 = deferred<{ ok: boolean }>()
    authedFetchMock.mockReturnValueOnce(exch2.promise)
    await w.findAll('.pui-item')[1].trigger('click') // 研判工作台
    await flushPromises()
    // 导航高亮即时；iframe 仍停在旧分区（预植在途）
    expect(w.find('.pui-item.active').text()).toBe('◇研判工作台')
    expect(frameSrc(w)).toContain('#/overview')

    exch2.resolve({ ok: true })
    await flushPromises()
    expect(frameSrc(w)).toBe(`/plugins/${PLUGIN}/ui/index.html?v=0.4.0&theme=dark#/analysis`)
    expect(exchangeBodies()).toEqual([{ ticket: 't-1' }, { ticket: 't-2' }])
    w.unmount()
  })

  it('分区切换：iframe 元素整体替换（真浏览器 fragment-only src 变化不重载文档，必须靠 key 强制重挂）', async () => {
    const w = await mountShell()
    const before = w.find('iframe').element
    await w.findAll('.pui-item')[1].trigger('click') // 研判工作台
    await flushPromises()
    expect(frameSrc(w)).toContain('#/analysis')
    // 元素身份必须换新：只补 src 属性时 hash 通道变化是浏览器同文档
    // fragment 导航（不重载、旧页面原地不动），分区切换会静默失效。
    expect(w.find('iframe').element).not.toBe(before)
    w.unmount()
  })

  it('连点两个分区：最后一次操作说了算（在途的那次作废）', async () => {
    const w = await mountShell()
    const exchA = deferred<{ ok: boolean }>()
    const exchB = deferred<{ ok: boolean }>()
    authedFetchMock.mockReturnValueOnce(exchA.promise).mockReturnValueOnce(exchB.promise)
    const items = w.findAll('.pui-item')
    await items[1].trigger('click') // 研判工作台
    await items[2].trigger('click') // 现场件
    await flushPromises()
    expect(authedFetchMock).toHaveBeenCalledTimes(3) // 预植 + 两次切换各一

    exchA.resolve({ ok: true })
    await flushPromises()
    expect(frameSrc(w)).toContain('#/overview') // 第一次切换已作废

    exchB.resolve({ ok: true })
    await flushPromises()
    expect(frameSrc(w)).toContain('#/asset')
    w.unmount()
  })

  it('点当前分区：不重载', async () => {
    const w = await mountShell()
    await w.findAll('.pui-item')[0].trigger('click')
    await flushPromises()
    expect(authedFetchMock).toHaveBeenCalledTimes(1)
    w.unmount()
  })

  it('运行中切主题：按当前分区重载，theme 参数随之更新', async () => {
    const w = await mountShell()
    await w.findAll('.pui-item')[3].trigger('click') // 行动面板
    await flushPromises()
    expect(frameSrc(w)).toContain('#/action')

    authedFetchMock.mockClear()
    useTheme().setTheme('light')
    await flushPromises()
    expect(authedFetchMock).toHaveBeenCalledTimes(1) // 重载同样先预植
    expect(frameSrc(w)).toBe(`/plugins/${PLUGIN}/ui/index.html?v=0.4.0&theme=light#/action`)
    w.unmount()
  })
})

describe('PluginUiShell 空态', () => {
  it('插件不在册：空态卡 + 不预植（没有无谓的兑换）', async () => {
    requestMock.mockImplementation((m: string, cmd: string) =>
      cmd === 'list' ? Promise.resolve({ plugins: [] }) : Promise.reject(new Error('x')),
    )
    const w = await mountShell()
    const empty = w.find('.pui-empty')
    expect(empty.exists()).toBe(true)
    expect(empty.text()).toContain('插件页面不可用')
    expect(empty.text()).toContain(PLUGIN)
    expect(w.find('iframe').exists()).toBe(false)
    expect(ticketCalls()).toHaveLength(0)
    expect(authedFetchMock).not.toHaveBeenCalled()
    w.unmount()
  })

  it('清单查询失败（网关不可达）：如实提示，不预植', async () => {
    requestMock.mockImplementation(() => Promise.reject(new Error('gateway unreachable')))
    const w = await mountShell()
    expect(w.find('.pui-empty').text()).toContain('plugins.ui.list 查询失败')
    expect(authedFetchMock).not.toHaveBeenCalled()
    w.unmount()
  })
})

// select() 页内分区导航契约（GCUI.navigate 接管）——子标签切换慢的根因修复
// 面：v1 每次切换整页重载 iframe（:key 绑 src → 元素替换）+ 完整握手重放
// （预植 cookie + 票据 + 兑换 + WS + SSE 重连），健康链路也要 1s+。修复 =
// 页面自证在场即接管：select() 先探测 contentWindow.GCUI.navigate，接管成功
// → 同文档 hash 导航（桥/WS/SSE 全存活，零网络零重载）；返回 false（页面
// 拒管该分区）或页面无 GCUI（旧插件页 / iframe 未装载完）→ 回落 v1 整页
// 重载。jsdom 里 iframe 文档为空、contentWindow 无 GCUI，回落路径由上面
// 「分区切换 / 主题」组覆盖；本组手工注入 GCUI 钉死三路裁决。
describe('PluginUiShell select 页内分区导航契约（GCUI.navigate 接管）', () => {
  function frameWindow(w: VueWrapper<any>): any {
    return (w.find('iframe').element as HTMLIFrameElement).contentWindow
  }

  it('GCUI.navigate 接管：同文档 hash 导航——iframeSrc 不变、零预植零票据', async () => {
    const w = await mountShell()
    expect(ticketCalls()).toHaveLength(1) // 首载预植那张
    const nav = vi.fn(() => true)
    ;(frameWindow(w) as any).GCUI = { navigate: nav }
    const srcBefore = frameSrc(w)
    const elBefore = w.find('iframe').element

    await w.findAll('.pui-item')[3].trigger('click') // 行动面板
    await flushPromises()

    expect(nav).toHaveBeenCalledTimes(1)
    expect(nav).toHaveBeenCalledWith('action')
    expect(w.find('.pui-item.active').text()).toBe('▶行动面板')
    // src 不变 = :key 不变 = iframe 元素原地不动（不重载不握手重放）
    expect(frameSrc(w)).toBe(srcBefore)
    expect(w.find('iframe').element).toBe(elBefore)
    // 接管路径零网络：没有第二次预植、没有第二次票据
    expect(authedFetchMock).toHaveBeenCalledTimes(1)
    expect(ticketCalls()).toHaveLength(1)
    w.unmount()
  })

  it('navigate 返回 false（页面拒管该分区）：回落整页重载（先预植）', async () => {
    const w = await mountShell()
    const nav = vi.fn(() => false)
    ;(frameWindow(w) as any).GCUI = { navigate: nav }

    await w.findAll('.pui-item')[3].trigger('click')
    await flushPromises()

    expect(nav).toHaveBeenCalledWith('action')
    expect(frameSrc(w)).toBe(`/plugins/${PLUGIN}/ui/index.html?v=0.4.0&theme=dark#/action`)
    expect(authedFetchMock).toHaveBeenCalledTimes(2) // 首载 + 回落各预植一次
    w.unmount()
  })

  it('页面无 GCUI（旧插件页）：回落整页重载（v1 行为不变）', async () => {
    const w = await mountShell()
    expect((frameWindow(w) as any).GCUI).toBeUndefined()

    await w.findAll('.pui-item')[3].trigger('click')
    await flushPromises()

    expect(frameSrc(w)).toContain('#/action')
    w.unmount()
  })
})
