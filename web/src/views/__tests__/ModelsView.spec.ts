// P10（能力扩展 WS5，2026-09-25）：模型管理页家族分组/筛选/折叠的组件级测试。
// 后端家族真相源 = nemesis-config PROVIDER_PRESETS（P9）；本文件只钉前端
// 分组渲染与筛选交互（卡片明细逻辑由既有页面行为覆盖，不在本测试范围）。
import { mount, flushPromises, type DOMWrapper } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { useToast } from '../../composables/useToast'

const requestMock = vi.fn()
// 注意：本 spec 位于 src/views/__tests__/，src 只隔两层（与既有 view specs 一致）。
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
  initWSAPI: vi.fn(),
}))

import ModelsView from '../ModelsView.vue'

function modelRow(over: Record<string, unknown> = {}) {
  return {
    model_name: 'alias',
    model: 'openai/gpt-4o',
    api_key: 'sk-***',
    api_base: 'https://api.openai.com/v1',
    is_default: false,
    protocol: null,
    ...over,
  }
}

function mockBackend(models: Record<string, unknown>[]) {
  requestMock.mockImplementation(async (module: string, cmd: string) => {
    if (module === 'models' && cmd === 'list') return { models }
    if (module === 'models' && cmd === 'catalog_info') {
      return { exists: false, fetched_at: '', entries: 0 }
    }
    if (module === 'models' && cmd === 'health') return { models: [], days: 0, note: '' }
    throw new Error(`unexpected request ${module}.${cmd}`)
  })
}

async function mountView(models: Record<string, unknown>[]) {
  mockBackend(models)
  const w = mount(ModelsView)
  await flushPromises()
  return w
}

beforeEach(() => {
  requestMock.mockReset()
})

describe('ModelsView 家族分组（P10）', () => {
  it('列表按家族分组渲染组头（标签 + 条数）', async () => {
    const w = await mountView([
      modelRow({ model_name: 'glm', model: 'zhipu/glm-4.7' }),
      modelRow({ model_name: 'gpt', model: 'openai/gpt-4o', is_default: true }),
      modelRow({ model_name: 'ds', model: 'deepseek/deepseek-chat' }),
    ])
    const headers = w.findAll('.family-header')
    expect(headers).toHaveLength(3)
    const labels = headers.map((h) => h.find('.family-name').text())
    // 表顺序：openai 在前，zhipu/deepseek 按表序。
    expect(labels).toEqual(['OpenAI', '智谱 AI', 'DeepSeek'])
    const counts = headers.map((h) => h.find('.family-count').text())
    expect(counts).toEqual(['1', '1', '1'])
    w.unmount()
  })

  it('同家族多模型聚合进同组；未知家族进「其他」且置底', async () => {
    const w = await mountView([
      modelRow({ model_name: 'a', model: 'deepseek/deepseek-chat' }),
      modelRow({ model_name: 'b', model: 'deepseek/deepseek-reasoner' }),
      modelRow({ model_name: 'c', model: 'mystery-model-9000' }),
    ])
    const headers = w.findAll('.family-header')
    expect(headers.map((h) => h.find('.family-name').text())).toEqual(['DeepSeek', '其他'])
    const grids = w.findAll('.family-grid')
    expect(grids[0].findAll('.model-card')).toHaveLength(2)
    expect(grids[1].findAll('.model-card')).toHaveLength(1)
    w.unmount()
  })

  it('家族筛选下拉：选家族后只显示该组卡片，选回全部恢复', async () => {
    const w = await mountView([
      modelRow({ model_name: 'glm', model: 'zhipu/glm-4.7' }),
      modelRow({ model_name: 'gpt', model: 'openai/gpt-4o' }),
    ])
    const select = w.find('select.family-filter')
    expect(select.exists()).toBe(true)
    // 全部家族（''）：两组都在。
    expect(w.findAll('.family-group')).toHaveLength(2)
    // 选 zhipu：只剩智谱组。
    await select.setValue('zhipu')
    const groups = w.findAll('.family-group')
    expect(groups).toHaveLength(1)
    expect(groups[0].find('.family-name').text()).toBe('智谱 AI')
    expect(groups[0].findAll('.model-card')).toHaveLength(1)
    // 选回 ''：恢复全部。
    await select.setValue('')
    expect(w.findAll('.family-group')).toHaveLength(2)
    w.unmount()
  })

  it('组头点击折叠/展开（v-show 收起组内网格）', async () => {
    const w = await mountView([modelRow({ model_name: 'gpt', model: 'openai/gpt-4o' })])
    const header = w.find('.family-header')
    const grid = w.find('.family-grid')
    expect((grid.element as HTMLElement).style.display).not.toBe('none')
    await header.trigger('click')
    expect((grid.element as HTMLElement).style.display).toBe('none')
    await header.trigger('click')
    expect((grid.element as HTMLElement).style.display).not.toBe('none')
    w.unmount()
  })

  it('单模型场景照样出组头；筛选下拉存在', async () => {
    const w = await mountView([modelRow({ model_name: 'glm', model: 'zhipu/glm-4.7' })])
    expect(w.findAll('.family-header')).toHaveLength(1)
    expect(w.find('select.family-filter').exists()).toBe(true)
    w.unmount()
  })
})

// ---------------------------------------------------------------------------
// 职能框架 M4/M6：images-openai 图像协议条目的展示与守卫
// （协议下拉新增项；卡片 🖼 徽标；「设为默认」对图像条目禁用——后端
// set_default 本身也拒绝，前端禁用只是防呆）。
describe('ModelsView 图像协议条目（职能框架 M6）', () => {
  it('图像条目：🖼 徽标 + 协议文案 + 设为默认禁用带提示', async () => {
    const w = await mountView([
      modelRow({ model_name: 'dalle', model: 'zhipu/dall-e-3', protocol: 'images-openai' }),
      modelRow({ model_name: 'glm', model: 'zhipu/glm-4.7' }),
    ])
    const cards = w.findAll('.model-card')
    expect(cards).toHaveLength(2)
    const img = cards[0]
    expect(img.text()).toContain('🖼 图像')
    expect(img.text()).toContain('图像生成（generate_image 专用）')
    const btn = img.findAll('button').find((b) => b.text().includes('设为默认'))!
    expect(btn.attributes('disabled')).toBeDefined()
    expect(btn.attributes('title')).toContain('generate_image')
    // 普通条目不受影响。
    const plain = cards[1]
    expect(plain.text()).not.toContain('🖼 图像')
    const plainBtn = plain.findAll('button').find((b) => b.text().includes('设为默认'))!
    expect(plainBtn.attributes('disabled')).toBeUndefined()
    w.unmount()
  })

  it('新建表单协议下拉含 images-openai 项', async () => {
    const w = await mountView([modelRow({ model_name: 'glm', model: 'zhipu/glm-4.7' })])
    // 打开新建表单。
    const addBtn = w.findAll('button').find((b) => b.text().includes('添加模型'))
    if (addBtn) await addBtn.trigger('click')
    await flushPromises()
    const options = w.findAll('select option').map((o) => (o.element as HTMLOptionElement).value)
    expect(options).toContain('images-openai')
    w.unmount()
  })
})

