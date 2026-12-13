// DevEnvTab（2026-12-13 dev_env 批）：开发环境盘点 TAB 1 组件测试。
// WSAPI / toast 全 mock；覆盖加载渲染 / 状态徽标语义 / 注入开关 /
// 覆盖编辑保存与清除 / 自定义工具增删改 / 多实例点选 / 预览弹窗 / 失效标红。
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { mount, flushPromises } from '@vue/test-utils'

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: requestMock }),
}))
const toastMocks = vi.hoisted(() => ({
  success: vi.fn(),
  warn: vi.fn(),
  error: vi.fn(),
}))
vi.mock('../../composables/useToast', () => ({
  useToast: () => toastMocks,
}))
// confirm（删除自定义工具用）
vi.stubGlobal('confirm', vi.fn(() => true))

import DevEnvTab from '../../components/coding/DevEnvTab.vue'

function tool(over: Record<string, unknown> = {}) {
  return {
    id: 'rust',
    name: 'Rust (rustc/cargo)',
    category: 'languages',
    category_label: '编程语言运行时',
    description: '',
    builtin: true,
    multi_instance: false,
    source: 'detected',
    path: 'C:\\Users\\me\\.cargo\\bin\\cargo.exe',
    version: '1.90.0',
    in_path: true,
    init_script: null,
    extra_info: null,
    note: null,
    enabled: true,
    path_valid: true,
    has_override: false,
    instances: [],
    auto_fixed_note: null,
    detected_path: null,
    ...over,
  }
}

function view(over: Record<string, unknown> = {}) {
  return {
    platform: 'windows',
    scanned_at: '2026-12-13T00:00:00Z',
    inject_enabled: true,
    ready_count: 2,
    total_count: 29,
    invalid_count: 1,
    items: [
      tool(),
      tool({ id: 'go', name: 'Go', path: 'C:\\Go\\bin\\go.exe', version: '1.25' }),
      tool({ id: 'python', name: 'Python', source: 'missing', path: null, version: null, in_path: false }),
      tool({ id: 'msvc', name: 'MSVC', path: 'C:\\gone\\vcvars64.bat', path_valid: false, init_script: 'C:\\gone\\vcvars64.bat' }),
    ],
    rendered_preview: '# Local Dev Environment\n- Rust 1.90.0: C:\\Users\\me\\.cargo\\bin\\cargo.exe',
    ...over,
  }
}

function mountTab() {
  return mount(DevEnvTab)
}

beforeEach(() => {
  requestMock.mockReset()
  toastMocks.success.mockClear()
  toastMocks.error.mockClear()
  requestMock.mockImplementation((_m: string, cmd: string) => {
    if (cmd === 'dev_env.get') return Promise.resolve(view())
    return Promise.resolve(view())
  })
})

describe('DevEnvTab 加载与渲染', () => {
  it('挂载即拉 dev_env.get；分类分组卡片渲染；统计徽标', async () => {
    const w = mountTab()
    await flushPromises()
    expect(requestMock).toHaveBeenCalledWith('coding', 'dev_env.get')
    expect(w.find('[data-test="dev-env-ready-badge"]').text()).toBe('2/29 可注入')
    // 四条工具都渲染（missing 也入列展示）
    expect(w.find('[data-test="dev-env-item-rust"]').exists()).toBe(true)
    expect(w.find('[data-test="dev-env-item-python"]').exists()).toBe(true)
    expect(w.text()).toContain('Rust (rustc/cargo)')
  })

  it('状态徽标语义：就绪/未检测/路径失效', async () => {
    const w = mountTab()
    await flushPromises()
    const rust = w.find('[data-test="dev-env-item-rust"]')
    expect(rust.text()).toContain('就绪')
    const py = w.find('[data-test="dev-env-item-python"]')
    expect(py.text()).toContain('未检测')
    const msvc = w.find('[data-test="dev-env-item-msvc"]')
    expect(msvc.text()).toContain('路径失效')
    expect(msvc.classes()).toContain('tool-row-invalid')
    // 失效项顶部出现红色计数徽标
    expect(w.find('[data-test="dev-env-invalid-badge"]').text()).toContain('1')
  })

  it('未在 PATH 徽标 + 激活脚本徽标', async () => {
    const v = view()
    v.items = [tool({ in_path: false, init_script: 'C:\\vs\\vcvars64.bat' })]
    requestMock.mockResolvedValue(v)
    const w = mountTab()
    await flushPromises()
    expect(w.text()).toContain('不在 PATH')
    expect(w.text()).toContain('需激活脚本')
  })

  it('wire 契约回归：instances 键缺席（后端 skip_serializing_if 空列表）不崩渲染', async () => {
    // 真实 wire 形态：EffectiveToolView.instances 带 skip_serializing_if =
    // "Vec::is_empty"——多实例内置项在无扫描快照时（如种子态 msvc）键整缺席。
    // 旧实现 `t.instances.length` 直接崩掉整组件渲染（e2e 实录 2026-12-13）。
    const v = view()
    const msvc = tool({
      id: 'msvc', name: 'MSVC', multi_instance: true,
      path: 'C:\\gone\\vcvars64.bat', path_valid: false, has_override: true,
      init_script: 'C:\\gone\\vcvars64.bat',
    })
    delete (msvc as Record<string, unknown>).instances
    v.items = [msvc]
    requestMock.mockResolvedValue(v)
    const w = mountTab()
    await flushPromises()
    const row = w.find('[data-test="dev-env-item-msvc"]')
    expect(row.exists()).toBe(true)
    expect(row.text()).toContain('路径失效')
    // 覆盖编辑弹窗同款访问点（overrideTarget.instances）同样不崩
    await w.find('[data-test="dev-env-edit-msvc"]').trigger('click')
    await flushPromises()
    expect(w.text()).toContain('编辑覆盖 — MSVC')
  })
})

