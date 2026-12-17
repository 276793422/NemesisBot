import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { useToast } from '../../composables/useToast'

// BUG-20261218-006 回归锁：命令页读失败 = 显式错误态 + 编辑面停用。
// commands.save 是整表覆盖——旧形态 commands.list 失败只弹一次性 toast、
// commands 留 []，命令管理页显示「暂无自定义命令」；用户添加一条点「保存全部」
// 即发 commands.save {commands: [新加的一条]} = 磁盘上已有命令全被抹掉。

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
}))

import CommandsView from '../CommandsView.vue'

const FAIL = 'connection lost: websocket disconnected'

function realCommands() {
  return [
    { name: 'review', description: '审查代码', argument_hint: '<文件>', prompt: '请审查 $ARGUMENTS' },
    { name: 'plan', description: '出方案', argument_hint: '', prompt: '为 $ARGUMENTS 出方案' },
  ]
}

function mockWith(fail: boolean) {
  requestMock.mockImplementation((_m: string, cmd: string) => {
    if (cmd === 'list') return fail ? Promise.reject(FAIL) : Promise.resolve({ commands: realCommands() })
    if (cmd === 'save') return Promise.resolve({ total: 2 })
    return Promise.resolve({})
  })
}

async function mountView(tab: '概览' | '命令管理' = '概览') {
  const w = mount(CommandsView)
  await flushPromises()
  if (tab === '命令管理') {
    await w.findAll('button.tab').find(b => b.text() === '命令管理')!.trigger('click')
    await flushPromises()
  }
  return w
}

function buttonByText(w: ReturnType<typeof mount>, text: string) {
  return w.findAll('button').find(b => b.text() === text)
}

function sent(cmd: string) {
  return requestMock.mock.calls.filter(c => c[1] === cmd)
}

/** 「命令名称」输入框（按 DOM 属性过滤，不依赖 CJK 属性选择器）。 */
function nameInput(w: ReturnType<typeof mount>) {
  return w.findAll('input').find(i => (i.element as HTMLInputElement).placeholder.startsWith('如 review'))
}

beforeEach(() => {
  requestMock.mockReset()
  useToast().toasts.splice(0)
  mockWith(false)
})

describe('CommandsView 读失败错误态（BUG-20261218-006）', () => {
  it('list 失败 → 错误行 + 概览不谎报「暂无自定义命令」+ 管理页编辑面/保存钮停用', async () => {
    mockWith(true)
    const w = await mountView()
    const notice = w.find('[data-test="commands-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)
    expect(w.text()).not.toContain('暂无自定义命令')
    await w.findAll('button.tab').find(b => b.text() === '命令管理')!.trigger('click')
    await flushPromises()
    expect(nameInput(w)).toBeUndefined()
    expect(w.text()).not.toContain('暂无自定义命令')
    expect(buttonByText(w, '+ 添加命令')!.attributes('disabled')).toBeDefined()
    expect(buttonByText(w, '保存全部')!.attributes('disabled')).toBeDefined()
    w.unmount()
  })

  it('list 失败 → addCommand/removeCommand/saveAll 函数级拦截（空基底不得落盘）+ 重试恢复', async () => {
    mockWith(true)
    const w = await mountView('命令管理')
    const vm = w.vm as any
    vm.addCommand()
    expect(vm.commands).toEqual([])
    // 即使绕过界面往空基底塞入条目，saveAll 也不得发整表覆盖
    vm.commands = [{ name: 'new', description: '', argument_hint: '', prompt: 'p' }]
    vm.removeCommand(0)
    expect(vm.commands).toHaveLength(1)
    requestMock.mockClear()
    await vm.saveAll()
    await flushPromises()
    expect(sent('save')).toHaveLength(0)

    // 重试成功 → 编辑面反映真实命令表
    mockWith(false)
    await w.find('[data-test="commands-load-error-retry"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="commands-load-error"]').exists()).toBe(false)
    expect(nameInput(w)).toBeDefined()
    expect((nameInput(w)!.element as HTMLInputElement).value).toBe('review')
    expect(buttonByText(w, '+ 添加命令')!.attributes('disabled')).toBeUndefined()
    expect(buttonByText(w, '保存全部')!.attributes('disabled')).toBeUndefined()

    // 阳性对照：读取恢复后同一写路径放行（整表 = 真实两条 + 本地修改）
    vm.commands[0].description = '改后'
    requestMock.mockClear()
    await vm.saveAll()
    await flushPromises()
    expect(sent('save')).toHaveLength(1)
    const payload = sent('save')[0][2]
    expect(payload.commands).toHaveLength(2)
    expect(payload.commands[0]).toMatchObject({ name: 'review', description: '改后', prompt: '请审查 $ARGUMENTS' })
    expect(payload.commands[1].name).toBe('plan')
    w.unmount()
  })

  it('读取成功 → 无错误行、编辑面可用（回归护栏）', async () => {
    const w = await mountView('命令管理')
    expect(w.findAll('.load-notice')).toHaveLength(0)
    expect(nameInput(w)).toBeDefined()
    expect(buttonByText(w, '保存全部')!.attributes('disabled')).toBeUndefined()
    w.unmount()
  })
})
