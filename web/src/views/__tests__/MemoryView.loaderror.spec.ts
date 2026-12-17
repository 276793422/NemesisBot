import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { useToast } from '../../composables/useToast'

// BUG-20261218-006 回归锁：记忆配置两个读取面读失败 = 显式错误态 + 写入口停用。
// ① config.get（记忆配置卡）：七个 typed 键防抖整组写回——旧形态读失败只弹
//   瞬时 toast、引用留缺省（主开关关/强化记忆关/中模型/0.7/10/注入关），任意
//   拨一个开关即把其余六键一并以缺省写回（强化记忆被关、模型规格被重置）；
// ② config.get（嵌入配置原始编辑器）：整文件覆盖——旧形态打开编辑器时重读失败
//   只弹 toast，编辑器以空白/陈旧内容示人，保存即整文件覆盖。

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
}))
vi.mock('../../composables/useSSE', () => ({
  on: vi.fn(),
  off: vi.fn(),
}))

import MemoryView from '../MemoryView.vue'

const FAIL = 'connection lost: websocket disconnected'
const REAL = {
  main_enabled: true,
  sub_enabled: true,
  active_tier: 'large',
  similarity_threshold: 0.45,
  max_results: 25,
  auto_inject: true,
  auto_inject_top_k: 6,
  embedding_config_content: '{"enabled": true, "active": "large"}',
}

function mockWith(failGet: boolean) {
  requestMock.mockImplementation((_m: string, cmd: string) => {
    if (cmd === 'config.get') return failGet ? Promise.reject(FAIL) : Promise.resolve({ ...REAL })
    return Promise.resolve({})
  })
}

async function mountView(tabText: string) {
  const w = mount(MemoryView)
  await flushPromises()
  await w.findAll('button.tab').find(b => b.text() === tabText)!.trigger('click')
  await flushPromises()
  return w
}

function btn(w: ReturnType<typeof mount>, text: string) {
  return w.findAll('button').find(b => b.text() === text)!
}

function inputOfKey(w: ReturnType<typeof mount>, key: string): HTMLInputElement | null {
  const span = w.findAll('span.settings-key').find(s => s.text() === key)
  return span ? span.element.parentElement!.querySelector('input') : null
}

function sent(cmd: string) {
  return requestMock.mock.calls.filter(c => c[1] === cmd)
}

beforeEach(() => {
  requestMock.mockReset()
  useToast().toasts.splice(0)
  vi.useFakeTimers()
})

afterEach(() => {
  vi.useRealTimers()
})

describe('MemoryView 读失败错误态（BUG-20261218-006）', () => {
  it('config.get 失败 → 记忆配置卡错误行 + 七键编辑面停用（不拿缺省冒充现状）+ 防抖保存函数级拦截 + 重试恢复', async () => {
    mockWith(true)
    const w = await mountView('强化记忆')
    const notice = w.find('[data-test="memory-config-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)
    // 缺省值不得冒充现状：主开关显示「停用」但禁用，不得可点
    const mainInput = inputOfKey(w, '主开关')!
    expect(mainInput.disabled).toBe(true)

    const vm = w.vm as any
    expect(vm.mainEnabled).toBe(false) // 引用仍是缺省（未谎称读到）
    requestMock.mockClear()
    vm.mainEnabled = true
    await vi.advanceTimersByTimeAsync(700)
    await flushPromises()
    expect(sent('config.set')).toHaveLength(0)

    // 重试成功 → 编辑面恢复且反映真实配置
    mockWith(false)
    await w.find('[data-test="memory-config-load-error-retry"]').trigger('click')
    await flushPromises()
    await vi.advanceTimersByTimeAsync(700) // 让「装载赋值触发的冗余回写」先落定
    expect(w.find('[data-test="memory-config-load-error"]').exists()).toBe(false)
    expect(inputOfKey(w, '主开关')!.disabled).toBe(false)
    expect(vm.activeTier).toBe('large')
    expect(vm.subEnabled).toBe(true)

    // 阳性对照：读取恢复后同一写路径放行（payload 携带真实配置）
    requestMock.mockClear()
    vm.maxResults = 30
    await vi.advanceTimersByTimeAsync(700)
    await flushPromises()
    expect(sent('config.set')).toHaveLength(1)
    const payload = sent('config.set')[0][2]
    expect(payload.max_results).toBe(30)
    expect(payload.active_tier).toBe('large')
    expect(payload.sub_enabled).toBe(true)
    w.unmount()
  })

  it('打开嵌入配置编辑器时 config.get 失败 → 错误行替代编辑器 + 保存函数级拦截 + 重试恢复', async () => {
    mockWith(false)
    const w = await mountView('强化记忆')
    await btn(w, '查看配置').trigger('click')
    await flushPromises()
    const before = w.findAll('textarea').length
    expect(before).toBe(2) // 编辑器 textarea + 测试卡 textarea
    await btn(w, '隐藏配置').trigger('click')
    // 再次打开时读取失败 → 错误行，编辑器不渲染（不留空白/陈旧编辑面）
    mockWith(true)
    await btn(w, '查看配置').trigger('click')
    await flushPromises()
    const notice = w.find('[data-test="memory-embedding-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)
    expect(w.findAll('textarea').length).toBe(before - 1)
    expect(w.findAll('button').some(b => b.text() === '保存')).toBe(false)

    // 函数级闸：读取失败的基底上不得整文件写回
    const vm = w.vm as any
    vm.embeddingConfigContent = '{"enabled": false}'
    requestMock.mockClear()
    await vm.saveEmbeddingConfig()
    await flushPromises()
    expect(sent('config.set')).toHaveLength(0)

    // 重试成功 → 编辑器恢复且反映真实内容
    mockWith(false)
    await w.find('[data-test="memory-embedding-load-error-retry"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="memory-embedding-load-error"]').exists()).toBe(false)
    expect((w.find('textarea').element as HTMLTextAreaElement).value).toBe(REAL.embedding_config_content)

    // 阳性对照：读取恢复后同一写路径放行
    requestMock.mockClear()
    vm.embeddingConfigContent = '{"enabled": false}'
    await vm.saveEmbeddingConfig()
    await flushPromises()
    expect(sent('config.set')).toHaveLength(1)
    expect(sent('config.set')[0][2]).toEqual({ embedding_config_content: '{"enabled": false}' })
    w.unmount()
  })

  it('读取全成功 → 无错误行、编辑面可用（回归护栏）', async () => {
    mockWith(false)
    const w = await mountView('强化记忆')
    expect(w.findAll('.load-notice')).toHaveLength(0)
    expect(inputOfKey(w, '主开关')!.disabled).toBe(false)
    w.unmount()
  })
})
