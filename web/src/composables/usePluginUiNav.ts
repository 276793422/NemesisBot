/**
 * 原生插件 UI 导航（P0.7 基建通用化 Batch 3）。
 *
 * 数据源 = WSAPI `plugins.ui.list`（gateway 注入的清单/资源双 provider
 * 投影——已装载且带 UI 面（v2 契约 np_ui_manifest）的原生插件快照）。
 * 条目路由走静态参数形态 `/plugins-ui/:plugin`（通用插件页
 * PluginUiView 承载——页面本体归插件，宿主只装配 shell + 票据桥）。
 *
 * 设计边界：与 usePanels（【定制】组）同款纪律——skins/navModel.ts 静态
 * 契约（「grouped ⊆ NAV_GROUPS」不变量）不动；「插件」动态分组在
 * Sidebar 渲染层合并（pluginUiNavItems 供数），插在【定制】之后。
 */
import { ref } from 'vue'
import type { NavItemModel } from '../skins/navModel'
import { useWSAPI } from './useWSAPI'

/**
 * 插件清单条目（UiPluginSummary 的前端投影，消费 plugin/title/nav_label）。
 */
export interface UiPluginEntry {
  plugin: string
  title: string
  /** 侧栏短名（manifest 自报，可选）——标签列空间有限，缺席回落 title。 */
  nav_label?: string
  version?: string
}

/** 侧栏「插件」组统一图标（积木块：装配面——单 path d，24×24 stroke 词汇）。 */
export const PLUGIN_UI_NAV_ICON =
  'M12 2l2.4 7.2H22l-6 4.4 2.3 7.2-6.3-4.5-6.3 4.5L2 9.2h7.6z'

/** 模块级单例清单：Sidebar / 通用插件页共享同一份。 */
const plugins = ref<UiPluginEntry[]>([])
let inflight: Promise<void> | null = null

/** 侧栏「插件」组条目（NavItemModel 形态，渲染层合并进 visibleNavGroups）。 */
export function pluginUiNavItems(): NavItemModel[] {
  return plugins.value.map((p) => ({
    id: `pluginui/${p.plugin}`,
    // 标签列空间有限：短名（nav_label）优先，回落 title，再回落注册名。
    label: p.nav_label || p.title || p.plugin,
    icon: PLUGIN_UI_NAV_ICON,
    route: `/plugins-ui/${p.plugin}`,
  }))
}

export function usePluginUiNav() {
  /**
   * 拉取清单（并发去重 + 变化去重，usePanels 同款；失败保持现状等下一轮
   * ——Sidebar 10s 轮询自愈语义。WS 未初始化时 request 直接 reject，
   * 静默吞掉等轮询即可。provider 未注入（非 gateway 装配形态）= 空
   * plugins 数组 + hint——按空表处理，组自然不渲染）。
   */
  async function fetchPluginUiList(): Promise<void> {
    if (inflight) return inflight
    inflight = (async () => {
      try {
        const { request } = useWSAPI()
        const resp: any = await request('plugins.ui', 'list', {}, 8000)
        const next: UiPluginEntry[] = Array.isArray(resp?.plugins)
          ? resp.plugins
              .filter((p: any) => typeof p?.plugin === 'string')
              .map((p: any) => ({
                plugin: p.plugin,
                title: p.title ?? '',
                nav_label: typeof p.nav_label === 'string' ? p.nav_label : undefined,
                version: p.version,
              }))
          : []
        // 变化去重：Sidebar 10s 轮询常态下内容不变——整单替换会打爆
        // 依赖 plugins 的 computed（usePanels 同款纪律）。
        if (JSON.stringify(next) !== JSON.stringify(plugins.value)) plugins.value = next
      } catch {
        // 保持现有清单，下个轮询周期再试（诚实降级，不弹错）。
      } finally {
        inflight = null
      }
    })()
    return inflight
  }

  return { plugins, fetchPluginUiList }
}
