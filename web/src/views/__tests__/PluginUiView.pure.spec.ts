import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { ref } from 'vue'

// 通用插件 UI 页 pure spec（P0.7 基建通用化 Batch 3）：`/plugins-ui/:plugin`
// 路由参数驱动，数据面 = plugins.native.status（三态：装载/未装载 hint/
// 传输失败）+ plugins.ui.list（UI 面在场判定）。三层语义：未装载 = 空态卡
// （后端精确原因 + 检查清单 + 重试）；在场带 UI 面 = PluginUiShell + 运行
// 态条；在场无 UI 面（v1 契约）= 信息卡 + 占位注记。路由参数变化重装载。

// ---- vue-router useRoute mock（参数可变，驱动 watch 重装载用例）----
// getter 形态：params 在被访问时读 ref——computed 里读 route.params 才能建立
// 响应式追踪（物化快照对象 = computed 永不失效，watch 重装载用例假死）。
const routeParams = ref<Record<string, string>>({ plugin: 'plugin_demo' })
vi.mock('vue-router', () => ({
  useRoute: () => ({ get params() { return routeParams.value } }),
}))

// ---- PluginUiShell stub（通用 shell 有独立票据桥交互，本 spec 只关心装配）----
vi.mock('../../components/PluginUiShell.vue', () => ({
  default: { props: ['plugin'], template: '<div class="shell-stub">{{ plugin }}</div>' },
}))

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
}))

import PluginUiView from '../PluginUiView.vue'

beforeEach(() => {
  requestMock.mockReset()
  routeParams.value = { plugin: 'plugin_demo' }
})

async function mountView() {
  const w = mount(PluginUiView)
  await flushPromises()
  return w
}

