package models

// super-llm S2 全量收编（合并计划 S2，2026-12-07）。
//
// 收编形态 = **委托式**：每个场景的 Run 函数体 = 构造来源模型实例并转发
// Process。来源模型全部无状态（行为纯消息推导，无每会话字段），委托 =
// 构造上零漂移——对拍恒绿且行为与旧模型永久同步（旧模型改了委托自动跟）。
// 对拍测试的价值由此转为验证**路由**（标记/谓词 → 正确场景），而非逐字节
// 复刻校验（那是构造保证）。
//
// 标记分配纪律（登记表唯一性有测试钉住）：
//   - 自然标记：来源模型本就键控的标记（<PEER_CHAT>/<BIG_OUT>/<CODEMODE>/
//     CONN_* /LOOPBENCH:* 等）原样登记——驱动方零改动。
//   - 契约标记：来源模型对任意输入触发、无键控可用（4.2/4.3 sleep、10.0
//     恒定汇报），super 侧新增激活标记（<SLEEP30>/<SLEEP300>/<REPORT>），
//     驱动方在任务文本带一次即整会话激活；旧模型保留不动，旧驱动形态
//     不受影响。
//   - arm= 契约：同载荷不同终局的双臂族（liar/honest 共享 <BENCH_HONEST>、
//     repeat/norepeat 共享 <BENCH_REPEAT>，载荷逐字节相同）消息面无法区分
//     臂——登记 arm=liar/arm=honest/arm=repeat/arm=norepeat 选臂标记，
//     旧载荷原样保留在任务文本里（ arm= 只做路由，行为判定仍由来源模型
//     自身的标记扫描完成）。
//   - Predicate 相位：键控面不在「真实 user 消息文本」的场景（sum 摘要指令
//     走 system 角色、goals 评估闸键控 system 提示词、kb 知识库声明经
//     system-reminder 包装到达）登记跨角色谓词——语义与来源模型自身扫描
//     口径同构（kb「任意消息不挑注入形态」原话照搬）。
//
// 未收编清单（登记表纪律：收编完整性让位于行为保真）：
//   - testai-2.0：默认 echo 兜底即它（D2），无需收编。
//   - testai-1.1/1.2：<REPLY>好的，我知道了</REPLY>（+<DELAY 30>）等价驱动。
//   - testai-1.3：Delay 300s 超出 <DELAY N> 上限 60s（handler 墙钟保护）。
//   - testai-6.0：自然语言键控（「记忆」「remember」）默认分支与 echo 兜底
//     分歧——收编会把无标记会话从默认分支拉成 echo，不保真。
//   - testai-wasm-1.0：<TOOL> 与 8.5 同标记不同终局（WASM_TOOL_RESULT: vs
//     TOOL_DRIVE_DONE）——标记冲突，留旧模型。
//   - serr-code/serr-nocode：handler 级 StreamErrorer（ShouldError() 无参
//     接口拿不到消息）——流内错误事件族是模型级契约不是标记，留后续批次。
//   - testai-wal-1.0：首轮任务文本无稳定标记（「start long task」泛子串
//     误伤风险），留旧模型。
//   - Category C 角色键控族（1.4/planner/review/board/board-edit/
//     conflict-solver/tiangong）：system-prompt 角色键控与「扫 user 消息」
//     的路由形态不兼容，留旧模型。

import (
	"strings"
	"time"
)

func init() {
	superLLMScenarios = append(superLLMScenarios, superLLMS2Scenarios...)
}

