import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { readFileSync, readdirSync } from 'node:fs'
import { resolve } from 'node:path'

// P2b 契约层守护（对齐 WSAPI commands() L1 注册表先例）：window.NemesisSkin
// 存在性 + 模型形状 + schema 漂移防线。契约破坏 = 这里红（宿主 CI），
// 不许烂在三方脚本里。

const wsRequestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => wsRequestMock(...args) }),
  initWSAPI: vi.fn(),
}))

import { installNemesisSkin, NEMESIS_SKIN_VERSION } from '../contract'
import { NAV_GROUPS, visibleNavGroups, flatNavModel } from '../navModel'
import { allSchemaFields } from '../configSchema'
import { router } from '../../router'
import configDefault from '../../../../nemesisbot/config/config.default.json'

beforeEach(() => {
  delete (window as { NemesisSkin?: unknown }).NemesisSkin
  wsRequestMock.mockReset()
})
afterEach(() => {
  vi.restoreAllMocks()
})

describe('NemesisSkin 契约 API', () => {
  it('install 后 window.NemesisSkin 在场且形状完整；幂等不覆盖', () => {
    installNemesisSkin()
    const api = window.NemesisSkin
    expect(api).toBeTruthy()
    expect(api!.version).toBe(NEMESIS_SKIN_VERSION)
    expect(typeof api!.navigate).toBe('function')
    expect(typeof api!.nav.model).toBe('function')
    expect(typeof api!.nav.onChange).toBe('function')
    expect(typeof api!.config.schema).toBe('function')
    expect(typeof api!.config.pages).toBe('function')

    // 幂等：二次安装不换实例（脚本持有的引用继续有效）
    const ref = api!
    installNemesisSkin()
    expect(window.NemesisSkin).toBe(ref)
  })

  it('nav.model() 形状：{id,label,icon,route,group} 全字符串、id 唯一', () => {
    installNemesisSkin()
    const model = window.NemesisSkin!.nav.model()
    expect(model.length).toBeGreaterThan(10)
    const ids = new Set<string>()
    for (const item of model) {
      expect(typeof item.id).toBe('string')
      expect(item.id.length).toBeGreaterThan(0)
      expect(typeof item.label).toBe('string')
      expect(typeof item.icon).toBe('string')
      expect(item.route.startsWith('/')).toBe(true)
      expect(typeof item.group).toBe('string')
      ids.add(item.id)
    }
    expect(ids.size).toBe(model.length)
  })

  it('model() 是深拷贝：改返回值不影响宿主模型', () => {
    installNemesisSkin()
    const a = window.NemesisSkin!.nav.model()
    a[0].label = '篡改'
    const b = window.NemesisSkin!.nav.model()
    expect(b[0].label).not.toBe('篡改')
    expect(b.map((i) => i.id)).toEqual(a.map((i) => i.id))
  })

  it('navigate(已知 id) 走 router.push；未知 id 返回 false 不抛错', async () => {
    installNemesisSkin()
    const push = vi.spyOn(router, 'push').mockResolvedValue(undefined as never)
    expect(window.NemesisSkin!.navigate('models')).toBe(true)
    expect(push).toHaveBeenCalledWith('/models')
    expect(window.NemesisSkin!.navigate('no-such-page')).toBe(false)
    expect(push).toHaveBeenCalledTimes(1)
  })

  it('nav.onChange 订阅即回调当前模型；退订后不再回调', () => {
    installNemesisSkin()
    const seen: number[] = []
    const unsub = window.NemesisSkin!.nav.onChange((m) => seen.push(m.length))
    expect(seen).toEqual([flatNavModel().length]) // 订阅即发布一次
    unsub()
    window.NemesisSkin!.nav.onChange(() => seen.push(-1)) // 二次订阅（验证退订不影响新订阅者）
    expect(seen.length).toBe(2)
  })

  it('config.schema(已知页) 返回字段；未知页返回 null', () => {
    installNemesisSkin()
    const page = window.NemesisSkin!.config.schema('agents')
    expect(page).not.toBeNull()
    expect(page!.id).toBe('agents')
    expect(page!.fields.length).toBeGreaterThanOrEqual(10)
    for (const f of page!.fields) {
      expect(f.key.startsWith('agents.')).toBe(true)
      expect(f.label.length).toBeGreaterThan(0)
      expect(['boolean', 'number', 'string', 'enum']).toContain(f.type)
      expect(f.default).toBeDefined()
    }
    // enum 有选项；number 有范围；秘密字段标记
    const mode = page!.fields.find((f) => f.key === 'agents.defaults.concurrent_request_mode')
    expect(mode!.options).toEqual(['queue', 'reject', 'steer'])
    // default 是 config.default.json 的编译期快照（单一真相源）——2026-11-03
    // 生产默认翻转 steer 后此处随之变化（跟随翻转，不是回归）。
    expect(mode!.default).toBe('steer')
    const temp = page!.fields.find((f) => f.key === 'agents.defaults.temperature')
    expect(temp!.range).toEqual({ min: 0, max: 2, step: 0.05 })
    const channels = window.NemesisSkin!.config.schema('channels')
    const tg = channels!.fields.find((f) => f.key === 'channels.telegram.token')
    expect(tg!.secret).toBe(true)
    expect(window.NemesisSkin!.config.schema('no-such')).toBeNull()
  })

  it('config.pages() 覆盖全部页 id', () => {
    installNemesisSkin()
    const pages = window.NemesisSkin!.config.pages()
    for (const p of ['agents', 'channels', 'tools', 'logging', 'gateway', 'memory']) {
      expect(pages).toContain(p)
    }
    for (const p of pages) {
      expect(window.NemesisSkin!.config.schema(p)).not.toBeNull()
    }
  })

  it('config.current()/set() 走 WSAPI config.get/set_field（P3-b 写回通路）', async () => {
    installNemesisSkin()
    wsRequestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'get') return Promise.resolve({ agents: { defaults: { temperature: 0.3 } } })
      if (cmd === 'set_field') return Promise.resolve({ ok: true })
      return Promise.reject(new Error(`unexpected ${cmd}`))
    })
    const cfg = (await window.NemesisSkin!.config.current()) as {
      agents: { defaults: { temperature: number } }
    }
    expect(cfg.agents.defaults.temperature).toBe(0.3)
    await window.NemesisSkin!.config.set('agents.defaults.temperature', 0.9)
    expect(wsRequestMock).toHaveBeenCalledWith('config', 'set_field', {
      path: 'agents.defaults.temperature',
      value: 0.9,
    })
  })
})

