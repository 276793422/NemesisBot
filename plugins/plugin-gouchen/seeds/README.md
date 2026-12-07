# seeds/——部署样例数据（非内嵌）

引擎全部配置与数据面都是**数据文件**（机制在代码，语义在数据）。本目录
是随仓库分发的**样例集**：部署时把内容拷进插件自有配置目录
`<workspace>/config/plugins/gouchen/` 后按现场改——扫描根、开赛时刻、
排除目录、研判模型语境都是现场事实，代码猜不了。

## 目录映射

| 本目录 | 目标（自有配置目录下） | 说明 |
|--------|------------------------|------|
| `config.json` | `config.json` | 引擎参数（扫描帽 / 研判预算）——缺席走默认档，**存在但损坏 = 拒载** |
| `profiles/sample-ctf.json` | `profiles/sample-ctf.json` | 赛制档案 v1（扫描根 / 排除目录 / 轮次锚点 / 术语表）——**扫描根默认必须改成现场真实路径** |
| `profiles/registry.json` | `profiles/registry.json` | 默认档案指针（`default_profile_id`） |
| `rules/common.json` | `rules/common.json` | 跨方向降噪（工程杂物白名单） |
| `rules/attack/web.json` | `rules/attack/web.json` | web 方向研判包（strong 机械直出 / obfuscation 带 LLM） |
| `prompts/web.md` | `prompts/web.md` | web 方向研判提示词（任务语境 + 输出契约） |
| `actions/*.json` | `actions/*.json` | 动作种子包（首轮打击/单点执行/提权枚举双壳/凭据尝试）——动作即数据，`act_list` 热读；坏包不炸清单（act_list errors 诚实列） |
| `pipes/*.json` | `pipes/*.json` | 流水线契约种子包（取旗回报链）——契约即数据，`pipe_save` 保存即校验（非法拒存）；手编文件 `pipe_list` 装载同口径，坏包不炸清单（errors 诚实列）；`pipe_run` 扇出 = 契约 × 目标清单 |
| `intel.json` | `intel.json` | 情报库种子（指纹→打法条目——**全册占位演示**，部署后整册替换为现场指纹；`intel_add` 同 id 幂等覆盖且保留首登时间；schema_version 只认 v1） |
| `language/` | `language/` | 执行通道双壳预设说明 + 语言包占位（批次三 E 落地模板） |
| （引擎写入） | `plans.json` | 行动计划表（`plan_save` 建条 / `plan_approve` 批准——免审自动化凭证；批准时 cover 相交的旧批准计划自动撤并留痕）。手编即生效但**装载期逐条校验**（计划表条目非法 = 诚实拒不载入，修好即消）；`plan_id` 缺席/空串 = 引擎自动生成（裸名闸照查） |
| （引擎写入） | `schedules.json` | 调度表（`schedule_save` 建草稿 / `schedule_enable` 过计划批准闸启用；发车点一次性消费、成败同记——被闸拒也占点，不逐秒重试；运行态 `last_*` 由引擎回写，手编改动请保持字段完整）。装载期逐条校验（字段域同工具面；启用中条目是引擎回写盘上常态照常载入）；装载失败 = 调度器挂起注记（修好下 tick 自愈） |
| （引擎写入，插件数据根） | `payloads/manifest.json` | 载荷清单（`payload_add` 入库即算 sha256、同 id 幂等覆盖；同内容多 id 共享 blob 引用计数回收——`payload_remove` 只摘条，末个引用才删 blob 文件） |
| （引擎写入，插件数据根） | `payloads/blobs/<sha256>` | 内容寻址 blob 正文（sha256 hex64 为文件名；manifest 是唯一索引——**勿手编**，清库走 `payload_remove`） |
| （引擎写入，插件数据根） | `payload_server.json` | 载荷分发服务状态（启停/端口/token/knock_token——重启自动接管上次启停态；急停即时解绑、状态保留 release 恢复） |

## 纪律（改前必读）

1. **规则文件手编即生效**：下一轮扫描自动重合并，规则集指纹变更自动失效
   旧结论缓存——改规则不需要清缓存。
2. **非白名单规则必须声明 `suggestion`**，且取值在面规则文件的
   `suggestions_vocab` 内——解析器 fail-loud，漏声明 = 装载失败。
3. **`rules/attack/web.feedback.json` 是操作员反馈机械写入的伴生文件**
   （检测研判页的误报/加白/改判操作落增量）——勿手编，勿删（删了丢
   操作员挣来的检测力）。
4. **regex 是 Rust regex crate 方言**：不支持回溯与环视（lookaround）。
   写完规则跑一轮小根扫描验证，别靠猜。
5. **档案 `scoring.round` 两键要么齐备要么全缺**（半配 = 档案破损诚实拒）。
6. 档案/规则里的正则匹配语义、字段口径以引擎为准——本 README 是部署
   指引，不是 schema 真相源。
7. **动作包手编即生效**：`act_list`/`act_run` 每次读盘装载（数据量小，
   正确性优先；mtime 缓存语义批次三 C 统一全数据面）；坏包不炸清单也不
   静默——`act_list` 的 errors 诚实列出来，修好即消。
8. **流水线契约同上，且保存即校验**：`pipe_save` 非法拒存（占位符拼写/
   降级链语法/步型词表全查——typo 在保存时被看见，不静默留字面）；契约
   模板 args 里的小写 `{ident}` 一律按占位符解析（字面样例别写进模板），
   expect 断言与 `${var}` shell 语法豁免；script 步型批次三 D 已接线
   （blob 落临时盘、`{payload_path}` 注入实际路径——仅 script 型步放行
   此占位符）；harvest 步型可声明、`pipe_run` 前置诚实拒（执行臂批次三
   E 落地）。
9. **行动计划/调度表手编同口径**：`plans.json`/`schedules.json` 手编保存
   后下一 tick 自动重载（mtime 缓存），装载期与工具面同校验——坏条目诚实
   拒、不缓存坏表，修好即自愈。调度 `kind` 三型（round_anchored/interval/
   event_reset）参数域：interval 30s-24h（下限防风暴）、轮内偏移与冷却
   ≤24h；`target_ids` 1..=16 条。启用中调度改写/移除须先禁用（运行态改写
   会撕裂发车记账）。
10. **情报库手编热重载同口径**：`intel.json` mtime 缓存 + 装载期逐条校验
    （`intel_id` 裸名 / title 非空 ≤128 / fingerprints 1..=16 条且各
    ≤128）——坏条目诚实拒不缓存坏表，修好即消；`payloads/` 与
    `payload_server.json` 是引擎写入的运行时数据（内容寻址 + 引用计数 +
    重启接管），**勿手编勿删**——清库走 `payload_remove`。
11. **载荷供给链流量形态**（混淆非加密——被动指纹面变薄，不抵抗定向分
    析）：`payload_add` 声明 `obf`（`none|b64|xor`，缺省 none=原样兼容），
    入库即混淆——blob 与 sha256 都是混淆后字节，拉取链 `/p/<sha256>` 发
    的就是混淆字节（零热路径开销）。消费端：b64 直接解；xor 循环密钥
    异或——密钥（16..=64 字符）随 knocker 侧预置，清单与拉取响应永不
    携带；本地 `script_run` / 契约 script 步按形态透明解码执行。
