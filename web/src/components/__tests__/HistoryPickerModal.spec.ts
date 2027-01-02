import { describe, it, expect, vi, beforeEach } from 'vitest'
import { setActivePinia, createPinia } from 'pinia'
import { mount, flushPromises, DOMWrapper } from '@vue/test-utils'

// 历史重发浮层（2027-01-02；同日晚改版：更名「历史重发」+ 浏览列表
// role:'user' 后端过滤——AI 行无重发语义）：分页浏览（独立游标）、系统
// 注记行过滤 + 计数、两动作上抛（填入覆盖 / 直接重发）、键盘流、FTS 搜索
// 态切换（上下文窗口保留全量、AI 行只读）、带图行 chip、游标隔离（绝不
// 写 chat store 的 oldestIndex）。
// WSAPI 打桩（request(module, cmd, data) 按命令分流回放夹具）；Teleport
// 到 body，DOM 断言走 document 查询。

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  // initWSAPI 保留：useWebSocket 顶层初始化（auth store import 链会拉起）。
  useWSAPI: () => ({ request: requestMock }),
  initWSAPI: vi.fn(),
}))

const toastMock = { success: vi.fn(), error: vi.fn(), warn: vi.fn(), info: vi.fn() }
vi.mock('../../composables/useToast', () => ({
  useToast: () => toastMock,
}))

import HistoryPickerModal from '../chat/HistoryPickerModal.vue'
import { useChatStore } from '../../stores/chat'

const q = (sel: string) => new DOMWrapper(document.querySelector(sel))
const qa = (sel: string) => [...document.querySelectorAll(sel)].map(el => new DOMWrapper(el))

/** 会话行夹具（与后端 project_message_row 投影同形：camelCase 键）。 */
function row(over: Record<string, unknown> = {}) {
  return {
    role: 'user',
    content: 'hello',
    ts: '2027-01-02T10:00:00Z',
    ...over,
  }
}

/** 首页夹具：**后端 wire 序（旧到新文件序）+ role:'user' 过滤后形态**——
 *  assistant/system 行已被后端滤掉（不出现在响应里），组件显示层倒序
 *  渲染（新到旧）。一条 systemNotice 注入行（role=user 带标记，后端照
 *  回、前端滤）+ 两条可见行。 */
function firstPageFixture() {
  return {
    session_id: 's1',
    messages: [
      row({ content: 'system notice row', systemNotice: 'bg_done', ts: '2027-01-02T09:59:00Z' }),
      row({
        content: '[steer] 注入行',
        steer: true,
        channel: 'feishu',
        ts: '2027-01-02T10:00:00Z',
      }),
      row({ content: 'with picture', images: ['C:/uploads/a.png', 'C:/uploads/b.png'], ts: '2027-01-02T10:01:00Z' }),
    ],
    total: 3,
    hasMore: true,
    oldestIndex: 0,
  }
}

beforeEach(() => {
  setActivePinia(createPinia())
  requestMock.mockReset()
  toastMock.success.mockClear()
  toastMock.error.mockClear()
  toastMock.warn.mockClear()
  document.body.innerHTML = ''
})

/** 挂载浮层（sessionId=s1），回放首页夹具，flush 后返回 wrapper。 */
async function mountPicker() {
  requestMock.mockImplementation((_m: string, cmd: string, _d: any) => {
    if (cmd === 'messages') return Promise.resolve(firstPageFixture())
    return Promise.reject(new Error(`unexpected cmd ${cmd}`))
  })
  const w = mount(HistoryPickerModal, { props: { sessionId: 's1' }, attachTo: document.body })
  await flushPromises()
  return w
}