// ---------------------------------------------------------------------------
// per-model 流式开关（2026-10-13 stream 键）：add 表单与属性编辑器的三档
// 下拉（''=auto / yes / no），值集与后端 normalize_stream_value 一致；
// 属性编辑器 seed 自条目 stream 值并带构造期生效标注。
describe('ModelsView 流式开关（stream 键 UI）', () => {
  it('新建表单流式开关下拉含三档，默认 auto', async () => {
    const w = await mountView([modelRow({ model_name: 'glm', model: 'zhipu/glm-4.7' })])
    const addBtn = w.findAll('button').find((b) => b.text().includes('添加模型'))
    if (addBtn) await addBtn.trigger('click')
    await flushPromises()
    const group = w.findAll('.form-group').find((g) => g.find('.form-label').text() === '流式开关')
    expect(group).toBeDefined()
    const sel = group!.find('select')
    expect(sel.exists()).toBe(true)
    const values = sel.findAll('option').map((o) => (o.element as HTMLOptionElement).value)
    expect(values).toEqual(['', 'yes', 'no'])
    expect((sel.element as HTMLSelectElement).value).toBe('')
    w.unmount()
  })

  it('属性编辑器流式开关下拉：seed 自条目 stream 值 + 生效标注', async () => {
    const w = await mountView([
      modelRow({ model_name: 'glm', model: 'zhipu/glm-4.7', stream: 'yes' }),
    ])
    const attrBtn = w.findAll('button').find((b) => b.text() === '属性')
    expect(attrBtn).toBeDefined()
    await attrBtn!.trigger('click')
    await flushPromises()
    const editor = w.find('.attr-editor')
    expect(editor.exists()).toBe(true)
    const field = editor
      .findAll('.attr-field')
      .find((f) => f.find('.form-label').text() === '流式开关')
    expect(field).toBeDefined()
    const sel = field!.find('select')
    const values = sel.findAll('option').map((o) => (o.element as HTMLOptionElement).value)
    expect(values).toEqual(['', 'yes', 'no'])
    expect((sel.element as HTMLSelectElement).value).toBe('yes')
    expect(field!.find('.attr-effect').text()).toContain('改默认模型立即生效（自动热切）')
    w.unmount()
  })
})

// ---------------------------------------------------------------------------
// per-model 绝对压缩点（2026-10-20 compact_context_tokens）：属性编辑器
// 输入行 seed / dirty 检出 / 保存调用（空串清除）/ 超窗口黄字提醒。
describe('ModelsView 上下文压缩点（compact_context_tokens UI）', () => {
  function findCcField(w: ReturnType<typeof mount>) {
    return w
      .find('.attr-editor')
      .findAll('.attr-field')
      .find((f) => f.find('.form-label').text().includes('上下文压缩点'))
  }

  async function openAttrs(w: ReturnType<typeof mount>) {
    const attrBtn = w.findAll('button').find((b) => b.text() === '属性')!
    await attrBtn.trigger('click')
    await flushPromises()
  }

  it('属性编辑器含压缩点输入行：seed 自条目值 + 即时生效标注', async () => {
    const w = await mountView([
      modelRow({ model_name: 'glm', model: 'zhipu/glm-4.7', compact_context_tokens: 200000 }),
    ])
    await openAttrs(w)
    const field = findCcField(w)
    expect(field).toBeDefined()
    const input = field!.find('input')
    expect((input.element as HTMLInputElement).value).toBe('200000')
    expect(field!.find('.attr-effect').text()).toContain('即时生效')
    expect(field!.find('.attr-clamp-warn').exists()).toBe(false)
    w.unmount()
  })

  it('dirty 检出 + 保存发 update_field；清空发空串（后端移键清除）', async () => {
    const updateCalls: any[] = []
    requestMock.mockImplementation(async (module: string, cmd: string, data?: any) => {
      if (module === 'models' && cmd === 'list') {
        return {
          models: [modelRow({ model_name: 'glm', model: 'zhipu/glm-4.7', compact_context_tokens: 200000 })],
        }
      }
      if (module === 'models' && cmd === 'catalog_info') return { exists: false, fetched_at: '', entries: 0 }
      if (module === 'models' && cmd === 'health') return { models: [], days: 0, note: '' }
      if (module === 'models' && cmd === 'update_field') {
        updateCalls.push(data)
        return { updated: true }
      }
      throw new Error(`unexpected request ${module}.${cmd}`)
    })
    const w = mount(ModelsView)
    await flushPromises()
    await openAttrs(w)

    // 改值 → dirty 显示 → 保存。
    const field = findCcField(w)!
    await field.find('input').setValue('100000')
    expect(w.find('.attr-dirty').text()).toContain('compact_context_tokens')
    const saveBtn = w.findAll('button').find((b) => b.text() === '保存属性')!
    await saveBtn.trigger('click')
    await flushPromises()
    expect(updateCalls).toHaveLength(1)
    expect(updateCalls[0]).toMatchObject({ name: 'glm', field: 'compact_context_tokens', value: '100000' })

    // 清空再保存 → 发空串（后端 0/空串 = 移键清除）。
    await findCcField(w)!.find('input').setValue('')
    await saveBtn.trigger('click')
    await flushPromises()
    expect(updateCalls).toHaveLength(2)
    expect(updateCalls[1]).toMatchObject({ field: 'compact_context_tokens', value: '' })
    w.unmount()
  })

  it('输入超过条目窗口 → 黄字钳制提醒；未超不提醒', async () => {
    const w = await mountView([
      modelRow({
        model_name: 'glm',
        model: 'zhipu/glm-4.7',
        context_window: 131072,
        compact_context_tokens: 100000,
      }),
    ])
    await openAttrs(w)
    const field = findCcField(w)!
    expect(field.find('.attr-clamp-warn').exists()).toBe(false)

    await field.find('input').setValue('500000')
    await flushPromises()
    const warn = findCcField(w)!.find('.attr-clamp-warn')
    expect(warn.exists()).toBe(true)
    expect(warn.text()).toContain('500,000')
    expect(warn.text()).toContain('钳到窗口')
    w.unmount()
  })
})

// ---------------------------------------------------------------------------
// 五项增强批（2026-10-27）：①真测试三态染点 ②复制 ③改名 ④列表模式
// ⑤一键测试全部（并发 3）。圆点是组件内存态（不落盘）；视图偏好 localStorage。
function baseMock(testImpl?: (data: any) => any) {
  requestMock.mockImplementation(async (module: string, cmd: string, data?: any) => {
    if (module === 'models' && cmd === 'list') return { models: [modelRow({ model_name: 'glm', model: 'zhipu/glm-4.7' })] }
    if (module === 'models' && cmd === 'catalog_info') return { exists: false, fetched_at: '', entries: 0 }
    if (module === 'models' && cmd === 'health') return { models: [], days: 0, note: '' }
    if (module === 'models' && cmd === 'test') return testImpl ? testImpl(data) : { name: 'glm', status: 'ok', latency_ms: 123, lane: 'openai-compat', detail: '' }
    throw new Error(`unexpected request ${module}.${cmd}`)
  })
}

