import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { setActivePinia, createPinia } from 'pinia'
import { mount, flushPromises } from '@vue/test-utils'
import { nextTick } from 'vue'

// 2026-12-20「⋯」菜单浮层化 spec：菜单 Teleport 到 body（fixed 定位、
// 滚动容器外）+ 菜单项数据驱动（16px 单 path 线性图标，替代 emoji 前缀）。
// 本文件钉住：渲染位置（body 非 wrapper 子树）、单项结构（图标 svg +
// 无 emoji 文本）、行/组头菜单标签全集与条件项、收起语义（菜单外
// pointerdown 收起且该点击照常生效——不吞点击；菜单内/触发钮按下不收；
// Escape 还焦点；外部滚动/resize 收起；目标行消失自动收起；unmount 无
// 残留）、键盘（打开即聚焦首项 + ↑/↓ 移动）。

const listMock = vi.fn()
const listProjectsMock = vi.fn()

vi.mock('vue-router', () => ({
  useRouter: () => ({ push: vi.fn() }),
}))
vi.mock('../../composables/useChatApi', () => ({
  useChatApi: () => ({
    list: (...a: any[]) => listMock(...a),
    delete: vi.fn(),
    listProjects: (...a: any[]) => listProjectsMock(...a),
    create: vi.fn(),
    rename: vi.fn(),
    clear: vi.fn(),
    export: vi.fn(),
    turns: vi.fn(),
    fork: vi.fn(),
    detach: vi.fn(),
    snooze: vi.fn(),
    unsnooze: vi.fn(),
    openProjectDir: vi.fn(),
    importSession: vi.fn(),
  }),
}))

import SessionSidebar from '../SessionSidebar.vue'
import { reloadSessionGroupingFromStorage } from '../../utils/sessionGrouping'
import { openMenu, menuItems, menuItemTexts, findMenuItem, clickMenuItem } from './sessionMenu'

function sess(id: string, over: Record<string, unknown> = {}) {
  return {
    id,
    channel: 'web',
    startTime: '2026-12-20T01:00:00Z',
    lastTime: '2026-12-20T02:00:00Z',
    messageCount: 1,
    firstMessage: `会话 ${id}`,
    model: '',
    ...over,
  }
}

function proj(id: string, name: string, running = true) {
  return { id, name, path: `C:/x/${id}`, running }
}

let w: any = null

beforeEach(() => {
  setActivePinia(createPinia())
  listMock.mockReset()
  listProjectsMock.mockReset()
  localStorage.clear()
})

afterEach(() => {
  // 全局监听（document/window）随 unmount 对称移除；Teleport 残留兜底清。
  w?.unmount()
  w = null
  document.body.innerHTML = ''
})

async function mountWith(sessions: any[] = [], projects: any[] = []) {
  // pin/排序状态是模块级单例（import 时读 localStorage）——种子须挂载前重载。
  reloadSessionGroupingFromStorage()
  // 换 pinia：store.fetchList/fetchProjects 有 5s 缓存，同测试内二次挂载
  // （条件项三臂）必须拿全新 store 才会重新拉 listMock。
  setActivePinia(createPinia())
  listMock.mockResolvedValue({ sessions })
  listProjectsMock.mockResolvedValue({ projects, count: projects.length })
  // attachTo：收起语义用例在真实文档树上派发 pointerdown/scroll（脱离文档
  // 树的事件不冒泡到 document/window 监听）。
  w = mount(SessionSidebar, { attachTo: document.body })
  await flushPromises()
  return w
}

async function openRowMenu(id: string) {
  await w.find(`.session-item[data-session-id="${id}"] .row-more`).trigger('click')
}

async function openGroupMenu(idx = 0) {
  await w.findAll('.group-header')[idx].find('.group-more').trigger('click')
}