describe('DevEnvTab 注入开关与扫描', () => {
  it('注入开关写失败 → toast.error + 回滚重拉 dev_env.get', async () => {
    const w = mountTab()
    await flushPromises()
    requestMock.mockClear()
    requestMock.mockImplementation((_m: string, cmd: string, data?: any) => {
      if (cmd === 'dev_env.set_inject' && data?.enabled === false) {
        return Promise.reject(new Error('落盘失败'))
      }
      return Promise.resolve(view())
    })
    await w.find('[data-test="dev-env-inject-toggle"]').setValue(false)
    await flushPromises()
    expect(toastMocks.error).toHaveBeenCalled()
    // 回滚：重新拉取 dev_env.get
    expect(requestMock.mock.calls.some(c => c[1] === 'dev_env.get')).toBe(true)
  })

  it('注入开关写成功 → toast.success + 视图替换', async () => {
    // 独立挂载（失败路径会留下 DOM checked 与 vnode 脱钩的状态，
    // Vue patch 对同值 :checked 不回写——全新挂载保证事件触发）。
    const w = mountTab()
    await flushPromises()
    requestMock.mockClear()
    requestMock.mockImplementation((_m: string, cmd: string, data?: any) => {
      if (cmd === 'dev_env.set_inject' && data?.enabled === false) {
        return Promise.resolve(view({ inject_enabled: false }))
      }
      return Promise.resolve(view())
    })
    await w.find('[data-test="dev-env-inject-toggle"]').setValue(false)
    await flushPromises()
    expect(toastMocks.success).toHaveBeenCalled()
    expect((w.find('[data-test="dev-env-inject-toggle"]').element as HTMLInputElement).checked).toBe(false)
  })

  it('重新扫描 → dev_env.scan（带 120s 超时参数）', async () => {
    const w = mountTab()
    await flushPromises()
    requestMock.mockClear()
    requestMock.mockResolvedValue(view())
    await w.find('[data-test="dev-env-scan"]').trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.find(c => c[1] === 'dev_env.scan')!
    expect(call).toBeTruthy()
    expect(call[2]).toEqual({})
    expect(call[3]).toBe(120000)
    expect(toastMocks.success).toHaveBeenCalled()
  })
})

describe('DevEnvTab 内置覆盖编辑', () => {
  it('编辑 → 改路径 → 保存写 dev_env.save_override（null 化空字段）', async () => {
    const w = mountTab()
    await flushPromises()
    requestMock.mockClear()
    await w.find('[data-test="dev-env-edit-rust"]').trigger('click')
    const pathInput = w.find('[data-test="override-path-rust"]')
    expect((pathInput.element as HTMLInputElement).value).toBe('C:\\Users\\me\\.cargo\\bin\\cargo.exe')
    await pathInput.setValue('D:\\new\\cargo.exe')
    await w.find('[data-test="override-save"]').trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.find(c => c[1] === 'dev_env.save_override')!
    expect(call[2].id).toBe('rust')
    expect(call[2].path).toBe('D:\\new\\cargo.exe')
    // 空 note / init_script / preferred_instance → null
    expect(call[2].note).toBeNull()
    expect(toastMocks.success).toHaveBeenCalled()
  })

  it('清除覆盖走 clear_override:true', async () => {
    const v = view()
    v.items = [tool({ has_override: true, source: 'user' })]
    requestMock.mockResolvedValue(v)
    const w = mountTab()
    await flushPromises()
    requestMock.mockClear()
    await w.find('[data-test="dev-env-edit-rust"]').trigger('click')
    await w.findAll('button').find(b => b.text() === '清除覆盖')!.trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.find(c => c[1] === 'dev_env.save_override')!
    expect(call[2]).toEqual({ id: 'rust', clear_override: true })
  })
})