describe('ModelsView 圆点状态灯（五项增强批⑤）', () => {
  it('初始灰点（idle）→ 测试通过染绿 + tooltip 带延迟', async () => {
    baseMock()
    const w = mount(ModelsView)
    await flushPromises()
    const dot = w.find('.model-card .test-dot')
    expect(dot.classes()).toContain('dot--idle')
    const testBtn = w.findAll('button').find((b) => b.text() === '测试')!
    await testBtn.trigger('click')
    await flushPromises()
    expect(dot.classes()).toContain('dot--ok')
    expect(dot.attributes('title')).toContain('123ms')
    w.unmount()
  })

  it('失败染红 + tooltip 带 kind 与 detail', async () => {
    baseMock(() => ({ name: 'glm', status: 'fail', kind: 'auth', detail: '401 未授权', lane: 'openai-compat' }))
    const w = mount(ModelsView)
    await flushPromises()
    const dot = w.find('.model-card .test-dot')
    const testBtn = w.findAll('button').find((b) => b.text() === '测试')!
    await testBtn.trigger('click')
    await flushPromises()
    expect(dot.classes()).toContain('dot--fail')
    expect(dot.attributes('title')).toContain('auth')
    expect(dot.attributes('title')).toContain('401')
    w.unmount()
  })

  it('图像 lane unsupported 保持灰（dot--unsupported）+ tooltip 诚实说明', async () => {
    baseMock(() => ({ name: 'glm', status: 'unsupported', detail: '图像生成条目不能对话测试（仅供 generate_image 工具消费）', lane: 'images-openai' }))
    const w = mount(ModelsView)
    await flushPromises()
    const dot = w.find('.model-card .test-dot')
    const testBtn = w.findAll('button').find((b) => b.text() === '测试')!
    await testBtn.trigger('click')
    await flushPromises()
    expect(dot.classes()).toContain('dot--unsupported')
    expect(dot.attributes('title')).toContain('generate_image')
    w.unmount()
  })
})

describe('ModelsView 一键测试全部（五项增强批⑤）', () => {
  it('对全部模型发测试请求，完成后全部染绿', async () => {
    const tested: string[] = []
    requestMock.mockImplementation(async (module: string, cmd: string, data?: any) => {
      if (module === 'models' && cmd === 'list') {
        return {
          models: [
            modelRow({ model_name: 'a', model: 'openai/gpt-4o' }),
            modelRow({ model_name: 'b', model: 'zhipu/glm-4.7' }),
            modelRow({ model_name: 'c', model: 'deepseek/deepseek-chat' }),
          ],
        }
      }
      if (module === 'models' && cmd === 'catalog_info') return { exists: false, fetched_at: '', entries: 0 }
      if (module === 'models' && cmd === 'health') return { models: [], days: 0, note: '' }
      if (module === 'models' && cmd === 'test') {
        tested.push(data.name)
        return { name: data.name, status: 'ok', latency_ms: 10, lane: 'openai-compat', detail: '' }
      }
      throw new Error(`unexpected request ${module}.${cmd}`)
    })
    const w = mount(ModelsView)
    await flushPromises()
    const allBtn = w.findAll('button').find((b) => b.text().includes('一键测试'))!
    await allBtn.trigger('click')
    await flushPromises()
    expect(tested.sort()).toEqual(['a', 'b', 'c'])
    const dots = w.findAll('.model-card .test-dot')
    expect(dots).toHaveLength(3)
    for (const d of dots) expect(d.classes()).toContain('dot--ok')
    w.unmount()
  })
})

describe('ModelsView 视图切换（五项增强批④）', () => {
  it('默认卡片视图 → 切列表出全景表（含圆点/延迟/操作列）+ localStorage 持久', async () => {
    localStorage.removeItem('models.viewMode')
    requestMock.mockImplementation(async (module: string, cmd: string) => {
      if (module === 'models' && cmd === 'list') {
        return { models: [modelRow({ model_name: 'a', model: 'openai/gpt-4o' }), modelRow({ model_name: 'b', model: 'zhipu/glm-4.7' })] }
      }
      if (module === 'models' && cmd === 'catalog_info') return { exists: false, fetched_at: '', entries: 0 }
      if (module === 'models' && cmd === 'health') return { models: [], days: 0, note: '' }
      throw new Error(`unexpected request ${module}.${cmd}`)
    })
    const w = mount(ModelsView)
    await flushPromises()
    expect(w.find('.list-table').exists()).toBe(false)
    expect(w.find('.family-grid').exists()).toBe(true)
    // 切列表。
    const listBtn = w.findAll('.view-toggle button').find((b) => b.text() === '列表')!
    await listBtn.trigger('click')
    expect(w.find('.list-table').exists()).toBe(true)
    const rows = w.findAll('.list-table tbody tr')
    expect(rows).toHaveLength(2)
    // 圆点在列表里；延迟列初始 --；操作列有 复制/改名。
    expect(rows[0].find('.test-dot').exists()).toBe(true)
    expect(rows[0].text()).toContain('--')
    const ops = rows[0].findAll('button').map((b) => b.text())
    expect(ops).toContain('复制')
    expect(ops).toContain('改名')
    expect(localStorage.getItem('models.viewMode')).toBe('list')
    // 切回卡片。
    const cardBtn = w.findAll('.view-toggle button').find((b) => b.text() === '卡片')!
    await cardBtn.trigger('click')
    expect(w.find('.family-grid').exists()).toBe(true)
    w.unmount()
    localStorage.removeItem('models.viewMode')
  })
})