describe('HistoryPickerModal', () => {
  it('打开即拉首页（带 role:user 过滤）并渲染新到旧行，注入行被过滤且计数', async () => {
    await mountPicker()
    expect(q('.hp-title').text()).toBe('历史重发')
    const bodies = qa('.hp-row .hp-row-body').map(w2 => w2.text())
    // systemNotice 注入行不出现；顺序=新到旧；AI 行已被后端 role 过滤，
    // 响应里根本没有（夹具即过滤后形态）。
    expect(bodies).toEqual(['with picture', '[steer] 注入行'])
    expect(q('.hp-meta').text()).toContain('系统注记 1 条未显示')
    expect(requestMock).toHaveBeenCalledWith(
      'sessions', 'messages',
      expect.objectContaining({ session_id: 's1', limit: 50, role: 'user' }),
      15000,
    )
  })

  it('带图行渲染图片 chip（张数 + 文件名）与徽标（steer/通道）', async () => {
    await mountPicker()
    const chips = qa('.hp-badge-img').map(w2 => w2.text())
    expect(chips.some(t => t.includes('×2') && t.includes('a.png'))).toBe(true)
    const badges = qa('.hp-row .hp-row-head').map(w2 => w2.text())
    expect(badges.some(t => t.includes('⚡插队'))).toBe(true)
    expect(badges.some(t => t.includes('feishu'))).toBe(true)
  })

  it('双击行=填入（覆盖语义 payload 上抛）', async () => {
    const w = await mountPicker()
    const rows = qa('.hp-row')
    await rows[0].trigger('dblclick')
    expect(w.emitted('fill')).toEqual([
      [{ content: 'with picture', images: ['C:/uploads/a.png', 'C:/uploads/b.png'] }],
    ])
    w.unmount()
  })

  it('键盘流：↑↓ 移动高亮，Enter 填入，Ctrl+Enter 直发，Esc 关闭', async () => {
    const w = await mountPicker()
    const panel = q('.hp-panel')
    // ↓ 一次（初值 -1）→ 高亮第 1 行（with picture，新到旧首行）。
    await panel.trigger('keydown', { key: 'ArrowDown' })
    expect(qa('.hp-row')[0].classes()).toContain('active')
    await panel.trigger('keydown', { key: 'Enter' })
    expect(w.emitted('fill')?.length).toBe(1)
    expect(w.emitted('send')).toBeUndefined()
    await panel.trigger('keydown', { key: 'Enter', ctrlKey: true })
    expect(w.emitted('send')).toEqual([
      [{ content: 'with picture', images: ['C:/uploads/a.png', 'C:/uploads/b.png'] }],
    ])
    await panel.trigger('keydown', { key: 'Escape' })
    expect(w.emitted('close')?.length).toBe(1)
    w.unmount()
  })

  it('滚动到底自动翻更早页（独立游标 before_index=oldestIndex）', async () => {
    requestMock.mockImplementation((_m: string, cmd: string, d: any) => {
      if (cmd !== 'messages') return Promise.reject(new Error('unexpected'))
      if (d.before_index === undefined) {
        return Promise.resolve({
          session_id: 's1',
          messages: [row({ content: 'p1-new' })],
          total: 2, hasMore: true, oldestIndex: 1,
        })
      }
      return Promise.resolve({
        session_id: 's1',
        messages: [row({ content: 'p2-old' })],
        total: 2, hasMore: false, oldestIndex: 0,
      })
    })
    mount(HistoryPickerModal, { props: { sessionId: 's1' }, attachTo: document.body })
    await flushPromises()
    expect(qa('.hp-row-body').map(w2 => w2.text())).toEqual(['p1-new'])
    const list = q('.hp-list')
    Object.defineProperty(list.element, 'scrollHeight', { value: 500, configurable: true })
    Object.defineProperty(list.element, 'clientHeight', { value: 100, configurable: true })
    list.element.scrollTop = 400
    await list.trigger('scroll')
    await flushPromises()
    expect(requestMock).toHaveBeenCalledWith(
      'sessions', 'messages',
      expect.objectContaining({ before_index: 1, limit: 50, role: 'user' }),
      15000,
    )
    expect(qa('.hp-row-body').map(w2 => w2.text())).toEqual(['p1-new', 'p2-old'])
  })

  it('FTS：回车搜索→命中列表；点「查看上下文」拉窗口进浏览态；Esc 回浏览态', async () => {
    const w = await mountPicker()
    // 搜索：命中两条（一条 system 只读）。
    requestMock.mockImplementation((_m: string, cmd: string, d: any) => {
      if (cmd === 'history_search') {
        return Promise.resolve({
          session_id: 's1',
          hits: [
            { seq: 4, role: 'user', ts: '2027-01-02T10:00:00Z', snippet: '…hello…' },
            { seq: 2, role: 'system', ts: '2027-01-02T10:02:00Z', snippet: '…compaction…' },
          ],
          count: 2, query: d.query, limit: 30,
        })
      }
      // 查看上下文：seq=4 → before_index=5 的窗口（wire 序旧到新，末行=命中行；
      // ctxMode 不带 role——AI 行在场只读）。
      return Promise.resolve({
        session_id: 's1',
        messages: [
          row({ content: 'ctx ai reply', role: 'assistant', ts: '2027-01-02T10:03:30Z' }),
          row({ content: 'ctx tail' }),
        ],
        total: 5, hasMore: false, oldestIndex: 3,
      })
    })
    await q('.hp-search').setValue('hello')
    await q('.hp-search').trigger('keydown', { key: 'Enter' })
    await flushPromises()
    expect(requestMock).toHaveBeenCalledWith(
      'sessions', 'history_search',
      expect.objectContaining({ query: 'hello' }),
      15000,
    )
    // 搜索态行 = hp-search-list 容器内（v-show 下浏览态行仍在 DOM）。
    const hitRows = qa('.hp-search-list .hp-row')
    expect(hitRows.length).toBe(2)
    // system 命中只读：无动作按钮。
    expect(hitRows[1].findAll('.hp-act').length).toBe(0)
    // 点普通命中 → 拉上下文进浏览态（before_index = seq+1；ctxMode 不带
    // role——raw 坐标续翻同形态）。
    await hitRows[0].findAll('.hp-act')[0].trigger('click')
    await flushPromises()
    expect(requestMock).toHaveBeenCalledWith(
      'sessions', 'messages',
      expect.objectContaining({ before_index: 5 }),
      15000,
    )
    const ctxCall = requestMock.mock.calls.at(-1)![2] as Record<string, unknown>
    expect(ctxCall).not.toHaveProperty('role')
    // 倒序窗口：命中行置顶；AI 行在场但只读（无动作按钮）。
    expect(qa('.hp-row-body').map(w2 => w2.text())).toEqual(['ctx tail', 'ctx ai reply'])
    const aiRow = qa('.hp-row').find(r => r.text().includes('ctx ai reply'))!
    expect(aiRow.findAll('.hp-act').length).toBe(0)
    const userRow = qa('.hp-row').find(r => r.text().includes('ctx tail'))!
    expect(userRow.findAll('.hp-act').length).toBe(2)
    // Esc 在浏览态 = 关闭；再开搜索态 Esc = 回浏览态。
    await q('.hp-search').setValue('hello')
    await q('.hp-search').trigger('keydown', { key: 'Enter' })
    await flushPromises()
    await q('.hp-panel').trigger('keydown', { key: 'Escape' })
    await flushPromises()
    expect(w.emitted('close')).toBeUndefined()
    expect(qa('.hp-row-body').map(w2 => w2.text())).toEqual(['ctx tail', 'ctx ai reply'])
    w.unmount()
  })

  it('游标隔离：浮层翻页绝不写 chat store 的 oldestIndex', async () => {
    const store = useChatStore()
    const before = store.oldestIndex
    await mountPicker()
    expect(store.oldestIndex).toBe(before)
    // 组件源不 import chat store（上面 import 只为本断言拉起 store 实例）。
  })

  it('检索失败诚实 toast（如 history-search 关的构建）', async () => {
    await mountPicker()
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'history_search') {
        return Promise.reject(new Error('会话全文检索未编译进本构建（history-search 关）'))
      }
      return Promise.reject(new Error('unexpected'))
    })
    await q('.hp-search').setValue('x')
    await q('.hp-search').trigger('keydown', { key: 'Enter' })
    await flushPromises()
    expect(toastMock.error).toHaveBeenCalledWith(expect.stringContaining('history-search'))
  })
})
