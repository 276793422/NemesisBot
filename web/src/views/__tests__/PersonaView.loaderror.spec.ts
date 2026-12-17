import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { setActivePinia, createPinia } from 'pinia'
import { useToast } from '../../composables/useToast'

// BUG-20261218-006 回归锁：persona.file.get 逐文件读失败 = 显式错误行 +
// 编辑停用。旧形态 catch 静默置 ''，预览以「(空文件)」冒充现状；经
// startEdit 进入编辑后 file.save 整文件替换 = 抹掉真实人格文件。

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
  initWSAPI: () => {},
}))
vi.mock('../../composables/useSSE', () => ({ on: vi.fn(), off: vi.fn() }))

import PersonaView from '../PersonaView.vue'

const CURRENT = { emoji: '🤖', name: 'Nemesis', active_dir: 'nemesis', files: ['IDENTITY.md', 'SOUL.md'] }
const FAIL = 'disk io error: permission denied'

function mockWith(soulFail: boolean) {
  requestMock.mockImplementation((_m: string, cmd: string, p?: any) => {
    if (cmd === 'current') return Promise.resolve(CURRENT)
    if (cmd === 'list') return Promise.resolve({ personas: [] })
    if (cmd === 'file.get') {
      if (soulFail && p?.file === 'SOUL.md') return Promise.reject(FAIL)
      return Promise.resolve({ content: `# ${p?.file} 正文` })
    }
    return Promise.resolve({})
  })
}

function soulCard(w: any) {
  return w.findAll('.persona-file-card').find((c: any) => c.text().includes('SOUL.md'))!
}

beforeEach(() => {
  setActivePinia(createPinia())
  requestMock.mockReset()
  useToast().toasts.splice(0)
  mockWith(false)
})

describe('PersonaView 读失败错误态（BUG-20261218-006）', () => {
  it('SOUL.md 读取失败 → 错误行替身 (空文件) 假文案 + 编辑停用 + startEdit 函数级拦截 + 重试恢复', async () => {
    mockWith(true)
    const w = mount(PersonaView)
    await flushPromises()
    const notices = w.findAll('[data-test="persona-file-load-error"]')
    expect(notices).toHaveLength(1)
    expect(notices[0].text()).toContain('SOUL.md 读取失败')
    expect(notices[0].text()).toContain(FAIL)
    expect(w.text()).not.toContain('(空文件)')

    const editBtn = soulCard(w).findAll('button').find((b: any) => b.text() === '编辑')!
    expect(editBtn.attributes('disabled')).toBeDefined()

    // 函数级闸：绕过停用按钮直接 startEdit 不进入编辑态（后续 file.save 不可达）
    const vm = w.vm as any
    vm.startEdit('SOUL.md')
    await flushPromises()
    expect(vm.editingFile).toBe('')
    expect(useToast().toasts.some(t => t.message.includes('暂不可编辑'))).toBe(true)

    // 重试成功 → 错误行消失、内容反映磁盘现状、编辑保存恢复
    mockWith(false)
    await notices[0].find('button').trigger('click')
    await flushPromises()
    expect(w.findAll('[data-test="persona-file-load-error"]')).toHaveLength(0)
    expect(soulCard(w).text()).toContain('# SOUL.md 正文')
    await soulCard(w).findAll('button').find((b: any) => b.text() === '编辑')!.trigger('click')
    await flushPromises()
    expect(vm.editingFile).toBe('SOUL.md')
    vm.editContent = '# SOUL.md 改'
    await vm.saveFile()
    await flushPromises()
    const saves = requestMock.mock.calls.filter(c => c[1] === 'file.save')
    expect(saves).toHaveLength(1)
    expect(saves[0][2]).toEqual({ name: 'nemesis', file: 'SOUL.md', content: '# SOUL.md 改' })
    w.unmount()
  })

  it('读取成功 → 无错误行、正文反映磁盘现状（回归护栏）', async () => {
    const w = mount(PersonaView)
    await flushPromises()
    expect(w.findAll('[data-test="persona-file-load-error"]')).toHaveLength(0)
    expect(w.findAll('.load-notice')).toHaveLength(0)
    expect(soulCard(w).text()).toContain('# SOUL.md 正文')
    w.unmount()
  })
})