describe('ModelsView 复制 / 改名（五项增强批②③）', () => {
  async function clickCardBtn(w: ReturnType<typeof mount>, label: string) {
    const btn = w.findAll('.model-card button').find((b) => b.text() === label)!
    await btn.trigger('click')
    await flushPromises()
  }

  it('复制弹窗预填 -copy 与源模型 ID；只改名时发 models.copy {name,new_name}', async () => {
    const copyCalls: any[] = []
    baseMock()
    requestMock.mockImplementation(async (module: string, cmd: string, data?: any) => {
      if (module === 'models' && cmd === 'copy') {
        copyCalls.push(data)
        return { copied: true, name: data.name, new_name: data.new_name }
      }
      if (module === 'models' && cmd === 'list') return { models: [modelRow({ model_name: 'glm', model: 'zhipu/glm-4.7' })] }
      if (module === 'models' && cmd === 'catalog_info') return { exists: false, fetched_at: '', entries: 0 }
      if (module === 'models' && cmd === 'health') return { models: [], days: 0, note: '' }
      throw new Error(`unexpected request ${module}.${cmd}`)
    })
    const w = mount(ModelsView)
    await flushPromises()
    await clickCardBtn(w, '复制')
    const modal = w.find('.modal-backdrop')
    expect(modal.exists()).toBe(true)
    const inputs = modal.findAll('input')
    expect(inputs).toHaveLength(2)
    // 名称预填 -copy；模型 ID 预填源条目的 model 串（可直接换）。
    expect((inputs[0].element as HTMLInputElement).value).toBe('glm-copy')
    expect((inputs[1].element as HTMLInputElement).value).toBe('zhipu/glm-4.7')
    await inputs[0].setValue('glm2')
    await modal.find('.modal-footer .btn-primary').trigger('click')
    await flushPromises()
    // 模型 ID 未改 → 不发 new_model（等值不落盘）。
    expect(copyCalls).toEqual([{ name: 'glm', new_name: 'glm2' }])
    w.unmount()
  })

  it('复制弹窗改模型 ID → 发 new_model（复制即换 LLM）', async () => {
    const copyCalls: any[] = []
    requestMock.mockImplementation(async (module: string, cmd: string, data?: any) => {
      if (module === 'models' && cmd === 'copy') {
        copyCalls.push(data)
        return { copied: true }
      }
      if (module === 'models' && cmd === 'list') return { models: [modelRow({ model_name: 'glm', model: 'zhipu/glm-4.7' })] }
      if (module === 'models' && cmd === 'catalog_info') return { exists: false, fetched_at: '', entries: 0 }
      if (module === 'models' && cmd === 'health') return { models: [], days: 0, note: '' }
      throw new Error(`unexpected request ${module}.${cmd}`)
    })
    const w = mount(ModelsView)
    await flushPromises()
    await clickCardBtn(w, '复制')
    const modal = w.find('.modal-backdrop')
    await modal.findAll('input')[1].setValue('zhipu/glm-4.8')
    await modal.find('.modal-footer .btn-primary').trigger('click')
    await flushPromises()
    expect(copyCalls).toEqual([{ name: 'glm', new_name: 'glm-copy', new_model: 'zhipu/glm-4.8' }])
    w.unmount()
  })

  it('改名弹窗预填当前名与模型 ID；改名+换模型都发（new_model 随行）', async () => {
    const renameCalls: any[] = []
    requestMock.mockImplementation(async (module: string, cmd: string, data?: any) => {
      if (module === 'models' && cmd === 'rename') {
        renameCalls.push(data)
        return { renamed: true }
      }
      if (module === 'models' && cmd === 'list') return { models: [modelRow({ model_name: 'glm', model: 'zhipu/glm-4.7' })] }
      if (module === 'models' && cmd === 'catalog_info') return { exists: false, fetched_at: '', entries: 0 }
      if (module === 'models' && cmd === 'health') return { models: [], days: 0, note: '' }
      throw new Error(`unexpected request ${module}.${cmd}`)
    })
    const w = mount(ModelsView)
    await flushPromises()
    await clickCardBtn(w, '改名')
    const modal = w.find('.modal-backdrop')
    expect(modal.exists()).toBe(true)
    const inputs = modal.findAll('input')
    expect(inputs).toHaveLength(2)
    expect((inputs[0].element as HTMLInputElement).value).toBe('glm')
    expect((inputs[1].element as HTMLInputElement).value).toBe('zhipu/glm-4.7')
    // 只换模型 ID、名称不动（2026-10-27 漏项回归锁：换模型的正门）。
    await inputs[1].setValue('zhipu/glm-4.8')
    await modal.find('.modal-footer .btn-primary').trigger('click')
    await flushPromises()
    expect(renameCalls).toEqual([{ name: 'glm', new_name: 'glm', new_model: 'zhipu/glm-4.8' }])
    w.unmount()
  })
})

describe('ModelsView 明文 Key 一步迁移（2026-10-27）', () => {
  /** 顶栏迁移卡按钮按文本定位（横幅不在 .model-card 内）。 */
  function bannerBtn(w: ReturnType<typeof mount>, label: string) {
    return w.findAll('.key-import-card button').find((b) => b.text().includes(label))!
  }
  /** 既有 mockBackend + migrate_keys / vault.status 通路。 */
  function migrateMock(opts: {
    inlineFirst?: boolean
    migrateResult?: Record<string, unknown> | Error
    vaultStatus?: Record<string, unknown> | null
  }) {
    let listCount = 0
    const migrateCalls: any[] = []
    let statusCalls = 0
    requestMock.mockImplementation(async (module: string, cmd: string, data?: any) => {
      if (module === 'models' && cmd === 'list') {
        listCount++
        const rows =
          opts.inlineFirst !== false && listCount === 1
            ? [modelRow({ model_name: 'a', key_source: { kind: 'inline' } })]
            : [modelRow({ model_name: 'a', key_source: { kind: 'vault' } })]
        return { models: rows }
      }
      if (module === 'models' && cmd === 'catalog_info') return { exists: false, fetched_at: '', entries: 0 }
      if (module === 'models' && cmd === 'health') return { models: [], days: 0, note: '' }
      if (module === 'vault' && cmd === 'status') {
        statusCalls++
        if (opts.vaultStatus === null) throw new Error('vault 未装配')
        return opts.vaultStatus ?? { exists: false, mode: 'dpapi', unlocked: true }
      }
      if (module === 'models' && cmd === 'migrate_keys') {
        migrateCalls.push(data)
        const r = opts.migrateResult ?? {
          target: 'yaml',
          migrated: [{ name: 'a', alias: 'a' }],
          reused: 0,
          conflicts: [],
        }
        if (r instanceof Error) throw r
        return r
      }
      throw new Error(`unexpected request ${module}.${cmd}`)
    })
    return { listCount: () => listCount, migrateCalls, statusCalls: () => statusCalls }
  }

  it('明文 Key 模型在场时渲染迁移卡（两按钮）；无明文时不渲染', async () => {
    const m = migrateMock({})
    const w = mount(ModelsView)
    await flushPromises()
    const card = w.find('.key-import-card')
    expect(card.exists()).toBe(true)
    expect(card.text()).toContain('1 个模型使用明文 Key')
    expect(bannerBtn(w, 'credentials.yaml').text()).toContain('迁移到 credentials.yaml')
    expect(bannerBtn(w, '迁移到加密 vault').exists()).toBe(true)
    w.unmount()

    requestMock.mockReset()
    migrateMock({ inlineFirst: false })
    const w2 = mount(ModelsView)
    await flushPromises()
    expect(w2.find('.key-import-card').exists()).toBe(false)
    expect(m.statusCalls()).toBe(0)
    w2.unmount()
  })

  it('点「迁移到 credentials.yaml」发 {target:yaml}；成功后重拉列表、banner 消失', async () => {
    const m = migrateMock({})
    const w = mount(ModelsView)
    await flushPromises()
    expect(w.find('.key-import-card').exists()).toBe(true)
    await bannerBtn(w, 'credentials.yaml').trigger('click')
    await flushPromises()
    expect(m.migrateCalls).toEqual([{ target: 'yaml' }])
    expect(m.listCount(), '成功后 loadModels 重拉列表').toBe(2)
    expect(w.find('.key-import-card').exists(), '迁移完成 banner 消失').toBe(false)
    w.unmount()
  })

  it('vault 为 argon2 锁定时先弹口令行，确认后带 passphrase 发迁移', async () => {
    const m = migrateMock({ vaultStatus: { exists: true, mode: 'argon2id', unlocked: false } })
    const w = mount(ModelsView)
    await flushPromises()
    await bannerBtn(w, '迁移到加密 vault').trigger('click')
    await flushPromises()
    expect(m.statusCalls()).toBe(1)
    expect(m.migrateCalls, '锁定态不直接发迁移').toEqual([])
    const pw = w.find('.vault-pw-input')
    expect(pw.exists()).toBe(true)
    await pw.setValue('op-w')
    await bannerBtn(w, '解锁并迁移').trigger('click')
    await flushPromises()
    expect(m.migrateCalls).toEqual([{ target: 'vault', passphrase: 'op-w' }])
    expect(w.find('.vault-pw-input').exists(), '完成后口令行收起').toBe(false)
    w.unmount()
  })

  it('vault 已解锁（DPAPI 等）直接迁移，不带 passphrase、不弹口令行', async () => {
    const m = migrateMock({ vaultStatus: { exists: true, mode: 'dpapi', unlocked: true } })
    const w = mount(ModelsView)
    await flushPromises()
    await bannerBtn(w, '迁移到加密 vault').trigger('click')
    await flushPromises()
    expect(m.migrateCalls).toEqual([{ target: 'vault' }])
    expect(w.find('.vault-pw-input').exists()).toBe(false)
    w.unmount()
  })

  it('迁移失败诚实报错：banner 留守、不重拉列表', async () => {
    const m = migrateMock({ migrateResult: new Error('解锁失败') })
    const w = mount(ModelsView)
    await flushPromises()
    await bannerBtn(w, 'credentials.yaml').trigger('click')
    await flushPromises()
    expect(m.listCount(), '失败不重拉').toBe(1)
    expect(w.find('.key-import-card').exists(), 'banner 留守').toBe(true)
    w.unmount()
  })

  it('口令行「取消」收起且不发迁移', async () => {
    const m = migrateMock({ vaultStatus: { exists: true, mode: 'argon2id', unlocked: false } })
    const w = mount(ModelsView)
    await flushPromises()
    await bannerBtn(w, '迁移到加密 vault').trigger('click')
    await flushPromises()
    await bannerBtn(w, '取消').trigger('click')
    await flushPromises()
    expect(w.find('.vault-pw-input').exists()).toBe(false)
    expect(m.migrateCalls).toEqual([])
    w.unmount()
  })
})