describe('导航模型与路由一致性（契约 vs router）', () => {
  it('每个 nav item 的 route 在 router 注册表里真实存在', () => {
    const routePaths = new Set(router.getRoutes().map((r) => r.path))
    for (const item of flatNavModel()) {
      expect(routePaths.has(item.route)).toBe(true)
    }
  })

  it('Sidebar 点击推 item.route 真路径（旧「/」+id 拼法对 layer/guardian/approval 等条目是死链 = 红）', () => {
    // id 是契约身份不是路径（security-overview 的 route 是 /security-overview、
    // layer-* 是 /security/layer/:layer、guardian/approval 带 /security 前缀）——
    // 曾以「'/' + item.id」推导路由，安全组 9 条目点侧栏落 404 空页。
    // 与 contract.ts navigate()（push item.route）保持同一真相。
    const sidebar = readFileSync(resolve(import.meta.dirname, '../../components/Sidebar.vue'), 'utf8')
    expect(sidebar).toContain('@click="navigate(item.route)"')
    expect(sidebar).not.toContain('navigate(item.id)')
  })

  it('data-nb-shell 容器标记在场（皮肤壳 CSS 的唯一合法锚点；标记消失 = 红）', () => {
    // 皮肤脚本（如 coraldusk-full）只许锚这四个标记，绝不引用宿主内部
    // 类名——宿主重构类名不破皮肤；删/改名标记必须过这道红。
    const appLayout = readFileSync(resolve(import.meta.dirname, '../../components/AppLayout.vue'), 'utf8')
    const sidebar = readFileSync(resolve(import.meta.dirname, '../../components/Sidebar.vue'), 'utf8')
    expect(appLayout).toContain('data-nb-shell="root"')
    expect(appLayout).toContain('data-nb-shell="main"')
    expect(appLayout).toContain('data-nb-shell="mobile-overlay"')
    expect(sidebar).toContain('data-nb-shell="sidebar"')
  })

  it('feature 门控过滤在 Sidebar 数据源与契约模型间一致（同一份模块）', () => {
    const grouped = visibleNavGroups().flatMap((g) => g.items.map((i) => i.id))
    expect(grouped).toEqual(flatNavModel().map((i) => i.id))
    // 全量清单（未过滤）包含过滤后的每一项（门控只隐藏不新增）
    const all = new Set(NAV_GROUPS.flatMap((g) => g.items.map((i) => i.id)))
    for (const id of grouped) expect(all.has(id)).toBe(true)
  })

  it('router 与侧栏的 feature 门控是同一映射（R497：一边加门控另一边漏改 = 红）', () => {
    // navModel ITEM_FEATURE 注释承诺「与 router/index.ts 的门控保持同一映射」，
    // 但此前无任何测试兑现——BUG-20261104-363（connectors/coding/local-models
    // 路由有、侧栏无门控）正是漏改一边漏出来的。本测试钉死两侧 VITE_FEATURE
    // 名集合相等：router 加了门控没同步 navModel（或反向）直接红。
    const routerSrc = readFileSync(resolve(import.meta.dirname, '../../router/index.ts'), 'utf8')
    const navSrc = readFileSync(resolve(import.meta.dirname, '../navModel.ts'), 'utf8')
    const routerFeatures = new Set(
      [...routerSrc.matchAll(/VITE_FEATURE_([A-Z_]+) !== 'false'/g)].map((m) => m[1]),
    )
    const table = navSrc.slice(
      navSrc.indexOf('const ITEM_FEATURE'),
      navSrc.indexOf('export const NAV_GROUPS'),
    )
    const navFeatures = new Set([...table.matchAll(/: '([A-Z_]+)'/g)].map((m) => m[1]))
    expect(navFeatures.size).toBeGreaterThan(10) // 表解析失败（空集）= 红，防假绿
    // 例外（2026-11-17 循环并入执行单元复合页【执行循环】TAB）：/loops 旧深链
    // redirect 保留 LOOP 门控（裁剪构建连 redirect 也不注册）；navModel 已无
    // loops 条目，TAB 闸在 ExecutorsView（同 VITE_FEATURE_LOOP，browser TAB 同款
    // 惯例——browser 从来没有 navModel 条目，不在两侧比对面）。
    // PANEL（BUG-20261216-019）：/panel/:route 门控裁 echarts 载荷；面板侧栏
    // 条目是运行期 plugins.ui.registry 注入（Sidebar「定制」分组，构建期
    // env 闸同点裁），navModel 无静态条目——不在两侧比对面（同 browser）。
    const ROUTER_ONLY = new Set(['LOOP', 'PANEL'])
    expect([...routerFeatures].filter((f) => !ROUTER_ONLY.has(f)).sort()).toEqual([
      ...navFeatures,
    ].sort())
  })

  it('皮肤 flyout 投影表与 navModel 门控同源（2026-12-04：security-overview/local-models 漏收编 = 红）', () => {
    // projection.ts 自持一份 ITEM_FEATURE（navMore 过滤臂），注释承诺
    // 「与 navModel 同源」——R497 同族第三份拷贝，契约测试此前只兜
    // navModel↔router 两面。该表对「路径常注册」类条目（loops→LOOP，
    // /executors 无门常注册）是承重层：router.resolve 拦不住，漏收编
    // 即死按钮复发（BUG-20261129-057 同族）。本测试钉死：NAV_MORE 每个
    // navModel 认识的门控 id，projection 表必须同名收编。
    const projSrc = readFileSync(resolve(import.meta.dirname, '../projection.ts'), 'utf8')
    const navSrc = readFileSync(resolve(import.meta.dirname, '../navModel.ts'), 'utf8')
    const moreBlock = projSrc.slice(
      projSrc.indexOf('const NAV_MORE'),
      projSrc.indexOf('const ITEM_FEATURE'),
    )
    const moreIds = [...moreBlock.matchAll(/id: '([^']+)'/g)].map((m) => m[1])
    expect(moreIds.length).toBeGreaterThan(20) // NAV_MORE 解析失败 = 红防假绿
    // 剥行注释（projection 表内有「曾陈旧地写 scanner: 'SECURITY'」历史
    // 注记，不剥会误匹配）+ 标识符边界锚定（overview 不得命中
    // security-overview 的尾巴）。
    const strip = (s: string) => s.replace(/\/\/[^\n]*/g, '')
    const navTable = strip(
      navSrc.slice(
        navSrc.indexOf('const ITEM_FEATURE'),
        navSrc.indexOf('export const NAV_GROUPS'),
      ),
    )
    const projTable = strip(
      projSrc.slice(
        projSrc.indexOf('const ITEM_FEATURE'),
        projSrc.indexOf('// ---- 会话时间分组'),
      ),
    )
    const gateOf = (table: string, id: string) =>
      table.match(new RegExp("(?:^|[^A-Za-z0-9_-])'?" + id + "'?: '([A-Z_]+)'"))?.[1]
    const missing: string[] = []
    for (const id of moreIds) {
      const navGate = gateOf(navTable, id)
      if (!navGate) continue // navModel 不门控的 id（overview/logs/...）不比
      if (gateOf(projTable, id) !== navGate) missing.push(`${id}（应为 ${navGate}）`)
    }
    expect(missing).toEqual([])
  })
})

