/**
 * 配置页字段 schema（P2b 契约层 §6.1 `config.schema(pageId)`）。
 *
 * 宿主发布每个配置页的字段 schema（key/label/type/range/options/default），
 * 皮肤脚本按 schema 渲染友好控件、写回走 `config.set_field` WSAPI——不抓
 * DOM、不硬编码字段清单。
 *
 * **漂移防线（v2 修订）**：`__tests__/contract.spec.ts` 遍历
 * `config.default.json` 全部叶子路径，断言「每叶有 schema 映射或显式
 * ignore」；反向断言 schema 每键在 config 里真实存在、声明 type 与默认值
 * 类型一致。新 config 字段未处理 → 测试红（强制显式决策，绝不静默缺失）。
 *
 * default 值运行时从 config.default.json 查（编译期内联，单一真相源——
 * 表内只写 label/type/range，不重复写默认值）。
 */

import configDefault from '../../../nemesisbot/config/config.default.json'

export type SchemaFieldType = 'boolean' | 'number' | 'string' | 'enum'

export interface SchemaField {
  /** config 路径（`config.set_field` 的 path 入参，点分；如 `agents.defaults.temperature`） */
  key: string
  label: string
  type: SchemaFieldType
  /** number 滑块范围（缺省 = 数值输入框） */
  range?: { min: number; max: number; step?: number }
  /** enum 下拉选项 */
  options?: string[]
  /** 秘密字段（token/secret/key）——脚本应按密码框渲染，宿主不回显明文 */
  secret?: boolean
  /** 默认值（config.default.json 编译期快照） */
  default: unknown
}

export interface SchemaPage {
  id: string
  title: string
  fields: SchemaField[]
}