// ---------------------------------------------------------------------------
// 属性数字输入类型漂移（BUG-20261029-175 回归锁）：裸 v-model + type="number"
// 的输入框，Vue looseToNumber 会把合法数字输入从字符串漂移成 number——
// 修复前渲染路径 dirtyFields 调 d.size.trim() 抛 TypeError → 组件子树卸载
// → 模型列表整页消失。修复后所有草稿读值经 asStr 归一。
describe('ModelsView 属性数字输入类型漂移（BUG-20261029-175）', () => {
  /** 属性编辑器里按 placeholder 定位 type="number" 输入框。 */
  function numberInput(w: ReturnType<typeof mount>, placeholder: string) {
    return w
      .find('.attr-editor')
      .findAll('input')
      .find((i) => (i.element as HTMLInputElement).type === 'number' && (i.element as HTMLInputElement).placeholder === placeholder)!
  }
  async function openAttrs(w: ReturnType<typeof mount>) {
    const attrBtn = w.findAll('button').find((b) => b.text() === '属性')!
    await attrBtn.trigger('click')
    await flushPromises()
  }

  it('数字输入框打入数字（草稿漂移成 number）后渲染不崩、dirty 徽标正确', async () => {
    const w = await mountView([
      modelRow({ model_name: 'glm', model: 'zhipu/glm-4.7', model_size_b: 30, context_window: 131072 }),
    ])
    await openAttrs(w)
    expect(w.find('.attr-editor').exists()).toBe(true)
    // setValue 走 v-model looseToNumber：草稿从 '30' 漂移成 number 3——
    // 修复前这一步触发重渲染 → d.size.trim() TypeError → 列表整页消失。
    await numberInput(w, '30').setValue('3')
    await flushPromises()
    expect(w.findAll('.model-card').length, '渲染树存活（列表未消失）').toBe(1)
    expect(w.find('.attr-editor').exists(), '属性编辑器未卸载').toBe(true)
    expect(w.find('.attr-dirty').text()).toContain('model_size_b')
    w.unmount()
  })

  it('number 草稿保存：载荷 Number 归一正确；渲染路径全程无异常', async () => {
    const updateCalls: any[] = []
    requestMock.mockImplementation(async (module: string, cmd: string, data?: any) => {
      if (module === 'models' && cmd === 'list') {
        return { models: [modelRow({ model_name: 'glm', model: 'zhipu/glm-4.7', model_size_b: 30, context_window: 131072 })] }
      }
      if (module === 'models' && cmd === 'catalog_info') return { exists: false, fetched_at: '', entries: 0 }
      if (module === 'models' && cmd === 'health') return { models: [], days: 0, note: '' }
      if (module === 'models' && cmd === 'update_field') {
        updateCalls.push(data)
        return { updated: true }
      }
      throw new Error(`unexpected request ${module}.${cmd}`)
    })
    const w = mount(ModelsView)
    await flushPromises()
    await openAttrs(w)
    // context_window 打入数字（本案用户现场：报错 e.ctx.trim）→ 保存。
    await numberInput(w, '131072').setValue('262144')
    await flushPromises()
    expect(w.find('.attr-dirty').text()).toContain('context_window')
    const saveBtn = w.findAll('button').find((b) => b.text() === '保存属性')!
    await saveBtn.trigger('click')
    await flushPromises()
    expect(updateCalls).toHaveLength(1)
    expect(updateCalls[0]).toMatchObject({ name: 'glm', field: 'context_window', value: 262144 })
    w.unmount()
  })
})

describe('ModelsView 属性 api_base 行内编辑（批次 4 C-4）', () => {
  async function openAttrs(w: ReturnType<typeof mount>) {
    const attrBtn = w.findAll('button').find((b) => b.text() === '属性')!
    await attrBtn.trigger('click')
    await flushPromises()
  }

  it('api_base 填新 URL → 保存 → update_field {field: api_base, value}', async () => {
    const updateCalls: any[] = []
    requestMock.mockImplementation(async (module: string, cmd: string, data?: any) => {
      if (module === 'models' && cmd === 'list') return { models: [modelRow({ model_name: 'glm', model: 'zhipu/glm-4.7' })] }
      if (module === 'models' && cmd === 'catalog_info') return { exists: false, fetched_at: '', entries: 0 }
      if (module === 'models' && cmd === 'health') return { models: [], days: 0, note: '' }
      if (module === 'models' && cmd === 'update_field') { updateCalls.push(data); return { updated: true } }
      throw new Error(`unexpected request ${module}.${cmd}`)
    })
    const w = mount(ModelsView)
    await flushPromises()
    await openAttrs(w)
    const input = w.find('[data-test="attr-api-base"]')
    expect((input.element as HTMLInputElement).value).toBe('https://api.openai.com/v1')
    await input.setValue('https://api.example.com/v1')
    await flushPromises()
    const saveBtn = w.findAll('button').find((b) => b.text() === '保存属性')!
    await saveBtn.trigger('click')
    await flushPromises()
    const apiBaseCalls = updateCalls.filter((c) => c.field === 'api_base')
    expect(apiBaseCalls).toHaveLength(1)
    expect(apiBaseCalls[0]).toEqual({ name: 'glm', field: 'api_base', value: 'https://api.example.com/v1' })
    w.unmount()
  })

  it('api_base 清空 → value 空串（清除语义 = 回落 provider 前缀自动推断）', async () => {
    const updateCalls: any[] = []
    requestMock.mockImplementation(async (module: string, cmd: string, data?: any) => {
      if (module === 'models' && cmd === 'list') return { models: [modelRow({ model_name: 'glm', model: 'zhipu/glm-4.7' })] }
      if (module === 'models' && cmd === 'catalog_info') return { exists: false, fetched_at: '', entries: 0 }
      if (module === 'models' && cmd === 'health') return { models: [], days: 0, note: '' }
      if (module === 'models' && cmd === 'update_field') { updateCalls.push(data); return { updated: true } }
      throw new Error(`unexpected request ${module}.${cmd}`)
    })
    const w = mount(ModelsView)
    await flushPromises()
    await openAttrs(w)
    await w.find('[data-test="attr-api-base"]').setValue('  ')
    await flushPromises()
    const saveBtn = w.findAll('button').find((b) => b.text() === '保存属性')!
    await saveBtn.trigger('click')
    await flushPromises()
    const apiBaseCalls = updateCalls.filter((c) => c.field === 'api_base')
    expect(apiBaseCalls).toHaveLength(1)
    expect(apiBaseCalls[0].value).toBe('') // 空串 = 清除（typed String 空串=未设）
    w.unmount()
  })
})

