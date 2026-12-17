import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { useToast } from '../../composables/useToast'

// BUG-20261218-006 回归锁：更新页下载代理读取失败 = 显式错误态 + 输入/保存停用。
// proxy.save 的 selfupdate 段是整段写回——旧形态 proxy.get 失败被 catch 静默
// 吞掉、downloadProxy 留 ''，输入框以空白示人；用户不敲直接回车（或在空白上
// 补几个字符）即发 proxy.save {selfupdate: {proxy: ''}} = 磁盘上已配置的下载
// 代理被清空。

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
}))
vi.mock('../../composables/useSSE', () => ({
  on: vi.fn(),
  off: vi.fn(),
}))

import UpdateView from '../UpdateView.vue'

const FAIL = 'connection lost: websocket disconnected'

const REAL_GET = {
  path: '/ws/config/config.proxy.json',
  file_exists: true,
  parse_error: null,
  selfupdate: { proxy: 'http://file:1' },
}

function mockWith(fail: boolean) {
  requestMock.mockImplementation((_m: string, cmd: string) => {
    if (cmd === 'get') return fail ? Promise.reject(FAIL) : Promise.resolve(REAL_GET)
    if (cmd === 'save') return Promise.resolve({ saved: ['selfupdate'], note: '已保存，下次下载/检查即生效' })
    if (cmd === 'status') return Promise.resolve({ wired: false })
    return Promise.resolve({})
  })
}

async function mountView() {
  const w = mount(UpdateView)
  await flushPromises()
  await flushPromises()
  return w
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

describe('UpdateView 读失败错误态（BUG-20261218-006）', () => {
  it('proxy.get 失败 → 错误行 + 代理输入/保存钮停用（页面其余部分照常）+ saveProxy 函数级拦截 + 重试恢复', async () => {
    mockWith(true)
    const w = await mountView()
    const notice = w.find('[data-test="update-proxy-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)
    expect(w.find('[data-test="proxy-input"]').attributes('disabled')).toBeDefined()
    expect(w.find('[data-test="proxy-save"]').attributes('disabled')).toBeDefined()
    // 读失败只停用代理卡，不拖垮页面主体（检查更新按钮照常）
    expect(w.find('[data-test="check-btn"]').exists()).toBe(true)

    // 函数级闸：绕过界面往空白基底塞值，saveProxy 也不得发整段覆盖
    const vm = w.vm as any
    expect(vm.downloadProxy).toBe('')
    vm.downloadProxy = 'http://typed:1'
    requestMock.mockClear()
    await vm.saveProxy()
    await flushPromises()
    expect(sent('save')).toHaveLength(0)

    // 重试成功 → 输入框反映磁盘现状
    mockWith(false)
    await w.find('[data-test="update-proxy-load-error-retry"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="update-proxy-load-error"]').exists()).toBe(false)
    const input = w.find('[data-test="proxy-input"]')
    expect((input.element as HTMLInputElement).value).toBe('http://file:1')
    expect(input.attributes('disabled')).toBeUndefined()
    expect(w.find('[data-test="proxy-save"]').attributes('disabled')).toBeUndefined()

    // 阳性对照：读取恢复后同一写路径放行
    await input.setValue('http://new:2')
    requestMock.mockClear()
    await w.find('[data-test="proxy-save"]').trigger('click')
    await flushPromises()
    expect(sent('save')).toHaveLength(1)
    expect(sent('save')[0][2]).toEqual({ selfupdate: { proxy: 'http://new:2' } })
    w.unmount()
  })

  it('读取成功 → 无错误行、代理输入可用（回归护栏）', async () => {
    const w = await mountView()
    expect(w.findAll('.load-notice')).toHaveLength(0)
    const input = w.find('[data-test="proxy-input"]')
    expect((input.element as HTMLInputElement).value).toBe('http://file:1')
    expect(input.attributes('disabled')).toBeUndefined()
    w.unmount()
  })
})
