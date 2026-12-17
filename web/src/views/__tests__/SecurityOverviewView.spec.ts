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

// useSSE：mock 掉（MemoryView.spec 同款）——SSE handler 从 on mock 的
// calls 里提取驱动，不建真连接。
vi.mock('../../composables/useSSE', () => ({
  on: vi.fn(),
  off: vi.fn(),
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
    exec_deny: { available: true, total: 42, disabled: 0, extra: 0, custom_replacement: false, deny_enabled: true },
    scanner: { enabled: true, total: 1, enabled_count: 1, ready_count: 1 },
    global: { available: true, enabled: true },
    executor: { available: true, enabled: false, sandbox: false, vm: false },
    // #60 态势段（2026-12-05）
    events_timeline: [
      { ts: '2026-12-04T10:00:00Z', kind: 'pipeline_intercept', level: 'high', session_key: 's1', tool: 'exec', tool_name: '', target: 'rm -rf /', summary: '危险命令拦截' },
      { ts: '2026-12-04T09:00:00Z', kind: 'loop_governance', level: 'critical', session_key: 's2', tool: '', tool_name: '', target: '', summary: '交替循环熔断硬停' },
    ],
    alerts: { total: 7, by_kind: { loop_governance: 1, pipeline_intercept: 6 }, by_level: { critical: 3, high: 4 }, by_day: {} },
    trends: { days: Array.from({ length: 7 }, (_, i) => ({ date: `2026-12-0${i + 1}`, total: i, denied: i > 2 ? 1 : 0 })) },
    quarantine: { available: true, count: 3 },
    eval: { total_reports: 5, by_conclusion: { safe: 4, risk: 1 }, latest: { dir: '20261204_x_prompt', conclusion: 'risk' } },
    response_actions: [
      { ts: '2026-12-04T10:05:00Z', action: 'pause_worker', target: 'node-a', decision: 'executed', reason: 'HIGH 风暴窗口' },
    ],
    // #13 端点健康段（2026-12-05 批二）：available 恒真 + 动态快照。
    endpoint: {
      available: true,
      health: {
        watching: true,
        models: [
          { model: 'glm-5', total: 42, fail: 1, window: 20, recent_fail_rate: 0.05, degraded_watch: false, last_alert_secs_ago: null },
          { model: 'gpt-test', total: 20, fail: 7, window: 0, recent_fail_rate: 0, degraded_watch: true, last_alert_secs_ago: 12 },
        ],
      },
    },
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

  it('⑬ 危险闸行：总开关关（deny_enabled=false）→ 「已关闭」off 徽标（不得假绿 N/42）；键缺席 = 旧行为', async () => {
    requestMock.mockImplementation((_m: string, cmd: string, _d: any) => {
      if (cmd === 'overview') {
        const o = overviewResult()
        o.exec_deny = { available: true, total: 42, disabled: 0, extra: 1, custom_replacement: false, deny_enabled: false }
        return Promise.resolve(o)
      }
      return Promise.resolve({})
    })
    const w = await mountView()
    expect(w.find('[data-test="layer-status-⑬"]').text()).toContain('已关闭')
    expect(w.find('[data-test="layer-status-⑬"]').text()).not.toContain('42/42')
    // 键缺席形态（旧后端快照）走旧行为
    requestMock.mockImplementation((_m: string, cmd: string, _d: any) => {
      if (cmd === 'overview') return Promise.resolve(overviewResult())
      return Promise.resolve({})
    })
    const w2 = await mountView()
    expect(w2.find('[data-test="layer-status-⑬"]').text()).toContain('42/42 条生效')
    w.unmount()
    w2.unmount()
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

// #60 安全态势段（2026-12-05）：计数条 / 趋势 7 柱 / 时间线回放+SSE 实时 /
// 处置联动 / 端点占位。SSE handler 从 useSSE on mock 的 calls 提取驱动
//（MemoryView.spec 同款）。
import { on as sseOn, off as sseOff } from '../../composables/useSSE'

describe('SecurityOverviewView 安全态势段（#60）', () => {
  it('态势四卡渲染：计数条/趋势 7 柱/时间线回放/处置动作/端点健康行', async () => {
    const w = await mountView()
    const s = w.find('[data-test="situation-section"]')
    expect(s.exists()).toBe(true)
    expect(s.find('[data-test="stat-alerts"]').text()).toBe('7')
    expect(s.find('[data-test="stat-loopgov"]').text()).toBe('1')
    expect(s.find('[data-test="stat-quarantine"]').text()).toBe('3')
    expect(s.find('[data-test="stat-eval"]').text()).toBe('5')
    expect(s.findAll('.trend-col')).toHaveLength(7)
    // 时间线回放 2 行 + kind 中文标签
    expect(s.findAll('[data-test="timeline-row"]')).toHaveLength(2)
    expect(s.text()).toContain('管线拦截')
    expect(s.text()).toContain('循环治理')
    // 处置动作 1 行（decision=executed）
    expect(s.findAll('[data-test="action-row"]')).toHaveLength(1)
    expect(s.text()).toContain('pause_worker')
    // 端点健康行（#13 夹具两模型：正常/劣化徽标 + 失败率投影）
    const rows = s.findAll('[data-test="endpoint-row"]')
    expect(rows).toHaveLength(2)
    expect(rows[0].text()).toContain('glm-5')
    expect(rows[0].text()).toContain('正常')
    expect(rows[0].text()).toContain('5%')
    expect(rows[1].text()).toContain('劣化')
    expect(rows[1].text()).toContain('12s 前告警')
    w.unmount()
  })

  it('探测端点按钮 → security.endpoint.probe；结果行渲染两维状态', async () => {
    const w = await mountView()
    ;(requestMock as unknown as import('vitest').Mock).mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'overview') return Promise.resolve(overviewResult())
      if (cmd === 'endpoint.probe') {
        return Promise.resolve({
          probed_at_ms: 1,
          endpoints: [
            { api_base: 'https://api.example.com/v1', aliases: ['glm-5'], tls: { status: 'pass', detail: 'TLS 加密' }, reachability: { status: 'pass', detail: '可达（HTTP 404）' } },
            { api_base: '', aliases: ['fallback'], tls: { status: 'info', detail: '未配置' }, reachability: { status: 'info', detail: '无端点地址可探' } },
          ],
        })
      }
      if (cmd === 'config.get') return Promise.resolve({ default_action: 'deny' })
      if (cmd === 'chain_verify') return Promise.resolve({ valid: true, total_segments: 12, first_broken_index: null, broken_count: 0 })
      return Promise.resolve({})
    })
    await w.find('[data-test="endpoint-probe"]').trigger('click')
    await flushPromises()
    const calls = requestMock.mock.calls.filter(c => c[1] === 'endpoint.probe')
    expect(calls).toHaveLength(1)
    const probeRows = w.findAll('[data-test="probe-row"]')
    expect(probeRows).toHaveLength(2)
    expect(probeRows[0].text()).toContain('https://api.example.com/v1')
    expect(probeRows[0].text()).toContain('TLS 加密')
    expect(probeRows[1].text()).toContain('未配置 api_base')
    w.unmount()
  })

  it('SSE security_alert 实时 prepend + cap 30；卸载时 off 摘除同 handler', async () => {
    ;(sseOn as unknown as import('vitest').Mock).mockClear()
    ;(sseOff as unknown as import('vitest').Mock).mockClear()
    const w = await mountView()
    const handler = (sseOn as unknown as import('vitest').Mock).mock.calls
      .filter(c => c[0] === 'security_alert').at(-1)![1] as (d: any) => void
    handler({ kind: 'estop_triggered', level: 'critical', session_key: 'sx', tool: '', summary: '急停触发' })
    await flushPromises()
    expect(w.text()).toContain('急停触发')
    // 回放 2 + 实时 1
    expect(w.findAll('[data-test="timeline-row"]')).toHaveLength(3)
    // 无 kind 的杂载荷诚实忽略
    handler({ level: 'high' })
    await flushPromises()
    expect(w.findAll('[data-test="timeline-row"]')).toHaveLength(3)
    // cap 30：再灌 28 条 → 31 超 cap → 弹出最旧（回放第二行，时间线数组新→旧序）
    for (let i = 0; i < 28; i++) {
      handler({ kind: 'pipeline_intercept', level: 'low', summary: `事件${i}` })
    }
    await flushPromises()
    expect(w.findAll('[data-test="timeline-row"]')).toHaveLength(30)
    expect(w.text()).not.toContain('交替循环熔断硬停')
    // 卸载 → off 同 handler（导航去回不累积死 handler）
    w.unmount()
    expect(sseOff).toHaveBeenCalledWith('security_alert', handler)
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

// 国标批 3 面板错误态（BUG-20261218-005 前端消费臂）：后端对损坏台账/
// 配置诚实 Err（拒读写）；面板不得把零计数与缺省空表单当当前事实渲染。
// 旧形态 catch-all 静默——理由「模块缺席（裁剪态）面板不渲染」恒不成立
//（面板存在即 complianceEnabled 真），吞掉的只会是真实失败。
describe('SecurityOverviewView 合规面板加载错误态（BUG-20261218-005）', () => {
  const CORRUPT_LEDGER =
    '投诉台账损坏（C:/ws/feedback/ledger.json）: expected value at line 1 column 2'
  const CORRUPT_TP =
    'config.transparency.json 解析失败: expected value at line 1 column 1——get 拒绝投影缺省（损坏即失真）；请手工修正该文件'

  function baseImpl(extra: (m: string, cmd: string) => any) {
    return (_m: string, cmd: string, _d: any) => {
      if (cmd === 'overview') return Promise.resolve(overviewResult())
      if (cmd === 'config.get') return Promise.resolve({ default_action: 'deny' })
      const hit = extra(_m, cmd)
      return hit === undefined ? Promise.resolve({}) : hit
    }
  }

  it('投诉台账读失败 → 统计行与空态行不渲染，错误行携带后端原文；时限输入与保存禁用；刷新成功后错误态清除', async () => {
    requestMock.mockImplementation(
      baseImpl((m, cmd) =>
        m === 'feedback' && (cmd === 'list' || cmd === 'config_get') ? Promise.reject(CORRUPT_LEDGER) : undefined,
      ),
    )
    const w = await mountView()
    const err = w.find('[data-test="feedback-load-error"]')
    expect(err.exists()).toBe(true)
    expect(err.text()).toContain(CORRUPT_LEDGER)
    // 零计数 / 「暂无记录」是合规陈述——数据面未证实时不得渲染
    expect(w.find('[data-test="feedback-stats"]').exists()).toBe(false)
    expect(w.find('[data-test="fb-empty"]').exists()).toBe(false)
    // 时限输入停留在缺省 72（非真实配置值）——禁止以缺省基底覆盖真实配置
    expect((w.find('[data-test="fb-deadline"]').element as HTMLInputElement).disabled).toBe(true)
    expect((w.find('[data-test="fb-deadline-save"]').element as HTMLButtonElement).disabled).toBe(true)
    // 受理入口保持可用（提交是后端整账 RMW 追加，无缺省基底覆盖面；后端拒绝经 toast 诚实上报）
    expect((w.find('[data-test="fb-submit"]').element as HTMLButtonElement).disabled).toBe(false)

    requestMock.mockImplementation(
      baseImpl((m, cmd) => {
        if (m !== 'feedback') return undefined
        if (cmd === 'list') return Promise.resolve({ total: 3, pending: 1, overdue: 0, entries: [] })
        if (cmd === 'config_get') return Promise.resolve({ deadline_hours: 48 })
        return undefined
      }),
    )
    await w.find('[data-test="feedback-refresh"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="feedback-load-error"]').exists()).toBe(false)
    expect(w.find('[data-test="feedback-stats"]').text()).toContain('台账 3 条')
    expect(w.find('[data-test="fb-empty"]').exists()).toBe(true)
    expect((w.find('[data-test="fb-deadline"]').element as HTMLInputElement).value).toBe('48')
    expect((w.find('[data-test="fb-deadline-save"]').element as HTMLButtonElement).disabled).toBe(false)
    w.unmount()
  })

  it('透明度配置读失败 → 表单不渲染 + 保存禁用（缺省基底的整表 PATCH 会把已声明字段覆盖成空串）；重试成功后表单恢复真实值', async () => {
    requestMock.mockImplementation(
      baseImpl((m, cmd) => (m === 'transparency' && cmd === 'get' ? Promise.reject(CORRUPT_TP) : undefined)),
    )
    const w = await mountView()
    const err = w.find('[data-test="tp-load-error"]')
    expect(err.exists()).toBe(true)
    expect(err.text()).toContain('解析失败')
    // 缺省空表单 = 虚假「未配置」陈述；其整表保存载荷 = 全字段空串覆盖
    expect(w.find('[data-test="tp-service-name"]').exists()).toBe(false)
    expect(w.find('[data-test="tp-statement"]').exists()).toBe(false)
    expect(w.find('[data-test="tp-data-retention"]').exists()).toBe(false)
    expect((w.find('[data-test="tp-enabled"]').element as HTMLInputElement).disabled).toBe(true)
    expect((w.find('[data-test="tp-save"]').element as HTMLButtonElement).disabled).toBe(true)
    await w.find('[data-test="tp-save"]').trigger('click')
    await flushPromises()
    expect(requestMock.mock.calls.filter(c => c[0] === 'transparency' && c[1] === 'set')).toHaveLength(0)

    requestMock.mockImplementation(
      baseImpl((m, cmd) =>
        m === 'transparency' && cmd === 'get'
          ? Promise.resolve({
              enabled: true,
              service_name: '既有服务名',
              operator: '既有主体',
              contact: 'old@x',
              statement: '既有声明',
              ai_disclosure: '既有披露',
              data_retention: '既有留存',
              updated_at: '2026-12-17',
            })
          : undefined,
      ),
    )
    await w.find('[data-test="tp-retry"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="tp-load-error"]').exists()).toBe(false)
    expect((w.find('[data-test="tp-service-name"]').element as HTMLInputElement).value).toBe('既有服务名')
    expect((w.find('[data-test="tp-statement"]').element as HTMLTextAreaElement).value).toBe('既有声明')
    expect((w.find('[data-test="tp-enabled"]').element as HTMLInputElement).disabled).toBe(false)
    expect((w.find('[data-test="tp-save"]').element as HTMLButtonElement).disabled).toBe(false)
    w.unmount()
  })
})