// ---------------------------------------------------------------------------
// 推理力度 effort 下拉（2026-11-09 7 档值域扩档）：属性编辑器选项集
// ''(off)+EFFORT_TIERS 六个非 off 档；seed 自条目 reasoning_effort；
// 保存发 update_field（off 以 'off' 发送，后端清键）。
describe('ModelsView 推理力度 effort 下拉（7 档扩档）', () => {
  async function openAttrs(w: ReturnType<typeof mount>) {
    const attrBtn = w.findAll('button').find((b) => b.text() === '属性')!
    await attrBtn.trigger('click')
    await flushPromises()
  }
  function effortField(w: ReturnType<typeof mount>) {
    return w
      .find('.attr-editor')
      .findAll('.attr-field')
      .find((f) => f.find('.form-label').text().includes('推理力度'))!
  }

  it('属性编辑器 effort 下拉 7 项选项集；seed 自条目 reasoning_effort', async () => {
    const w = await mountView([
      modelRow({ model_name: 'glm', model: 'zhipu/glm-4.7', reasoning_effort: 'high' }),
    ])
    await openAttrs(w)
    const sel = effortField(w).find('select')
    const values = sel.findAll('option').map((o) => (o.element as HTMLOptionElement).value)
    expect(values).toEqual(['', 'minimal', 'low', 'medium', 'high', 'xhigh', 'max'])
    expect((sel.element as HTMLSelectElement).value).toBe('high')
    w.unmount()
  })

  it('改 xhigh 保存 → update_field {field:"reasoning_effort", value:"xhigh"}；off 保存发 "off"', async () => {
    const updateCalls: any[] = []
    requestMock.mockImplementation(async (module: string, cmd: string, data?: any) => {
      if (module === 'models' && cmd === 'list') return { models: [modelRow({ model_name: 'glm', model: 'zhipu/glm-4.7', reasoning_effort: 'high' })] }
      if (module === 'models' && cmd === 'catalog_info') return { exists: false, fetched_at: '', entries: 0 }
      if (module === 'models' && cmd === 'health') return { models: [], days: 0, note: '' }
      if (module === 'models' && cmd === 'update_field') { updateCalls.push(data); return { updated: true } }
      throw new Error(`unexpected request ${module}.${cmd}`)
    })
    const w = mount(ModelsView)
    await flushPromises()
    await openAttrs(w)
    const sel = effortField(w).find('select')
    await sel.setValue('xhigh')
    await flushPromises()
    expect(w.find('.attr-dirty').text()).toContain('reasoning_effort')
    const saveBtn = w.findAll('button').find((b) => b.text() === '保存属性')!
    await saveBtn.trigger('click')
    await flushPromises()
    expect(updateCalls).toContainEqual({ name: 'glm', field: 'reasoning_effort', value: 'xhigh' })

    // 切回 off（草稿 ''）→ 保存发 'off'（后端清键语义）。
    await effortField(w).find('select').setValue('')
    await saveBtn.trigger('click')
    await flushPromises()
    expect(updateCalls).toContainEqual({ name: 'glm', field: 'reasoning_effort', value: 'off' })
    w.unmount()
  })
})

// effort 探针（probe 二期，2026-11-09）：属性编辑器强度下拉 ✓/✗/? 标记
// （后端方言映射随 models.list 下发，前端零重建）+ 强度重探按钮走
// models.probe_effort 并刷新列表。
describe('ModelsView effort 探针标记与重探（probe 二期）', () => {
  const probed = modelRow({
    model_name: 'probed',
    model: 'vendor/model-x',
    reasoning_effort: 'low',
    effort_probe: { control: 'strict', probed_at: '2026-11-09T00:00:00Z' },
    effort_marks: ['ok', 'unknown', 'ok', 'bad', 'unknown', 'unknown', 'ok'],
    effort_notes: ['', '', '', 'status 400: unsupported value medium', '', '', ''],
  })

  async function mountExpanded(m: Record<string, unknown>) {
    const w = await mountView([m])
    // 展开属性编辑器（按 model_name 定位卡片）。
    const name = String(m.model_name)
    const card = w.findAll('.model-card').find((c) => c.text().includes(name))!
    const attrBtn = card.findAll('button').find((b) => b.text().includes('属性'))!
    await attrBtn.trigger('click')
    await flushPromises()
    return { w, card }
  }

  function effortOptions(card: DOMWrapper<Element>) {
    return card
      .findAll('select')
      .flatMap((s) => s.findAll('option'))
      .filter((o) => ['minimal', 'low', 'medium', 'high', 'xhigh', 'max'].includes(o.element.value))
  }

  it('属性编辑器强度下拉渲染 ✓/✗/? 标记 + 拒绝原文 tooltip', async () => {
    const { w, card } = await mountExpanded(probed)
    const opts = effortOptions(card)
    expect(opts).toHaveLength(6)
    const byVal = (v: string) => opts.find((o) => o.element.value === v)!
    expect(byVal('low').text()).toBe('low ✓')
    expect(byVal('medium').text()).toBe('medium ✗')
    expect(byVal('medium').attributes('title')).toContain('unsupported value medium')
    expect(byVal('high').text()).toBe('high ?')
    expect(byVal('max').text()).toBe('max ✓')
    w.unmount()
  })

  it('stale=true → 下拉回落 ? + 卡片显失效提示', async () => {
    const staleRow = modelRow({
      model_name: 'probed',
      model: 'vendor/model-x',
      reasoning_effort: 'low',
      effort_probe: { control: 'strict', stale: true, probed_at: '2026-11-09T00:00:00Z' },
      effort_marks: ['ok', 'unknown', 'unknown', 'unknown', 'unknown', 'unknown', 'unknown'],
      effort_notes: ['', '', '', '', '', '', ''],
    })
    const { w, card } = await mountExpanded(staleRow)
    const byVal = (v: string) => effortOptions(card).find((o) => o.element.value === v)!
    expect(byVal('low').text()).toBe('low ?')
    expect(card.text()).toContain('探针已失效')
    w.unmount()
  })

  it('强度重探按钮 → models.probe_effort + 完成后刷新列表', async () => {
    const w = await mountView([probed])
    const card = w.findAll('.model-card').find((c) => c.text().includes('probed'))!
    const probeBtn = card.findAll('button').find((b) => b.text().includes('强度重探'))!
    let probeCalled = false
    let listedAgain = false
    requestMock.mockImplementation(async (module: string, cmd: string) => {
      if (module === 'models' && cmd === 'probe_effort') {
        probeCalled = true
        return { status: 'ok', probe: { control: 'strict' } }
      }
      if (module === 'models' && cmd === 'list') {
        if (probeCalled) listedAgain = true
        return { models: [probed] }
      }
      if (module === 'models' && cmd === 'catalog_info') return { exists: false, fetched_at: '', entries: 0 }
      if (module === 'models' && cmd === 'health') return { models: [], days: 0, note: '' }
      throw new Error(`unexpected request ${module}.${cmd}`)
    })
    await probeBtn.trigger('click')
    await flushPromises()
    expect(probeCalled).toBe(true)
    expect(listedAgain).toBe(true)
    w.unmount()
  })

  it('无探针记录（marks 未知档）→ 未探测档渲染 ?（诚实未知）', async () => {
    const noProbe = modelRow({
      model_name: 'plain',
      model: 'vendor/model-x',
      reasoning_effort: 'low',
      effort_marks: ['ok', 'unknown', 'unknown', 'unknown', 'unknown', 'unknown', 'unknown'],
      effort_notes: ['', '', '', '', '', '', ''],
    })
    const { w, card } = await mountExpanded(noProbe)
    const byVal = (v: string) => effortOptions(card).find((o) => o.element.value === v)!
    expect(byVal('low').text()).toBe('low ?')
    expect(byVal('minimal').text()).toBe('minimal ?')
    w.unmount()
  })
})

