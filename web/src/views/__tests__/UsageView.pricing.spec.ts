import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { setActivePinia, createPinia } from 'pinia'

// A⑥/A⑦（usage-pricing goal，2026-08-31）：使用统计页「价格」tab ——
// 嵌入式价目表渲染、当前模型高亮（alias / provider 前缀匹配）、
// 搜索过滤、惰性加载（不切 tab 不拉取）、失败态重试。
// 后端 /api/usage/pricing 由 api_usage_extra_tests.rs 钉住；本 spec 钉展示契约。

const PRICING = [
  {
    modelId: 'deepseek-chat',
    displayName: 'DeepSeek V3',
    inputCostPerMillion: 0.28,
    outputCostPerMillion: 0.42,
    cacheReadCostPerMillion: 0.03,
    cacheCreationCostPerMillion: 0,
    maxInputTokens: 65536,
    maxOutputTokens: 8192,
    aliases: ['deepseek/deepseek-chat'],
    source: 'embedded',
  },
  {
    modelId: 'gpt-4o',
    displayName: 'GPT-4o',
    inputCostPerMillion: 2.5,
    outputCostPerMillion: 10,
    cacheReadCostPerMillion: 1.25,
    cacheCreationCostPerMillion: 0,
    maxInputTokens: null,
    maxOutputTokens: null,
    aliases: [],
    source: 'downloaded',
  },
]

// loadData 期望的 /api/usage/summary 响应形状（ApiSummary，注意 totalCostUsd）。
const SUMMARY = {
  totalRequests: 3,
  successCount: 3,
  totalInputTokens: 100,
  totalOutputTokens: 50,
  totalCacheCreationTokens: 0,
  totalCacheReadTokens: 0,
  totalCostUsd: 0.01,
  avgLatencyMs: 120,
  cacheHitRate: 0.5,
}

const fetchMock = vi.fn()

// vue-echarts 在 <script setup> 中是直接引用，字符串 stub 拦不住；
// 直接 mock 掉（jsdom 无 ResizeObserver / canvas）。
vi.mock('vue-echarts', () => ({
  default: { name: 'VChart', props: ['option', 'autoresize'], template: '<div class="v-chart-stub" />' },
}))

function jsonResponse(body: unknown, ok = true, status = 200) {
  return { ok, status, json: async () => body }
}

function route(url: string) {
  if (url.startsWith('/api/usage/pricing')) {
    return jsonResponse({ status: 'success', data: PRICING, meta: { etag: '"v1"', fetchedAt: 1700000000, sourceUrl: 'https://x', entryCount: 2 }, custom: [] })
  }
  if (url.startsWith('/api/status')) return jsonResponse({ model_name: 'deepseek/deepseek-chat', version: 'test' })
  if (url.startsWith('/api/usage/summary')) return jsonResponse({ data: SUMMARY })
  if (url.startsWith('/api/usage/trends')) return jsonResponse({ data: [] })
  return jsonResponse({ data: null })
}

import UsageView from '../UsageView.vue'

beforeEach(() => {
  setActivePinia(createPinia()) // authedFetch 读 auth store（token 头），需 active Pinia
  fetchMock.mockReset()
  fetchMock.mockImplementation((url: string) => Promise.resolve(route(url)))
  vi.stubGlobal('fetch', fetchMock)
})

afterEach(() => {
  vi.unstubAllGlobals()
})

async function mountView() {
  const w = mount(UsageView)
  await flushPromises()
  return w
}

function clickPricingTab(w: ReturnType<typeof mount>) {
  const btn = w.findAll('button').find(b => b.text().includes('价格'))!
  return btn.trigger('click').then(() => flushPromises())
}

function pricedRows(w: ReturnType<typeof mount>) {
  return w.find('[data-testid="pricing-table"]').findAll('tbody tr')
}

