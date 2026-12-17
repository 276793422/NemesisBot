import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { useToast } from '../../composables/useToast'

// BUG-20261218-006 回归锁：代理设置页 config.proxy.json 读取失败 = 显式错误态 +
// env 段编辑面停用。proxy.save 的 env 段是整段写回——旧形态 proxy.get 失败只弹
// 一次性 toast、envFile 留四键全空；用户只填 no_proxy 点保存即发
// proxy.save {env: {http_proxy: '', https_proxy: '', all_proxy: '', no_proxy: 'x'}}
// = 磁盘上已有的 HTTP(S)_PROXY 被抹成空。

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
}))

import ProxySettingsView from '../ProxySettingsView.vue'

const FAIL = 'connection lost: websocket disconnected'

const REAL_GET = {
  path: '/ws/config/config.proxy.json',
  file_exists: true,
  parse_error: null,
  env_file: { http_proxy: 'http://file:1', https_proxy: '', all_proxy: 'socks5://file:2', no_proxy: 'localhost' },
  env_process: { http_proxy: 'http://proc:1', https_proxy: '', all_proxy: '', no_proxy: '' },
}

function mockWith(fail: boolean) {
  requestMock.mockImplementation((_m: string, cmd: string) => {
    if (cmd === 'get') return fail ? Promise.reject(FAIL) : Promise.resolve(REAL_GET)
    if (cmd === 'save') return Promise.resolve({ saved: ['env'], note: '已保存，重启网关后生效' })
    return Promise.resolve({})
  })
}

async function mountView() {
  const w = mount(ProxySettingsView)
  await flushPromises()
  return w
}

function envInputs(w: ReturnType<typeof mount>) {
  return w.findAll('input').filter(i => i.attributes('placeholder') === '留空 = 不设置该项')
}

function sent(cmd: string) {
  return requestMock.mock.calls.filter(c => c[1] === cmd)
}

beforeEach(() => {
  requestMock.mockReset()
  useToast().toasts.splice(0)
  mockWith(false)
})

describe('ProxySettingsView 读失败错误态（BUG-20261218-006）', () => {
  it('proxy.get 失败 → 错误行 + env 四键输入/保存钮停用（不拿空白冒充现状）+ saveEnv 函数级拦截 + 重试恢复', async () => {
    mockWith(true)
    const w = await mountView()
    const notice = w.find('[data-test="proxy-env-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)
    const inputs = envInputs(w)
    expect(inputs).toHaveLength(4)
    for (const i of inputs) expect(i.attributes('disabled')).toBeDefined()
    expect(w.find('[data-test="proxy-env-save"]').attributes('disabled')).toBeDefined()

    // 函数级闸：绕过界面往空白基底塞值，saveEnv 也不得发整段覆盖
    const vm = w.vm as any
    vm.envFile.http_proxy = 'http://typed:1'
    requestMock.mockClear()
    await vm.saveEnv()
    await flushPromises()
    expect(sent('save')).toHaveLength(0)

    // 重试成功 → 编辑面恢复且反映磁盘现状
    mockWith(false)
    await w.find('[data-test="proxy-env-load-error-retry"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="proxy-env-load-error"]').exists()).toBe(false)
    const restored = envInputs(w)
    expect((restored[0]!.element as HTMLInputElement).value).toBe('http://file:1')
    expect((restored[2]!.element as HTMLInputElement).value).toBe('socks5://file:2')
    expect(restored[0]!.attributes('disabled')).toBeUndefined()
    expect(w.find('[data-test="proxy-env-save"]').attributes('disabled')).toBeUndefined()

    // 阳性对照：读取恢复后只改 no_proxy 保存 → 整段 = 真实四键 + 本地修改
    await restored[3]!.setValue('localhost, .internal')
    requestMock.mockClear()
    await w.find('[data-test="proxy-env-save"]').trigger('click')
    await flushPromises()
    expect(sent('save')).toHaveLength(1)
    expect(sent('save')[0][2]).toEqual({
      env: { http_proxy: 'http://file:1', https_proxy: '', all_proxy: 'socks5://file:2', no_proxy: 'localhost, .internal' },
    })
    w.unmount()
  })

  it('读取成功 → 无错误行、env 编辑面可用（回归护栏）', async () => {
    const w = await mountView()
    expect(w.findAll('.load-notice')).toHaveLength(0)
    expect(envInputs(w)[0]!.attributes('disabled')).toBeUndefined()
    expect(w.find('[data-test="proxy-env-save"]').attributes('disabled')).toBeUndefined()
    w.unmount()
  })
})