// effort 自动修正（C · 探测后自动修正，拍板 2026-11-09）：卡片注记
// 「已自动修正 from→to」+ 重探 toast 带修正结果——全程零手动填写。
describe('ModelsView effort 自动修正注记（C）', () => {
  it('effort_probe.auto_fix 在场 → 卡片显「已自动修正」注记', async () => {
    const fixed = modelRow({
      model_name: 'fixed',
      model: 'sol/gpt-5.6-sol',
      reasoning_effort: 'high',
      effort_probe: {
        control: 'strict',
        probed_at: '2026-11-09T00:00:00Z',
        auto_fix: { from: 'xhigh', to: 'high', at: '2026-11-09T01:00:00Z' },
      },
      effort_marks: ['unknown', 'unknown', 'ok', 'ok', 'bad', 'unknown', 'unknown'],
      effort_notes: ['', '', '', '', 'status 400: no', '', ''],
    })
    const w = await mountView([fixed])
    // 注记在属性编辑器内（与 stale 提示同位）——先展开。
    const card = w.findAll('.model-card').find((c) => c.text().includes('fixed'))!
    const attrBtn = card.findAll('button').find((b) => b.text().includes('属性'))!
    await attrBtn.trigger('click')
    await flushPromises()
    expect(card.text()).toContain('已自动修正 xhigh→high')
    expect(card.text()).toContain('就近取可接受档')
    w.unmount()
  })

  it('无 auto_fix → 不渲染注记', async () => {
    const plain = modelRow({
      model_name: 'plain',
      model: 'vendor/model-x',
      reasoning_effort: 'low',
      effort_probe: { control: 'strict', probed_at: '2026-11-09T00:00:00Z' },
      effort_marks: ['ok', 'unknown', 'ok', 'unknown', 'unknown', 'unknown', 'unknown'],
      effort_notes: ['', '', '', '', '', '', ''],
    })
    const w = await mountView([plain])
    const card = w.findAll('.model-card').find((c) => c.text().includes('plain'))!
    const attrBtn = card.findAll('button').find((b) => b.text().includes('属性'))!
    await attrBtn.trigger('click')
    await flushPromises()
    expect(card.text()).not.toContain('已自动修正')
    w.unmount()
  })

  it('重探 receipt 带 auto_fix → toast 提及修正结果', async () => {
    const fixed = modelRow({
      model_name: 'fixed',
      model: 'sol/gpt-5.6-sol',
      reasoning_effort: 'high',
      effort_probe: { control: 'strict', probed_at: '2026-11-09T00:00:00Z' },
      effort_marks: ['unknown', 'unknown', 'ok', 'ok', 'bad', 'unknown', 'unknown'],
      effort_notes: ['', '', '', '', '', '', ''],
    })
    const w = await mountView([fixed])
    const card = w.findAll('.model-card').find((c) => c.text().includes('fixed'))!
    const probeBtn = card.findAll('button').find((b) => b.text().includes('强度重探'))!
    requestMock.mockImplementation(async (module: string, cmd: string) => {
      if (module === 'models' && cmd === 'probe_effort') {
        return {
          status: 'ok',
          probe: { control: 'strict' },
          auto_fix: { from: 'xhigh', to: 'high' },
        }
      }
      if (module === 'models' && cmd === 'list') return { models: [fixed] }
      throw new Error(`unexpected request ${module}.${cmd}`)
    })
    await probeBtn.trigger('click')
    await flushPromises()
    expect(
      useToast().toasts.some(
        (t) => t.type === 'success' && t.message.includes('已自动修正 xhigh→high'),
      ),
    ).toBe(true)
    w.unmount()
  })
})

