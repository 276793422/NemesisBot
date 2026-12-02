import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { createRouter, createMemoryHistory } from 'vue-router'
import { useToast } from '../../composables/useToast'

// 安全总览页 spec（十层页面化 2026-11-10；⑪⑫⑬ 编号 2026-11-14 拍板；
// 2026-11-21 ⑬ 重指危险闸、凭据隔离撤号列尾）：防线状态表（①…⑬ + 无号
// 凭据隔离行，行内容来自 security.overview 聚合快照）+ 运行状态区
// （只读）+ 链校验按钮 + JSON
// 编辑器（唯一任意键写入口）。

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
}))

// 配置备份传输面（2026-12-03 后补）：fetch 面不做真网络，mock 掉。
const uploadZipMock = vi.hoisted(() => vi.fn())
const downloadZipMock = vi.hoisted(() => vi.fn())
vi.mock('../../composables/useConfigBackup', () => ({
  uploadConfigZip: (...args: any[]) => uploadZipMock(...args),
  downloadConfigExport: (...args: any[]) => downloadZipMock(...args),
}))

import SecurityOverviewView from '../SecurityOverviewView.vue'

function overviewResult() {
  return {
    layers: {
      injection: { enabled: true, threshold: 0.7, threshold_configured: false },
      command_guard: { enabled: true },
      abac: { standalone_switch: false },
      credential: { enabled: true },
      dlp: { enabled: true, rules: ['email'], action: 'block', low_confidence_action: 'log', inbound_action: 'log' },
      ssrf: { enabled: true, allowed_hosts: ['127.0.0.1'] },
      audit: { log_file_enabled: true, chain_enabled: false },
      default_action: 'deny',
      effective: 'restart',
    },
    intercepts: { total: 42, denied: 7, by_policy: { abac: { total: 30, denied: 5, last_ts: '' }, command_guard: { total: 12, denied: 2, last_ts: '' } } },
    chain: { present: true, segments: 12 },
    estop: { injected: true, engaged: false },
    plan_mode: { available: true, mode: 'build' },
    editor: { injected: true, full_access: false, external_write: false },
    approvals: { injected: true, enabled: false, auto_approved_count: 0 },
    guardian: { mode: 'critical', failure_policy: 'ask' },
    vault: { exists: true },
    exec_deny: { available: true, total: 42, disabled: 0, extra: 0, custom_replacement: false },
    scanner: { enabled: true, total: 1, enabled_count: 1, ready_count: 1 },
    global: { available: true, enabled: true },
    executor: { available: true, enabled: false, sandbox: false, vm: false },
  }
}

function makeRouter() {
  return createRouter({
    history: createMemoryHistory(),
    routes: [
      { path: '/', component: { template: '<div />' } },
      { path: '/settings', component: { template: '<div />' } },
      { path: '/security/approval', component: { template: '<div />' } },
    ],
  })
}

async function mountView() {
  const router = makeRouter()
  const w = mount(SecurityOverviewView, { global: { plugins: [router] } })
  await flushPromises()
  return w
}

beforeEach(() => {
  requestMock.mockReset()
  uploadZipMock.mockReset()
  downloadZipMock.mockReset()
  useToast().toasts.splice(0)
  requestMock.mockImplementation((_m: string, cmd: string, _data: any) => {
    if (cmd === 'overview') return Promise.resolve(overviewResult())
    if (cmd === 'config.get') return Promise.resolve({ default_action: 'deny' })
    if (cmd === 'config.save') return Promise.resolve({ saved: true })
    if (cmd === 'chain_verify') return Promise.resolve({ valid: true, total_segments: 12, first_broken_index: null, broken_count: 0 })
    return Promise.resolve({})
  })
})