describe('UsageView 价格 tab（A⑥）', () => {
  it('惰性加载：不切到价格 tab 不拉取价目表', async () => {
    const w = await mountView()
    const urls = fetchMock.mock.calls.map(c => c[0])
    expect(urls.some((u: string) => u.startsWith('/api/usage/pricing'))).toBe(false)
    // 切过去才拉。
    await clickPricingTab(w)
    const after = fetchMock.mock.calls.map(c => c[0])
    expect(after.some((u: string) => u.startsWith('/api/usage/pricing'))).toBe(true)
    expect(after.some((u: string) => u.startsWith('/api/status'))).toBe(true)
  })

  it('渲染价目表 + 当前模型高亮（alias 匹配带 provider 前缀）', async () => {
    const w = await mountView()
    await clickPricingTab(w)

    const table = w.find('[data-testid="pricing-table"]')
    expect(table.exists()).toBe(true)
    // /api/status 的 model_name 通过别名命中 deepseek 行。
    const rows = pricedRows(w)
    expect(rows).toHaveLength(2)
    const dsRow = rows[0]
    expect(dsRow.classes()).toContain('is-active-model')
    expect(dsRow.text()).toContain('当前')
    expect(dsRow.text()).toContain('$0.28')
    expect(dsRow.text()).toContain('$0.03')
    expect(dsRow.text()).toContain('66K')
    // gpt-4o 行不高亮；空上下文显示 —；$2.50 两位小数。
    const gptRow = rows[1]
    expect(gptRow.classes()).not.toContain('is-active-model')
    expect(gptRow.text()).toContain('$2.50')
    expect(gptRow.text()).toContain('—')
    // 头部标明当前模型。
    expect(w.text()).toContain('deepseek/deepseek-chat')
  })

  it('搜索过滤：按 displayName 命中，别名也参与匹配', async () => {
    const w = await mountView()
    await clickPricingTab(w)
    const search = w.find('[data-testid="pricing-search"]')

    await search.setValue('gpt')
    let rows = pricedRows(w)
    expect(rows).toHaveLength(1)
    expect(rows[0].text()).toContain('GPT-4o')
    expect(w.text()).not.toContain('DeepSeek V3')

    // 别名反查。
    await search.setValue('deepseek/deepseek-chat')
    rows = pricedRows(w)
    expect(rows).toHaveLength(1)
    expect(rows[0].text()).toContain('DeepSeek V3')

    // 无命中提示。
    await search.setValue('zzzqqqxxx')
    expect(w.text()).toContain('没有匹配的模型')
  })

  it('失败态：显示错误 + 重试成功后渲染', async () => {
    fetchMock.mockImplementation((url: string) => {
      if (url.startsWith('/api/usage/pricing')) return Promise.resolve(jsonResponse({}, false, 503))
      return Promise.resolve(route(url))
    })
    const w = await mountView()
    await clickPricingTab(w)
    expect(w.text()).toContain('加载失败：HTTP 503')
    expect(w.find('[data-testid="pricing-table"]').exists()).toBe(false)

    // 修好端点 → 重试成功。
    fetchMock.mockImplementation((url: string) => Promise.resolve(route(url)))
    const retry = w.findAll('button').find(b => b.text().includes('重试'))!
    await retry.trigger('click')
    await flushPromises()
    expect(pricedRows(w)).toHaveLength(2)
  })
})

// -----------------------------------------------------------------------
// A2 价目表在线更新（2026-08-31）：来源徽标 / 在线更新按钮 / 自定义条目
// -----------------------------------------------------------------------