// ---------------------------------------------------------------------------
// 新建表单敏感草稿生命周期 + busy 闸（BUG-20261127-012/013）：
// - 012：取消/收起路径此前不清 addForm——明文 API Key 留在响应式状态且重开
//   预填旧值（BUG-009 同族，R3053 横向排查留线索点名本位点）。
// - 013：addModel 此前无 busy 闸——快速连点「添加」并发双发 models.add
//   （兄弟 submitCopy/submitRename 均有 copyBusy/renameBusy 闸）。
describe('ModelsView 新建表单草稿清理与 busy 闸（BUG-20261127-012/013）', () => {
  async function openAddForm(w: ReturnType<typeof mount>) {
    const addBtn = w.findAll('button').find((b) => b.text().includes('添加模型'))!
    await addBtn.trigger('click')
    await flushPromises()
  }

  function addFormCard(w: ReturnType<typeof mount>) {
    return w.findAll('.card').find((c) => c.find('h3').text() === '添加模型')!
  }

  async function fillAddForm(w: ReturnType<typeof mount>) {
    const inputs = addFormCard(w).findAll('input.form-input')
    await inputs[0].setValue('my-model') // 名称
    await inputs[1].setValue('vendor/m1') // 模型 ID
    await inputs[2].setValue('sk-secret-key-123') // 明文 API Key
    return inputs
  }

  it('头部「取消」收起：重开恒为空白表单（明文 Key 不驻留不预填）', async () => {
    const w = await mountView([modelRow({ model_name: 'glm', model: 'zhipu/glm-4.7' })])
    await openAddForm(w)
    await fillAddForm(w)
    // 头部按钮（文案已翻转为「取消」，btn-primary；表单内取消是普通 btn）。
    const headerCancel = w.findAll('button.btn-primary').find((b) => b.text() === '取消')!
    await headerCancel.trigger('click')
    await flushPromises()
    expect(w.findAll('.card').find((c) => c.find('h3').text() === '添加模型'), '表单已收起').toBeUndefined()
    // 重开：三个输入框必须全空（修复前 Key 预填 sk-secret-key-123）。
    await openAddForm(w)
    const inputs = addFormCard(w).findAll('input.form-input')
    expect((inputs[0].element as HTMLInputElement).value, '名称不驻留').toBe('')
    expect((inputs[1].element as HTMLInputElement).value, '模型 ID 不驻留').toBe('')
    expect((inputs[2].element as HTMLInputElement).value, '明文 Key 不驻留').toBe('')
    w.unmount()
  })

  it('表单内「取消」：关闭并清草稿（同纪律第二路径）', async () => {
    const w = await mountView([modelRow({ model_name: 'glm', model: 'zhipu/glm-4.7' })])
    await openAddForm(w)
    await fillAddForm(w)
    const cardCancel = addFormCard(w).findAll('button').find((b) => b.text() === '取消')!
    await cardCancel.trigger('click')
    await flushPromises()
    expect(w.findAll('.card').find((c) => c.find('h3').text() === '添加模型'), '表单已收起').toBeUndefined()
    await openAddForm(w)
    const inputs = addFormCard(w).findAll('input.form-input')
    expect((inputs[2].element as HTMLInputElement).value, '明文 Key 不驻留').toBe('')
    w.unmount()
  })

  it('busy 闸：在飞期间再点「添加」不重复发 models.add；按钮禁用带文案', async () => {
    let resolveAdd!: (v: any) => void
    const addCalls: any[] = []
    requestMock.mockImplementation(async (module: string, cmd: string) => {
      if (module === 'models' && cmd === 'add') {
        addCalls.push(1)
        return new Promise((res) => { resolveAdd = res })
      }
      if (module === 'models' && cmd === 'list') return { models: [modelRow({ model_name: 'glm', model: 'zhipu/glm-4.7' })] }
      if (module === 'models' && cmd === 'catalog_info') return { exists: false, fetched_at: '', entries: 0 }
      if (module === 'models' && cmd === 'health') return { models: [], days: 0, note: '' }
      throw new Error(`unexpected request ${module}.${cmd}`)
    })
    const w = mount(ModelsView)
    await flushPromises()
    await openAddForm(w)
    await fillAddForm(w)
    const addBtn = addFormCard(w).findAll('button').find((b) => b.text() === '添加')!
    await addBtn.trigger('click')
    // 第一发在飞：按钮禁用 + 文案翻转；第二发被函数内 busy 闸拦住。
    expect(addBtn.attributes('disabled')).toBeDefined()
    expect(addBtn.text()).toBe('添加中…')
    await addBtn.trigger('click')
    expect(addCalls, '连点只发一次 models.add').toHaveLength(1)
    resolveAdd({ ok: true })
    await flushPromises()
    expect(addCalls).toHaveLength(1)
    // 成功后表单收起（成功路径 resetAddForm 共用出口）。
    expect(w.findAll('.card').find((c) => c.find('h3').text() === '添加模型')).toBeUndefined()
    w.unmount()
  })
})

// ---------------------------------------------------------------------------
// 供应商合规档案三键 attr 编辑器行（国标批 4 遗留补齐，2026-12-07）：
// seed 自 models.list 投影 / 保存发 update_field / 清空发空串（后端 Null
// 哨兵移键清除）。纯记录键——FIELD_EFFECT 标注无运行期消费。
describe('ModelsView 供应商合规档案三键（vendor）', () => {
  async function openAttrs(w: ReturnType<typeof mount>) {
    const attrBtn = w.findAll('button').find((b) => b.text() === '属性')!
    await attrBtn.trigger('click')
    await flushPromises()
  }
  function vendorInput(w: ReturnType<typeof mount>, test: string) {
    return w.find(`[data-test="${test}"]`)
  }

  it('三键 seed 自条目投影；编辑保存 → update_field trim 后落盘', async () => {
    const updateCalls: any[] = []
    requestMock.mockImplementation(async (module: string, cmd: string, data?: any) => {
      if (module === 'models' && cmd === 'list') {
        return {
          models: [
            modelRow({
              model_name: 'glm',
              model: 'zhipu/glm-4.7',
              vendor_filing: '京网信备 2026-001 号',
              vendor_agreement: '已签协议 v2',
            }),
          ],
        }
      }
      if (module === 'models' && cmd === 'catalog_info') return { exists: false, fetched_at: '', entries: 0 }
      if (module === 'models' && cmd === 'health') return { models: [], days: 0, note: '' }
      if (module === 'models' && cmd === 'update_field') { updateCalls.push(data); return { updated: true } }
      throw new Error(`unexpected request ${module}.${cmd}`)
    })
    const w = mount(ModelsView)
    await flushPromises()
    await openAttrs(w)
    // seed：已有两键原样显示，未设键为空。
    expect((vendorInput(w, 'attr-vendor-filing').element as HTMLInputElement).value).toBe('京网信备 2026-001 号')
    expect((vendorInput(w, 'attr-vendor-agreement').element as HTMLInputElement).value).toBe('已签协议 v2')
    expect((vendorInput(w, 'attr-vendor-data-source').element as HTMLInputElement).value).toBe('')
    // 编辑 filing + 补 data_source。
    await vendorInput(w, 'attr-vendor-filing').setValue('  沪备-77  ')
    await vendorInput(w, 'attr-vendor-data-source').setValue('供应商自有语料')
    await flushPromises()
    expect(w.find('.attr-dirty').text()).toContain('vendor_filing')
    expect(w.find('.attr-dirty').text()).toContain('vendor_data_source')
    const saveBtn = w.findAll('button').find((b) => b.text() === '保存属性')!
    await saveBtn.trigger('click')
    await flushPromises()
    const byField = (f: string) => updateCalls.filter((c) => c.field === f)
    expect(byField('vendor_filing')).toHaveLength(1)
    expect(byField('vendor_filing')[0]).toEqual({ name: 'glm', field: 'vendor_filing', value: '沪备-77' })
    expect(byField('vendor_data_source')).toHaveLength(1)
    expect(byField('vendor_data_source')[0]).toEqual({ name: 'glm', field: 'vendor_data_source', value: '供应商自有语料' })
    expect(byField('vendor_agreement'), '未动键不发').toHaveLength(0)
    w.unmount()
  })

  it('清空 → value 空串（后端 Null 哨兵移键清除）；无修改保存不发请求', async () => {
    const updateCalls: any[] = []
    requestMock.mockImplementation(async (module: string, cmd: string, data?: any) => {
      if (module === 'models' && cmd === 'list') {
        return {
          models: [modelRow({ model_name: 'glm', model: 'zhipu/glm-4.7', vendor_filing: '京网信备 2026-001 号' })],
        }
      }
      if (module === 'models' && cmd === 'catalog_info') return { exists: false, fetched_at: '', entries: 0 }
      if (module === 'models' && cmd === 'health') return { models: [], days: 0, note: '' }
      if (module === 'models' && cmd === 'update_field') { updateCalls.push(data); return { updated: true } }
      throw new Error(`unexpected request ${module}.${cmd}`)
    })
    const w = mount(ModelsView)
    await flushPromises()
    await openAttrs(w)
    await vendorInput(w, 'attr-vendor-filing').setValue('')
    await flushPromises()
    const saveBtn = w.findAll('button').find((b) => b.text() === '保存属性')!
    await saveBtn.trigger('click')
    await flushPromises()
    const calls = updateCalls.filter((c) => c.field === 'vendor_filing')
    expect(calls).toHaveLength(1)
    expect(calls[0].value).toBe('') // 空串 = 清除（后端 Null 哨兵移键）
    w.unmount()
  })
})