/** 非通道字段的显式映射表（key = config 路径；label/type/range/options）。 */
const FIELDS: Record<string, Omit<SchemaField, 'key' | 'default'>> = {
  // ---- agents ----
  'agents.defaults.workspace': { label: '工作区目录', type: 'string' },
  'agents.defaults.restrict_to_workspace': { label: '限制在工作区内', type: 'boolean' },
  'agents.defaults.llm': { label: '默认模型', type: 'string' },
  'agents.defaults.max_tokens': { label: '单轮最大 token', type: 'number', range: { min: 256, max: 1_000_000, step: 256 } },
  'agents.defaults.temperature': { label: '温度', type: 'number', range: { min: 0, max: 2, step: 0.05 } },
  'agents.defaults.max_tool_iterations': { label: '工具迭代上限（0=不限）', type: 'number', range: { min: 0, max: 1000, step: 1 } },
  'agents.defaults.session_token_budget': { label: '会话 token 预算（0=关）', type: 'number', range: { min: 0, max: 100_000_000, step: 1000 } },
  'agents.defaults.rate_limit_retries': { label: '限流重试次数', type: 'number', range: { min: 0, max: 100, step: 1 } },
  // ---- B66 网络等待环（2026-12-28 补映射：6abc9007c 加键漏登记本 schema，
  // contract 防漂移闸红出；0=禁环 / 0=不限 见 Rust 侧语义注释）----
  'agents.defaults.network_wait_retries': { label: '网络等待探测次数（0=禁环）', type: 'number', range: { min: 0, max: 100, step: 1 } },
  'agents.defaults.network_wait_budget_secs': { label: '网络等待总预算（秒，0=不限）', type: 'number', range: { min: 0, max: 86_400, step: 60 } },
  'agents.defaults.concurrent_request_mode': { label: '并发消息模式', type: 'enum', options: ['queue', 'reject', 'steer'] },
  'agents.defaults.queue_size': { label: '队列长度', type: 'number', range: { min: 1, max: 256, step: 1 } },
  'agents.defaults.max_continuation_permits': { label: '续行并发许可（0=不限）', type: 'number', range: { min: 0, max: 64, step: 1 } },
  // ---- agents.codemode（2026-10-25 默认开决策；Dashboard Tools 页有专属开关卡，
  // 这里登记进 skins 设置 schema 只是防漂移 + 设置页可见。timeout_secs/
  // memory_limit_mb 不在 config.default.json（serde 默认=单一真相源），故不登记。----
  'agents.codemode.enabled': { label: 'codemode（JS 脚本批量编排，仅 big 档可见）', type: 'boolean' },
  // ---- executor ----
  // executor.enabled 不在 config.default.json（BUG-20261203-002：出厂模板不 pin
  // 该键——键缺席才走安全档位查表，模板显式 false 会击穿 strict 档缺省），无
  // 编译期默认值可内联，故不登记（同上方 codemode.timeout_secs 纪律）；
  // 运行面在「沙盒」页，启停经 overview 专属命令，不走本 schema。
  'executor.sandbox': { label: '沙盒隔离（Layer 2）', type: 'boolean' },
  // ---- executor.persistent（持久执行体，P3）----
  'executor.persistent.enabled': { label: '持久执行体进程池', type: 'boolean' },
  'executor.persistent.max_slots': { label: '常驻槽位上限', type: 'number', range: { min: 1, max: 16, step: 1 } },
  'executor.persistent.idle_shutdown_secs': { label: '空闲回收（秒，0=不回收）', type: 'number', range: { min: 0, max: 3600, step: 30 } },
  'executor.persistent.call_timeout_secs': { label: '单次调用超时（秒）', type: 'number', range: { min: 30, max: 3600, step: 30 } },
  // ---- executor.vm（桌面级 VM，P5；运行面在「虚拟化」页，这里是设置 schema 映射）----
  'executor.vm.enabled': { label: 'VM 档总开关（默认关）', type: 'boolean' },
  'executor.vm.arch': { label: 'Guest 架构', type: 'enum', options: ['x86_64', 'aarch64'] },
  'executor.vm.hypervisor': { label: '硬件加速', type: 'enum', options: ['auto', 'kvm', 'whpx'] },
  'executor.vm.desktop': { label: '桌面形态', type: 'enum', options: ['minimal', 'full'] },
  'executor.vm.image.source': { label: 'base 镜像 URL', type: 'string' },
  'executor.vm.image.sha256': { label: '镜像 SHA-256（空=sidecar 查表）', type: 'string' },
  'executor.vm.resources.vcpu': { label: 'vCPU / 台', type: 'number', range: { min: 1, max: 64, step: 1 } },
  'executor.vm.resources.ram_mb': { label: '内存 MB / 台', type: 'number', range: { min: 256, max: 65536, step: 256 } },
  'executor.vm.resources.disk_gb': { label: '磁盘 GB / 台', type: 'number', range: { min: 5, max: 4096, step: 5 } },
  'executor.vm.max_instances': { label: '实例上限', type: 'number', range: { min: 1, max: 16, step: 1 } },
  'executor.vm.idle_sleep_secs': { label: '空闲自动睡眠（秒，0=不睡）', type: 'number', range: { min: 0, max: 86400, step: 30 } },
  'executor.vm.gc.max_total_disk_gb': { label: '磁盘总预算 GB（0=不限）', type: 'number', range: { min: 0, max: 10_000, step: 10 } },
  'executor.vm.gc.over_limit': { label: '超限动作', type: 'enum', options: ['warn', 'stop'] },
  // ---- terminal ----
  'terminal.enabled': { label: '启用内嵌终端', type: 'boolean' },
  'terminal.max_sessions': { label: '最大会话数', type: 'number', range: { min: 1, max: 32, step: 1 } },
  // ---- session_error（会话错误记录框架 v1，2026-11-25）----
  'session_error.recording': { label: '会话错误记录（落 logs/session_errors/）', type: 'boolean' },
  // ---- workflow ----
  'workflow.wall_clock_budget_secs': { label: '工作流墙钟保险丝（秒，0=关）', type: 'number', range: { min: 0, max: 604800, step: 60 } },
  // ---- gateway ----
  'gateway.host': { label: '监听地址', type: 'string' },
  'gateway.port': { label: '监听端口', type: 'number', range: { min: 1, max: 65535, step: 1 } },
  // ---- tools.web ----
  'tools.web.brave.enabled': { label: 'Brave 搜索', type: 'boolean' },
  'tools.web.brave.api_key': { label: 'Brave API Key', type: 'string', secret: true },
  'tools.web.brave.max_results': { label: 'Brave 结果数上限', type: 'number', range: { min: 1, max: 20, step: 1 } },
  'tools.web.duckduckgo.enabled': { label: 'DuckDuckGo 搜索', type: 'boolean' },
  'tools.web.perplexity.enabled': { label: 'Perplexity 搜索', type: 'boolean' },
  'tools.web.perplexity.api_key': { label: 'Perplexity API Key', type: 'string', secret: true },
  'tools.web.perplexity.max_results': { label: 'Perplexity 结果数上限', type: 'number', range: { min: 1, max: 20, step: 1 } },
  // ---- tools.exec（exec 同步阻塞超时上限：0/缺省=600 旧行为，生效下限 30；estop 残留窗口唯一在飞终止原语，部署主权参数）----
  'tools.exec.max_timeout_secs': { label: 'Exec 超时上限（秒，0=缺省600）', type: 'number', range: { min: 0, max: 3600, step: 30 } },
  // ---- tools.background_detach（detach 跨重启存活总闸：false=detach 一律拒绝，
  // true=后台任务可跨 gateway 重启被下一启收养；headless/测试不注入 = 恒拒绝）----
  'tools.background_detach': { label: '后台任务跨重启存活（detach 总闸）', type: 'boolean' },
  // ---- cron（定时任务扫描 misfire 宽限窗：扫描时消费，gateway 装配注入；
  // BUG-20261231-018：r14 批次加键漏登记本 schema，contract 防漂移闸红出）----
  'cron.misfire_grace_secs': { label: 'misfire 宽限窗（秒）', type: 'number', range: { min: 0, max: 86_400, step: 30 } },
  // ---- heartbeat ----
  'heartbeat.enabled': { label: '启用心跳', type: 'boolean' },
  'heartbeat.interval': { label: '心跳间隔（秒）', type: 'number', range: { min: 5, max: 3600, step: 5 } },
  // ---- devices ----
  'devices.enabled': { label: '启用设备管理', type: 'boolean' },
  'devices.monitor_usb': { label: '监控 USB 设备', type: 'boolean' },
  // ---- logging ----
  'logging.llm.enabled': { label: '记录 LLM 请求日志', type: 'boolean' },
  'logging.llm.log_dir': { label: 'LLM 日志目录', type: 'string' },
  'logging.llm.detail_level': { label: 'LLM 日志详细度', type: 'enum', options: ['full', 'truncated'] },
  'logging.llm.save_raw': { label: '保存原始请求/响应', type: 'boolean' },
  'logging.general.enabled': { label: '启用文件日志', type: 'boolean' },
  'logging.general.enable_console': { label: '控制台输出', type: 'boolean' },
  'logging.general.level': { label: '日志级别', type: 'enum', options: ['TRACE', 'DEBUG', 'INFO', 'WARN', 'ERROR'] },
  'logging.general.file': { label: '日志文件路径', type: 'string' },
  // ---- 顶层开关 ----
  'security.enabled': { label: '启用安全管线（8 层）', type: 'boolean' },
  'skills.enabled': { label: '启用技能系统', type: 'boolean' },
  'forge.enabled': { label: '启用 Forge 自学习', type: 'boolean' },
  'cluster.enabled': { label: '启用集群', type: 'boolean' },
  'memory.enabled': { label: '启用增强记忆', type: 'boolean' },
  'memory.dreaming.enabled': { label: '记忆整理（dreaming）', type: 'boolean' },
  'memory.dreaming.cron': { label: '整理计划（cron）', type: 'string' },
  'memory.dreaming.top_k': { label: '整理检索条数', type: 'number', range: { min: 1, max: 64, step: 1 } },
  // ---- 召回质量闸（项2 P2）----
  'memory.recall_gate.enabled': { label: '启用召回质量闸（小模型判相关）', type: 'boolean' },
  'memory.recall_gate.model': { label: '判定模型别名（空=走小模型回落链）', type: 'string' },
  'memory.recall_gate.max_items': { label: '注入条数上限（0=沿用 top_k）', type: 'number', range: { min: 0, max: 20, step: 1 } },
  'memory.recall_gate.min_candidates': { label: '成本闸阈值（候选低于此数不判定）', type: 'number', range: { min: 1, max: 20, step: 1 } },
  'memory.recall_gate.cache_secs': { label: '判定缓存时长（秒）', type: 'number', range: { min: 0, max: 3600, step: 30 } },
  'mcp.enabled': { label: '启用 MCP', type: 'boolean' },
  // ---- 用户习惯画像（自进化升级 B 线，2026-10-14）----
  'user_profile.enabled': { label: '启用用户习惯画像', type: 'boolean' },
  'user_profile.confidence_threshold': { label: '上榜置信度阈值', type: 'number', range: { min: 0, max: 1, step: 0.05 } },
  'user_profile.max_entries': { label: '注入条目上限', type: 'number', range: { min: 1, max: 50, step: 1 } },
  'user_profile.decay_days': { label: '衰减天数（两段）', type: 'number', range: { min: 1, max: 365, step: 1 } },
  'user_profile.stats_scan_interval_secs': { label: '统计扫描间隔（秒）', type: 'number', range: { min: 60, max: 86400, step: 60 } },
  'user_profile.reflect_every_sweeps': { label: '反思间隔（每 N 次扫描）', type: 'number', range: { min: 1, max: 200, step: 1 } },
  // ---- connectors（行动连接器，2026-10-14 AI 原生行动代理）----
  'connectors.enabled': { label: '启用行动连接器', type: 'boolean' },
  'connectors.max_ops_per_hour': { label: '每小时操作上限（0=不限）', type: 'number', range: { min: 0, max: 10_000, step: 1 } },
  'connectors.finance.max_order_qty': { label: '单笔下单数量上限（0=拒绝所有）', type: 'number', range: { min: 0, max: 1_000_000, step: 1 } },
  'connectors.finance.max_orders_per_day': { label: '每日下单笔数上限（0=拒绝所有）', type: 'number', range: { min: 0, max: 10_000, step: 1 } },
  // ---- board（看板编排，2026-11-30 骨架入模板；运行面在「看板」页，这里登记进
  // skins 设置 schema 是防漂移 + 设置页可见）----
  'board.auto_review': { label: '子单 done 自动评审', type: 'boolean' },
  'board.auto_accept': { label: '评审 PASS 自动验收', type: 'boolean' },
  'board.auto_close_parent': { label: '全子单 done 自动收父单', type: 'boolean' },
  'board.max_redispatch': { label: 'FAIL 重派次数上限', type: 'number', range: { min: 0, max: 20, step: 1 } },
  'board.review.max_turns': { label: '评审取证轮数（0=不限）', type: 'number', range: { min: 0, max: 10, step: 1 } },
  'board.review.selfcheck': { label: '两段式自检（取证→复核）', type: 'boolean' },
  'board.review.auto_close_project': { label: '项目自动收口（缺省 opt-in）', type: 'boolean' },
  'board.review.checkers': { label: '多检查员路数（全票通过制）', type: 'number', range: { min: 1, max: 5, step: 1 } },
  'board.review.tier': { label: '评审档位', type: 'enum', options: ['thorough', 'fast'] },
  'board.review.exec_anchors_enabled': { label: 'exec 锚点验收（命令实测）', type: 'boolean' },
  'board.review.exec_anchor_timeout_secs': { label: 'exec 锚点单命令超时（秒）', type: 'number', range: { min: 1, max: 3600, step: 10 } },
  'board.expert_auto': { label: '使用本地专家（自动派发匹配已雇用专家）', type: 'boolean' },
  'board.budget.max_subissues_per_parent': { label: '每父单子单数上限', type: 'number', range: { min: 1, max: 200, step: 1 } },
  'board.budget.max_total_redispatch': { label: '全局重派总上限（0=关）', type: 'number', range: { min: 0, max: 500, step: 1 } },
  'board.budget.wall_clock_budget_secs': { label: '墙钟预算（秒，0=关）', type: 'number', range: { min: 0, max: 2_592_000, step: 60 } },
  'board.budget.max_tokens_per_parent': { label: '每父单 token 预算（0=关）', type: 'number', range: { min: 0, max: 100_000_000, step: 10_000 } },
  'board.relay.enabled': { label: '接力确认（评审无法定案换人核验）', type: 'boolean' },
  'board.relay.self_relay_max': { label: '接力自继续轮数上限（0=关）', type: 'number', range: { min: 0, max: 10, step: 1 } },
  'board.challenge.enabled': { label: '需求级挑战回路（验收质疑可发起修订）', type: 'boolean' },
  'board.challenge.max_amendment_rounds': { label: '每条挑战链修订轮数上限', type: 'number', range: { min: 1, max: 10, step: 1 } },
  'board.challenge.max_chains_per_project': { label: '每项目挑战链总数上限（0=关）', type: 'number', range: { min: 0, max: 50, step: 1 } },
  'board.challenge.max_chains_per_issue': { label: '每单挑战链数上限（0=关）', type: 'number', range: { min: 0, max: 20, step: 1 } },
  'board.challenge.replan_min_scope': { label: '重规划触发阈值（修订失效次数）', type: 'number', range: { min: 1, max: 10, step: 1 } },
  'board.attendance.mode': { label: '全局考勤模式（无人值守/有人值守检查点）', type: 'enum', options: ['unattended', 'checkpoint'] },
  'board.attendance.spec_timeout_secs': { label: '规格确认触点等待窗（秒，0=不超时）', type: 'number', range: { min: 0, max: 604_800, step: 600 } },
  'board.attendance.prototype_timeout_secs': { label: '原型评审触点等待窗（秒，0=不超时）', type: 'number', range: { min: 0, max: 604_800, step: 600 } },
  'board.attendance.veto_max_rounds': { label: '否决轮数上限（0=不限）', type: 'number', range: { min: 0, max: 10, step: 1 } },
  'board.attendance.blocking_cap_secs': { label: '停车场熔断兜底窗（秒，0=不兜底）', type: 'number', range: { min: 0, max: 2_592_000, step: 600 } },
  'board.attendance.unattended_auto_approve': { label: '无人值守自动放行（session_allow_all 任务窗）', type: 'boolean' },
  'board.plan.allow_out_of_env_criteria': { label: '允许超宿主环境验收标准（拆解环境对账闸豁免）', type: 'boolean' },
}

