import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { useToast } from '../../composables/useToast'

// BUG-20261218-006 回归锁：TOOLS.md（tools.save 整文件替换）读取失败 = 显式错误态 +
// 编辑/保存停用。旧形态 catch 只弹 toast、content 留 ''，编辑器以空白为底保存 = 抹掉
// 本地工具笔记；「（空文件）」假文案冒充现状。

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
  initWSAPI: () => {},
}))

import ToolsView from '../ToolsView.vue'

const FAIL = 'connection lost: websocket disconnected'
const REAL = '- 摄像头: cam-front\n- SSH 别名: zoo'
const EDITED = '- 摄像头: cam-front\n- SSH 别名: zoo-b'

function mockWith(fail: boolean) {
  requestMock.mockImplementation((_m: string, cmd: string) => {
    if (cmd === 'get') return fail ? Promise.reject(FAIL) : Promise.resolve({ content: REAL })
    if (cmd === 'save') return Promise.resolve({ success: true })
    return Promise.resolve({})
  })
}

function sent(cmd: string) {
  return requestMock.mock.calls.filter(c => c[1] === cmd)
}

beforeEach(() => {
  requestMock.mockReset()
  useToast().toasts.splice(0)
  mockWith(false)
})

afterEach(() => {
  vi.restoreAllMocks()
})

describe('ToolsView 读失败错误态（BUG-20261218-006）', () => {
  it('tools.get 失败 → 错误行替身假空态 + 编辑停用 + saveTools 函数级拦截 + 重试恢复', async () => {
    mockWith(true)
    const w = mount(ToolsView)
    await flushPromises()
    const notice = w.find('[data-test="tools-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)
    // 假空态文案不得出现
    expect(w.text()).not.toContain('空文件')
    expect((w.findAll('button').find(b => b.text() === '编辑')!).attributes('disabled')).toBeDefined()

    // 函数级闸：绕过停用按钮直接 saveTools 也不得以空白为底整文件覆盖
    const vm = w.vm as any
    vm.editing = true
    vm.editContent = 'wiped'
    requestMock.mockClear()
    await vm.saveTools()
    await flushPromises()
    expect(sent('save')).toHaveLength(0)
    vm.editing = false
    await flushPromises()

    // 重试成功 → 错误行消失、内容反映磁盘现状、编辑保存恢复
    mockWith(false)
    await notice.find('button').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="tools-load-error"]').exists()).toBe(false)
    expect(w.text()).toContain('cam-front')
    await w.findAll('button').find(b => b.text() === '编辑')!.trigger('click')
    await flushPromises()
    const ta = w.find('textarea')
    expect((ta.element as HTMLTextAreaElement).value).toBe(REAL)
    await ta.setValue(EDITED)
    requestMock.mockClear()
    await w.findAll('button').find(b => b.text() === '保存')!.trigger('click')
    await flushPromises()
    expect(sent('save')).toHaveLength(1)
    expect(sent('save')[0][2]).toEqual({ content: EDITED })
    w.unmount()
  })

  it('读取成功 → 无错误行、内容反映磁盘现状（回归护栏）', async () => {
    const w = mount(ToolsView)
    await flushPromises()
    expect(w.findAll('.load-notice')).toHaveLength(0)
    expect(w.text()).toContain('cam-front')
    w.unmount()
  })
})