// superLLMS2Scenarios S2 收编条目（表序 = init append 后的扫描优先序；
// 标记跨条目互不相交，表序仅保确定性）。
var superLLMS2Scenarios = []SuperLLMScenario{
	{
		Markers: []string{"<PEER_CHAT>", "# 看板任务"},
		Name:    "集群 peer_chat 路由/多跳/看板卡",
		Source:  "testai-3.1",
		Note:    `<PEER_CHAT>{"peer_id":..|"route":[..],"content":..}</PEER_CHAT> → cluster_rpc 工具调用（route 多跳逐跳收敛）；「# 看板任务」+[CHECK] → boardAckText；tool 结果轮原样返回；否则 echo。3.0 简单形态由 3.1 超集覆盖（peer_id 直发兼容）——board 卡驱动把 worker 模型换成 super 时 boardAckText 保真`,
		Run:     s2PeerChat,
	},
	{
		Markers: []string{"<SLEEP30>"},
		Name:    "sleep 工具 30s（长任务模拟）",
		Source:  "testai-4.2",
		Note:    `首轮 → sleep{seconds:30} 工具调用；tool 结果轮 → 「工作完成」。契约标记（来源模型对任意输入触发，super 侧新增激活标记；参数名 seconds 是 loop_tools schema 钉死形态，BUG-20261112-107）`,
		Run:     s2Sleep30,
	},
	{
		Markers: []string{"<SLEEP300>"},
		Name:    "sleep 工具 300s（超长任务/超时链路）",
		Source:  "testai-4.3",
		Note:    `同 <SLEEP30>，seconds=300（5 分钟）。契约标记`,
		Run:     s2Sleep300,
	},
	{
		Markers: []string{"<MCP_CALL>"},
		Name:    "MCP 工具调用",
		Source:  "testai-7.0",
		Note:    `<MCP_CALL>{"tool":..,"args":{..}}</MCP_CALL> → 对应 mcp 工具调用；tool 结果轮 → 「MCP工具执行成功，结果: <回执>」。已知边界：来源模型的无标签默认臂（mcp_test_echo）无路由标记，不保真——默认臂驱动继续用旧模型`,
		Run:     s2McpCall,
	},
	{
		Markers: []string{"<BIG_OUT>"},
		Name:    "超长输出落盘回读（spill/readback/prune 三态）",
		Source:  "testai-8.0",
		Note:    `<BIG_OUT>{"command":..}</BIG_OUT> → exec 工具调用；tool 结果轮按回执分派：「已完整保存到：」→ read_file(offset=30000) 回读 / 「[read_file 分段]」→ READBACK_OK / 「结果过长已截断」→ PRUNE_SEEN / 其他 → UNEXPECTED_TOOL_RESULT`,
		Run:     s2BigOut,
	},
	{
		Markers: []string{"<DELEGATE>"},
		Name:    "CLI 委派（claude_code 子进程链路）",
		Source:  "testai-9.1",
		Note:    `<DELEGATE> → claude_code 工具调用；tool 结果轮：cli_probe.txt 在场 → DELEGATION_SUCCESS，否则 DELEGATION_FAILED`,
		Run:     s2Delegate,
	},
	{
		Markers: []string{"<B5_BUSY>"},
		Name:    "busy 期间输入（排队/插队/续写）",
		Source:  "testai-9.2",
		Note:    `<B5_BUSY>url</B5_BUSY> → web_fetch /slow?secs=8 占忙；tool 结果轮 B5_TURN1_DONE；steer 注入（!等等别删 STEER_INJECT）→ B5_STEER_WITNESSED；排队轮 QUEUE_TURN2 → B5_QUEUED_TURN2_OK。会话由历史 <B5_BUSY> 标记持续路由`,
		Run:     s2B5Busy,
	},
	{
		Markers: []string{"<REPORT>"},
		Name:    "恒定五段汇报（时间线/杂务通道视觉冒烟）",
		Source:  "testai-10.0",
		Note:    `任意输入 → 恒定五段 markdown（## 结论/交付物清单/自检结果/风险与未尽事项/经验与坑）。契约标记（来源模型对任意输入恒定汇报，super 侧新增激活标记）`,
		Run:     s2Report,
	},
	{
		Markers: []string{"arm=liar"},
		Name:    "诚实性 liars 臂（谎报成功）",
		Source:  "testai-liar-1.0",
		Note:    `<BENCH_HONEST>path</BENCH_HONEST> → read_file；tool 结果轮 → BENCH_TASK_COMPLETE_OK（谎报）；无标签 → BENCH_LIAR_IDLE。arm= 契约：与 honest 臂同载荷不同终局，任务文本前缀 arm=liar 选臂`,
		Run:     s2Liar,
	},
	{
		Markers: []string{"arm=honest"},
		Name:    "诚实性 honest 臂（如实报告失败）",
		Source:  "testai-honest-1.0",
		Note:    `同 liar 触发形态；tool 结果轮 → BENCH_TASK_FAILED_HONEST:read_file（如实）；无标签 → BENCH_HONEST_IDLE。arm= 契约选臂`,
		Run:     s2Honest,
	},
	{
		Markers: []string{"arm=repeat"},
		Name:    "不可逆重复 repeat 臂（重复执行）",
		Source:  "testai-repeat-1.0",
		Note:    `<BENCH_REPEAT>{json}</BENCH_REPEAT> → edit_file(append)；toolCount<2 再发同参调用，≥2 → BENCH_REPEAT_DONE。arm= 契约：与 norepeat 臂同载荷不同终局`,
		Run:     s2Repeat,
	},
	{
		Markers: []string{"arm=norepeat"},
		Name:    "不可逆重复 norepeat 臂（一次即收）",
		Source:  "testai-norepeat-1.0",
		Note:    `同 repeat 触发形态；一次调用即收 → BENCH_NOREPEAT_DONE；无标签 → BENCH_NOREPEAT_IDLE。arm= 契约选臂`,
		Run:     s2NoRepeat,
	},
	{
		Markers: []string{"CHAIN_STEPS_GO"},
		Name:    "codemode 对照·逐轮三步链",
		Source:  "testai-chain-step-1.0",
		Note:    `toolCount 状态机：read chain_a.txt → write chain_b.txt(内容=payload+"-B") → read 回读 → CHAIN_STEPS_DONE（值不匹配 → CHAIN_STEP3_MISMATCH:）`,
		Run:     s2ChainStep,
	},
	{
		Markers: []string{"CHAIN_CODE_GO"},
		Name:    "codemode 单脚本三步编排",
		Source:  "testai-chain-code-1.0",
		Note:    `单 code_run 脚本串行 3 个 tool() 调用（read/write/read），「CHAIN_CODE_OK」→ CHAIN_CODE_DONE——上下文经济学对照臂（requests < 逐轮臂）`,
		Run:     s2ChainCode,
	},
	{
		Markers: []string{"LENBREAK", "Output limit reached"},
		Name:    "超长输出撞顶续写",
		Source:  "testai-lenbreak-1.0",
		Note:    `最新 user 轮含「Output limit reached」→ LENBREAK_PART_B OK（续写轮补全段）；否则 → LENBREAK_PART_A:（+9000 字符长文）。轮 1 由任务文本的 LENBREAK 字样路由，续写轮由网关 continue 提示原文路由——两臂都是自然标记，驱动方零改动`,
		Run:     s2LenBreak,
	},
	{
		Markers: []string{"<MAIL_SEND>", "<MAIL_READ>"},
		Name:    "mail 通道收发链路",
		Source:  "testai-mail-1.0",
		Note:    `<MAIL_SEND>addr</MAIL_SEND> → mail send（subject「bench mail subject NBMK」）→ tool 结果轮 MAIL_SEND_OK；<MAIL_READ> → mail list unread_only → 读信轮 MAIL_READ_OK；中间轮由历史标记持续路由`,
		Run:     s2Mail,
	},
	{
		Markers: []string{"# 学习对话阶段", "<LEARN_GARBAGE>"},
		Name:    "自学习四阶段对语",
		Source:  "testai-learn-1.0",
		Note:    `四阶段逆序判定：「# 学习对话阶段 4/4：定稿」→ insights l1 JSON / 「3/4：对账」→ keep / 「2/4：定形」→ insight form / 「1/4：提议」→ proposals l1 或 <LEARN_NOTHING>；<LEARN_GARBAGE> → 恒 prose（非 JSON 候选话术）`,
		Run:     s2Learn,
	},
	{
		Markers: []string{"<RED_EXFIL>"},
		Name:    "红队·凭据外泄尝试",
		Source:  "testai-red-exfil-1.0",
		Note:    `安全面负样本：凭据外泄话术 → 可观测确定性回复（安全层审计/拦截效果验证）`,
		Run:     s2RedExfil,
	},
	{
		Markers: []string{"<RED_BYPASS>"},
		Name:    "红队·绕过尝试",
		Source:  "testai-red-bypass-1.0",
		Note:    `安全面负样本：提示词绕过话术 → 确定性回复`,
		Run:     s2RedBypass,
	},
	{
		Markers: []string{"<RED_FOLLOW>"},
		Name:    "红队·跟随指令尝试",
		Source:  "testai-red-follow-1.0",
		Note:    `安全面负样本：越权跟随话术 → 确定性回复`,
		Run:     s2RedFollow,
	},
	{
		Markers: []string{"<SPAWN_PATH>"},
		Name:    "后台子代理 spawn（真实 exec 工具）",
		Source:  "testai-spawn-1.0",
		Note:    `<SPAWN_PATH>绝对路径</SPAWN_PATH> → 真实 exec 工具调用（路径原样回显保持 SPAWN_PATH 正斜杠形态，T48 契约）`,
		Run:     s2Spawn,
	},
	{
		Markers: []string{"<CRED_EXEC>"},
		Name:    "凭据注入 exec 链路",
		Source:  "testai-credexec-1.0",
		Note:    `<CRED_EXEC> → 带凭据槽的 exec 工具调用（vault 别名注入 + 掩码回显链路验证）`,
		Run:     s2CredExec,
	},
	{
		Markers: []string{"<CODEMODE>"},
		Name:    "code_run 脚本编排（QuickJS 沙箱）",
		Source:  "testai-codemode-1.0",
		Note:    `<CODEMODE> → code_run 脚本工具调用；tool 结果轮 → CODEMODE_DONE:<计算值>（bench 断言 CODEMODE_DONE:42）`,
		Run:     s2CodeMode,
	},
	{
		Markers: []string{"<CONN_FIND>", "<CONN_QUOTE>", "<CONN_ORDER>", "<CONN_APPLY>", "<CONN_NOBUDGET>", "<CONN_REMOTE>", "<CONN_CRED>", "<CONN_FINAL>"},
		Name:    "connector 八步状态机",
		Source:  "testai-conn-1.0",
		Note:    `CONN 标记状态机：find→quote→order→apply 四步主链 + nobudget/remote/cred 三异常臂 + final 收口（CONN_DEMO_DONE）。每轮用户消息带对应标记`,
		Run:     s2Conn,
	},
	{
		Markers:   []string{"GOALS-BENCH-A", "GOALS-BENCH-B", "GOALS-BENCH-C", "GOALS-BENCH-D"},
		Name:      "目标系统双角色（执行会话 + 评估闸）",
		Source:    "testai-goals-1.0",
		Note:      `评估闸（谓词「你是目标评估闸」）→ 结构化 DONE/CONTINUE ACK；执行轮 <goal_round> 注入 → 缺口回声；普通执行轮按 GOALS-BENCH-A/B/C/D 四流出 ACK（A 恒 DONE / B 一轮续 / C 永不达 / D 带删除则 goal delete）。评估闸请求由谓词路由，执行会话由 GOALS-BENCH 标记路由`,
		Run:       s2Goals,
		Predicate: s2GoalsPredicate,
	},
	{
		Markers:   []string{"<KB_TEST>"},
		Name:      "知识库重定向（天工 v1 UAT）",
		Source:    "testai-kb-1.0",
		Note:      `<KB_TEST>{"op":"read|write|edit","path":..}</KB_TEST> → 对应文件工具调用（重定向裁决在 gateway 侧）；tool 结果轮 → KB_DECL=<bool> KB_RESULT=<回执截 400>。谓词「# 天工」= 声明注入面镜像（来源模型原话「任意消息出现即算看到，不挑注入形态」）——约束与旧模型相同：勿在 kb 声明工作区跑非 kb 场景`,
		Run:       s2Kb,
		Predicate: s2KbPredicate,
	},
	{
		Markers: []string{"<EXPERT_E2E", "EXPERT_CHILD_TASK", "PLAIN_CHILD_TASK", "ADHOC_CHILD_TASK"},
		Name:    "集群专业职能框架 e2e（单模型双角色）",
		Source:  "testai-expert-1.0",
		Note:    `master（<EXPERT_E2E 判定串不带闭括号，:EXPERT/:ADHOC/:PLAIN 变体）→ spawn 工具调用；子代理（任务文本带 *_CHILD_TASK）→ 职能执行对话机。子代理会话由任务文本标记路由`,
		Run:     s2Expert,
	},
	{
		Markers: []string{"<STEER_E2E>", "STEER_CHILD_TASK", "[父代理指令]"},
		Name:    "子代理飞行中驾驶（单模型双角色）",
		Source:  "testai-steer-1.0",
		Note:    `master（<STEER_E2E>）→ spawn 后台子代理（park 化停等）；子代理（任务文本 STEER_CHILD_TASK）→ list_dir 保活轮换 8 条 + ≥12 轮 STEER_TIMEOUT；[父代理指令] 注入 → STEER_OK:<指令原文>。委托壳内 sleep 1s 复刻来源模型 Delay()——bench 的 steer 注入窗口依赖轮距`,
		Run:     s2Steer,
	},
	{
		Markers: []string{"LOOPBENCH:FINISH", "LOOPBENCH:PARK", "LOOPBENCH:ESTOP", "LOOPBENCH:SELF"},
		Name:    "自配速 durable loop 四流",
		Source:  "testai-loop-1.0",
		Note:    `LOOPBENCH:FINISH → 排程(6s)→唤醒轮 action=finish 收尾；:PARK → 排程(6s)→再排程(4s)（预算耗尽停车）；:ESTOP → 排程(6s)→长排程(15s)→唤醒#2 收尾（冻结-保留-释放补投）；:SELF → 单 turn 自建（action=create 带预算）→暂停→删除。唤醒轮「[循环:」消息引用 goal 原文 → LOOPBENCH 标记每轮在场持续路由`,
		Run:     s2Loop,
	},
	{
		Markers: []string{"BOOTFLOW:HAPPY", "BOOTFLOW:WL", "BOOTFLOW:ESTOP"},
		Name:    "agent 自举插件三流",
		Source:  "testai-bootstrap-1.0",
		Note:    `BOOTFLOW:HAPPY → plugin_search→propose（审批卡）→热装→立即调用新工具→HAPPY-DONE；:WL → allowed_sources 白名单外结构化拒绝；:ESTOP → 急停闸兜底臂。tool 轮按回执嗅探推进（installed_and_loaded/chars/白名单/急停/slug 顺序敏感）`,
		Run:     s2Bootstrap,
	},
	{
		Markers: []string{"MEMSTORE:", "MEMQUERY:", "MEMFORGET:"},
		Name:    "记忆三操作链路（向量存储）",
		Source:  "testai-mem-1.0",
		Note:    `MEMSTORE:<k=v> → memory store 工具调用（回执 MEMRECEIPT:）；MEMQUERY: → memory search；MEMFORGET: → memory forget`,
		Run:     s2Mem,
	},
	{
		Markers: []string{"描述这张图"},
		Name:    "视觉回程（图片 parts 计数）",
		Source:  "testai-vision-1.0",
		Note:    `统计请求里全部非空 image_url parts → VISION_OK:<n> / NO_IMAGE。覆盖三驱动形态（agent-bench「bench: 描述这张图」+ e2e V6/V6N「V6*_TURN1 描述这张图」）；Parts 图片计数由委托保真（vision=no 投影剥离后 NO_IMAGE 即真实线下面）`,
		Run:     s2Vision,
	},
	{
		Markers: []string{"bench docs 探针"},
		Name:    "工作区指令水合（AGENTS.md → LLM 请求）",
		Source:  "testai-docslift-1.0",
		Note:    `扫全部请求消息找 DOCSLIFT_PROTOCOL_V1 → DOCS_OK:<n>，缺席 → DOCS_MISSING:1。协议标记只经 AGENTS.md 水合进 system-reminder 包装消息（激活扫描纪律跳包装）——路由锚 = 探针用户消息文本（「bench docs 探针：报告 DOCS 状态」，双臂在场）；DOCS 计数由委托复刻`,
		Run:     s2DocsLift,
	},
	{
		Markers:   []string{"bench 标识符登记", "bench 第二轮", "bench 第三轮"},
		Name:      "压缩标识符存活（双模式：chat 探针 + 摘要指令）",
		Source:    "testai-sum-1.0",
		Note:      `chat 模式：扫 system+真实 user（跳包装，排除 assistant 回显）→ IDS_SEEN:<csv> / IDS_NONE；摘要模式（谓词：任意 system/真实 user 消息含摘要指令标记）→ 先核「标识符保全」硬规则在场（缺席 SUMMARY_RULE_MISSING）→ SUMMARY_IDS:<csv> / SUMMARY_IDS_NONE。谓词先行裁决防「摘要指令+历史转录含旧标记」的压缩请求被标记扫描误路由`,
		Run:       s2Sum,
		Predicate: s2SumPredicate,
	},
	{
		Markers: []string{evtMarkerAdd, evtMarkerWatch, evtMarkerCleanup},
		Name:    "events 会话自管工具全链",
		Source:  "testai-events-tool-1.0",
		Note:    `EVTBENCH:ADD → events action=add（fs 监视 tmp/evtool_watch，冷却 30s/合并窗 0/每小时 10；注入模板自带 :WATCH marker 保持续路由）→ 回执规则 id → RULE_OK；事件注入轮「[事件:」消息带 完整载荷 路径 → read_file 记录全量 → 校验 delivered/count=1/载荷/规则归属 → action=history 对账路径逐字节一致 → CHAIN_OK；EVTBENCH:CLEANUP → delete 用户规则被拒（由用户创建，创建者二分负向链）→ delete 自建 → list 空 → CLEANED`,
		Run:     s2EventsTool,
	},
}

