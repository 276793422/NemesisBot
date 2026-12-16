// 四 TAB 结构（2026-12-16 配置页化改造）：TAB 导航 + 域名联动（收信地址
// TAB 域 ∉ local_domains 内联警示 + 一键跳服务端）+ 发送测试信预填 +
// 服务端 TAB 运维按钮（server_start/server_stop 新 WSAPI 命令）+
// 保存后面板常驻（config_set 后端已自动生效——init 幂等重入 + 服务面重启）。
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
  vi.restoreAllMocks()
})

function loadedMock(overrides?: { localDomains?: string[]; addresses?: string[]; default?: string }) {
  const def = overrides?.default ?? 'bot-a@a.example'
  requestMock.mockImplementation((_m: string, cmd: string, data?: any) => {
    if (cmd === 'status') return Promise.resolve({ loaded: true, smtp: { running: true, bind: '127.0.0.1', port: 2526, tls: true }, pop3: { running: false } })
    if (cmd === 'stats') return Promise.resolve({ mailboxes: [{ mailbox: def, total: 1, unread: 0, bytes: 10 }] })
    if (cmd === 'addr_list') return Promise.resolve({ addresses: overrides?.addresses ?? [def], default: def })
    if (cmd === 'list') return Promise.resolve({ items: [] })
    if (cmd === 'config_get') return Promise.resolve({
      path: 'C:/ws/config/config.mail.json',
      config: { enabled: true, smtp: { enabled: true, local_domains: overrides?.localDomains ?? [] } },
    })
    if (cmd === 'config_set') return Promise.resolve({ ok: true, note: '已保存并即时生效（配置已刷新，SMTP/POP3 面已按新配置重启）' })
    if (cmd === 'server_start') return Promise.resolve({ ok: true })
    if (cmd === 'server_stop') return Promise.resolve({ ok: true })
    return Promise.resolve({})
  })
}

async function mountThenTab(tabText: string) {
  loadedMock()
  const w = mount(MailboxView)
  await flushPromises()
  await w.findAll('.mail-tab').find((b) => b.text() === tabText)!.trigger('click')
  await flushPromises()
  return w
}

describe('MailboxView TAB 导航', () => {
  it('默认收件箱：mail-main 在场；切服务端/发信客户端/收信地址各面板在场；切回收件箱恢复', async () => {
    const w = await mountThenTab('服务端')
    // 默认 TAB1 先渲染过（mount 后切走）
    expect(w.find('.server-panel').exists()).toBe(true)
    expect(w.find('.mail-main').exists()).toBe(false)
    await w.findAll('.mail-tab').find((b) => b.text() === '发信客户端')!.trigger('click')
    await flushPromises()
    expect(w.find('.client-panel').exists()).toBe(true)
    await w.findAll('.mail-tab').find((b) => b.text() === '收信地址')!.trigger('click')
    await flushPromises()
    expect(w.find('.addr-panel').exists()).toBe(true)
    await w.findAll('.mail-tab').find((b) => b.text() === '收件箱')!.trigger('click')
    await flushPromises()
    expect(w.find('.mail-main').exists()).toBe(true)
    expect(w.find('.server-panel').exists()).toBe(false)
    w.unmount()
  })
})

describe('MailboxView 域名联动（收信地址 TAB）', () => {
  it('注册域 ∉ local_domains：内联警示 + 一键跳服务端', async () => {
    loadedMock({ localDomains: ['corp.example'] })
    const w = mount(MailboxView)
    await flushPromises()
    await w.findAll('.mail-tab').find((b) => b.text() === '收信地址')!.trigger('click')
    await flushPromises()
    // 域名 chips 在场
    expect(w.find('.domain-chips').text()).toContain('corp.example')
    const input = w.find('.addr-panel .addr-input')
    await input.setValue('a@other.example')
    const warn = w.find('.addr-panel .cfg-note.warn')
    expect(warn.exists()).toBe(true)
    expect(warn.text()).toContain('other.example')
    expect(warn.text()).toContain('550')
    // 一键跳服务端
    await warn.find('.btn-link').trigger('click')
    await flushPromises()
    expect(w.find('.server-panel').exists()).toBe(true)
    w.unmount()
  })

  it('注册域 ∈ local_domains：无警示', async () => {
    loadedMock({ localDomains: ['corp.example'] })
    const w = mount(MailboxView)
    await flushPromises()
    await w.findAll('.mail-tab').find((b) => b.text() === '收信地址')!.trigger('click')
    await flushPromises()
    await w.find('.addr-panel .addr-input').setValue('a@corp.example')
    expect(w.find('.addr-panel .cfg-note.warn').exists()).toBe(false)
    w.unmount()
  })

  it('未配置任何域名：警示引导去服务端（SMTP 拒绝全部投递）', async () => {
    loadedMock({ localDomains: [] })
    const w = mount(MailboxView)
    await flushPromises()
    await w.findAll('.mail-tab').find((b) => b.text() === '收信地址')!.trigger('click')
    await flushPromises()
    expect(w.find('.addr-panel .cfg-note.warn').text()).toContain('尚未配置收信域名')
    w.unmount()
  })
})

describe('MailboxView 发信客户端 TAB', () => {
  it('发送测试信：预填收件人=默认地址 + 主题自检 + 打开写信模态', async () => {
    const w = await mountThenTab('发信客户端')
    const btn = w.findAll('.client-panel button').find((b) => b.text().includes('发送测试信'))!
    await btn.trigger('click')
    await flushPromises()
    expect(w.find('.compose-modal').exists()).toBe(true)
    const inputs = w.findAll('.compose-modal input')
    expect((inputs[0].element as HTMLInputElement).value).toBe('bot-a@a.example')
    expect((inputs[1].element as HTMLInputElement).value).toBe('邮箱自检测试')
    w.unmount()
  })
})

describe('MailboxView 服务端 TAB 运维按钮', () => {
  it('重启服务 → mail.server_start；停止服务（confirm 后）→ mail.server_stop', async () => {
    const confirmSpy = vi.spyOn(window, 'confirm').mockReturnValue(true)
    const w = await mountThenTab('服务端')
    const restartBtn = w.findAll('.server-panel button').find((b) => b.text().includes('重启服务'))!
    await restartBtn.trigger('click')
    await flushPromises()
    expect(requestMock.mock.calls.some((c) => c[1] === 'server_start')).toBe(true)
    const stopBtn = w.findAll('.server-panel button').find((b) => b.text().includes('停止服务'))!
    await stopBtn.trigger('click')
    await flushPromises()
    expect(confirmSpy).toHaveBeenCalled()
    expect(requestMock.mock.calls.some((c) => c[1] === 'server_stop')).toBe(true)
    w.unmount()
  })

  it('保存：config_set 发出后面板常驻（后端已自动生效，无模态可关）', async () => {
    const w = await mountThenTab('服务端')
    const saveBtn = w.findAll('.server-panel button').find((b) => b.text().includes('保存'))!
    await saveBtn.trigger('click')
    await flushPromises()
    expect(requestMock.mock.calls.some((c) => c[1] === 'config_set')).toBe(true)
    expect(w.find('.server-panel').exists()).toBe(true)
    w.unmount()
  })
})