/** 通道显示名（`channels.<id>.*` 分组标题用）。 */
const CHANNEL_NAMES: Record<string, string> = {
  whatsapp: 'WhatsApp', telegram: 'Telegram', feishu: '飞书', discord: 'Discord',
  maixcam: 'MaixCam', qq: 'QQ', dingtalk: '钉钉', wecom: '企业微信', slack: 'Slack',
  line: 'LINE', onebot: 'OneBot', web: 'Web', websocket: 'WebSocket', external: 'External',
  desktoppet: '桌宠',
}

/** 通道字段映射（`channels.<id>.<field>` 的 field 段；所有已配置通道共用）。 */
const CHANNEL_FIELDS: Record<string, Omit<SchemaField, 'key' | 'default'>> = {
  enabled: { label: '启用', type: 'boolean' },
  token: { label: 'Bot Token', type: 'string', secret: true },
  proxy: { label: '代理', type: 'string' },
  bridge_url: { label: '桥接地址', type: 'string' },
  app_id: { label: 'App ID', type: 'string' },
  app_secret: { label: 'App Secret', type: 'string', secret: true },
  encrypt_key: { label: '加密 Key', type: 'string', secret: true },
  verification_token: { label: 'Verification Token', type: 'string', secret: true },
  host: { label: '主机地址', type: 'string' },
  port: { label: '端口', type: 'number', range: { min: 1, max: 65535, step: 1 } },
  path: { label: '路径', type: 'string' },
  auth_token: { label: '鉴权 Token', type: 'string', secret: true },
  heartbeat_interval: { label: '心跳间隔（秒）', type: 'number', range: { min: 1, max: 600, step: 1 } },
  session_timeout: { label: '会话超时（秒）', type: 'number', range: { min: 10, max: 86400, step: 10 } },
  webhook_url: { label: 'Webhook 地址', type: 'string' },
  encoding_aes_key: { label: 'Encoding AES Key', type: 'string', secret: true },
  corp_id: { label: 'Corp ID', type: 'string' },
  listen_addr: { label: '监听地址', type: 'string' },
  callback_path: { label: '回调路径', type: 'string' },
  // wecom 回调重放防护时效窗（BUG-20261230-001 d3b0ae53d 加键漏登记本 schema，
  // contract 防漂移闸红出；0=显式关闭防护，见 Rust 侧语义注释）
  replay_window_secs: { label: '回调重放防护时效窗（秒，0=关）', type: 'number', range: { min: 0, max: 86_400, step: 30 } },
  bot_token: { label: 'Bot Token', type: 'string', secret: true },
  app_token: { label: 'App Token', type: 'string', secret: true },
  channel_secret: { label: 'Channel Secret', type: 'string', secret: true },
  channel_access_token: { label: 'Channel Access Token', type: 'string', secret: true },
  webhook_host: { label: 'Webhook 主机', type: 'string' },
  webhook_port: { label: 'Webhook 端口', type: 'number', range: { min: 1, max: 65535, step: 1 } },
  webhook_path: { label: 'Webhook 路径', type: 'string' },
  ws_url: { label: 'WebSocket 地址', type: 'string' },
  access_token: { label: 'Access Token', type: 'string', secret: true },
  reconnect_interval: { label: '重连间隔（秒）', type: 'number', range: { min: 1, max: 600, step: 1 } },
  input_exe: { label: '输入程序', type: 'string' },
  output_exe: { label: '输出程序', type: 'string' },
  chat_id: { label: '会话 ID', type: 'string' },
  client_id: { label: 'Client ID', type: 'string' },
  client_secret: { label: 'Client Secret', type: 'string', secret: true },
  persona_dir: { label: '人格目录', type: 'string' },
}

