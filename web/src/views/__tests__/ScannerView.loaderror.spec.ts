import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { useToast } from '../../composables/useToast'

// BUG-20261218-006 回归锁：病毒扫描页两处读失败 = 显式错误态 + 写入口停用。
// ① scanner.status 失败旧形态只 console.error、engines 留 [] → 页面显示
//    「未检测到扫描引擎」假空态 + 层头「未启用」假徽标；空态里的「添加 ClamAV」
//    发 scanner.add = 后端 engines.insert 覆盖语义，磁盘上已配置的 clamav 条目
//    （自定义路径/下载源/数据目录/扫描开关）被整条默认值覆盖、安装状态重置 pending。
// ② scanner.config.get 失败旧形态 `catch { /* ignore */ }` → JSON 编辑器空白示人；
//    用户在「看起来是空的」编辑器里敲一份配置保存 = scanner.config.save 整文档替换。

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
}))
vi.mock('../../composables/useSSE', () => ({
  on: vi.fn(),
  off: vi.fn(),
}))

import ScannerView from '../ScannerView.vue'

const FAIL = 'connection lost: websocket disconnected'

const FILE_ENGINE = {
  name: 'clamav',
  enabled: true,
  url: 'https://file:1/clamav.zip',
  clamav_path: 'D:/tools/clamav',
  address: '127.0.0.1:3310',
  data_dir: 'D:/tools/clamav/database',
  scan_on_write: true,
  scan_on_download: true,
  scan_on_exec: false,
  state: { install_status: 'installed', install_error: '', last_install_attempt: '', db_status: 'ready', last_db_update: '' },
}

const REAL_STATUS = { engines: [FILE_ENGINE] }

const REAL_CONFIG = {
  enabled: ['clamav'],
  engines: { clamav: { url: 'https://file:1/clamav.zip', clamav_path: 'D:/tools/clamav' } },
  scan_on_write: true,
  max_file_size: 50,
}

function mockWith(opts: { statusFail?: boolean; configFail?: boolean; emptyEngines?: boolean }) {
  requestMock.mockImplementation((_m: string, cmd: string) => {
    if (cmd === 'status') {
      if (opts.statusFail) return Promise.reject(FAIL)
      return Promise.resolve(opts.emptyEngines ? { engines: [] } : REAL_STATUS)
    }
    if (cmd === 'config.get') return opts.configFail ? Promise.reject(FAIL) : Promise.resolve(REAL_CONFIG)
    return Promise.resolve({ engines: FILE_ENGINE })
  })
}

async function mountView() {
  const w = mount(ScannerView)
  await flushPromises()
  await flushPromises()
  return w
}

function sent(cmd: string) {
  return requestMock.mock.calls.filter(c => c[1] === cmd)
}

function buttonByText(w: ReturnType<typeof mount>, text: string) {
  return w.findAll('button').find(b => b.text() === text)
}

async function openConfigTab(w: ReturnType<typeof mount>) {
  await w.findAll('button.tab').find(b => b.text() === '配置')!.trigger('click')
  await flushPromises()
}

beforeEach(() => {
  requestMock.mockReset()
  useToast().toasts.splice(0)
  mockWith({})
})

afterEach(() => {
  vi.restoreAllMocks()
})