describe('config schema 漂移防线（v2 修订）', () => {
  type Leaf = { path: string; kind: 'scalar' | 'list' }

  function walkLeaves(node: unknown, path: string, out: Leaf[]): void {
    if (Array.isArray(node)) {
      out.push({ path: path + '[]', kind: 'list' })
    } else if (node && typeof node === 'object') {
      for (const [k, v] of Object.entries(node as Record<string, unknown>)) {
        walkLeaves(v, path ? `${path}.${k}` : k, out)
      }
    } else {
      out.push({ path, kind: 'scalar' })
    }
  }

  /** 显式 ignore：列表叶（v1 schema 不做列表编辑——allow_from/sync_to/
   * model_list 等由各专页管理）。新列表叶自动入此规则，无需逐条标注；
   * 标量叶必须逐叶显式映射（无 blanket ignore）。 */
  const isIgnored = (leaf: Leaf): boolean => leaf.kind === 'list'

  it('config.default.json 每个标量叶都有 schema 映射（新字段未映射 = 红）', () => {
    const leaves: Leaf[] = []
    walkLeaves(configDefault, '', leaves)
    const scalars = leaves.filter((l) => !isIgnored(l))
    expect(scalars.length).toBeGreaterThan(40)
    const mapped = new Set(allSchemaFields().map((f) => f.key))
    const missing = scalars.filter((l) => !mapped.has(l.path))
    expect(missing.map((l) => l.path)).toEqual([]) // 失败时列出全部缺映射路径
  })

  it('schema 每个键都在 config.default.json 里真实存在且类型一致（无幽灵字段）', () => {
    const leaves: Leaf[] = []
    walkLeaves(configDefault, '', leaves)
    const paths = new Set(leaves.map((l) => l.path))
    const ghost = allSchemaFields().filter((f) => !paths.has(f.key))
    expect(ghost.map((f) => f.key)).toEqual([])

    // 声明 type 与默认值实际类型一致（enum 是 string 的控件细化——默认值
    // 仍是字符串且必须 ∈ options；其余类型逐字段比对）
    const typeOf = (v: unknown): string =>
      typeof v === 'boolean' ? 'boolean' : typeof v === 'number' ? 'number' : 'string'
    for (const f of allSchemaFields()) {
      if (f.type === 'enum') {
        // enum 是 string 的控件细化：默认值仍是字符串且必须 ∈ options
        expect(typeOf(f.default)).toBe('string')
        expect(Array.isArray(f.options)).toBe(true)
        expect(f.options!.length).toBeGreaterThan(0)
        expect(f.options).toContain(f.default)
      } else {
        expect(f.type).toBe(typeOf(f.default))
      }
      if (f.type === 'number') {
        expect(f.range).toBeTruthy()
        expect(f.default).toBeGreaterThanOrEqual(f.range!.min)
        expect(f.default).toBeLessThanOrEqual(f.range!.max)
      }
    }
  })
})