describe('SecurityOverviewView 防线状态表', () => {
  it('渲染 14 行（①…⑬ + 凭据隔离无号行）；行文本带层号/摘要（阈值/DLP 处置/白名单/引擎计数/Guardian 档/词表生效数）', async () => {
    const w = await mountView()
    const rows = w.find('[data-test="layers-table"]').findAll('tbody tr')
    expect(rows).toHaveLength(14)
    expect(w.text()).toContain('判定阈值 0.7（默认）')
    expect(w.text()).toContain('处置 block')
    expect(w.text()).toContain('白名单 1 项')
    expect(w.text()).toContain('引擎 1 个')
    expect(w.text()).toContain('CRITICAL 全审')
    expect(w.text()).toContain('已初始化')
    expect(w.text()).toContain('42/42 条生效')
    w.unmount()
  })

  it('⑦ 病毒扫描行：enabled 但无就绪引擎 → 「未就绪」warn 徽标', async () => {
    requestMock.mockImplementation((_m: string, cmd: string, _d: any) => {
      if (cmd === 'overview') {
        const o = overviewResult()
        o.scanner = { enabled: true, total: 1, enabled_count: 1, ready_count: 0 }
        return Promise.resolve(o)
      }
      return Promise.resolve({})
    })
    const w = await mountView()
    expect(w.find('[data-test="layer-status-⑦"]').text()).toContain('未就绪')
    w.unmount()
  })

  it('行点击跳对应页（⑨ → /sandbox）', async () => {
    const router = makeRouter()
    const pushSpy = vi.spyOn(router, 'push')
    const w = mount(SecurityOverviewView, { global: { plugins: [router] } })
    await flushPromises()
    await w.find('[data-test="layer-row-⑨"]').trigger('click')
    await flushPromises()
    expect(pushSpy).toHaveBeenCalledWith('/sandbox')
    w.unmount()
  })
})

describe('SecurityOverviewView 运行状态区 + 链校验', () => {
  it('状态区只读渲染：estop 未触发 / Plan Build / Full Access 关 / 免打扰关 / 总闸开启', async () => {
    const w = await mountView()
    const states = w.find('[data-test="runtime-states"]').text()
    expect(states).toContain('未触发')
    expect(states).toContain('Build')
    expect(states).toContain('关闭')
    expect(states).toContain('总闸开启')
    w.unmount()
  })

  it('链校验按钮 → logs.chain_verify；结果展示通过文案', async () => {
    const w = await mountView()
    requestMock.mockClear()
    await w.find('[data-test="overview-chain-verify"]').trigger('click')
    await flushPromises()
    expect(requestMock).toHaveBeenCalledWith('logs', 'chain_verify')
    expect(w.find('[data-test="overview-chain-result"]').text()).toContain('通过')
    w.unmount()
  })
})

describe('SecurityOverviewView JSON 编辑器', () => {
  it('编辑 → textarea 出现；保存 → config.save 载荷为解析后 JSON', async () => {
    const w = await mountView()
    requestMock.mockClear()
    await w.find('[data-test="json-edit"]').trigger('click')
    const editor = w.find('[data-test="json-editor"]')
    expect(editor.exists()).toBe(true)
    await editor.setValue('{"default_action":"allow","layers":{}}')
    await w.find('[data-test="json-save"]').trigger('click')
    await flushPromises()
    const saveCalls = requestMock.mock.calls.filter(c => c[1] === 'config.save')
    expect(saveCalls.length).toBe(1)
    expect(saveCalls[0][2]).toEqual({ default_action: 'allow', layers: {} })
    w.unmount()
  })

  it('JSON 非法 → error toast 且不退出编辑态', async () => {
    const w = await mountView()
    await w.find('[data-test="json-edit"]').trigger('click')
    await w.find('[data-test="json-editor"]').setValue('{oops')
    await w.find('[data-test="json-save"]').trigger('click')
    await flushPromises()
    expect(useToast().toasts.some(t => t.type === 'error')).toBe(true)
    expect(w.find('[data-test="json-editor"]').exists()).toBe(true)
    w.unmount()
  })
})