describe('UsageView 价格 tab A2（在线更新 + 自定义条目）', () => {
  it('来源徽标渲染：custom 行带编辑/删除按钮，非 custom 行没有', async () => {
    const w = await mountView()
    await clickPricingTab(w)
    const rows = pricedRows(w)
    // fixture：deepseek=embedded（内置）、gpt-4o=downloaded（下载）。
    expect(rows[0].text()).toContain('内置')
    expect(rows[1].text()).toContain('下载')
    expect(w.text()).not.toContain('自定义条目已保存')
    // 无 custom 行 → 无编辑/删除按钮。
    expect(w.findAll('.pricing-action-btn')).toHaveLength(0)
    // meta 摘要渲染（2 条 + fetchedAt 格式化）。
    expect(w.find('[data-testid="pricing-meta"]').text()).toContain('2 条')
  })

  // BUG-20261227-070 残留面：失败留痕后 fetchedAt 是「尝试时间」语义，
  // lastAttemptOk=false → 诚实标签（与 CLI model prices list 同源措辞）。
  it('lastAttemptOk=false → 显示上次拉取尝试失败 + 表格未变', async () => {
    fetchMock.mockImplementation((url: string) => {
      if (url.startsWith('/api/usage/pricing')) {
        return Promise.resolve(jsonResponse({ status: 'success', data: PRICING, meta: { etag: '"v1"', fetchedAt: 1700000000, sourceUrl: 'http://127.0.0.1:1/x', entryCount: 2, lastAttemptOk: false }, custom: [] }))
      }
      return Promise.resolve(route(url))
    })
    const w = await mountView()
    await clickPricingTab(w)
    const meta = w.find('[data-testid="pricing-meta"]')
    expect(meta.text()).toContain('2 条')
    expect(meta.text()).toContain('上次拉取尝试失败')
    expect(meta.text()).toContain('表格未变')
  })

  it('在线更新：点击 → POST /api/usage/pricing/update → 成功后强制重拉价目表', async () => {
    const w = await mountView()
    await clickPricingTab(w)
    const callsBefore = fetchMock.mock.calls.length

    fetchMock.mockImplementation((url: string, init?: RequestInit) => {
      if (url === '/api/usage/pricing/update') {
        expect(init?.method).toBe('POST')
        return Promise.resolve(jsonResponse({ status: 'success', data: { updated: true, entryCount: 3400 } }))
      }
      return Promise.resolve(route(url))
    })
    await w.find('[data-testid="pricing-update"]').trigger('click')
    await flushPromises()

    const urls = fetchMock.mock.calls.map(c => c[0])
    expect(urls).toContain('/api/usage/pricing/update')
    // 更新成功 → loadPricing(true) 重拉（调用数增加）。
    expect(fetchMock.mock.calls.length).toBeGreaterThan(callsBefore)
  })

  it('新增自定义条目：弹窗填表 → POST /api/usage/pricing/custom（snake_case body）', async () => {
    const w = await mountView()
    await clickPricingTab(w)

    await w.find('[data-testid="pricing-add-custom"]').trigger('click')
    const modal = w.find('.modal-backdrop')
    expect(modal.exists()).toBe(true)
    await modal.find('[data-testid="custom-model-id"]').setValue('my-model/v1')
    await modal.find('[data-testid="custom-input-price"]').setValue('1.5')
    await modal.find('[data-testid="custom-output-price"]').setValue('6')

    let customBody: Record<string, unknown> | null = null
    fetchMock.mockImplementation((url: string, init?: RequestInit) => {
      if (url === '/api/usage/pricing/custom') {
        customBody = JSON.parse(String(init?.body))
        return Promise.resolve(jsonResponse({ status: 'success' }))
      }
      return Promise.resolve(route(url))
    })
    await modal.find('[data-testid="custom-save"]').trigger('click')
    await flushPromises()

    expect(customBody).not.toBeNull()
    expect(customBody!['model_id']).toBe('my-model/v1')
    expect(customBody!['input_cost_per_million']).toBe(1.5)
    expect(customBody!['output_cost_per_million']).toBe(6)
    // 保存成功 → 弹窗关 + 重拉价目表。
    expect(w.find('.modal-backdrop').exists()).toBe(false)
  })

  it('自定义行操作：编辑回填表单；删除确认后 POST remove', async () => {
    const withCustom = [
      { ...PRICING[0], modelId: 'my-model/v1', source: 'custom' },
    ]
    fetchMock.mockImplementation((url: string) => {
      if (url.startsWith('/api/usage/pricing')) {
        return Promise.resolve(jsonResponse({ status: 'success', data: withCustom, meta: null, custom: [] }))
      }
      return Promise.resolve(route(url))
    })
    // confirm 返回 true（删除直接确认）。
    vi.stubGlobal('confirm', () => true)
    const w = await mountView()
    await clickPricingTab(w)

    const rows = pricedRows(w)
    expect(rows[0].text()).toContain('自定义')
    const [editBtn, delBtn] = w.findAll('.pricing-action-btn')

    // 编辑：回填 modelId 与价格。
    await editBtn.trigger('click')
    const modal = w.find('.modal-backdrop')
    expect((modal.find('[data-testid="custom-model-id"]').element as HTMLInputElement).value).toBe('my-model/v1')
    expect((modal.find('[data-testid="custom-input-price"]').element as HTMLInputElement).value).toBe('0.28')
    await modal.find('button[type="button"]').trigger('click') // 关弹窗（取消钮）
    expect(w.find('.modal-backdrop').exists()).toBe(false)

    // 删除：POST /api/usage/pricing/custom/remove。
    let removeBody: Record<string, unknown> | null = null
    fetchMock.mockImplementation((url: string, init?: RequestInit) => {
      if (url === '/api/usage/pricing/custom/remove') {
        removeBody = JSON.parse(String(init?.body))
        return Promise.resolve(jsonResponse({ status: 'success', removed: true }))
      }
      return Promise.resolve(route(url))
    })
    await delBtn.trigger('click')
    await flushPromises()
    expect(removeBody).not.toBeNull()
    expect(removeBody!['model_id']).toBe('my-model/v1')
  })
})