// ---------------------------------------------------------------------------
// 渲染位置与单项结构
// ---------------------------------------------------------------------------
describe('「⋯」菜单浮层化：渲染位置与结构', () => {
  it('菜单渲染在 document.body（wrapper 子树内无）；每项=16px 图标 svg + 文本标签', async () => {
    await mountWith([sess('a')])
    await openRowMenu('a')
    const m = openMenu()
    expect(m).toBeTruthy()
    expect(w.find('.session-menu').exists()).toBe(false)
    expect(document.body.contains(m!)).toBe(true)
    expect(m!.getAttribute('role')).toBe('menu')
    expect(menuItems().every(el => el.getAttribute('role') === 'menuitem')).toBe(true)

    for (const el of menuItems()) {
      const svg = el.querySelector('.session-menu-icon svg')
      expect(svg, '每项必须有固定 16px 图标位').toBeTruthy()
      expect(svg!.getAttribute('width')).toBe('16')
      expect(svg!.getAttribute('viewBox')).toBe('0 0 24 24')
      expect(svg!.getAttribute('fill')).toBe('none')
      expect(svg!.getAttribute('stroke')).toBe('currentColor')
      expect(el.querySelector('.session-menu-label')!.textContent!.trim()).not.toBe('')
    }
  })

  it('行菜单标签全集（emoji 前缀已去）；danger 标记只在「删除会话」', async () => {
    await mountWith([sess('a')])
    await openRowMenu('a')
    expect(menuItemTexts()).toEqual([
      '会话信息', '置顶', '暂停会话', '重命名', '创建分支', '变更对比', '清空消息', '导出', '删除会话',
    ])
    const dangers = menuItems().filter(el => el.classList.contains('danger'))
    expect(dangers.map(el => (el.textContent || '').trim())).toEqual(['删除会话'])
  })

  it('条件项：分支行含「脱离父分支」；暂停行=取消暂停（无暂停会话）；置顶行=取消置顶', async () => {
    const FUTURE = new Date(Date.now() + 10 * 60000).toISOString()
    await mountWith([
      sess('root'),
      sess('child', { parent: 'agent:main:session:root' }),
    ])
    await openRowMenu('child')
    expect(menuItemTexts()).toContain('脱离父分支')
    // 单开互斥：换目标行 → 全集重算，根行无脱离项。
    await openRowMenu('root')
    expect(menuItemTexts()).not.toContain('脱离父分支')

    // 暂停行：snooze 入口反转为「取消暂停」（icon 同步换 play）。
    await w.unmount()
    localStorage.clear()
    await mountWith([sess('a', { snoozedUntil: FUTURE })])
    await openRowMenu('a')
    expect(menuItemTexts()).toEqual([
      '会话信息', '置顶', '取消暂停', '重命名', '创建分支', '变更对比', '清空消息', '导出', '删除会话',
    ])

    // 置顶行：「置顶」反转为「取消置顶」。
    await w.unmount()
    localStorage.clear()
    localStorage.setItem('nb_pinned_sessions', JSON.stringify(['a']))
    await mountWith([sess('a')])
    await openRowMenu('a')
    expect(menuItemTexts()).toEqual([
      '会话信息', '取消置顶', '暂停会话', '重命名', '创建分支', '变更对比', '清空消息', '导出', '删除会话',
    ])
  })

  it('组头菜单：可用=新建会话在前；不可用无「新建会话」；danger=移除项目+移除并删除会话', async () => {
    await mountWith([], [proj('p1', '项目一')])
    await openGroupMenu(0)
    expect(menuItemTexts()).toEqual(['新建会话', '打开目录', '重命名', '置顶项目', '移除项目', '移除并删除会话'])
    const dangers = menuItems().filter(el => el.classList.contains('danger'))
    expect(dangers.map(el => (el.textContent || '').trim())).toEqual(['移除项目', '移除并删除会话'])

    await w.unmount()
    localStorage.clear()
    await mountWith([], [proj('p9', '坏项目', false)])
    await openGroupMenu(0)
    expect(menuItemTexts()).toEqual(['打开目录', '重命名', '置顶项目', '移除项目', '移除并删除会话'])
  })

  it('点菜单项执行动作且不冒泡到行（置顶写 localStorage，当前会话不变）', async () => {
    await mountWith([sess('a'), sess('b')])
    await openRowMenu('a')
    await clickMenuItem('置顶')
    expect(JSON.parse(localStorage.getItem('nb_pinned_sessions')!)).toEqual(['a'])
    const { useSessionStore } = await import('../../stores/session')
    expect(useSessionStore().currentId).toBeNull()
    expect(findMenuItem('置顶')).toBeUndefined() // 菜单已随动作收起
  })
})

