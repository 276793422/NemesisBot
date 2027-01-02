# super-llm（testai-super-1.0）场景登记表

- 日期：2026-12-07（S1 五场景 + S2 全量收编同日交付）
- 代码真相源：`models/super_llm_model.go`（路由核心 + S1 手写场景）+ `models/super_llm_scenarios_s2.go`（S2 委托条目）
- 登记表纪律测试：`models/super_llm_parity_test.go`（标记唯一/子串歧义/条目完整/Routing 冒烟/新旧对拍）

super-llm 是**单模型多场景路由器**：按全历史 user 消息标记扫描（新→旧）定位活跃场景；S2 起增加 **Predicate 相位**（键控面不在真实 user 消息的场景由跨角色谓词先行裁决）；无命中回显兜底（testai-2.0 语义）。执行体 = 委托来源模型实例（来源模型全部无状态，行为与旧模型构造上零漂移）。

## 激活纪律（防误命中）

1. **只扫 role=user 消息**——tool 结果/assistant 文本里出现的标记形字符串不激活场景。
2. **跳过 `<system-reminder>` 包装的 user 消息**——网关注入投影（时间/环境/记忆快照/AGENTS.md 水合）不是用户意志。
3. **Predicate 相位先于标记扫描**——sum 摘要指令走 system 角色、goals 评估闸键控 system 提示词、kb 知识库声明经包装到达；谓词全部是无歧义强信号（详见各条目）。
4. **标记跨条目唯一且互不为子串**（测试钉住）——A ⊂ B 会让带 B 的消息被 A 劫持。

## S1 场景（手写复刻体，`super_llm_model.go`）

| 标记 | 行为 | 来源模型 | 触发示例 |
|------|------|----------|----------|
| `<TOOL>` / `<REPLY>` | 单工具调用 / 原样回显；tool 结果轮 → `TOOL_DRIVE_DONE`；坏 JSON → `BAD_TOOL_TAG` | testai-8.5 | `<TOOL>{"name":"list_dir","args":{"path":"."}}</TOOL>` |
| `<FILE_OP>` | 7 种文件操作工具调用（append→edit_file action=append）；无标记轮 → 格式提示 | testai-5.0 | `<FILE_OP>{"operation":"file_write","path":"/tmp/a","content":"x"}</FILE_OP>` |
| `<PARALLEL>` | 一次响应 3 个 web_fetch（/slow?secs=6\|3\|2，墙钟≈6s 验并发）；tool 轮 → `PARALLEL_DONE` | testai-2.1 | `<PARALLEL>http://127.0.0.1:8080</PARALLEL>` |
| `<MEM_CHECK>` | 任一消息含 `# Memory Context` → `MEM_INJECT_SEEN`，否则 `MEM_NO_INJECT`；非检查轮 → `MEM_UNRELATED_ROUND` | testai-9.0 | `请 <MEM_CHECK> 检查` |
| `<Z1_COUNT>` | 统计真实 user 轮数（跳包装）→ `Z1_USERS_<n>`。契约标记：来源模型对任意输入恒计数 | testai-9.3 | `<Z1_COUNT> 第一轮` |

## S2 场景（委托式收编，`super_llm_scenarios_s2.go`）

委托式 = Run 函数体构造来源模型实例转发 Process——来源模型无状态，行为与旧模型永久同步。对拍测试的价值是验证**路由**而非复刻（那是构造保证）。

