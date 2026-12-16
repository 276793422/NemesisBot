// 公网发信（TAB5）/ 公网收信（TAB6）：TAB 导航 + 配置往返（client.ehlo_name /
// client.dkim.* / smtp.ehlo_name 读进表单、保存写回 config_set 载荷）+
// 「已知键视图 + 未知键保留」纪律（client / smtp 段嵌套 spread 不抹未知键）+
// 页内直填形态（TAB5 连接参数表单 / TAB6 收信服务面 + 快速注册地址，与
// TAB3/TAB4 同一 reactive cfg 双入口实时同步）+ 指南内容在场（六步信任面 /
// DKIM openssl 命令 / MX-A-PTR 收信三记录）。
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

function baseMock(config?: any) {
  requestMock.mockImplementation((_m: string, cmd: string) => {
    if (cmd === 'status') return Promise.resolve({ loaded: true, smtp: { running: false }, pop3: { running: false } })
    if (cmd === 'stats') return Promise.resolve({ mailboxes: [] })
    if (cmd === 'addr_list') return Promise.resolve({ addresses: ['bot@a.example'], default: 'bot@a.example' })
    if (cmd === 'list') return Promise.resolve({ items: [] })
    if (cmd === 'config_get') return Promise.resolve({ path: 'C:/ws/config/config.mail.json', config: config ?? { enabled: true } })
    if (cmd === 'config_set') return Promise.resolve({ ok: true, note: '已保存' })
    return Promise.resolve({})
  })
}

async function mountThenTab(tabText: string, config?: any) {
  baseMock(config)
  const w = mount(MailboxView)
  await flushPromises()
  await w.findAll('.mail-tab').find((b) => b.text() === tabText)!.trigger('click')
  await flushPromises()
  return w
}

function lastConfigSetPayload(): any {
  const call = requestMock.mock.calls.filter((c) => c[1] === 'config_set').at(-1)!
  return call[2].config
}

describe('MailboxView 公网 TAB 导航', () => {
  it('TAB 栏含【公网发信】【公网收信】；切换各自面板在场', async () => {
    const w = await mountThenTab('公网发信')
    const tabTexts = w.findAll('.mail-tab').map((b) => b.text())
    expect(tabTexts).toContain('公网发信')
    expect(tabTexts).toContain('公网收信')
    expect(w.find('.public-panel').exists()).toBe(true)
    await w.findAll('.mail-tab').find((b) => b.text() === '公网收信')!.trigger('click')
    await flushPromises()
    expect(w.find('.public-panel').exists()).toBe(false)
    expect(w.find('.pubreceive-panel').exists()).toBe(true)
    w.unmount()
  })
})