// ---------------------------------------------------------------------------
// 收起语义
// ---------------------------------------------------------------------------
describe('「⋯」菜单收起语义（不吞点击）', () => {
  it('菜单外 pointerdown 收起，该次点击照常生效（另一行被选中）', async () => {
    await mountWith([sess('a'), sess('b')])
    await openRowMenu('a')
    expect(openMenu()).toBeTruthy()
    const rowB = w.find('.session-item[data-session-id="b"]').element as HTMLElement
    rowB.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }))
    await nextTick()
    expect(openMenu()).toBeNull()
    rowB.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    await flushPromises()
    const { useSessionStore } = await import('../../stores/session')
    expect(useSessionStore().currentId).toBe('b')
  })

  it('菜单内/触发钮 pointerdown 不收；触发钮再 click 才收（toggle）', async () => {
    await mountWith([sess('a')])
    await openRowMenu('a')
    openMenu()!.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }))
    expect(openMenu()).toBeTruthy()
    const btn = w.find('.session-item[data-session-id="a"] .row-more').element as HTMLElement
    btn.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }))
    expect(openMenu()).toBeTruthy()
    btn.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    await nextTick()
    expect(openMenu()).toBeNull()
  })

  it('Escape 收起并还焦点到触发钮', async () => {
    await mountWith([sess('a')])
    await openRowMenu('a')
    const btn = w.find('.session-item[data-session-id="a"] .row-more').element as HTMLElement
    expect(openMenu()).toBeTruthy()
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))
    await nextTick()
    expect(openMenu()).toBeNull()
    expect(document.activeElement).toBe(btn)
  })

  it('外部滚动收起；菜单自身内部滚动不收', async () => {
    await mountWith([sess('a')])
    await openRowMenu('a')
    expect(openMenu()).toBeTruthy()
    w.find('.session-list').element.dispatchEvent(new Event('scroll'))
    await nextTick()
    expect(openMenu()).toBeNull()

    await openRowMenu('a')
    openMenu()!.dispatchEvent(new Event('scroll'))
    await nextTick()
    expect(openMenu()).toBeTruthy()
  })

  it('window resize 收起', async () => {
    await mountWith([sess('a')])
    await openRowMenu('a')
    expect(openMenu()).toBeTruthy()
    window.dispatchEvent(new Event('resize'))
    await nextTick()
    expect(openMenu()).toBeNull()
  })

  it('目标行从列表消失 → 菜单自动收起（watch menuItems 空）', async () => {
    await mountWith([sess('a'), sess('b')])
    await openRowMenu('a')
    expect(openMenu()).toBeTruthy()
    const { useSessionStore } = await import('../../stores/session')
    const store = useSessionStore()
    store.sessions = store.sessions.filter((s: any) => s.id !== 'a')
    await nextTick()
    expect(openMenu()).toBeNull()
  })

  it('unmount 后 body 无菜单残留', async () => {
    await mountWith([sess('a')])
    await openRowMenu('a')
    expect(document.querySelector('.session-menu')).toBeTruthy()
    w.unmount()
    w = null
    expect(document.querySelector('.session-menu')).toBeNull()
  })
})

// ---------------------------------------------------------------------------
// 键盘
// ---------------------------------------------------------------------------
describe('「⋯」菜单键盘操作', () => {
  it('打开即聚焦首项（click.detail===0 键盘路径）；↓/↑ 在项间移动', async () => {
    await mountWith([sess('a')])
    await openRowMenu('a') // VTU trigger 的 click detail=0 → 键盘/读屏激活路径
    await nextTick() // 聚焦在样式落盘后的第二个 tick（真实浏览器 visibility:hidden 元素不可聚焦）
    const items = menuItems()
    expect(items.length).toBeGreaterThan(1)
    expect(document.activeElement).toBe(items[0])
    items[0].dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }))
    expect(document.activeElement).toBe(items[1])
    items[1].dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }))
    expect(document.activeElement).toBe(items[2])
    items[2].dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowUp', bubbles: true }))
    expect(document.activeElement).toBe(items[1])
  })
})
