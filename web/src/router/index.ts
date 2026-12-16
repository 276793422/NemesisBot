import { createRouter, createWebHashHistory, type RouteRecordRaw } from 'vue-router'
import { useWSAPI } from '../composables/useWSAPI'

// 旧 /loops 深链 redirect（独立常量拿 RouteRecordRaw 上下文类型——条目
// 落在条件 spread 里会丢失上下文推断，redirect 回调参数变隐式 any）。
const loopsRedirect: RouteRecordRaw = {
  path: '/loops',
  redirect: (to) => ({ path: '/executors', query: { ...to.query, tab: 'loops' } }),
}

const routes: RouteRecordRaw[] = [
  // Main
  { path: '/', name: 'chat', component: () => import('../views/ChatView.vue') },
  { path: '/overview', name: 'overview', component: () => import('../views/OverviewView.vue') },
  ...(import.meta.env.VITE_FEATURE_USAGE !== 'false' ? [{ path: '/usage', name: 'usage', component: () => import('../views/UsageView.vue') }] : []),
  { path: '/persona', name: 'persona', component: () => import('../views/PersonaView.vue') },
  // Management
  { path: '/logs', name: 'logs', component: () => import('../views/LogsView.vue') },
  { path: '/models', name: 'models', component: () => import('../views/ModelsView.vue') },
  // 本地模型页（voice feature / VITE_FEATURE_VOICE 门控）：消费 voice.status/
  // install_runtime，IoT 预设 voice=false 时模块整包退出。页面内 unavailable
  // 空态保留作纵深防御（非 Windows 等运行期场景仍需诚实提示）。
  ...(import.meta.env.VITE_FEATURE_VOICE !== 'false' ? [{ path: '/local-models', name: 'local-models', component: () => import('../views/LocalModelsView.vue') }] : []),
  // Feature-gated views: dropped from the bundle when the matching cargo
  // feature is off (Vite tree-shakes the dead `import()` when
  // `import.meta.env.VITE_FEATURE_MEMORY === 'false'`). `!== 'false'` = default
  // include, so a full build (no .env) keeps every view. See
  // nemesis-build-config `export --frontend-env` + scripts/customize.
  ...(import.meta.env.VITE_FEATURE_MEMORY !== 'false' ? [{ path: '/memory', name: 'memory', component: () => import('../views/MemoryView.vue') }] : []),
  { path: '/skills', name: 'skills', component: () => import('../views/SkillsView.vue') },
  { path: '/mcp', name: 'mcp', component: () => import('../views/McpView.vue') },
  // 专家Agent（2026-11-13 专家子代理）：恒编译无 feature 闸（与 navModel
  // experts 条目同构——资源层无裁剪面）。
  { path: '/experts', name: 'experts', component: () => import('../views/ExpertsView.vue') },
  // 2026-08-29：管理分组新增页（MCP 之后）。Hook 页自设置页迁移；
  // 命令/插件为实页（命令=slash 命令 CRUD，插件=三 Tab 含 WASM）。
  // 执行单元复合页（2026-11-07 布局重构）：子代理 + 后台任务两 TAB
  // （?tab=subagents|processes，默认子代理）；旧深链路由 redirect 保兼容。
  { path: '/hooks', name: 'hooks', component: () => import('../views/HookView.vue') },
  { path: '/commands', name: 'commands', component: () => import('../views/CommandsView.vue') },
  { path: '/plugins', name: 'plugins', component: () => import('../views/PluginsView.vue') },
  { path: '/executors', name: 'executors', component: () => import('../views/ExecutorsView.vue') },
  // 旧路由 redirect：query 全透传——聊天迷你 tail「完整输出→」深链
  // /processes?focus= 与历史工作块 spawn 行钻取 /subagents?focus= 不破。
  { path: '/subagents', redirect: (to) => ({ path: '/executors', query: { ...to.query, tab: 'subagents' } }) },
  { path: '/processes', redirect: (to) => ({ path: '/executors', query: { ...to.query, tab: 'processes' } }) },
  { path: '/channels', name: 'channels', component: () => import('../views/ChannelsView.vue') },
  // 行动连接器（2026-10-14 AI 原生行动代理）：只读面——连接器注册表 +
  // 行动回执（行动账本）+ 纸面券商模拟账本（WSAPI connectors 模块）。
  // connectors feature 门控：IoT/单机预设关掉后 WSAPI connectors.* 模块
  // 整包退出（features.toml「IoT/单机建议关」），页面必须同步裁剪
  //（R497：此前两预设关掉后页面仍注册，打开=对着已消失后端报 unknown command）。
  ...(import.meta.env.VITE_FEATURE_CONNECTORS !== 'false' ? [{ path: '/connectors', name: 'connectors', component: () => import('../views/ConnectorsView.vue') }] : []),
  // P2-1 (2026-08-24 UI entry gap): 「代码开发」页（开发环境盘点 + LSP/CLI
  // 委派配置，2026-12-13 起双 TAB）。恒注册：coding WSAPI 模块本身无 feature
  // 门控（dev_env.* / coding.config 恒在），开发环境盘点 TAB 不随 lsp 裁剪；
  // TAB 2 内的 LSP 卡片单独按 VITE_FEATURE_LSP 门控（IoT 预设 lsp=false 时
  // 仅 LSP 卡消失，页面与其余卡照常）。
  { path: '/coding', name: 'coding', component: () => import('../views/CodingView.vue') },
  ...(import.meta.env.VITE_FEATURE_WORKFLOW !== 'false' ? [{ path: '/workflows', name: 'workflows', component: () => import('../views/WorkflowView.vue') }] : []),
  // 事件管理面（项1 事件驱动唤醒 P2，events feature / VITE_FEATURE_EVENTS
  // 门控）：fs 事件规则（events.json）+ 泵统计 + cron/后台进程源只读收编。
  ...(import.meta.env.VITE_FEATURE_EVENTS !== 'false' ? [{ path: '/events', name: 'events', component: () => import('../views/EventsView.vue') }] : []),
  // 循环管理面（项5 自配速 durable loop）已并入执行单元复合页【执行循环】
  // TAB（2026-11-17）；旧 /loops 深链 redirect 保兼容（loop feature 门控同构）。
  ...(import.meta.env.VITE_FEATURE_LOOP !== 'false' ? [loopsRedirect] : []),
  // 目标管理面（目标系统，goals feature / VITE_FEATURE_GOALS 门控）：
  // goal 注册表 + 评估台账 + 人控 create/update/enable/disable/delete。
  ...(import.meta.env.VITE_FEATURE_GOALS !== 'false' ? [{ path: '/goals', name: 'goals', component: () => import('../views/GoalsView.vue') }] : []),
  // 天工知识库生成面（天工系统 B2，tiangong feature / VITE_FEATURE_TIANGONG
  // 门控）：知识库列表（pair 概览 + 生成/续跑/取消）+ 生成任务（相位/进度/
  // 缺口清单 + SSE 实时刷新）；pair 增删改走知识库设置弹窗（双入口同真相源）。
  ...(import.meta.env.VITE_FEATURE_TIANGONG !== 'false' ? [{ path: '/tiangong', name: 'tiangong', component: () => import('../views/TiangongView.vue') }] : []),
  // Note: `/workflow/chat/<index>` is served as a standalone HTML page
  // (workflow-chat.html, see vite.config.ts + serve_embedded_static),
  // not as a Vue Router route. The dashboard SPA never renders this path;
  // WorkflowList opens it via window.open to a fresh tab.
  ...(import.meta.env.VITE_FEATURE_FORGE !== 'false' ? [{ path: '/forge', name: 'forge', component: () => import('../views/ForgeView.vue') }] : []),
  // B 线用户习惯画像（2026-10-14）：运行期 config 闸（user_profile.enabled）
  // + forge 编译期门——profile.* 后端 handler 随 forge feature 注册
  // （handlers/mod.rs cfg），裁剪构建关 forge = 模块缺席，整页空态无意义，
  // 随 ForgeView 一起 tree-shake（同组同门，navModel「自进化」组同源）。
  ...(import.meta.env.VITE_FEATURE_FORGE !== 'false' ? [{ path: '/profile', name: 'profile', component: () => import('../views/ProfileView.vue') }] : []),
  { path: '/persona-shop', name: 'persona-shop', component: () => import('../views/PersonaShopView.vue') },
  // 人格文档编辑器（identity.list/get/save）：2026-06-12 人格市场上线时被
  // 误删路由（后端命令与视图持续维护但 UI 入口断链），2026-11-30 恢复。
  { path: '/identity', name: 'identity', component: () => import('../views/IdentityView.vue') },
  // Configuration
  { path: '/settings', name: 'settings', component: () => import('../views/SettingsView.vue') },
  { path: '/tools', name: 'tools', component: () => import('../views/ToolsView.vue') },
  { path: '/tasks', name: 'tasks', component: () => import('../views/TasksView.vue') },
  // W2 P3 (2026-08-31)：托管 Agent 看板（board feature / VITE_FEATURE_BOARD 门控）。
  // 容器视图 = 看板（Kanban 拖拽）/ 列表 / 项目 / 收件箱 四页签（ClusterView 同构）。
  ...(import.meta.env.VITE_FEATURE_BOARD !== 'false' ? [{ path: '/board', name: 'board', component: () => import('../views/BoardView.vue') }] : []),
  // 交付审核（P4 人审闭环，2026-10-25）：交付账本查询/裁决/发布留痕。
  // 发布命令（delivery.publish，flow 模板声明驱动）挂在 board 模块——与看板同 feature 门控。
  ...(import.meta.env.VITE_FEATURE_BOARD !== 'false' ? [{ path: '/deliveries', name: 'deliveries', component: () => import('../views/DeliveriesView.vue') }] : []),
  // 统一工作台（人工触点体系 P2，2026-11-07）：/workbench/touchpoint-{kind}/{id}
  // （kind=spec|prototype——前缀形态与后端 kind_of strip_prefix 对齐）。
  // 触点详情/裁决重页（规格全文/原型报告 markdown + 决定史 + 粘性操作条）。
  // board feature 门控（workbench.get/respond 挂 board 模块）。
  ...(import.meta.env.VITE_FEATURE_BOARD !== 'false' ? [{ path: '/workbench/:kind/:id', name: 'workbench', component: () => import('../views/WorkbenchView.vue') }] : []),
  ...(import.meta.env.VITE_FEATURE_CLUSTER !== 'false' ? [{ path: '/cluster', name: 'cluster', component: () => import('../views/ClusterView.vue') }] : []),
  // ── 安全域（十层页面化 2026-11-10）：总览 + 六配置驱动层页（同一
  // SecurityLayerView 静态 props）+ ABAC/Guardian/Approval 独立视图，
  // 全部挂 VITE_FEATURE_SECURITY（vault 原有同闸保持）。旧 SecurityView
  // 四 tab 页退役；/security 深链 redirect 总览（tabs 是纯本地 state
  // 不进 URL，无需 query 映射）。
  ...(import.meta.env.VITE_FEATURE_SECURITY !== 'false' ? [{ path: '/security-overview', name: 'security-overview', component: () => import('../views/SecurityOverviewView.vue') }] : []),
  ...(import.meta.env.VITE_FEATURE_SECURITY !== 'false' ? [{ path: '/security/layer/injection', name: 'layer-injection', component: () => import('../views/SecurityLayerView.vue'), props: { layer: 'injection' } }] : []),
  ...(import.meta.env.VITE_FEATURE_SECURITY !== 'false' ? [{ path: '/security/layer/command', name: 'layer-command', component: () => import('../views/SecurityLayerView.vue'), props: { layer: 'command' } }] : []),
  ...(import.meta.env.VITE_FEATURE_SECURITY !== 'false' ? [{ path: '/security/layer/credential', name: 'layer-credential', component: () => import('../views/SecurityLayerView.vue'), props: { layer: 'credential' } }] : []),
  ...(import.meta.env.VITE_FEATURE_SECURITY !== 'false' ? [{ path: '/security/layer/dlp', name: 'layer-dlp', component: () => import('../views/SecurityLayerView.vue'), props: { layer: 'dlp' } }] : []),
  ...(import.meta.env.VITE_FEATURE_SECURITY !== 'false' ? [{ path: '/security/layer/ssrf', name: 'layer-ssrf', component: () => import('../views/SecurityLayerView.vue'), props: { layer: 'ssrf' } }] : []),
  ...(import.meta.env.VITE_FEATURE_SECURITY !== 'false' ? [{ path: '/security/layer/abac', name: 'layer-abac', component: () => import('../views/SecurityAbacView.vue') }] : []),
  ...(import.meta.env.VITE_FEATURE_SECURITY !== 'false' ? [{ path: '/security/layer/audit', name: 'layer-audit', component: () => import('../views/SecurityLayerView.vue'), props: { layer: 'audit' } }] : []),
  ...(import.meta.env.VITE_FEATURE_SECURITY !== 'false' ? [{ path: '/security/guardian', name: 'guardian', component: () => import('../views/SecurityGuardianView.vue') }] : []),
  ...(import.meta.env.VITE_FEATURE_SECURITY !== 'false' ? [{ path: '/security/approval', name: 'approval', component: () => import('../views/SecurityApprovalView.vue') }] : []),
  // 危险闸（2026-11-20）：确定性硬闸家族聚合页（工具执行词表本期；注册表
  // 路径/URL 硬闸等后续入页）。后端 security.exec_deny_* 挂 security feature
  // ——与安全域同一 VITE_FEATURE_SECURITY 门控。
  ...(import.meta.env.VITE_FEATURE_SECURITY !== 'false' ? [{ path: '/security/hard-gates', name: 'hard-gates', component: () => import('../views/HardGatesView.vue') }] : []),
  { path: '/security', redirect: '/security-overview' },
  // L7c (2026-10-13)：凭据 Vault 管理页（后端 vault handler 挂 security
  // feature——与安全域同一 VITE_FEATURE_SECURITY 门控）。
  ...(import.meta.env.VITE_FEATURE_SECURITY !== 'false' ? [{ path: '/vault', name: 'vault', component: () => import('../views/VaultView.vue') }] : []),
  ...(import.meta.env.VITE_FEATURE_SCANNER !== 'false' ? [{ path: '/scanner', name: 'scanner', component: () => import('../views/ScannerView.vue') }] : []),
  ...(import.meta.env.VITE_FEATURE_SANDBOX !== 'false' ? [{ path: '/sandbox', name: 'sandbox', component: () => import('../views/SandboxView.vue') }] : []),
  // 邮箱页（邮件基础设施 B3，mail feature / VITE_FEATURE_MAIL 门控）：
  // mail.* 命令管理面（列表/读信/写信/地址注册制）。插件未装载时页面
  // 顶部横幅诚实提示（mail.* 命令后端报「插件未装载」）。
  ...(import.meta.env.VITE_FEATURE_MAIL !== 'false' ? [{ path: '/mailbox', name: 'mailbox', component: () => import('../views/MailboxView.vue') }] : []),
  // 通用插件 UI 页（P0.7 基建通用化）：任意带 UI 面的原生插件经
  // /plugins-ui/:plugin 路由装配（侧栏「插件」动态组入口，Sidebar 按
  // plugins.ui.list 生成；直接输 URL 到未装载插件 = 诚实空态）。
  { path: '/plugins-ui/:plugin', name: 'plugins-ui', component: () => import('../views/PluginUiView.vue') },
  // P5 第 4 步 ②：桌面级 VM 管理页（vm feature / VITE_FEATURE_VM 门控）。
  ...(import.meta.env.VITE_FEATURE_VM !== 'false' ? [{ path: '/vm', name: 'vm', component: () => import('../views/VmView.vue') }] : []),
  // 紫微系统（2026-10-22）：三方程序受控接管（【万物皆工具】）。
  // ziwei feature / VITE_FEATURE_ZIWEI 门控；config ziwei.enabled 是另一道
  // 运行闸（默认关——页面上诚实报未启用）。
  ...(import.meta.env.VITE_FEATURE_ZIWEI !== 'false' ? [{ path: '/ziwei', name: 'ziwei', component: () => import('../views/ZiweiView.vue') }] : []),
  // L8 (2026-09-07)：PTY 内嵌终端（terminal feature / VITE_FEATURE_TERMINAL 门控）。
  // 后端 /ws/pty 另有 config terminal.enabled 运行闸（默认关）——路由可达时
  // 页面会显示连接失败，属于诚实降级。
  ...(import.meta.env.VITE_FEATURE_TERMINAL !== 'false' ? [{ path: '/terminal', name: 'terminal', component: () => import('../views/TerminalView.vue') }] : []),
  // P2-2 (2026-08-24 UI entry gap): 「二次开发」SDK 内嵌导出页。
  { path: '/sdk', name: 'sdk', component: () => import('../views/SdkView.vue') },
  // 面板页（2026-10-31 插件 UI 面板扩展 P2）：静态参数路由，插件声明面
  // 动态挂载——深链免 addRoute 时窗；route 段唯一性由后端注册面保证。
  // 清单来自 plugins.ui.registry（见 composables/usePanels.ts）。
  // VITE_FEATURE_PANEL 门控（BUG-20261216-019）：本页挂 echartsLoader，
  // 是 echarts 载荷主通道——关掉后页面+echarts 整块 tree-shake。
  ...(import.meta.env.VITE_FEATURE_PANEL !== 'false'
    ? [{ path: '/panel/:route', name: 'panel', component: () => import('../views/PanelView.vue') }]
    : []),
  // 代理设置（2026-09-17）：per-model 代理总览 + 环境变量 + lane 支持。
  { path: '/proxy-settings', name: 'proxy-settings', component: () => import('../views/ProxySettingsView.vue') },
  // Other
  // 更新页（selfupdate feature / VITE_FEATURE_SELFUPDATE 门控）：版本对照 +
  // 手动更新操作面。侧栏自更新长条（同 feature 门控）保留快速入口。
  ...(import.meta.env.VITE_FEATURE_SELFUPDATE !== 'false' ? [{ path: '/update', name: 'update', component: () => import('../views/UpdateView.vue') }] : []),
  { path: '/about', name: 'about', component: () => import('../views/AboutView.vue') },
  { path: '/license', name: 'license', component: () => import('../views/LicenseView.vue') },
]

export const router = createRouter({
  history: createWebHashHistory(),
  routes,
})

// 页面路由遥测（Forge 化重构批三，2026-11-24）：每次导航上报
// profile.route → 后端落 wsapi_usage.jsonl（用户画像挖掘器的页面足迹
// 信号——「使用集群前先去诊断页」这类 UI 习惯的数据源）。前端恒发：
// 发送是零成本旁路；后端按 forge feature / user_profile.enabled /
// ui_telemetry 门控落盘（存储即隐私闸）。fire-and-forget：失败静默，
// 绝不影响导航。
router.afterEach((to) => {
  try {
    const { request } = useWSAPI()
    request('profile', 'route', { path: to.path }, 5000).catch(() => {})
  } catch {
    // WS 未初始化等场景静默（遥测绝不影响导航）。
  }
})