describe('TAB5 公网发信（直投）', () => {
  it('配置往返：盘上 client.ehlo_name / dkim 读进表单；保存写回 config_set 载荷', async () => {
    const w = await mountThenTab('公网发信', {
      enabled: true,
      client: {
        enabled: true,
        ehlo_name: 'mx.corp.example',
        dkim: { enabled: true, domain: 'corp.example', selector: 'nb', key_path: 'keys/dkim.priv.pem' },
        // 未知键（表单外）——保存后必须保留
        legacy_hint: 'keepme',
      },
    })
    const inputs = w.findAll('.public-panel input')
    const ehlo = inputs.find((i) => (i.element as HTMLInputElement).value === 'mx.corp.example')!
    expect(ehlo.exists()).toBe(true)
    // DKIM 开关勾选态来自盘上
    const checks = w.findAll('.public-panel input[type=checkbox]')
    expect((checks[0].element as HTMLInputElement).checked).toBe(true)
    // 保存 → 载荷含配置 + 未知键保留
    const saveBtn = w.findAll('.public-panel button').find((b) => b.text().includes('保存'))!
    await saveBtn.trigger('click')
    await flushPromises()
    const payload = lastConfigSetPayload()
    expect(payload.client.ehlo_name).toBe('mx.corp.example')
    expect(payload.client.dkim).toMatchObject({ enabled: true, domain: 'corp.example', selector: 'nb', key_path: 'keys/dkim.priv.pem' })
    expect(payload.client.legacy_hint).toBe('keepme')
    w.unmount()
  })

  it('缺省：无 client 段时表单空态，保存后 dkim 四键齐全（空值合法，空 = 功能关）', async () => {
    const w = await mountThenTab('公网发信')
    const saveBtn = w.findAll('.public-panel button').find((b) => b.text().includes('保存'))!
    await saveBtn.trigger('click')
    await flushPromises()
    const payload = lastConfigSetPayload()
    expect(payload.client.ehlo_name).toBe('')
    expect(payload.client.dkim).toEqual({ enabled: false, domain: '', selector: '', key_path: '' })
    w.unmount()
  })

  it('指南内容在场：直投定义、六步信任面、DKIM openssl 命令、连接参数表单', async () => {
    const w = await mountThenTab('公网发信')
    const text = w.find('.public-panel').text()
    expect(text).toContain('直投')
    expect(text).toContain('PTR')
    expect(text).toContain('SPF')
    expect(text).toContain('DMARC')
    expect(text).toContain('信誉')
    expect(w.find('.public-panel').html()).toContain('openssl genpkey')
    // 连接参数表单（与【发信客户端】TAB 同一组 cfg 字段）：MX 示例在 placeholder、
    // 直投说明在正文。
    expect(text).toContain('发信连接参数')
    expect(text).toContain('直投只需这四项')
    expect(w.find('.public-panel').html()).toContain('mx1.qq.com')
    w.unmount()
  })

  it('发信方式 radio：默认直投且三方专属字段（账号/密码）不可见；切三方即现', async () => {
    const w = await mountThenTab('公网发信')
    const radios = w.findAll('.public-panel input[type=radio]')
    expect(radios.length).toBe(2)
    // 默认直投（盘上无 send_mode 键 = 旧配置零漂移）
    expect((radios[0].element as HTMLInputElement).checked).toBe(true)
    expect((radios[0].element as HTMLInputElement).value).toBe('direct')
    expect(w.findAll('.public-panel input[type=radio]').filter((r) => (r.element as HTMLInputElement).checked).length).toBe(1)
    // 直投态：账号/密码输入框整组不存在（密码框是面板里唯一 type=password——
    // 文本断言不可用：radio 行描述本身含「账号/授权码」字样）
    expect(w.find('.public-panel input[type=password]').exists()).toBe(false)
    expect(w.findAll('.public-panel .fld').filter((l) => l.text().includes('登录账号')).length).toBe(0)
    // 切三方：互斥翻转 + 账号/密码字段出现
    await radios[1].setValue(true)
    expect((radios[0].element as HTMLInputElement).checked).toBe(false)
    expect((radios[1].element as HTMLInputElement).checked).toBe(true)
    expect(w.find('.public-panel input[type=password]').exists()).toBe(true)
    expect(w.findAll('.public-panel .fld').filter((l) => l.text().includes('登录账号')).length).toBe(1)
    w.unmount()
  })

  it('send_mode 往返：盘上 relay 读进 radio；切直投保存写 send_mode=direct', async () => {
    const w = await mountThenTab('公网发信', {
      enabled: true,
      client: { enabled: true, send_mode: 'relay', smtp_host: 'smtp.qq.com', username: 'nb@qq.com', password: 'authcode' },
    })
    const radios = w.findAll('.public-panel input[type=radio]')
    expect((radios[1].element as HTMLInputElement).checked).toBe(true)
    // relay 态账号读进表单
    const user = w.findAll('.public-panel input').find((i) => (i.element as HTMLInputElement).value === 'nb@qq.com')!
    expect(user.exists()).toBe(true)
    // 切回直投 → 账号密码输入框消失（值保留在 cfg，不显示即不打扰）
    await radios[0].setValue(true)
    expect(w.find('.public-panel input[type=password]').exists()).toBe(false)
    const saveBtn = w.findAll('.public-panel button').find((b) => b.text().includes('保存'))!
    await saveBtn.trigger('click')
    await flushPromises()
    expect(lastConfigSetPayload().client.send_mode).toBe('direct')
    w.unmount()
  })

  it('指南一键生成按钮：表单三格现读直传 dkim_keygen；回显 TXT 主机名与分段', async () => {
    const w = await mountThenTab('公网发信')
    // 按 placeholder 定位三格（卡片内还混着 EHLO input 与 DKIM 启用 checkbox，序号定位脆）
    const byPlaceholder = (p: string) =>
      w.findAll('.public-panel input').find((i) => i.attributes('placeholder') === p)!
    await byPlaceholder('your.domain').setValue('corp.example')
    await byPlaceholder('nb').setValue('nb-selector')
    await byPlaceholder('keys/dkim.priv.pem').setValue('keys/dkim.priv.pem')
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'dkim_keygen') {
        return Promise.resolve({
          ok: true, key_path: 'keys/dkim.priv.pem', bits: 2048,
          txt_host: 'nb-selector._domainkey.corp.example',
          txt_value: 'v=DKIM1; k=rsa; p=AAAABBBB',
          txt_segments: ['"v=DKIM1; k=rsa; p=AAAA"', '"BBBB"'],
        })
      }
      return Promise.resolve({})
    })
    const btn = w.findAll('.public-panel button').find((b) => b.text().includes('一键生成'))!
    await btn.trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.filter((c) => c[1] === 'dkim_keygen').at(-1)!
    // 表单三格现读直传（不依赖盘上配置——未保存也能生成）
    expect(call[2]).toEqual({ key_path: 'keys/dkim.priv.pem', domain: 'corp.example', selector: 'nb-selector' })
    // 回显块：落盘路径 + TXT 主机名 + 分段（>255 走多段）+ 手工折叠在场
    const res = w.find('.dkim-result')
    expect(res.exists()).toBe(true)
    expect(res.text()).toContain('keys/dkim.priv.pem')
    expect(res.text()).toContain('nb-selector._domainkey.corp.example')
    expect(res.text()).toContain('255')
    expect(w.findAll('.dkim-result .seg-row').length).toBe(2)
    expect(w.find('.public-panel .manual-way').exists()).toBe(true)
    expect(w.find('.public-panel .manual-way').text()).toContain('openssl genpkey')
    w.unmount()
  })

  it('一键生成前置闸：表单三格未填齐不发起请求', async () => {
    const w = await mountThenTab('公网发信')
    const before = requestMock.mock.calls.filter((c) => c[1] === 'dkim_keygen').length
    const btn = w.findAll('.public-panel button').find((b) => b.text().includes('一键生成'))!
    await btn.trigger('click')
    await flushPromises()
    const after = requestMock.mock.calls.filter((c) => c[1] === 'dkim_keygen').length
    expect(after).toBe(before)
    expect(w.find('.dkim-result').exists()).toBe(false)
    w.unmount()
  })

  it('一键生成拒绝分支：插件 ok=false（覆盖护栏）不渲染回显不假成功', async () => {
    const w = await mountThenTab('公网发信')
    const byPlaceholder = (p: string) =>
      w.findAll('.public-panel input').find((i) => i.attributes('placeholder') === p)!
    await byPlaceholder('your.domain').setValue('corp.example')
    await byPlaceholder('nb').setValue('nb-selector')
    await byPlaceholder('keys/dkim.priv.pem').setValue('keys/dkim.priv.pem')
    // wire 形态：插件拒绝经 proxy 落 data.ok=false（response 层无 error，不 reject）
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'dkim_keygen') {
        return Promise.resolve({ ok: false, err_msg: '私钥文件已存在：keys/dkim.priv.pem——覆盖会让已发布 DNS 的公钥对不上' })
      }
      return Promise.resolve({})
    })
    const btn = w.findAll('.public-panel button').find((b) => b.text().includes('一键生成'))!
    await btn.trigger('click')
    await flushPromises()
    // 拒绝 = 无回显块（不渲染空 TXT 假成功）
    expect(w.find('.dkim-result').exists()).toBe(false)
    w.unmount()
  })

  it('一键启用并保存：按生成时快照回填表单发 config_set（enabled=true + 快照三格）', async () => {
    const w = await mountThenTab('公网发信')
    const byPlaceholder = (p: string) =>
      w.findAll('.public-panel input').find((i) => i.attributes('placeholder') === p)!
    await byPlaceholder('your.domain').setValue('corp.example')
    await byPlaceholder('nb').setValue('nb-selector')
    await byPlaceholder('keys/dkim.priv.pem').setValue('keys/dkim.priv.pem')
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'dkim_keygen') {
        return Promise.resolve({
          ok: true, key_path: 'keys/dkim.priv.pem', bits: 2048,
          txt_host: 'nb-selector._domainkey.corp.example',
          txt_value: 'v=DKIM1; k=rsa; p=AAAABBBB',
          txt_segments: ['"v=DKIM1; k=rsa; p=AAAA"', '"BBBB"'],
        })
      }
      return Promise.resolve({})
    })
    await w.findAll('.public-panel button').find((b) => b.text().includes('一键生成'))!.trigger('click')
    await flushPromises()
    // 回显卡内出现「启用并保存」按钮——不让用户滚回上方找 checkbox
    const enableBtn = w.findAll('.dkim-result button').find((b) => b.text().includes('启用 DKIM 签名并保存'))!
    await enableBtn.trigger('click')
    await flushPromises()
    const cs = lastConfigSetPayload()
    expect(cs.client.dkim.enabled).toBe(true)
    expect(cs.client.dkim.domain).toBe('corp.example')
    expect(cs.client.dkim.selector).toBe('nb-selector')
    expect(cs.client.dkim.key_path).toBe('keys/dkim.priv.pem')
    // 成功后按钮退位为已启用文案
    expect(w.find('.dkim-result .dkim-enabled-note').text()).toContain('已启用并生效')
    w.unmount()
  })

  it('一键启用按快照回填：生成后改表单 selector 再启用，写入的是生成时快照值（防 DNS 记录与配置错位）', async () => {
    const w = await mountThenTab('公网发信')
    const byPlaceholder = (p: string) =>
      w.findAll('.public-panel input').find((i) => i.attributes('placeholder') === p)!
    await byPlaceholder('your.domain').setValue('corp.example')
    await byPlaceholder('nb').setValue('nb-selector')
    await byPlaceholder('keys/dkim.priv.pem').setValue('keys/dkim.priv.pem')
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'dkim_keygen') {
        return Promise.resolve({
          ok: true, key_path: 'keys/dkim.priv.pem', bits: 2048,
          txt_host: 'nb-selector._domainkey.corp.example',
          txt_value: 'v=DKIM1; k=rsa; p=AAAABBBB',
          txt_segments: ['"v=DKIM1; k=rsa; p=AAAA"', '"BBBB"'],
        })
      }
      return Promise.resolve({})
    })
    await w.findAll('.public-panel button').find((b) => b.text().includes('一键生成'))!.trigger('click')
    await flushPromises()
    // 生成后用户改了 selector（回显卡 DNS 记录还是 nb-selector 的）——
    // 此时点启用必须按快照回填，不允许把改动值写进配置。
    await byPlaceholder('nb').setValue('changed-selector')
    const enableBtn = w.findAll('.dkim-result button').find((b) => b.text().includes('启用 DKIM 签名并保存'))!
    await enableBtn.trigger('click')
    await flushPromises()
    const cs = lastConfigSetPayload()
    expect(cs.client.dkim.selector).toBe('nb-selector')
    expect(cs.client.dkim.domain).toBe('corp.example')
    // 表单三格也被回填为快照值（所见 DNS 记录 = 所配 selector）
    expect((byPlaceholder('nb').element as HTMLInputElement).value).toBe('nb-selector')
    w.unmount()
  })
})

