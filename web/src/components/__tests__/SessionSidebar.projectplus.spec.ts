import { describe, it, expect, vi, beforeEach } from 'vitest'
import { setActivePinia, createPinia } from 'pinia'
import { mount, flushPromises } from '@vue/test-utils'

// 2026-12-10 用户裁决（取代 D 批 2026-11-19 分叉语义）：侧栏项目区 ＋ 按钮
// **恒 = 新建项目**，不随当前会话类型分叉。项目会话里加放行目录的入口归
// 资源窗「＋项目」（SessionResourcesPanel，分叉语义保留在该处）——否则项目
// 会话里侧栏没有新建项目的入口。tooltip 恒「新建项目」。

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
    addProjectDir: vi.fn(),
    removeProjectDir: vi.fn(),
    removeProject: vi.fn(),
    renameProject: vi.fn(),
    openProjectDir: vi.fn(),
    rename: vi.fn(),
    clear: vi.fn(),
    export: vi.fn(),
    delete: vi.fn(),
    turns: vi.fn(),
    fork: vi.fn(),
  }),
}))

import SessionSidebar from '../SessionSidebar.vue'
import ProjectCreateModal from '../ProjectCreateModal.vue'
import { useSessionStore } from '../../stores/session'

const PROJECT = {
  id: 'p-plus-01',
  name: '计费服务',
  path: 'C:/x/billing',
  created_at: 't',
  running: true,
  extra_dirs: [],
}

beforeEach(() => {
  setActivePinia(createPinia())
  listMock.mockReset()
  listProjectsMock.mockReset()
})

async function mountWithStore(sessions: any[], projects: any[]) {
  listMock.mockResolvedValue({ sessions })
  listProjectsMock.mockResolvedValue({ projects, count: projects.length })
  const w = mount(SessionSidebar)
  await flushPromises()
  return w
}

describe('SessionSidebar ＋项目按钮恒新建项目（2026-12-10）', () => {
  it('当前会话属项目 → 仍新建项目弹窗（mode 缺省 create，不分叉）', async () => {
    const w = await mountWithStore(
      [{ id: 's1', firstMessage: '项目会话', projectId: 'p-plus-01' }],
      [PROJECT],
    )
    const store = useSessionStore()
    store.switchTo('s1')
    await flushPromises()

    expect(w.find('.project-create-btn').attributes('title')).toBe('新建项目')
    await w.find('.project-create-btn').trigger('click')

    const modal = w.findComponent(ProjectCreateModal)
    expect(modal.exists()).toBe(true)
    expect(modal.props('mode')).toBeUndefined()
    expect(modal.props('project')).toBeUndefined()
    w.unmount()
  })

  it('当前会话非项目 → 新建项目弹窗', async () => {
    const w = await mountWithStore(
      [{ id: 's1', firstMessage: '项目会话', projectId: 'p-plus-01' }, { id: 's2', firstMessage: '普通会话' }],
      [PROJECT],
    )
    const store = useSessionStore()
    store.switchTo('s2')
    await flushPromises()

    expect(w.find('.project-create-btn').attributes('title')).toBe('新建项目')
    await w.find('.project-create-btn').trigger('click')

    const modal = w.findComponent(ProjectCreateModal)
    expect(modal.props('mode')).toBeUndefined()
    w.unmount()
  })

  it('无选中会话 → 新建项目弹窗；整个组件树只挂一个 ProjectCreateModal', async () => {
    const w = await mountWithStore(
      [{ id: 's1', firstMessage: '项目会话', projectId: 'p-plus-01' }],
      [PROJECT],
    )
    await flushPromises()

    await w.find('.project-create-btn').trigger('click')
    const modals = w.findAllComponents(ProjectCreateModal)
    expect(modals.length).toBe(1)
    expect(modals[0].props('mode')).toBeUndefined()
    w.unmount()
  })
})