describe('VITE_FEATURE 键 ↔ features.toml 单一真相源契约（BUG-20261213-001 回归锁）', () => {
  function walkSources(dir: string, acc: string[] = []): string[] {
    for (const e of readdirSync(dir, { withFileTypes: true })) {
      const p = resolve(dir, e.name)
      if (e.isDirectory()) walkSources(p, acc)
      else if (/\.(ts|vue)$/.test(e.name)) acc.push(p)
    }
    return acc
  }

  it('web/src 引用的每个 VITE_FEATURE_<KEY> 都能由 features.toml 的 id 生成', () => {
    // 键漂移实录：ModelsView 曾读 WEBSOCKET 键（VITE_FEATURE_ 前缀），而 customize
    // export --frontend-env 只按 features.toml id 生成键（id=webchat →
    // VITE_FEATURE_WEBCHAT）——引用键无产出源，undefined !== 'false' 恒真，
    // 闸静默恒失效。本测试钉死：前端任何 VITE_FEATURE_<KEY> 引用（含注释
    // 引例）必须有 features.toml id 背书。
    const sources = walkSources(resolve(import.meta.dirname, '../..'))
    expect(sources.length).toBeGreaterThan(100) // 遍历失败（近空）= 红，防假绿
    const keys = new Set<string>()
    for (const p of sources) {
      for (const m of readFileSync(p, 'utf8').matchAll(/VITE_FEATURE_([A-Z0-9_]+)/g)) {
        keys.add(m[1])
      }
    }
    expect(keys.size).toBeGreaterThan(20) // 键集解析失败（空集）= 红，防假绿
    const toml = readFileSync(
      resolve(import.meta.dirname, '../../../../scripts/customize/features.toml'),
      'utf8',
    )
    const ids = new Set(
      [...toml.matchAll(/^id\s*=\s*\"([^\"]+)\"$/gm)].map((m) =>
        m[1].replace(/-/g, '_').toUpperCase(),
      ),
    )
    expect(ids.size).toBeGreaterThan(40) // 清单解析失败 = 红，防假绿
    const bogus = [...keys].filter((k) => !ids.has(k))
    expect(bogus).toEqual([])
  })
})