/** 页标题（pageId → 中文标题；pageId = config 顶层段名）。 */
const PAGE_TITLES: Record<string, string> = {
  agents: 'Agent 默认', executor: '执行体隔离', terminal: '内嵌终端', gateway: '网关',
  tools: '工具', heartbeat: '心跳', devices: '设备', logging: '日志', security: '安全',
  skills: '技能', forge: 'Forge', cluster: '集群', memory: '记忆', mcp: 'MCP',
  channels: '通道', connectors: '行动连接器', workflow: '工作流', board: '看板',
  cron: '定时任务',
  // BUG-20261217-027：user_profile / session_error 段在 FIELDS 有注册字段，
  // 缺页标题 = schema 永远不可达（fields ↔ pages 两半必须成对）。
  user_profile: '用户习惯', session_error: '会话错误',
}

/** 编译期默认值按路径查找（drift 测试同时保证此查找不落空）。 */
function defaultAt(path: string): unknown {
  let cur: unknown = configDefault
  for (const seg of path.split('.')) {
    if (cur && typeof cur === 'object' && seg in (cur as Record<string, unknown>)) {
      cur = (cur as Record<string, unknown>)[seg]
    } else {
      return undefined
    }
  }
  return cur
}

/** 渠道内层字段 → SchemaField（channels.<id>.<field>）。 */
function channelField(key: string): SchemaField | null {
  const parts = key.split('.')
  if (parts.length !== 3 || parts[0] !== 'channels') return null
  const [, id, field] = parts
  const ent = CHANNEL_FIELDS[field]
  if (!ent) return null
  const name = CHANNEL_NAMES[id] || id
  return { key, default: defaultAt(key), ...ent, label: `${name} · ${ent.label}` }
}