describe('DevEnvTab 自定义工具', () => {
  it('添加：id/name/path 校验走后端（空表单提交 → 后端报错 toast，不关弹窗）', async () => {
    const w = mountTab()
    await flushPromises()
    requestMock.mockClear()
    // 模拟后端校验拒绝（名称/路径为空）
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'dev_env.upsert_custom') return Promise.reject(new Error('工具名称不能为空'))
      return Promise.resolve(view())
    })
    await w.find('[data-test="dev-env-add-custom"]').trigger('click')
    await w.find('[data-test="custom-save"]').trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.find(c => c[1] === 'dev_env.upsert_custom')!
    expect(call[2].id).toBe('')
    expect(toastMocks.error).toHaveBeenCalled()
    expect(w.find('[data-test="custom-save"]').exists()).toBe(true) // 弹窗未关
  })

  it('添加成功 → 弹窗关闭 + 视图刷新', async () => {
    const w = mountTab()
    await flushPromises()
    requestMock.mockClear()
    await w.find('[data-test="dev-env-add-custom"]').trigger('click')
    await w.find('[data-test="custom-id"]').setValue('keil-mdk')
    await w.find('[data-test="custom-name"]').setValue('Keil MDK')
    await w.find('[data-test="custom-path"]').setValue('D:\\Keil\\UV4.exe')
    await w.find('[data-test="custom-save"]').trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.find(c => c[1] === 'dev_env.upsert_custom')!
    expect(call[2]).toMatchObject({ id: 'keil-mdk', name: 'Keil MDK', path: 'D:\\Keil\\UV4.exe', category: 'other' })
    expect(w.find('[data-test="custom-save"]').exists()).toBe(false)
    expect(toastMocks.success).toHaveBeenCalled()
  })

  it('自定义条目渲染删除按钮，删除走 dev_env.delete_custom', async () => {
    const v = view()
    v.items = [tool({ id: 'my-tool', name: 'My Tool', builtin: false, source: 'custom' })]
    requestMock.mockResolvedValue(v)
    const w = mountTab()
    await flushPromises()
    requestMock.mockClear()
    const row = w.find('[data-test="dev-env-item-my-tool"]')
    await row.findAll('button').find(b => b.text() === '删除')!.trigger('click')
    await flushPromises()
    const call = requestMock.mock.calls.find(c => c[1] === 'dev_env.delete_custom')!
    expect(call[2]).toEqual({ id: 'my-tool' })
  })

  it('自定义条目渲染编辑按钮（复用同一弹窗带 id）', async () => {
    const v = view()
    v.items = [tool({ id: 'my-tool', name: 'My Tool', builtin: false, source: 'custom', note: '提示' })]
    requestMock.mockResolvedValue(v)
    const w = mountTab()
    await flushPromises()
    requestMock.mockClear()
    const row = w.find('[data-test="dev-env-item-my-tool"]')
    await row.findAll('button').find(b => b.text() === '编辑')!.trigger('click')
    expect((w.find('[data-test="custom-id"]').element as HTMLInputElement).value).toBe('my-tool')
    expect((w.find('[data-test="custom-id"]').element as HTMLInputElement).disabled).toBe(true)
  })
})

describe('DevEnvTab 多实例', () => {
  it('多实例点选 → dev_env.save_override preferred_instance', async () => {
    const inst = (id: string, label: string, cpp: boolean) => ({
      instance_id: id,
      label,
      version: '17.0',
      install_path: `C:\\vs\\${id}`,
      init_script: null,
      anchor_path: null,
      has_cpp_tools: cpp,
      workloads: [],
    })
    const v = view()
    v.items = [
      tool({
        id: 'msvc',
        name: 'MSVC',
        multi_instance: true,
        instances: [inst('vs2022', 'VS 2022', true), inst('vs2019', 'VS 2019', false)],
        selected_instance: 'vs2022',
      }),
    ]
    requestMock.mockResolvedValue(v)
    const w = mountTab()
    await flushPromises()
    requestMock.mockClear()
    const radios = w.find('[data-test="dev-env-item-msvc"]').findAll('input[type="radio"]')
    expect(radios).toHaveLength(2)
    await radios[1].setValue(true)
    await flushPromises()
    const call = requestMock.mock.calls.find(c => c[1] === 'dev_env.save_override')!
    expect(call[2]).toEqual({ id: 'msvc', preferred_instance: 'vs2019' })
  })
})

describe('DevEnvTab 预览弹窗', () => {
  it('预览直显后端 rendered_preview；空内容显示占位', async () => {
    const w = mountTab()
    await flushPromises()
    await w.find('[data-test="dev-env-preview"]').trigger('click')
    expect(w.find('[data-test="dev-env-preview-pre"]').text()).toContain('# Local Dev Environment')

    requestMock.mockResolvedValue(view({ rendered_preview: null }))
    const w2 = mountTab()
    await flushPromises()
    await w2.find('[data-test="dev-env-preview"]').trigger('click')
    expect(w2.find('[data-test="dev-env-preview-pre"]').text()).toContain('当前无可注入内容')
  })
})