// -----------------------------------------------------------------------
// embeddedSource 短摘要（2026-09-08）：溯源长文案只进 title 悬浮，
// 工具栏显示短摘要（类型 + 日期）防 UI 变形。
// -----------------------------------------------------------------------

describe('UsageView 价格 tab embeddedSource 短摘要', () => {
  function routeNoDownload(embeddedSource: string | null) {
    return (url: string) => {
      if (url.startsWith('/api/usage/pricing')) {
        return Promise.resolve(jsonResponse({ status: 'success', data: PRICING, meta: { etag: null, fetchedAt: null, sourceUrl: null, entryCount: 0, embeddedSource }, custom: [] }))
      }
      if (url.startsWith('/api/status')) return Promise.resolve(jsonResponse({ model_name: 'deepseek/deepseek-chat', version: 'test' }))
      if (url.startsWith('/api/usage/summary')) return Promise.resolve(jsonResponse({ data: SUMMARY }))
      if (url.startsWith('/api/usage/trends')) return Promise.resolve(jsonResponse({ data: [] }))
      return Promise.resolve(jsonResponse({ data: null }))
    }
  }

  it('bundled 快照来源 → 显示「内置快照 · 日期」，完整文案进 title', async () => {
    const long = 'bundled snapshot (LiteLLM model_prices_and_context_window.json, extracted 2026-09-07; filtered to chat/completion entries with both base prices (2799 entries) + 15 curated bare-name extras merged)'
    fetchMock.mockImplementation(routeNoDownload(long))
    const w = await mountView()
    await clickPricingTab(w)
    const meta = w.find('[data-testid="pricing-meta"]')
    expect(meta.text()).toBe('内置快照 · 2026-09-07')
    expect(meta.text()).not.toContain('model_prices_and_context_window')
    expect(meta.attributes('title')).toBe(long)
  })

  it('downloaded 编译期来源 → 显示「在线更新 · 日期」', async () => {
    fetchMock.mockImplementation(routeNoDownload('downloaded https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json (2799 entries, build 2026-09-08)'))
    const w = await mountView()
    await clickPricingTab(w)
    expect(w.find('[data-testid="pricing-meta"]').text()).toBe('在线更新 · 2026-09-08')
  })

  it('无 embeddedSource（旧后端）→ 回落「内置价目表」', async () => {
    fetchMock.mockImplementation(routeNoDownload(null))
    const w = await mountView()
    await clickPricingTab(w)
    const meta = w.find('[data-testid="pricing-meta"]')
    expect(meta.text()).toBe('内置价目表')
    expect(meta.attributes('title')).toBe('内置价目表')
  })
})

// -----------------------------------------------------------------------
// L3（2026-10-12 内部专项 T0）：prompt-length 阶梯价——徽标渲染、
// 保存载荷（snake_case price_tiers）、坏输入客户端拒绝、编辑回填。
// -----------------------------------------------------------------------