// 配置备份传输面（2026-12-03 后补）：导出→下载取件 + 浏览器选 zip 上传导入。
describe('SecurityOverviewView 配置备份传输面', () => {
  function exportResult() {
    return {
      saved: 'C:/ws/logs/config_exports/config_export_20261203_000000_000.zip',
      file_name: 'config_export_20261203_000000_000.zip',
      files: 5,
      redacted: false,
      redacted_count: 0,
      level: 'basic',
    }
  }

  it('下载按钮初始禁用；导出返回 file_name 后启用；点击调 downloadConfigExport(file_name)', async () => {
    const w = await mountView()
    const dl = w.find('[data-test="do-download"]')
    expect(dl.exists()).toBe(true)
    expect((dl.element as HTMLButtonElement).disabled).toBe(true)

    requestMock.mockImplementation(async (_m: string, cmd: string) => {
      if (cmd === 'export') return exportResult()
      if (cmd === 'overview') return overviewResult()
      if (cmd === 'config.get') return { default_action: 'deny' }
      return {}
    })
    await w.find('[data-test="do-export"]').trigger('click')
    await flushPromises()
    expect((w.find('[data-test="do-download"]').element as HTMLButtonElement).disabled).toBe(false)
    expect(w.find('[data-test="last-export"]').text()).toContain('config_export_20261203_000000_000.zip')

    downloadZipMock.mockResolvedValue(undefined)
    await w.find('[data-test="do-download"]').trigger('click')
    await flushPromises()
    expect(downloadZipMock).toHaveBeenCalledWith('config_export_20261203_000000_000.zip')
    expect(useToast().toasts.some(t => t.type === 'success' && t.message.includes('下载'))).toBe(true)
    w.unmount()
  })

  it('浏览器选 zip → confirm → uploadConfigZip → config.import 用返回的 path', async () => {
    const confirmSpy = vi.spyOn(window, 'confirm').mockReturnValue(true)
    const w = await mountView()
    const file = new File([new Uint8Array([0x50, 0x4b, 0x03, 0x04])], 'my-export.zip', {
      type: 'application/zip',
    })
    const input = w.find('[data-test="import-file"]').element as HTMLInputElement
    Object.defineProperty(input, 'files', { value: [file], configurable: true })

    uploadZipMock.mockResolvedValue({ id: 'cfg_1.zip', path: 'C:/srv/uploads/cfg_1.zip', size: 4 })
    requestMock.mockImplementation(async (_m: string, cmd: string) => {
      if (cmd === 'import') return { imported: ['config.json'], skipped: [], redacted_markers_resolved: 0 }
      if (cmd === 'overview') return overviewResult()
      if (cmd === 'config.get') return { default_action: 'deny' }
      return {}
    })

    await w.find('[data-test="import-file"]').trigger('change')
    await flushPromises()
    expect(confirmSpy).toHaveBeenCalled()
    expect(uploadZipMock).toHaveBeenCalledWith(file)
    const importCalls = requestMock.mock.calls.filter(c => c[1] === 'import')
    expect(importCalls.length).toBe(1)
    expect(importCalls[0][2]).toEqual({ path: 'C:/srv/uploads/cfg_1.zip' })
    expect(useToast().toasts.some(t => t.type === 'success' && t.message.includes('导入完成'))).toBe(true)
    // 选择器复位（允许重选同一文件）
    expect((w.find('[data-test="import-file"]').element as HTMLInputElement).value).toBe('')
    confirmSpy.mockRestore()
    w.unmount()
  })

  it('confirm 取消 → 不上传不导入', async () => {
    const confirmSpy = vi.spyOn(window, 'confirm').mockReturnValue(false)
    const w = await mountView()
    const file = new File([new Uint8Array([0x50, 0x4b])], 'x.zip', { type: 'application/zip' })
    const input = w.find('[data-test="import-file"]').element as HTMLInputElement
    Object.defineProperty(input, 'files', { value: [file], configurable: true })
    await w.find('[data-test="import-file"]').trigger('change')
    await flushPromises()
    expect(uploadZipMock).not.toHaveBeenCalled()
    expect(requestMock.mock.calls.filter(c => c[1] === 'import')).toHaveLength(0)
    confirmSpy.mockRestore()
    w.unmount()
  })
})
