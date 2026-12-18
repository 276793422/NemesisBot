import { describe, it, expect, vi, beforeEach } from 'vitest'
import { setActivePinia, createPinia } from 'pinia'
import { mount, flushPromises } from '@vue/test-utils'

// B38（2026-12-18）：会话归档灰组。后端 sessions.list 纯读盘投影
// `archived`（lastTime 距今 > 14 天；不落盘无状态机），前端把它从对话区
// 拆成「归档」灰组（复用孤儿组样式：垫底、orphan 弱化、无＋无⋯），
// 默认折叠可展开；恢复 = 任意新消息自然脱离（纯投影无动作）。范围
// 刻意收窄：仅对话区（项目组不参与）；置顶行不拆（pin = 常驻可见承诺，
// 归档组默认折叠会把它藏住）。

const listMock = vi.fn()
const listProjectsMock = vi.fn()

vi.mock('vue-router', () => ({
  useRouter: () => ({ push: vi.fn() }),
}))

vi.mock('../../composables/useChatApi', () => ({
  useChatApi: () => ({
    list: (...a: any[]) => listMock(...a),
    listProjects: (...a: any[]) => listProjectsMock(...a),
    create: vi.fn(),
    createProject: vi.fn(),
    removeProject: vi.fn(),
    renameProject: vi.fn(),
    openProjectDir: vi.fn(),
    rename: vi.fn(),
    clear: vi.fn(),
    export: vi.fn(),
    delete: vi.fn().mockResolvedValue({}),
    turns: vi.fn(),
    fork: vi.fn(),
  }),
}))

import SessionSidebar from '../SessionSidebar.vue'
import { reloadSessionGroupingFromStorage } from '../../utils/sessionGrouping'

beforeEach(() => {
  setActivePinia(createPinia())
  listMock.mockReset()
  listProjectsMock.mockReset()
  localStorage.clear()
})

async function mountWith(sessions: any[], projects: any[] = []) {
  // pin/排序状态是模块级单例（import 时读 localStorage）——种子须挂载前重载。
  reloadSessionGroupingFromStorage()
  listMock.mockResolvedValue({ sessions })
  listProjectsMock.mockResolvedValue({ projects, count: projects.length })
  const w = mount(SessionSidebar)
  await flushPromises()
  return w
}

function groupNames(w: any): string[] {
  return w.findAll('.group-header .group-name').map((n: any) => n.text().trim())
}

function titles(w: any): string[] {
  return w
    .findAll('.session-item .session-title')
    .map((t: any) => t.text().replace('📌', '').trim())
}

function headerByName(w: any, name: string) {
  return w.findAll('.group-header').find((h: any) => h.find('.group-name').text().trim() === name)
}

describe('SessionSidebar 归档灰组 (B38)', () => {
  it('archived 会话落「归档」灰组：垫底、orphan 弱化、无＋无⋯，活跃会话留在对话组', async () => {
    const w = await mountWith([
      { id: 'a', firstMessage: '活跃会话' },
      { id: 'old', firstMessage: '老会话', archived: true },
    ])
    expect(groupNames(w)).toEqual(['归档'])
    const h = headerByName(w, '归档')
    expect(h.classes()).toContain('orphan')
    // 灰组同款：无就地新建（＋）无管理菜单（⋯）。
    expect(h.find('.add-in-group').exists()).toBe(false)
    expect(h.find('.group-more').exists()).toBe(false)
    // 行序：对话组在上、归档组垫底。
    expect(titles(w)).toEqual(['活跃会话'])
    w.unmount()
  })

  it('归档组默认折叠：行不渲染；点 caret 展开后可见', async () => {
    const w = await mountWith([
      { id: 'a', firstMessage: '活跃会话' },
      { id: 'old', firstMessage: '老会话', archived: true },
    ])
    // 默认折叠：归档行不渲染（titles 只有活跃行）。
    expect(titles(w)).toEqual(['活跃会话'])
    const h = headerByName(w, '归档')
    expect(h.find('.caret').text()).toBe('▸')
    // 展开 → 行出现。
    await h.find('.caret').trigger('click')
    expect(titles(w)).toEqual(['活跃会话', '老会话'])
    // 再点收起。
    await headerByName(w, '归档').find('.caret').trigger('click')
    expect(titles(w)).toEqual(['活跃会话'])
    w.unmount()
  })

  it('置顶归档会话不拆：pin = 常驻可见承诺，留在对话组', async () => {
    localStorage.setItem('nb_pinned_sessions', JSON.stringify(['old']))
    const w = await mountWith([
      { id: 'a', firstMessage: '活跃会话' },
      { id: 'old', firstMessage: '置顶老会话', archived: true },
    ])
    expect(groupNames(w)).toEqual([])
    expect(titles(w)).toEqual(['置顶老会话', '活跃会话'])
    w.unmount()
  })

  it('项目会话 archived 不拆：归档仅对话区（项目组是显式用户构造）', async () => {
    const P = { id: 'p1', name: '项目一', path: 'C:/x/1', created_at: 't', running: true }
    const w = await mountWith(
      [
        { id: 'x', firstMessage: 'P1 老会话', projectId: 'p1', archived: true },
        { id: 'a', firstMessage: '活跃会话' },
      ],
      [P],
    )
    expect(groupNames(w)).toEqual(['项目一'])
    expect(titles(w)).toEqual(['P1 老会话', '活跃会话'])
    w.unmount()
  })

  it('无归档会话：归档组不渲染（零噪声）', async () => {
    const w = await mountWith([{ id: 'a', firstMessage: '活跃会话' }])
    expect(groupNames(w)).toEqual([])
    expect(titles(w)).toEqual(['活跃会话'])
    w.unmount()
  })
})
