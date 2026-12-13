import { describe, it, expect, vi, beforeEach } from 'vitest'

// 侧栏「插件」组标签回落链（用户拍板：标签列空间有限，长标题插件自报
// 短导航名）：nav_label → title → 注册名。清单数据源 plugins.ui.list。

const requestMock = vi.fn()
vi.mock('../useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
}))

import { usePluginUiNav, pluginUiNavItems } from '../usePluginUiNav'

beforeEach(() => {
  requestMock.mockReset()
})

describe('usePluginUiNav 侧栏标签回落链', () => {
  it('nav_label 优先：长标题插件在标签列显示短名', async () => {
    requestMock.mockResolvedValue({
      plugins: [
        { plugin: 'plugin_gouchen', title: '勾陈上宫天皇大帝系统', nav_label: '勾陈系统', version: '0.4.0' },
        { plugin: 'plugin_alpha', title: '阿尔法工作台', version: '1.0.0' }, // 无 nav_label
        { plugin: 'plugin_bare' }, // 连 title 都没有
      ],
    })
    await usePluginUiNav().fetchPluginUiList()
    expect(pluginUiNavItems().map((i) => i.label)).toEqual([
      '勾陈系统',
      '阿尔法工作台',
      'plugin_bare',
    ])
  })

  it('nav_label 非字符串（服务端异常形态）按缺席处理，不进回落链', async () => {
    requestMock.mockResolvedValue({
      plugins: [{ plugin: 'p', title: '标题', nav_label: 42 }],
    })
    await usePluginUiNav().fetchPluginUiList()
    expect(pluginUiNavItems()[0].label).toBe('标题')
  })
})
