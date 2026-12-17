import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { useToast } from '../../composables/useToast'

// BUG-20261218-006 回归锁：邮箱页 mail.config_get 读取失败 = 显式错误态 + 编辑/开关面
// 停用。mail.config_set 是整文件替换语义——旧形态空态卡预取静默吞错（cfgRaw={}）、
// 勾选总闸开关 = 以 {} 为底 whole-replace 落盘（盘上 notify/smtp/client 等全部被抹）；
// 配置面板 catch 只弹瞬时 toast、表单回落默认值，保存 = 默认值整档覆盖现状。

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
  initWSAPI: () => {},
}))

import MailboxView from '../MailboxView.vue'

const FAIL = 'connection lost: websocket disconnected'

const REAL_CONFIG = {
  enabled: false,
  notify: { events: ['quota'], to: 'ops@corp.example' },
  smtp: {
    enabled: true,
    bind: '10.0.0.5',
    port: 25,
    local_domains: ['corp.example'],
    tls: { enabled: true, cert_path: 'c.pem', key_path: 'k.pem' },
    max_messages_per_connection: 33,
    max_rcpt_failures: 4,
    idle_timeout_secs: 240,
    ehlo_name: 'mail.file',
  },
  pop3: { enabled: true, bind: '127.0.0.1', port: 1110, username: 'u', password: 'p' },
  client: {
    enabled: true,
    smtp_host: 'smtp.file',
    smtp_port: 465,
    username: 'bot@corp.example',
    password: 'secret',
    tls_mode: 'implicit',
    send_mode: 'relay',
  },
}

function mockWith(fail: boolean) {
  requestMock.mockImplementation((_m: string, cmd: string) => {
    if (cmd === 'config_get') return fail ? Promise.reject(FAIL) : Promise.resolve({ path: 'w/config/config.mail.json', config: REAL_CONFIG })
    if (cmd === 'config_set') return Promise.resolve({ loaded: true, note: 'ok' })
    if (cmd === 'status') return Promise.resolve({ loaded: false, hint: 'off' })
    if (cmd === 'addr_list') return Promise.resolve({ addresses: [] })
    if (cmd === 'list') return Promise.resolve({ messages: [] })
    return Promise.resolve({})
  })
}