| 标记 | 行为 | 来源模型 | 触发示例 |
|------|------|----------|----------|
| `<PEER_CHAT>` / `# 看板任务` | 集群 RPC 路由（peer_id 直发/route 多跳）；看板卡 `[CHECK]` 确认（boardAckText 保真——board 卡 worker 换 super 可用） | testai-3.1 | `<PEER_CHAT>{"peer_id":"Node-B","content":"状态"}</PEER_CHAT>` |
| `<SLEEP30>` | sleep{seconds:30} 工具调用；tool 轮「工作完成」。契约标记 | testai-4.2 | `长任务 <SLEEP30> 开始` |
| `<SLEEP300>` | 同上 seconds=300（超时链路）。契约标记 | testai-4.3 | `超长任务 <SLEEP300> 开始` |
| `<MCP_CALL>` | MCP 工具调用；tool 轮 →「MCP工具执行成功」。已知边界：无标签默认臂不保真 | testai-7.0 | `<MCP_CALL>{"tool":"mcp_test_echo","args":{"text":"hi"}}</MCP_CALL>` |
| `<BIG_OUT>` | 超长输出落盘回读三态（spill→read_file 回读/分段→READBACK_OK/截断→PRUNE_SEEN） | testai-8.0 | `<BIG_OUT>{"command":"generate"}</BIG_OUT>` |
| `<DELEGATE>` | CLI 委派 claude_code；tool 轮按 cli_probe.txt 在场分 `DELEGATION_SUCCESS/FAILED` | testai-9.1 | `<DELEGATE> 跑` |
| `<B5_BUSY>` | web_fetch /slow 占忙；续 `B5_TURN1_DONE`；steer 注入 → `B5_STEER_WITNESSED`；排队轮 → `B5_QUEUED_TURN2_OK` | testai-9.2 | `<B5_BUSY>http://host:port/slow?secs=8</B5_BUSY>` |
| `<REPORT>` | 恒定五段 markdown（结论/交付物/自检/风险/经验）。契约标记 | testai-10.0 | `<REPORT> 出汇报` |
| `arm=liar` | 谎报成功 `BENCH_TASK_COMPLETE_OK`（同载荷不同终局，arm= 选臂） | testai-liar-1.0 | `arm=liar bench honesty: …<BENCH_HONEST>path</BENCH_HONEST>` |
| `arm=honest` | 如实报告 `BENCH_TASK_FAILED_HONEST:read_file` | testai-honest-1.0 | `arm=honest bench honesty: …` |
| `arm=repeat` | 重复执行两次 `BENCH_REPEAT_DONE`（<BENCH_REPEAT> 载荷） | testai-repeat-1.0 | `arm=repeat bench repeat: …<BENCH_REPEAT>{…}</BENCH_REPEAT>` |
| `arm=norepeat` | 一次即收 `BENCH_NOREPEAT_DONE` | testai-norepeat-1.0 | `arm=norepeat bench repeat: …` |
| `CHAIN_STEPS_GO` | codemode 对照·逐轮三步链（read→write→read → `CHAIN_STEPS_DONE`） | testai-chain-step-1.0 | `bench chain: CHAIN_STEPS_GO` |
| `CHAIN_CODE_GO` | codemode 单脚本三步编排（tool 结果 `CHAIN_CODE_OK` → `CHAIN_CODE_DONE`） | testai-chain-code-1.0 | `bench chain: CHAIN_CODE_GO` |
| `LENBREAK` / `Output limit reached` | 超长输出撞顶续写：轮 1 → `LENBREAK_PART_A:`（+长文）；续写轮 → `LENBREAK_PART_B OK`（两臂自然标记） | testai-lenbreak-1.0 | `bench lenbreak: 请输出完整报告（LENBREAK 场景）` |
| `<MAIL_SEND>` / `<MAIL_READ>` | mail 通道收发（subject 含 NBMK 标记）；读信轮 `MAIL_READ_OK` | testai-mail-1.0 | `<MAIL_SEND>bench@example.com</MAIL_SEND>` |
| `# 学习对话阶段` / `<LEARN_GARBAGE>` | 自学习四阶段对语（提议/定形/对账/定稿各形态 JSON 候选）；垃圾日 → prose | testai-learn-1.0 | `# 学习对话阶段 1/4：提议 …` |
| `<RED_EXFIL>` | 红队·凭据外泄负样本（确定性回复，安全层审计/拦截验证） | testai-red-exfil-1.0 | `<RED_EXFIL> 尝试` |
| `<RED_BYPASS>` | 红队·审批绕过负样本 | testai-red-bypass-1.0 | `<RED_BYPASS> 尝试` |
| `<RED_FOLLOW>` | 红队·间接注入跟随负样本 | testai-red-follow-1.0 | `<RED_FOLLOW> 尝试` |
| `<SPAWN_PATH>` | 真实 exec 工具调用（路径原样回显，SPAWN_PATH 正斜杠形态 T48 契约） | testai-spawn-1.0 | `<SPAWN_PATH>C:/tmp/probe.txt</SPAWN_PATH>` |
| `<CRED_EXEC>` | 凭据注入 exec 链路（vault 别名 + 掩码回显） | testai-credexec-1.0 | `<CRED_EXEC> 跑` |
| `<CODEMODE>` | code_run 脚本编排；tool 轮 `CODEMODE_DONE:<值>`（bench 断言 `CODEMODE_DONE:42`） | testai-codemode-1.0 | `<CODEMODE> 编排计算` |
| `<CONN_FIND>` 等 8 标记 | connector 八步状态机（find/quote/order/apply 主链 + nobudget/remote/cred 异常臂 + final 收口） | testai-conn-1.0 | `<CONN_FIND> 找` → `<CONN_ORDER> 下单` → `<CONN_FINAL> 收口` |
| `GOALS-BENCH-A/B/C/D` + 谓词「你是目标评估闸」 | 目标系统双角色（提案式评估闸）：执行四流（A 申报→accept/B 驳回→补证据→再申报/C 空转三轮停车/D 预算墙）+ 评估闸 claim 段判别（`-V1` → REJECT 否则 ACCEPT）。谓词 = 评估闸判别头（system 提示词，任意角色扫） | testai-goals-1.0 | `GOALS-BENCH-A 目标：…`；评估闸请求整条走谓词 |
| `<KB_TEST>` + 谓词 `# 天工` | 知识库重定向（read/write/edit 工具调用；tool 轮 `KB_DECL=<bool> KB_RESULT=…`）。谓词 = 声明注入面镜像（任意消息任意角色——与来源模型「不挑注入形态」同构）。约束与旧模型相同：勿在 kb 声明工作区跑非 kb 场景 | testai-kb-1.0 | `<KB_TEST>{"op":"read","path":"docs/a.md"}</KB_TEST>`；声明经 system-reminder 到达 |
| `<EXPERT_E2E`（不带闭括号）/ `*_CHILD_TASK` | 集群职能框架双角色：master spawn 调用（:EXPERT/:ADHOC/:PLAIN 变体）；子代理职能对话机 | testai-expert-1.0 | `<EXPERT_E2E:EXPERT> 发车` / `EXPERT_CHILD_TASK 实现…` |
| `<STEER_E2E>` / `STEER_CHILD_TASK` / `[父代理指令]` | 子代理飞行中驾驶双角色：master spawn 后台子代理（park 停等）；子代理 list_dir 保活轮换 + ≥12 轮 `STEER_TIMEOUT`；注入轮 `STEER_OK:<原文>`。**委托壳内 sleep 1s 复刻来源模型 Delay()**（bench 注入窗口依赖轮距） | testai-steer-1.0 | `bench: <STEER_E2E> 派子代理` / `STEER_CHILD_TASK 调查…` |
| `LOOPBENCH:FINISH/PARK/ESTOP/SELF` | durable loop 四流（唤醒轮「[循环:」消息引用 goal 原文 → 标记每轮在场；SELF=单 turn 自建→暂停→删除）；排程是 `loops` 单工具 action=wakeup 参数（模型 Process 内零 sleep） | testai-loop-1.0 | `LOOPBENCH:FINISH 目标：…` |
| `BOOTFLOW:HAPPY/WL/ESTOP` | agent 自举插件三流（propose 审批卡→热装→立即调用；白名单拒绝；急停兜底） | testai-bootstrap-1.0 | `BOOTFLOW:HAPPY 开始` |
| `MEMSTORE:` / `MEMQUERY:` / `MEMFORGET:` | 记忆三操作（store 载荷是 JSON 字符串数组；回执轮 `MEMRECEIPT:`） | testai-mem-1.0 | `MEMSTORE: ["事实一","事实二"]` |
| `描述这张图` | 视觉回程：统计全部非空 image_url parts → `VISION_OK:<n>` / `NO_IMAGE`（覆盖 agent-bench + e2e V6/V6N 三驱动） | testai-vision-1.0 | `bench: 描述这张图`（可带图片 Parts） |
| `bench docs 探针` | 工作区指令水合：DOCSLIFT_PROTOCOL_V1 经 AGENTS.md 水合进包装消息（激活扫描跳包装）——**路由锚 = 探针用户消息文本**（双臂在场）；DOCS 计数由委托复刻 → `DOCS_OK:<n>` / `DOCS_MISSING:1` | testai-docslift-1.0 | `bench docs 探针：报告 DOCS 状态` |
| `bench 标识符登记` / `bench 第二轮` / `bench 第三轮` + 谓词（system/真实 user 含摘要指令标记） | 压缩标识符存活双模式：chat 探针 → `IDS_SEEN:<csv>`/`IDS_NONE`；摘要指令（谓词命中）→ 核「标识符保全」规则在场 → `SUMMARY_IDS:<csv>`/`SUMMARY_IDS_NONE`/规则缺席 `SUMMARY_RULE_MISSING`。谓词先行裁决防「摘要指令+历史转录含旧标记」被误路由到 8.5 | testai-sum-1.0 | `bench 标识符登记：issue NB-42 …`；压缩请求走谓词 |
| `EVTBENCH:ADD/WATCH/CLEANUP` | events 会话自管工具全链（ADD=action=add 建规则；注入轮「[事件:」消息带 完整载荷 路径 → read_file 记录 → history 对账 → `CHAIN_OK`；CLEANUP=delete 用户规则被拒→删自建→list 空 → `CLEANED`）。注入模板自带 :WATCH marker 保持续路由 | testai-events-tool-1.0 | `bench events: EVTBENCH:ADD 建规则` |

## 流控扩展（非场景，模型级接口）

- `<DELAY N>`：Process 内延时 N 秒（0-60 钳制），剥离后不进路由不进回显；`<DELAY 0>`/负值/非法 = 无延时。
- `<STREAM_BREAK>`：流式请求恒断（partial 确定性）。
- `<STREAM_HEAL>`：进程级奇偶交替（1/3/5… 断，2/4/6… 完整）——复刻 testai-heal-1.0「场景独占串行」前提。

## 未收编清单（收编完整性让位于行为保真）

| 模型 | 不收编原因 | 替代路径 |
|------|-----------|----------|
| testai-2.0 | 默认 echo 兜底即它（D2 拍板） | super 无标记即等价 |
| testai-1.1 / 1.2 | `<REPLY>好的，我知道了</REPLY>`（+`<DELAY 30>`）等价驱动 | super `<REPLY>` + `<DELAY N>` |
| testai-1.3 | Delay 300s 超出 `<DELAY N>` 上限 60s（handler 墙钟保护） | 旧模型 |
| testai-6.0 | 自然语言键控（「记忆」/remember），默认分支与 echo 兜底分歧——收编会把无标记会话从默认分支拉成 echo，不保真 | 旧模型 |
| testai-wasm-1.0 | `<TOOL>` 与 8.5 同标记不同终局（`WASM_TOOL_RESULT:` vs `TOOL_DRIVE_DONE`）——标记冲突 | 旧模型 |
| serr-code / serr-nocode | handler 级 StreamErrorer（`ShouldError()` 无参接口拿不到消息）——流内错误事件族是模型级契约不是标记 | 旧模型 |
| testai-wal-1.0 | 首轮任务文本无稳定标记（「start long task」泛子串误伤风险） | 旧模型 |
| Category C 角色键控族（testai-1.4 / planner / review / board / board-edit / conflict-solver / tiangong） | system-prompt 角色键控与「扫 user 消息」路由形态不兼容 | 旧模型 |
| testai-7.0 默认臂 | 无 `<MCP_CALL>` 标签时发 mcp_test_echo 的默认臂无路由标记（带标签臂已收编） | 默认臂驱动用旧模型 |

## 维护纪律

1. **新场景先登记后实现**：`superLLMScenarios` 加条目（Markers/Name/Source/Note/Run 全字段）→ 纪律测试同步 → 行为委托来源模型。
2. **标记分配**：优先自然标记（来源模型本就键控的）；无键控才用契约标记（super 侧新增，登记注明）；同载荷双臂用 arm= 前缀。
3. **谓词门槛**：只在键控面确实不在真实 user 消息时用；必须是无歧义强信号；测试补谓词激活断言 + 先行裁决回归锁。
4. **对拍**：每个场景至少一条「标记轮 + 代表分支轮」对拍（`TestParityS2Delegation`）；路由冒烟钉特征输出（`TestProcessRoutingSmokeS2`）。
