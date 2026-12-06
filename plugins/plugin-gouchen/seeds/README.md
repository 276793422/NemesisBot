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
