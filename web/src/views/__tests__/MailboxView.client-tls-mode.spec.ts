// 出站发信 TLS 连接模式（tls_mode）配置面（2026-12-16 邮件互通计划 B1）：
// 发信客户端 TAB 下拉四态（auto/implicit/starttls/plain）读写回路——读
// （盘上 config.client.tls_mode 缺席缺省 'auto'）与写（config_set 载荷带
// client.tls_mode），配合 client.rs resolve_tls_mode 单一真相源。
// 2026-12-16 TAB 化改造：配置从模态迁「发信客户端」TAB 内联面板
// （.cfg-modal → .client-panel，入口从「⚙ 配置」按钮改为 TAB 导航）。
import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach } from 'vitest'

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
}))
vi.mock('../../composables/useSSE', () => ({
  on: vi.fn(),
  off: vi.fn(),
}))

import MailboxView from '../MailboxView.vue'

beforeEach(() => {
  requestMock.mockReset()
})

function baseMock(clientConfig: any) {
  requestMock.mockImplementation((_m: string, cmd: string) => {
    if (cmd === 'status') return Promise.resolve({ loaded: true, smtp: { running: false }, pop3: { running: false } })
    if (cmd === 'stats') return Promise.resolve({ mailboxes: [] })
    if (cmd === 'addr_list') return Promise.resolve({ addresses: [], default: '' })
    if (cmd === 'list') return Promise.resolve({ items: [] })
    if (cmd === 'config_get') return Promise.resolve({ path: '/tmp/config.mail.json', config: clientConfig })
    if (cmd === 'config_set') return Promise.resolve({ note: '配置已保存' })
    return Promise.resolve({})
  })
}

async function mountClientTab(clientConfig: any) {
  baseMock(clientConfig)
  const w = mount(MailboxView)
  await flushPromises()
  const tabBtn = w.findAll('.mail-tab').find((b) => b.text() === '发信客户端')!
  await tabBtn.trigger('click')
  await flushPromises()
  return w
}

describe('MailboxView 出站 TLS 连接模式配置面（互通 B1）', () => {
  it('盘上无 tls_mode 键时缺省 auto（旧配置零漂移）', async () => {
    const w = await mountClientTab({ enabled: true, client: { enabled: false, smtp_port: 465 } })
    const sel = w.find('.client-panel select')
    expect(sel.exists()).toBe(true)
    expect((sel.element as HTMLSelectElement).value).toBe('auto')
    w.unmount()
  })

  it('盘上显式 tls_mode 读进下拉', async () => {
    const w = await mountClientTab({ enabled: true, client: { enabled: true, tls_mode: 'starttls' } })
    const sel = w.find('.client-panel select')
    expect((sel.element as HTMLSelectElement).value).toBe('starttls')
    w.unmount()
  })

  it('改下拉后保存：config_set 载荷 client.tls_mode 跟随', async () => {
    const w = await mountClientTab({ enabled: true, client: { enabled: true, tls_mode: 'auto' } })
    const sel = w.find('.client-panel select')
    await sel.setValue('plain')
    const saveBtn = w.findAll('.client-panel button').find((b) => b.text().includes('保存'))!
    await saveBtn.trigger('click')
    await flushPromises()
    const setCall = requestMock.mock.calls.find((c) => c[1] === 'config_set')
    expect(setCall, 'config_set 已发出').toBeTruthy()
    expect(setCall![2].config.client.tls_mode).toBe('plain')
    w.unmount()
  })

  it('四态选项齐全（auto/implicit/starttls/plain）', async () => {
    const w = await mountClientTab({ enabled: true, client: {} })
    const opts = w.findAll('.client-panel select option').map((o) => o.element as HTMLOptionElement)
    const values = opts.map((o) => o.value)
    expect(values).toEqual(['auto', 'implicit', 'starttls', 'plain'])
    w.unmount()
  })
})