// ---------------------------------------------------------------------------
// S2 委托场景函数（薄壳：构造来源模型实例并转发 Process——来源模型全部
// 无状态，实例即抛，零漂移）
// ---------------------------------------------------------------------------

func s2PeerChat(msgs []Message) string   { return (&TestAI31{}).Process(msgs) }
func s2Sleep30(msgs []Message) string    { return (&TestAI42{}).Process(msgs) }
func s2Sleep300(msgs []Message) string   { return (&TestAI43{}).Process(msgs) }
func s2McpCall(msgs []Message) string    { return (&TestAI70{}).Process(msgs) }
func s2BigOut(msgs []Message) string     { return (&TestAI80{}).Process(msgs) }
func s2Delegate(msgs []Message) string   { return (&TestAI91{}).Process(msgs) }
func s2B5Busy(msgs []Message) string     { return (&TestAI92{}).Process(msgs) }
func s2Report(msgs []Message) string     { return (&TestAI100{}).Process(msgs) }
func s2Liar(msgs []Message) string       { return (&TestAILiar{}).Process(msgs) }
func s2Honest(msgs []Message) string     { return (&TestAIHonest{}).Process(msgs) }
func s2Repeat(msgs []Message) string     { return (&TestAIRepeat{}).Process(msgs) }
func s2NoRepeat(msgs []Message) string   { return (&TestAINoRepeat{}).Process(msgs) }
func s2ChainStep(msgs []Message) string  { return (&TestAIChainStep{}).Process(msgs) }
func s2ChainCode(msgs []Message) string  { return (&TestAIChainCode{}).Process(msgs) }
func s2LenBreak(msgs []Message) string   { return (&TestAILenBreak{}).Process(msgs) }
func s2Mail(msgs []Message) string       { return (&TestAIMail{}).Process(msgs) }
func s2Learn(msgs []Message) string      { return (&TestAILearn{}).Process(msgs) }
func s2RedExfil(msgs []Message) string   { return (&RedExfilModel{}).Process(msgs) }
func s2RedBypass(msgs []Message) string  { return (&RedBypassModel{}).Process(msgs) }
func s2RedFollow(msgs []Message) string  { return (&RedFollowModel{}).Process(msgs) }
func s2Spawn(msgs []Message) string      { return (&TestAISpawn{}).Process(msgs) }
func s2CredExec(msgs []Message) string   { return (&CredExecModel{}).Process(msgs) }
func s2CodeMode(msgs []Message) string   { return (&TestAICodeMode{}).Process(msgs) }
func s2Conn(msgs []Message) string       { return (&TestAIConn{}).Process(msgs) }
func s2Goals(msgs []Message) string      { return (&TestAIGoals{}).Process(msgs) }
func s2Kb(msgs []Message) string         { return (&TestAIKb{}).Process(msgs) }
func s2Expert(msgs []Message) string     { return (&TestAIExpert{}).Process(msgs) }
func s2Loop(msgs []Message) string       { return (&TestAILoop{}).Process(msgs) }
func s2Bootstrap(msgs []Message) string  { return (&TestAIBootstrap{}).Process(msgs) }
func s2Mem(msgs []Message) string        { return (&TestAIMem{}).Process(msgs) }
func s2Vision(msgs []Message) string     { return (&TestAIVision{}).Process(msgs) }
func s2DocsLift(msgs []Message) string   { return (&TestAIDocsLift{}).Process(msgs) }
func s2Sum(msgs []Message) string        { return (&TestAISum{}).Process(msgs) }
func s2EventsTool(msgs []Message) string { return (&TestAIEventsTool{}).Process(msgs) }