describe('ScannerView 读失败错误态（BUG-20261218-006）', () => {
  it('status 失败 → 错误行取代假空态、层头不再报「未启用」、addClamav 函数级拦截 + 重试恢复', async () => {
    mockWith({ statusFail: true })
    const w = await mountView()
    const notice = w.find('[data-test="scanner-engines-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)
    // 假空态不得出现：空态里的「添加」是整条引擎覆盖写
    expect(w.text()).not.toContain('未检测到扫描引擎')
    expect(buttonByText(w, '添加 ClamAV')).toBeUndefined()
    expect(w.find('[data-test="layer-status"]').text()).toBe('状态未知')

    // 函数级闸：绕过界面直接调 addClamav 也不得发覆盖写
    requestMock.mockClear()
    await (w.vm as any).addClamav()
    await flushPromises()
    expect(sent('add')).toHaveLength(0)

    // 重试成功 → 引擎卡与层头反映磁盘现状
    mockWith({})
    await w.find('[data-test="scanner-engines-load-error-retry"]').trigger('click')
    await flushPromises()
    await flushPromises()
    expect(w.find('[data-test="scanner-engines-load-error"]').exists()).toBe(false)
    expect(w.text()).toContain('CLAMAV')
    expect(w.text()).toContain('D:/tools/clamav')
    expect(w.find('[data-test="layer-status"]').text()).toBe('启用 1/1')
    w.unmount()
  })

  it('真空态（status 成功且无引擎）→ 空态与「添加 ClamAV」照常可用（阳性对照）', async () => {
    mockWith({ emptyEngines: true })
    const w = await mountView()
    expect(w.findAll('.load-notice')).toHaveLength(0)
    expect(w.text()).toContain('未检测到扫描引擎')
    const addBtn = buttonByText(w, '添加 ClamAV')
    expect(addBtn).toBeDefined()
    expect(addBtn!.attributes('disabled')).toBeUndefined()
    await addBtn!.trigger('click')
    await flushPromises()
    expect(sent('add')).toHaveLength(1)
    expect(sent('add')[0][2]).toEqual({ name: 'clamav' })
    w.unmount()
  })

  it('config.get 失败 → 配置页错误行 + 编辑钮停用 + saveConfig 函数级拦截 + 重试恢复后保存放行', async () => {
    mockWith({ configFail: true })
    const w = await mountView()
    await openConfigTab(w)
    const notice = w.find('[data-test="scanner-config-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)
    const editBtn = buttonByText(w, '编辑')
    expect(editBtn).toBeDefined()
    expect(editBtn!.attributes('disabled')).toBeDefined()
    // 引擎页签不受配置读失败牵连
    expect(w.find('[data-test="scanner-engines-load-error"]').exists()).toBe(false)

    // 函数级闸：绕过界面进入编辑态、塞一份合法 JSON，saveConfig 也不得整文档覆盖
    const vm = w.vm as any
    vm.editing = true
    vm.editConfig = '{"scan_on_write": true}'
    requestMock.mockClear()
    await vm.saveConfig()
    await flushPromises()
    expect(sent('config.save')).toHaveLength(0)

    // 重试成功 → 编辑钮恢复、编辑器内容 = 磁盘现状
    mockWith({})
    await w.find('[data-test="scanner-config-load-error-retry"]').trigger('click')
    await flushPromises()
    await flushPromises()
    expect(w.find('[data-test="scanner-config-load-error"]').exists()).toBe(false)
    vm.editing = false
    await flushPromises()
    const editBtn2 = buttonByText(w, '编辑')
    expect(editBtn2!.attributes('disabled')).toBeUndefined()
    await editBtn2!.trigger('click')
    const ta = w.find('textarea')
    expect(ta.exists()).toBe(true)
    expect((ta.element as HTMLTextAreaElement).value).toBe(JSON.stringify(REAL_CONFIG, null, 2))

    // 阳性对照：读取恢复后同一保存路径放行，载荷 = 磁盘现状 + 本地修改
    await ta.setValue(JSON.stringify({ ...REAL_CONFIG, scan_on_write: false }, null, 2))
    requestMock.mockClear()
    await buttonByText(w, '保存')!.trigger('click')
    await flushPromises()
    expect(sent('config.save')).toHaveLength(1)
    expect(sent('config.save')[0][2]).toEqual({ ...REAL_CONFIG, scan_on_write: false })
    w.unmount()
  })

  it('两路读取均成功 → 无错误行（回归护栏）', async () => {
    const w = await mountView()
    expect(w.findAll('.load-notice')).toHaveLength(0)
    expect(w.find('[data-test="layer-status"]').text()).toBe('启用 1/1')
    await openConfigTab(w)
    expect(w.findAll('.load-notice')).toHaveLength(0)
    expect(buttonByText(w, '编辑')!.attributes('disabled')).toBeUndefined()
    w.unmount()
  })
})