describe('UsageView 价格 tab 阶梯价（L3）', () => {
  const TIERED = {
    ...PRICING[0],
    modelId: 'tiered-model',
    source: 'custom',
    priceTiers: [
      { minPromptTokens: 200000, inputCostPerMillion: 3, outputCostPerMillion: null, cacheReadCostPerMillion: null, cacheCreationCostPerMillion: null },
      { minPromptTokens: 500000, inputCostPerMillion: 4, outputCostPerMillion: 16, cacheReadCostPerMillion: null, cacheCreationCostPerMillion: null },
    ],
  }

  function routeWith(rows: unknown[]) {
    return (url: string) => {
      if (url.startsWith('/api/usage/pricing')) {
        return Promise.resolve(jsonResponse({ status: 'success', data: rows, meta: null, custom: [] }))
      }
      if (url.startsWith('/api/status')) return Promise.resolve(jsonResponse({ model_name: 'deepseek/deepseek-chat', version: 'test' }))
      if (url.startsWith('/api/usage/summary')) return Promise.resolve(jsonResponse({ data: SUMMARY }))
      if (url.startsWith('/api/usage/trends')) return Promise.resolve(jsonResponse({ data: [] }))
      return Promise.resolve(jsonResponse({ data: null }))
    }
  }

  it('阶梯徽标：带 priceTiers 的行显示「阶梯×N」+ 悬浮明细；无阶梯行没有', async () => {
    fetchMock.mockImplementation(routeWith([TIERED, PRICING[1]]))
    const w = await mountView()
    await clickPricingTab(w)
    const rows = pricedRows(w)
    // 表按 modelId 排序：gpt-4o 在前、tiered-model 在后。
    const badged = rows[1].find('.pricing-tier-badge')
    expect(badged.exists()).toBe(true)
    expect(badged.text()).toBe('阶梯×2')
    expect(badged.attributes('title')).toContain('≥200,000')
    expect(rows[0].find('.pricing-tier-badge').exists()).toBe(false)
  })

  it('新增带阶梯：textarea 两行 → POST body 带 snake_case price_tiers', async () => {
    const w = await mountView()
    await clickPricingTab(w)
    await w.find('[data-testid="pricing-add-custom"]').trigger('click')
    const modal = w.find('.modal-backdrop')
    await modal.find('[data-testid="custom-model-id"]').setValue('my-tiered')
    await modal.find('[data-testid="custom-input-price"]').setValue('1')
    await modal.find('[data-testid="custom-output-price"]').setValue('2')
    await modal.find('[data-testid="custom-tiers"]').setValue('200000:3:9\n500000:4:16')

    let customBody: Record<string, unknown> | null = null
    fetchMock.mockImplementation((url: string, init?: RequestInit) => {
      if (url === '/api/usage/pricing/custom') {
        customBody = JSON.parse(String(init?.body))
        return Promise.resolve(jsonResponse({ status: 'success' }))
      }
      return Promise.resolve(routeWith([])(url))
    })
    await modal.find('[data-testid="custom-save"]').trigger('click')
    await flushPromises()

    expect(customBody).not.toBeNull()
    const tiers = customBody!['price_tiers'] as Array<Record<string, unknown>>
    expect(tiers).toHaveLength(2)
    expect(tiers[0]['min_prompt_tokens']).toBe(200000)
    expect(tiers[0]['input_cost_per_million']).toBe(3)
    expect(tiers[0]['output_cost_per_million']).toBe(9)
    // 缓存价恒 null（继承基础价）。
    expect(tiers[0]['cache_read_cost_per_million']).toBeNull()
  })

  it('坏阶梯文本：客户端拒绝（错误 toast，不发请求）', async () => {
    const w = await mountView()
    await clickPricingTab(w)
    await w.find('[data-testid="pricing-add-custom"]').trigger('click')
    const modal = w.find('.modal-backdrop')
    await modal.find('[data-testid="custom-model-id"]').setValue('bad-tier')
    await modal.find('[data-testid="custom-tiers"]').setValue('200000:3')
    await modal.find('[data-testid="custom-save"]').trigger('click')
    await flushPromises()
    // 弹窗仍开着（保存被拦），且没有发出 custom POST。
    expect(w.find('.modal-backdrop').exists()).toBe(true)
    expect(fetchMock.mock.calls.some((c: unknown[]) => c[0] === '/api/usage/pricing/custom')).toBe(false)
  })

  it('编辑回填：custom 行的阶梯序列化回 textarea（<min>:<in>:<out> 语法）', async () => {
    fetchMock.mockImplementation(routeWith([TIERED]))
    vi.stubGlobal('confirm', () => true)
    const w = await mountView()
    await clickPricingTab(w)
    const editBtn = w.findAll('.pricing-action-btn')[0]
    await editBtn.trigger('click')
    const modal = w.find('.modal-backdrop')
    const text = (modal.find('[data-testid="custom-tiers"]').element as HTMLTextAreaElement).value
    const lines = text.split('\n')
    // None 字段回填有效值（继承语义）：第一档输出价 null → 基础输出价 0.42。
    expect(lines[0]).toBe('200000:3:0.42')
    expect(lines[1]).toBe('500000:4:16')
  })
})