function mockLoadedStatus() {
  requestMock.mockImplementation((_m: string, cmd: string) => {
    if (cmd === 'config_get') return Promise.reject(FAIL)
    if (cmd === 'config_set') return Promise.resolve({ note: 'ok' })
    if (cmd === 'status') return Promise.resolve({ loaded: true, smtp: { listening: true }, pop3: { listening: true } })
    if (cmd === 'addr_list') return Promise.resolve({ addresses: [] })
    if (cmd === 'list') return Promise.resolve({ messages: [] })
    if (cmd === 'stats') return Promise.resolve({})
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

describe('MailboxView 读失败错误态（BUG-20261218-006）', () => {
  it('未装载态 config_get 失败 → 空态卡错误行 + 总闸开关停用 + toggleEmptySwitch 函数级拦截 + 重试恢复', async () => {
    mockWith(true)
    const w = mount(MailboxView)
    await flushPromises()
    const notice = w.find('[data-test="mail-switch-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)
    const sw = w.find('[data-test="mail-empty-switch"]')
    expect(sw.exists()).toBe(true)
    expect(sw.attributes('disabled')).toBeDefined()

    // 函数级闸：绕过停用的开关直接调 toggleEmptySwitch 也不得以 {} 为底整文件覆盖
    requestMock.mockClear()
    await (w.vm as any).toggleEmptySwitch(true)
    await flushPromises()
    expect(sent('config_set')).toHaveLength(0)

    // 重试成功 → 错误行消失、开关反映盘上 enabled 现状
    mockWith(false)
    await notice.find('button').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="mail-switch-load-error"]').exists()).toBe(false)
    const sw2 = w.find('[data-test="mail-empty-switch"]')
    expect(sw2.attributes('disabled')).toBeUndefined()
    expect((sw2.element as HTMLInputElement).checked).toBe(false)

    // 阳性对照：读取恢复后同一开关路径放行，载荷 = 盘上现状 + enabled 覆写（notify 保留）
    await sw2.setValue(true)
    await flushPromises()
    expect(sent('config_set')).toHaveLength(1)
    expect(sent('config_set')[0][2]).toEqual({ config: { ...REAL_CONFIG, enabled: true } })
    w.unmount()
  })

  it('已装载态 config_get 失败 → 服务端面板错误行替代表单 + saveConfig 函数级拦截 + 重试恢复 + 现状底载荷', async () => {
    mockLoadedStatus()
    const w = mount(MailboxView)
    await flushPromises()
    await w.findAll('button.mail-tab').find(b => b.text() === '服务端')!.trigger('click')
    await flushPromises()
    await flushPromises()
    const notice = w.find('[data-test="mailbox-config-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)
    // 表单（含保存按钮）被错误行替代——没有可点的「保存」面
    expect(w.find('.server-panel .panel-actions').exists()).toBe(false)

    // 函数级闸：绕过界面直接 saveConfig 不得以默认值表单整档覆盖
    requestMock.mockClear()
    const ok = await (w.vm as any).saveConfig()
    await flushPromises()
    expect(ok).toBe(false)
    expect(sent('config_set')).toHaveLength(0)

    // 重试成功 → 错误行消失、表单反映盘上现状、保存可用
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'config_get') return Promise.resolve({ path: 'w/config/config.mail.json', config: REAL_CONFIG })
      if (cmd === 'config_set') return Promise.resolve({ note: 'ok' })
      if (cmd === 'status') return Promise.resolve({ loaded: true })
      if (cmd === 'addr_list') return Promise.resolve({ addresses: [] })
      if (cmd === 'list') return Promise.resolve({ messages: [] })
      if (cmd === 'stats') return Promise.resolve({})
      return Promise.resolve({})
    })
    await notice.find('button').trigger('click')
    await flushPromises()
    await flushPromises()
    expect(w.find('[data-test="mailbox-config-load-error"]').exists()).toBe(false)
    expect(w.find('.server-panel .panel-actions').exists()).toBe(true)

    // 阳性对照：改一处限流值保存 → 载荷 = cfgRaw 现状为底 + 该键覆写（notify/client 段保留）
    const maxMsgs = w.findAll('input').find(i => (i.element as HTMLInputElement).placeholder === '20（0=不限）')!
    await maxMsgs.setValue('77')
    await w.find('.server-panel .panel-actions button').trigger('click')
    await flushPromises()
    await flushPromises()
    expect(sent('config_set')).toHaveLength(1)
    expect(sent('config_set')[0][2]).toEqual({
      config: {
        ...REAL_CONFIG,
        smtp: { ...REAL_CONFIG.smtp, max_messages_per_connection: 77 },
        pop3: {
          ...REAL_CONFIG.pop3,
          allow_plaintext_auth: false,
          idle_timeout_secs: 600,
          tls: { enabled: false, cert_path: '', key_path: '' },
        },
        client: {
          ...REAL_CONFIG.client,
          ca_cert_path: '',
          from: '',
          ehlo_name: '',
          dkim: { enabled: false, domain: '', selector: '', key_path: '' },
        },
      },
    })
    w.unmount()
  })

  it('读取成功 → 无错误行、表单反映盘上现状（回归护栏）', async () => {
    mockLoadedStatus()
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'config_get') return Promise.resolve({ path: 'p', config: REAL_CONFIG })
      if (cmd === 'status') return Promise.resolve({ loaded: true })
      if (cmd === 'addr_list') return Promise.resolve({ addresses: [] })
      if (cmd === 'list') return Promise.resolve({ messages: [] })
      if (cmd === 'stats') return Promise.resolve({})
      return Promise.resolve({})
    })
    const w = mount(MailboxView)
    await flushPromises()
    expect(w.findAll('.load-notice')).toHaveLength(0)
    await w.findAll('button.mail-tab').find(b => b.text() === '服务端')!.trigger('click')
    await flushPromises()
    await flushPromises()
    expect(w.findAll('.load-notice')).toHaveLength(0)
    expect((w.vm as any).cfg.smtpBind).toBe('10.0.0.5')
    expect((w.vm as any).cfgRaw).toEqual(REAL_CONFIG)
    w.unmount()
  })
})