describe('TAB6 公网收信', () => {
  it('配置往返：smtp.ehlo_name/bind/local_domains 读进表单；保存写回；smtp 段未知键保留', async () => {
    const w = await mountThenTab('公网收信', {
      enabled: true,
      smtp: { enabled: true, bind: '0.0.0.0', port: 2525, ehlo_name: 'mx.corp.example', local_domains: 'corp.example', custom_smtp_key: 42 },
    })
    const input = w.findAll('.pubreceive-panel input').find((i) => (i.element as HTMLInputElement).value === 'mx.corp.example')!
    expect(input.exists()).toBe(true)
    await input.setValue('new.corp.example')
    const saveBtn = w.findAll('.pubreceive-panel button').find((b) => b.text().includes('保存'))!
    await saveBtn.trigger('click')
    await flushPromises()
    const payload = lastConfigSetPayload()
    expect(payload.smtp.ehlo_name).toBe('new.corp.example')
    expect(payload.smtp.custom_smtp_key).toBe(42)
    expect(payload.smtp.port).toBe(2525)
    expect(payload.smtp.bind).toBe('0.0.0.0')
    expect(payload.smtp.local_domains).toEqual(['corp.example'])
    w.unmount()
  })

  it('快速注册收信地址：页内输入 + 注册按钮触发 addr_add 并清空输入', async () => {
    const w = await mountThenTab('公网收信')
    const input = w.find('.pubreceive-panel .addr-input')
    await input.setValue('user@corp.example')
    const btn = w.findAll('.pubreceive-panel button').find((b) => b.text().includes('注册'))!
    await btn.trigger('click')
    await flushPromises()
    const addCall = requestMock.mock.calls.filter((c) => c[1] === 'addr_add').at(-1)!
    expect(addCall[2]).toEqual({ address: 'user@corp.example' })
    // 注册成功后输入框清空（同一 addrInput ref 与【收信地址】TAB 共享）
    expect((w.find('.pubreceive-panel .addr-input').element as HTMLInputElement).value).toBe('')
    w.unmount()
  })

  it('指南内容在场：A 记录 / MX / PTR / 25 入站 / 非 open relay / SPF 挂账注记', async () => {
    const w = await mountThenTab('公网收信')
    const text = w.find('.pubreceive-panel').text()
    expect(text).toContain('A 记录')
    expect(text).toContain('MX 记录')
    expect(text).toContain('PTR')
    expect(text).toContain('25')
    expect(text).toContain('open relay')
    expect(text).toContain('SPF')
    expect(text).toContain('CAP_NET_BIND_SERVICE')
    w.unmount()
  })
})