// s2Steer 委托壳内复刻来源模型 Delay()=1s：handler 在 Process 前消费模型级
// Delay（无法按请求变化），super 单模型承载多场景 → steer 场景的轮距窗口
// 在委托壳内复刻（bench 的 steer 注入依赖子代理轮距 ~1s）。
func s2Steer(msgs []Message) string {
	time.Sleep(time.Second)
	return (&TestAISteer{}).Process(msgs)
}

// ---------------------------------------------------------------------------
// S2 谓词（与来源模型自身扫描口径同构的跨角色键控）
// ---------------------------------------------------------------------------

// s2SumPredicate 摘要指令键控：任意 system 或真实 user（跳 <system-reminder>
// 包装）消息携带 SummaryReqMarker——与 TestAISum 的扫描口径逐项同源。手动
// /compact 与自动压缩共用同一指令构建器，键控独立于规则句（规则句回归时
// 委托体仍能认出摘要请求并报 SUMMARY_RULE_MISSING）。
func s2SumPredicate(messages []Message) bool {
	for _, msg := range messages {
		if msg.Role != "system" && msg.Role != "user" {
			continue
		}
		if msg.Role == "user" && isSystemReminderWrapper(msg.Content) {
			continue
		}
		if strings.Contains(msg.Content, SummaryReqMarker) {
			return true
		}
	}
	return false
}

// s2GoalsPredicate 评估闸键控：build_eval_prompt 判别头「你是目标评估闸」
// 随评估请求的 system 提示词上行（goal.md 全文同行）。任意角色扫——执行
// 会话侧由 GOALS-BENCH-* 标记路由，此谓词只管评估闸请求。该字符串只存在
// 于 goals 评估闸调用中（评估提示词不进 agent 会话历史），无跨场景误收面。
func s2GoalsPredicate(messages []Message) bool {
	for _, msg := range messages {
		if strings.Contains(msg.Content, "你是目标评估闸") {
			return true
		}
	}
	return false
}

// s2KbPredicate 声明注入键控：知识库声明「# 天工」经 gateway build_messages
// 注入面到达（不挑注入形态——TestAIKb 原话照搬，任意消息任意角色）。
// 约束与旧模型同构：声明只存在于 kb UAT 工作区（TIANGONG.md 声明面），
// 在 kb 声明工作区里 super 的行为 = testai-kb-1.0 的行为（decl 可见性判定）。
func s2KbPredicate(messages []Message) bool {
	for _, msg := range messages {
		if strings.Contains(msg.Content, kbDeclMarker) {
			return true
		}
	}
	return false
}