describe('PluginUiView 通用插件页', () => {
  it('未装载：空态卡渲染（后端 hint 透传 + 检查清单含注册名 + 重试），只发 status + list 两请求', async () => {
    const calls: Array<[string, string, any]> = []
    requestMock.mockImplementation((m: string, cmd: string, data?: any) => {
      calls.push([m, cmd, data])
      if (m === 'plugins.native' && cmd === 'status') {
        return Promise.resolve({ loaded: false, hint: 'plugin_demo 未装载（DLL 缺席 / 开关停用 / 装载失败——见 gateway 启动日志）' })
      }
      // plugins.ui.list 走 catch → uiEntry=null
      return Promise.reject(new Error('x'))
    })
    const w = await mountView()
    const empty = w.find('.pluginui-empty')
    expect(empty.exists()).toBe(true)
    expect(empty.text()).toContain('插件未装载')
    expect(empty.text()).toContain('plugin_demo 未装载（DLL 缺席 / 开关停用 / 装载失败——见 gateway 启动日志）')
    // 检查清单：注册名进路径与开关键
    expect(empty.text()).toContain('plugins/plugin_demo')
    expect(empty.text()).toContain('config.plugin.native.json')
    expect(empty.text()).toContain('重启网关')
    // 重试按钮在场
    expect(empty.find('button').text()).toContain('重试')
    // 请求面：status 带 { plugin } 参数；shell 不装配
    expect(calls[0]).toEqual(['plugins.native', 'status', { plugin: 'plugin_demo' }])
    expect(w.find('.shell-host').exists()).toBe(false)
    w.unmount()
  })

  it('缺省 hint：空态卡兜底文案带注册名', async () => {
    requestMock.mockImplementation((m: string) => {
      if (m === 'plugins.native') return Promise.resolve({ loaded: false })
      return Promise.reject(new Error('x'))
    })
    const w = await mountView()
    expect(w.find('.pluginui-empty').text()).toContain('plugins/ 目录中 plugin_demo 载荷缺席')
    w.unmount()
  })

  it('传输层失败：同样落空态卡（hint 缺省通用文案），不炸页面', async () => {
    requestMock.mockImplementation(() => Promise.reject(new Error('gateway unreachable')))
    const w = await mountView()
    const empty = w.find('.pluginui-empty')
    expect(empty.exists()).toBe(true)
    expect(empty.text()).toContain('载荷缺席')
    w.unmount()
  })

  it('重试：点击后重拉——装载恢复后 shell + 运行态条回归', async () => {
    requestMock.mockImplementation((m: string) => {
      if (m === 'plugins.native') return Promise.resolve({ loaded: false })
      return Promise.reject(new Error('x'))
    })
    const w = await mountView()
    expect(w.find('.pluginui-empty').exists()).toBe(true)
    requestMock.mockImplementation((m: string, cmd: string) => {
      if (m === 'plugins.native') {
        return Promise.resolve({
          loaded: true, name: 'plugin_demo', prefix: 'demo', abi_version: 3,
          path: 'C:/bot/plugins/plugin_demo.dll', tools: ['demo_a'],
        })
      }
      if (m === 'plugins.ui' && cmd === 'list') {
        return Promise.resolve({ plugins: [{ plugin: 'plugin_demo', title: '示例插件', version: '0.2.0', sections: [] }] })
      }
      return Promise.resolve({})
    })
    await w.find('.pluginui-empty button').trigger('click')
    await flushPromises()
    expect(w.find('.pluginui-empty').exists()).toBe(false)
    expect(w.find('.shell-host').exists()).toBe(true)
    expect(w.find('.shell-stub').text()).toBe('plugin_demo')
    expect(w.find('.status-strip').text()).toContain('ABI v3')
    expect(w.find('.status-strip').text()).toContain('1 工具')
    w.unmount()
  })

  it('在场带 UI 面：shell 装配 + 运行态条（注册名/前缀/路径/工具 chips）', async () => {
    requestMock.mockImplementation((m: string, cmd: string) => {
      if (m === 'plugins.native') {
        return Promise.resolve({
          loaded: true, name: 'plugin_demo', prefix: 'demo', abi_version: 3,
          path: 'C:/bot/plugins/plugin_demo.dll', tools: ['demo_a', 'demo_b'],
          plugin_status: { emergency_stop: false, jobs: 2 },
        })
      }
      if (m === 'plugins.ui' && cmd === 'list') {
        return Promise.resolve({ plugins: [{ plugin: 'plugin_demo', title: '示例插件', version: '0.2.0', sections: [] }] })
      }
      return Promise.reject(new Error('unexpected: ' + cmd))
    })
    const w = await mountView()
    expect(w.find('.shell-stub').exists()).toBe(true)
    // 运行态条折叠态默认收起；标题带注册名 + ABI + 工具数
    expect(w.find('.status-strip').text()).toContain('plugin_demo')
    expect(w.find('.strip-body').exists()).toBe(false)
    await w.find('.strip-toggle').trigger('click')
    expect(w.find('.strip-body').exists()).toBe(true)
    const body = w.find('.strip-body').text()
    expect(body).toContain('demo_<裸名>')
    expect(body).toContain('C:/bot/plugins/plugin_demo.dll')
    expect(body).toContain('demo_a')
    expect(body).toContain('demo_b')
    // 插件自报运行态透传
    expect(body).toContain('emergency_stop')
    expect(body).toContain('false')
    w.unmount()
  })

  it('在场无 UI 面（v1 契约）：信息卡 + 占位注记，无 shell', async () => {
    requestMock.mockImplementation((m: string) => {
      if (m === 'plugins.native') {
        return Promise.resolve({
          loaded: true, name: 'plugin_demo', prefix: 'demo', abi_version: 3,
          path: 'C:/bot/plugins/plugin_demo.dll', tools: [],
        })
      }
      return Promise.resolve({ plugins: [] })
    })
    const w = await mountView()
    expect(w.find('.shell-host').exists()).toBe(false)
    expect(w.find('.info-card').exists()).toBe(true)
    expect(w.find('.placeholder-note').text()).toContain('未带 UI 面')
    expect(w.find('.placeholder-note').text()).toContain('plugin_demo')
    w.unmount()
  })

  it('status_error：运行态条内 warn 卡优先于 plugin_status 卡', async () => {
    requestMock.mockImplementation((m: string) => {
      if (m === 'plugins.native') {
        return Promise.resolve({
          loaded: true, name: 'plugin_demo', prefix: 'demo', abi_version: 3,
          path: 'C:/bot/plugins/plugin_demo.dll', tools: ['demo_a'],
          status_error: 'np_status 返回 NULL', plugin_status: { x: 1 },
        })
      }
      return Promise.resolve({ plugins: [{ plugin: 'plugin_demo', title: '示例插件', version: '0.2.0', sections: [] }] })
    })
    const w = await mountView()
    await w.find('.strip-toggle').trigger('click')
    const body = w.find('.strip-body').text()
    expect(body).toContain('np_status 返回 NULL')
    expect(body).not.toContain('np_status 透传')
    w.unmount()
  })

  it('路由参数变化：watch 重装载新插件（同一组件实例复用）', async () => {
    requestMock.mockImplementation((m: string) => {
      if (m === 'plugins.native') {
        return Promise.resolve({ loaded: false, hint: `${routeParams.value.plugin} 未装载` })
      }
      return Promise.resolve({ plugins: [] })
    })
    const w = await mountView()
    expect(w.find('.pluginui-empty').text()).toContain('plugin_demo 未装载')
    routeParams.value = { plugin: 'plugin_other' }
    await flushPromises()
    expect(w.find('.pluginui-empty').text()).toContain('plugin_other 未装载')
    const statusCalls = requestMock.mock.calls.filter((c: any[]) => c[0] === 'plugins.native')
    expect(statusCalls.some((c: any[]) => c[2]?.plugin === 'plugin_other')).toBe(true)
    w.unmount()
  })
})