/** 所有已映射 schema 字段（扁平；测试与分页共用）。 */
export function allSchemaFields(): SchemaField[] {
  const out: SchemaField[] = []
  for (const [key, ent] of Object.entries(FIELDS)) {
    out.push({ key, default: defaultAt(key), ...ent })
  }
  // 通道字段按 config.default.json 实际在场的通道展开（配置里没有的通道
  // 不产幽灵字段；在场通道缺映射字段 = drift 测试红）
  const channels = ((configDefault as Record<string, unknown>).channels ?? {}) as Record<
    string,
    Record<string, unknown>
  >
  for (const id of Object.keys(channels).sort()) {
    for (const field of Object.keys(channels[id]).sort()) {
      const f = channelField(`channels.${id}.${field}`)
      if (f) out.push(f)
    }
  }
  return out
}

/** 全部页 id（`NemesisSkin.config.pages()` 载荷）。 */
export function schemaPageIds(): string[] {
  return Object.keys(PAGE_TITLES)
}

/**
 * 按页取 schema（`NemesisSkin.config.schema(pageId)`；未知页返回 null）。
 * 字段按 key 排序（通道页内同通道字段相邻，确定性输出便于脚本渲染）。
 */
export function configSchema(pageId: string): SchemaPage | null {
  const title = PAGE_TITLES[pageId]
  if (!title) return null
  const fields = allSchemaFields()
    .filter((f) => f.key === pageId || f.key.startsWith(pageId + '.'))
    .sort((a, b) => a.key.localeCompare(b.key))
  return { id: pageId, title, fields }
}
