import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { useToast } from '../../composables/useToast'

// BUG-20261218-006 回归锁：Skills 配置页 config.skills.json 读取失败 = 显式错误态 +
// JSON 编辑入口停用。skills.config.save 是整档替换语义——旧形态 config.get 失败
// `catch { /* ignore */ }`、skillsConfig 留 {}；「JSON 编辑」入口内置重读同样静默失败
// 后把 {} 序列化进编辑器（合法 JSON！连 JSON.parse 闸都拦不住）；用户在编辑器里改一个
// 开关保存 = github_sources / 缓存 / clawhub 等未写进编辑器的字段全部回落默认值，
// 用户添加的远程源被清空。

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
}))

import SkillsView from '../SkillsView.vue'

const FAIL = 'connection lost: websocket disconnected'

const REAL_CONFIG = {
  enabled: true,
  search_cache: { enabled: true, max_size: 200, ttl_seconds: 900 },
  max_concurrent_searches: 3,
  github_sources: [{ name: 'team-skills', repo: 'acme/team-skills', enabled: true, branch: 'main' }],
}

function mockWith(fail: boolean) {
  requestMock.mockImplementation((_m: string, cmd: string) => {
    if (cmd === 'config.get') return fail ? Promise.reject(FAIL) : Promise.resolve(REAL_CONFIG)
    if (cmd === 'config.save') return Promise.resolve({ saved: true })
    if (cmd === 'source.list') return Promise.resolve({ sources: [] })
    if (cmd === 'installed') return Promise.resolve({ skills: [] })
    return Promise.resolve({})
  })
}

async function mountOnConfigTab() {
  const w = mount(SkillsView)
  await flushPromises()
  await w.findAll('button.tab').find(b => b.text() === '配置')!.trigger('click')
  await flushPromises()
  await flushPromises()
  return w
}

function sent(cmd: string) {
  return requestMock.mock.calls.filter(c => c[1] === cmd)
}

function jsonEditBtn(w: ReturnType<typeof mount>) {
  return w.findAll('button').find(b => b.text() === 'JSON 编辑')!
}

beforeEach(() => {
  requestMock.mockReset()
  useToast().toasts.splice(0)
  mockWith(false)
})

afterEach(() => {
  vi.restoreAllMocks()
})

describe('SkillsView 读失败错误态（BUG-20261218-006）', () => {
  it('config.get 失败 → 错误行 + JSON 编辑钮停用 + 不再显示「停用」假徽标 + 编辑/保存函数级拦截 + 重试恢复', async () => {
    mockWith(true)
    const w = await mountOnConfigTab()
    const notice = w.find('[data-test="skills-config-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)
    expect(jsonEditBtn(w).attributes('disabled')).toBeDefined()
    // 读不到现状就不拿 {} 冒充：假「停用」徽标不得出现
    expect(w.text()).not.toContain('停用')

    // 函数级闸：openJsonEditor 内置重读仍失败 → 不进编辑态
    const vm = w.vm as any
    await vm.openJsonEditor()
    await flushPromises()
    expect(vm.configEditing).toBe(false)
    expect(w.find('textarea').exists()).toBe(false)

    // 函数级闸：绕过界面进入编辑态、塞合法 JSON，saveConfig 也不得整档覆盖
    vm.configEditing = true
    vm.configEditContent = '{"enabled": true}'
    requestMock.mockClear()
    await vm.saveConfig()
    await flushPromises()
    expect(sent('config.save')).toHaveLength(0)
    vm.configEditing = false
    await flushPromises()

    // 重试成功 → 错误行消失、基础配置反映磁盘现状、JSON 编辑钮恢复
    mockWith(false)
    await w.find('[data-test="skills-config-load-error-retry"]').trigger('click')
    await flushPromises()
    await flushPromises()
    expect(w.find('[data-test="skills-config-load-error"]').exists()).toBe(false)
    expect(w.text()).toContain('启用')
    expect(jsonEditBtn(w).attributes('disabled')).toBeUndefined()

    // 阳性对照：读取恢复后同一编辑保存路径放行，载荷 = 磁盘现状 + 本地修改
    await jsonEditBtn(w).trigger('click')
    await flushPromises()
    await flushPromises()
    const ta = w.find('textarea')
    expect(ta.exists()).toBe(true)
    expect((ta.element as HTMLTextAreaElement).value).toBe(JSON.stringify(REAL_CONFIG, null, 2))
    await ta.setValue(JSON.stringify({ ...REAL_CONFIG, enabled: false }, null, 2))
    requestMock.mockClear()
    await w.findAll('button').find(b => b.text() === '保存')!.trigger('click')
    await flushPromises()
    await flushPromises()
    expect(sent('config.save')).toHaveLength(1)
    expect(sent('config.save')[0][2]).toEqual({ ...REAL_CONFIG, enabled: false })
    w.unmount()
  })

  it('读取成功 → 无错误行、基础配置可用（回归护栏）', async () => {
    const w = await mountOnConfigTab()
    expect(w.findAll('.load-notice')).toHaveLength(0)
    expect(w.text()).toContain('启用')
    expect(jsonEditBtn(w).attributes('disabled')).toBeUndefined()
    w.unmount()
  })
})
