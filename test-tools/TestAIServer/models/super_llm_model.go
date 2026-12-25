package models

// super-llm（testai-super-1.0）—— 无状态全历史标记路由器（S1 2026-12-07，
// S2 全量收编 2026-12-07：登记表扩至全部可路由场景，执行体改为委托来源
// 模型实例——见 super_llm_scenarios_s2.go 与 docs/super_llm_registry.md）。
//
// 设计定案（2026-11-09_testaiserver-super-llm合并计划，已归档 REPORT）：
//   - D1 路由依据 = 全历史标记扫描：扫 user 消息（新→旧），首个命中标记的
//     场景即活跃场景——handler 不传 session 标识，「一个会话一个场景」是
//     现有测试隐含契约，全历史扫描即无状态定位活跃场景。S2 增补 Predicate
//     相位：键控面不在真实 user 消息的场景（system 角色/包装消息）由谓词
//     先行裁决。
//   - D2 默认 echo 兜底（testai-2.0 语义：最后一条消息内容原样返回）。
//   - D3 tool 轮终局按先前 user 消息标记路由（工作完成/PARALLEL_DONE/
//     TOOL_DRIVE_DONE 各归各）——tool 结果本身不携带激活标记，活跃场景由
//     历史中的 user 标记决定。
//   - D4 工具调用协议 ProcessedResponse{Content,ToolCalls} 原样复用（handler 零改动）。
//   - D5 中心标记登记表 superLLMScenarios：新场景先登记后实现——历史词表
//     互不相交靠运气，合并后靠纪律（登记表唯一性有测试钉住）。
//
// 激活扫描纪律（防误命中，登记表契约的一部分）：
//   - 只扫 role=="user" 消息——场景标记是用户意图标记；tool 结果/assistant
//     文本里出现的标记形字符串（如 8.5 提示语自带 <TOOL> 字样）不激活场景。
//   - 跳过 <system-reminder> 包装的 user 消息——网关注入的时间/环境/记忆
//     快照是投影不是用户意志（与 testai-9.3「真实 user 轮」纪律同源）。
//
// 行为保真红线：S1 五场景函数逐字节复刻来源模型 Process 体（对拍门禁 =
// 新旧模型同输入跑批、call ID 时间戳归一后输出逐字节一致）；S2 起场景执行
// 体改为委托来源模型实例（来源模型全部无状态，委托 = 构造上零漂移）；存量
// 旧模型全部保留注册、一行不改——super-llm 是增量超集。

import (
	"encoding/json"
	"fmt"
	"regexp"
	"strconv"
	"strings"
	"sync/atomic"
	"time"
)

// ---------------------------------------------------------------------------
// D5 中心标记登记表（新场景先登记后实现；唯一性有测试钉住）
// ---------------------------------------------------------------------------

// SuperLLMScenario 登记表条目：激活标记 → 行为 → 来源模型。
type SuperLLMScenario struct {
	// Markers 激活标记（任一命中即激活本场景）。与 Predicate 至少有其一。
	Markers []string
	// Name 行为名（登记表文档单点与代码 map 的对齐锚）。
	Name string
	// Source 来源模型（行为逐字节复刻的对象）。
	Source string
	// Note 语义摘要（供 /v1/help 与登记表文档生成）。
	Note string
	// Run 场景执行体（S2 起全量收编为委托式：函数体 = 调来源模型实例的
	// Process——来源模型全部无状态（行为纯消息推导），委托 = 构造上零漂移，
	// 对拍恒绿且行为与旧模型永久同步。S1 五场景保留手写复刻体不动）。
	Run func([]Message) string
	// Predicate 可选的跨角色激活谓词：标记扫描全程未命中时按表序求值，
	// 命中即激活本场景。用于键控面不在「真实 user 消息文本」的场景——
	// sum 摘要指令走 system 角色、goals 评估闸键控 system 提示词、kb 知识库
	// 声明经 system-reminder 包装到达（包装消息按激活纪律跳过标记扫描）。
	// 谓词必须是无歧义强信号（详见各条目注记），否则会把别的场景误收。
	Predicate func([]Message) bool
}

// superLLMScenarios 有序登记表：扫描按表序、命中取最新消息所在场景。
// 倒序扫（新→旧）保证「最新触发的场景优先」——多场景混入时会话契约已被
// 破坏，此时行为取最新标记是唯一无状态可定义的语义。
var superLLMScenarios = []SuperLLMScenario{
	{
		Markers: []string{"<TOOL>", "<REPLY>"},
		Name:    "通用单工具调用/回显",
		Source:  "testai-8.5",
		Note:    `<TOOL>{"name":"...","args":{...}}</TOOL> → 单工具调用；<REPLY>text</REPLY> → 原样回显 text（多行支持）；tool 结果轮 → TOOL_DRIVE_DONE；坏 JSON → BAD_TOOL_TAG`,
		Run:     scenarioToolReply,
	},
	{
		Markers: []string{"<FILE_OP>"},
		Name:    "文件操作工具调用",
		Source:  "testai-5.0",
		Note:    `<FILE_OP>{"operation":..,"path":..}</FILE_OP> → 7 种文件操作工具调用（read/write/delete/append→edit_file(append)/dir_create/dir_delete/list）；tool 结果轮与无标记轮 → 格式提示`,
		Run:     scenarioFileOp,
	},
	{
		Markers: []string{"<PARALLEL>"},
		Name:    "3 路 web_fetch 并行批",
		Source:  "testai-2.1",
		Note:    `<PARALLEL>http://host:port</PARALLEL> → 一次响应 3 个 web_fetch（/slow?secs=6|3|2，墙钟≈6s 验并发）；tool 结果轮 → PARALLEL_DONE`,
		Run:     scenarioParallel,
	},
	{
		Markers: []string{"<MEM_CHECK>"},
		Name:    "记忆注入检测",
		Source:  "testai-9.0",
		Note:    `任一消息含 "# Memory Context" → MEM_INJECT_SEEN，否则 MEM_NO_INJECT；非检查轮 → MEM_UNRELATED_ROUND`,
		Run:     scenarioMemCheck,
	},
	{
		Markers: []string{"<Z1_COUNT>"},
		Name:    "user 轮计数（会话分叉投影验证）",
		Source:  "testai-9.3",
		Note:    `统计真实 user 轮数（跳过 <system-reminder> 包装）→ Z1_USERS_<n>。来源模型无显式标记（对任意输入恒计数），<Z1_COUNT> 是 super-llm 侧新增的场景激活标记——带一次即整会话激活`,
		Run:     scenarioZ1Count,
	},
}

// superLLMDelayCap <DELAY N> 的 N 上限（秒）。对齐 /slow?secs=N 端点的
// 0-60 钳制——防止误写 N=3600 把 handler 单请求墙钟拖穿。
const superLLMDelayCap = 60

// ---------------------------------------------------------------------------
// 模型本体
// ---------------------------------------------------------------------------

// SuperLLM 单模型多场景路由器。healCalls 是 <STREAM_HEAL> 的进程级奇偶
// 计数器（复刻 testai-heal-1.0 形态：场景独占串行前提下每对请求恰好一断
// 一成；不设每会话状态——现状继承，非回归）。
type SuperLLM struct {
	healCalls atomic.Int64
}

func NewSuperLLM() *SuperLLM { return &SuperLLM{} }

func (m *SuperLLM) Name() string { return "testai-super-1.0" }

// Delay 恒 0：模型级 Delay 无法按请求变化（handler 在 Process 前消费），
// 延时走 Process 内 <DELAY N> 标记（语义等价且场景可组合）。
func (m *SuperLLM) Delay() time.Duration { return 0 }

// superLLMDelayRe / superLLMDelayStripRe <DELAY N> 抽取与剥离。
// 抽取只认带数字的单标记 <DELAY N>（N 允许负号与空白，负值按无延时处理）；
// 剥离同时收配对收尾形态 </DELAY N> / </DELAY>（用户自然写法，剥离后
// 不残留在回显/路由输入里）。
var (
	superLLMDelayRe      = regexp.MustCompile(`<DELAY\s*(-?\d+)\s*>`)
	superLLMDelayStripRe = regexp.MustCompile(`</?DELAY\s*(?:-?\d+\s*)?>`)
)

// stripDelayMarkers 工作副本剥离全部 <DELAY N>（echo 干净性：延时是修饰
// 标记，剥离后不进路由也不进回显输出）。
func stripDelayMarkers(messages []Message) []Message {
	out := make([]Message, len(messages))
	for i, msg := range messages {
		if superLLMDelayStripRe.MatchString(msg.Content) {
			cp := msg
			cp.Content = superLLMDelayStripRe.ReplaceAllString(msg.Content, "")
			out[i] = cp
		} else {
			out[i] = msg
		}
	}
	return out
}

// applyDelayMarker 倒序找最新一条 user 消息里的 <DELAY N>，命中即 sleep
// N 秒（钳 0..superLLMDelayCap）。解析失败/负值/0 = 无延时（未知值诚实
// 忽略，不做静默纠偏以外的猜测）。
func applyDelayMarker(messages []Message) {
	for i := len(messages) - 1; i >= 0; i-- {
		msg := messages[i]
		if msg.Role != "user" || isSystemReminderWrapper(msg.Content) { // BUG-20261225-005 全帧谓词
			continue
		}
		if matches := superLLMDelayRe.FindStringSubmatch(msg.Content); len(matches) >= 2 {
			n, err := strconv.Atoi(matches[1])
			if err != nil || n <= 0 {
				return
			}
			if n > superLLMDelayCap {
				n = superLLMDelayCap
			}
			time.Sleep(time.Duration(n) * time.Second)
			return
		}
	}
}

// isSystemReminderWrapper 网关注入投影帧判定（时间/环境/记忆快照以
// user-role <system-reminder> 包装随请求上行）——激活扫描跳过。
// BUG-20261220-018：全帧匹配（前缀+后缀字节锚），不用包含性——含标签
// 子串的业务/tool 尾消息（读入含标签文件）会被包含性误剥/误跳；gateway
// 三个构造点全为纯全包独立消息，全帧匹配零漏剥。
func isSystemReminderWrapper(content string) bool {
	return strings.HasPrefix(content, "<system-reminder>") &&
		strings.HasSuffix(content, "</system-reminder>")
}

// activeScenario 全历史激活扫描，两相位：
//
// ① Predicate 相位（表序求值）：键控面不在「真实 user 消息文本」的场景
//
//	（sum 摘要指令走 system 角色、goals 评估闸键控 system 提示词、kb 知识
//	库声明经 system-reminder 包装到达）。跨角色键必须是明确无歧义的强信号，
//	先于标记扫描裁决——否则全历史标记扫描会把「摘要指令 + 历史转录含
//	<TOOL> 字样」的压缩请求误路由到 8.5（历史转录嵌在请求消息文本里，
//	最新优先扫到的是旧标记）。
//
// ② 标记相位（纪律不变）：只扫 user 消息（跳 system-reminder 包装），新→旧，
//
//	首个命中登记表标记的场景即活跃场景。
//
// 返回表下标，-1 = 无命中（echo 兜底）。
func activeScenario(messages []Message) int {
	for si := range superLLMScenarios {
		if p := superLLMScenarios[si].Predicate; p != nil && p(messages) {
			return si
		}
	}
	for i := len(messages) - 1; i >= 0; i-- {
		msg := messages[i]
		if msg.Role != "user" || isSystemReminderWrapper(msg.Content) {
			continue
		}
		for si := range superLLMScenarios {
			for _, marker := range superLLMScenarios[si].Markers {
				if strings.Contains(msg.Content, marker) {
					return si
				}
			}
		}
	}
	return -1
}

// Process 路由主入口：<DELAY> 抽取 → 场景分发（登记表 Run 委托）→ 默认
// echo 兜底。
func (m *SuperLLM) Process(messages []Message) string {
	applyDelayMarker(messages)
	msgs := stripDelayMarkers(messages)

	if si := activeScenario(msgs); si >= 0 {
		if run := superLLMScenarios[si].Run; run != nil {
			return run(msgs)
		}
	}

	// 默认兜底：testai-2.0 语义——最后一条业务消息内容原样返回。
	// BUG-20261220-007：与 2.0 同用 LastBusinessMessage（F1 快照恒尾，
	// 裸尾取值会把快照帧当回复——对拍门禁 TestEchoParity 快照尾用例钉）。
	if len(msgs) > 0 {
		return LastBusinessMessage(msgs).Content
	}
	return ""
}

// ---------------------------------------------------------------------------
// 条件流中断（StreamBreakerByMessages）
// ---------------------------------------------------------------------------

// StreamBreakerByMessages 条件流中断契约（super-llm 专用扩展，2026-12-07）。
//
// 既有 StreamBreaker 的 ShouldBreak() 无参——super-llm 单模型承载多场景，
// 中断条件必须按请求标记判别（<STREAM_BREAK>/<STREAM_HEAL>），无参形态
// 拿不到消息。本接口是按消息判别的可选扩展：handler 在既有 StreamBreaker
// 检查之前先查本接口；旧模型零实现 → 存量行为零改动。
type StreamBreakerByMessages interface {
	Model
	// ShouldBreakFor 按请求消息判别是否中断（仅流式请求被消费）。
	ShouldBreakFor(messages []Message) bool
	// PartialContent 中断前发出的确定性 partial。
	PartialContent() string
}

// ShouldBreakFor 标记判别：最新 user 消息含 <STREAM_BREAK> → 恒断；
// 含 <STREAM_HEAL> → 进程级奇偶计数（1/3/5… 断，2/4/6… 完整——heal 模型
// 的「场景独占串行」前提照搬）。无命中 → 不中断（其余场景照常流式）。
func (m *SuperLLM) ShouldBreakFor(messages []Message) bool {
	kind := newestStreamMarker(messages)
	switch kind {
	case "<STREAM_BREAK>":
		return true
	case "<STREAM_HEAL>":
		return m.healCalls.Add(1)%2 == 1
	}
	return false
}

// PartialContent 复用 break 模型的确定性 partial（bench 断言错误通知携带
// 全文的 marker；避开错误分类词表污染面）。
func (m *SuperLLM) PartialContent() string { return breakPartialContent }

// newestStreamMarker 倒序扫 user 消息（跳 system-reminder 包装），返回最新
// 命中的流控标记；无命中返回空串。只认 <STREAM_BREAK>/<STREAM_HEAL> 两个
// 标记（S1 范围；流内错误事件族 serr-* 不收编——它们是模型级契约不是标记）。
func newestStreamMarker(messages []Message) string {
	streamMarkers := []string{"<STREAM_BREAK>", "<STREAM_HEAL>"}
	for i := len(messages) - 1; i >= 0; i-- {
		msg := messages[i]
		if msg.Role != "user" || isSystemReminderWrapper(msg.Content) {
			continue
		}
		for _, marker := range streamMarkers {
			if strings.Contains(msg.Content, marker) {
				return marker
			}
		}
	}
	return ""
}

// ---------------------------------------------------------------------------
// 场景函数：逐字节复刻来源模型 Process 体（对拍基准）
// ---------------------------------------------------------------------------

// scenarioToolReply testai-8.5 语义（通用工具驱动 + REPLY 回显）。
// 标记优先级复刻来源模型：<REPLY> 先于 <TOOL>（同消息双标记时 REPLY 赢）。
func scenarioToolReply(messages []Message) string {
	if len(messages) == 0 {
		return ""
	}
	last := LastBusinessMessage(messages)
	if last.Role == "tool" {
		return "TOOL_DRIVE_DONE"
	}
	if last.Role == "user" {
		// <REPLY>text</REPLY> → 原样回显 text（多行支持）。视觉/前端冒烟用：
		// 让 assistant 消息携带任意 markdown（如 ```diff 围栏）走真实管线
		// （LLM → agent loop → chat_log → WS → 前端渲染），而不是只有固定文本。
		if i := strings.Index(last.Content, "<REPLY>"); i >= 0 {
			rest := last.Content[i+len("<REPLY>"):]
			if j := strings.Index(rest, "</REPLY>"); j >= 0 {
				return rest[:j]
			}
		}
		if i := strings.Index(last.Content, "<TOOL>"); i >= 0 {
			rest := last.Content[i+len("<TOOL>"):]
			if j := strings.Index(rest, "</TOOL>"); j >= 0 {
				var req struct {
					Name string                 `json:"name"`
					Args map[string]interface{} `json:"args"`
				}
				if err := json.Unmarshal([]byte(strings.TrimSpace(rest[:j])), &req); err == nil && req.Name != "" {
					if req.Args == nil {
						req.Args = map[string]interface{}{}
					}
					return buildSingleToolCall(req.Name, req.Args)
				}
				return "BAD_TOOL_TAG"
			}
		}
	}
	return `send <TOOL>{"name":"...","args":{...}}</TOOL> to drive any tool call`
}

// scenarioFileOp testai-5.0 语义（文件操作工具调用，7 操作映射）。
func scenarioFileOp(messages []Message) string {
	if len(messages) == 0 {
		return "请提供文件操作参数"
	}

	lastMsg := LastBusinessMessage(messages).Content

	// 检查是否包含 <FILE_OP> 标记
	if !strings.Contains(lastMsg, "<FILE_OP>") || !strings.Contains(lastMsg, "</FILE_OP>") {
		return "请使用 <FILE_OP> 标签指定文件操作。格式：<FILE_OP>{\"operation\":\"file_read\",\"path\":\"/path/to/file\",\"risk_level\":\"CRITICAL\"}</FILE_OP>"
	}

	// 提取标记内的 JSON
	start := strings.Index(lastMsg, "<FILE_OP>") + len("<FILE_OP>")
	end := strings.Index(lastMsg, "</FILE_OP>")

	if end <= start {
		return "文件操作参数格式错误"
	}

	jsonStr := strings.TrimSpace(lastMsg[start:end])

	// 解析文件操作请求
	var req struct {
		Operation string `json:"operation"`
		Path      string `json:"path"`
		Content   string `json:"content,omitempty"`
		RiskLevel string `json:"risk_level,omitempty"`
	}

	if err := json.Unmarshal([]byte(jsonStr), &req); err != nil {
		return fmt.Sprintf("解析文件操作参数失败: %v", err)
	}

	// 验证操作类型
	validOps := map[string]bool{
		"file_read":   true,
		"file_write":  true,
		"file_delete": true,
		"file_append": true,
		"dir_create":  true,
		"dir_delete":  true,
		"dir_list":    true,
	}

	if !validOps[req.Operation] {
		return fmt.Sprintf("不支持的操作类型: %s。支持的操作: %v", req.Operation, []string{"file_read", "file_write", "file_delete", "file_append", "dir_create", "dir_delete", "dir_list"})
	}

	// 构造工具调用
	toolCallID := fmt.Sprintf("call-%d", time.Now().UnixNano())

	// 构造工具参数
	args := map[string]interface{}{
		"path": req.Path,
	}

	// 根据操作类型添加特定参数
	if req.Operation == "file_write" && req.Content != "" {
		args["content"] = req.Content
	}
	if req.Operation == "file_append" && req.Content != "" {
		args["content"] = req.Content
	}
	// 2026-11-06 append_file 并入 edit_file：追加操作改走 edit_file 的 action=append 形态。
	if req.Operation == "file_append" {
		args["action"] = "append"
	}

	// 如果有风险级别，添加到参数中
	if req.RiskLevel != "" {
		args["risk_level"] = req.RiskLevel
	}

	argsJSON, _ := json.Marshal(args)

	// 映射操作名称到实际工具名称
	operationMapping := map[string]string{
		"file_read":   "read_file",
		"file_write":  "write_file",
		"file_delete": "delete_file",
		"file_append": "edit_file", // 2026-11-06 append_file 并入 edit_file（action=append 由上方 args 注入）
		"dir_create":  "create_dir",
		"dir_delete":  "delete_dir",
		"dir_list":    "list_dir",
	}

	toolName, ok := operationMapping[req.Operation]
	if !ok {
		toolName = req.Operation // 如果没有映射，使用原始名称
	}

	// 返回工具调用响应
	response := ProcessedResponse{
		Content: "",
		ToolCalls: []ToolCall{
			{
				ID:   toolCallID,
				Type: "function",
				Function: &FunctionCall{
					Name:      toolName,
					Arguments: string(argsJSON),
				},
			},
		},
	}

	responseJSON, _ := json.Marshal(response)
	return string(responseJSON)
}

// scenarioParallel testai-2.1 语义（3 路 web_fetch 并行批）。
func scenarioParallel(messages []Message) string {
	if len(messages) == 0 {
		return ""
	}
	last := LastBusinessMessage(messages)

	// After the 3 tool results are appended the loop makes one more call whose
	// last message is a tool result — terminal reply.
	if last.Role == "tool" {
		return "PARALLEL_DONE"
	}

	// <PARALLEL>http://host:port</PARALLEL> → ONE response with 3 web_fetch
	// calls hitting /slow?secs=6|3|2: wall-clock ≈ 6s (not 11s) iff the agent
	// runs read-only batches concurrently.
	if i := strings.Index(last.Content, "<PARALLEL>"); i >= 0 {
		rest := last.Content[i+len("<PARALLEL>"):]
		if j := strings.Index(rest, "</PARALLEL>"); j >= 0 {
			base := strings.TrimRight(strings.TrimSpace(rest[:j]), "/")
			calls := make([]ToolCall, 0, 3)
			for k, secs := range []int{6, 3, 2} {
				argsJSON, _ := json.Marshal(map[string]interface{}{
					"url": fmt.Sprintf("%s/slow?secs=%d", base, secs),
				})
				calls = append(calls, ToolCall{
					ID:   fmt.Sprintf("call-p%d-%d", k, time.Now().UnixNano()),
					Type: "function",
					Function: &FunctionCall{
						Name:      "web_fetch",
						Arguments: string(argsJSON),
					},
				})
			}
			response := ProcessedResponse{ToolCalls: calls}
			responseJSON, _ := json.Marshal(response)
			return string(responseJSON)
		}
	}
	return "send <PARALLEL>http://host:port</PARALLEL> to trigger a 3-call web_fetch batch"
}

// scenarioMemCheck testai-9.0 语义（记忆注入检测）。
func scenarioMemCheck(messages []Message) string {
	if len(messages) == 0 {
		return "no messages"
	}
	last := LastBusinessMessage(messages)
	if last.Role == "user" && strings.Contains(last.Content, "<MEM_CHECK>") {
		for _, msg := range messages {
			if strings.Contains(msg.Content, "# Memory Context") {
				return "MEM_INJECT_SEEN"
			}
		}
		return "MEM_NO_INJECT"
	}
	return "MEM_UNRELATED_ROUND"
}

// scenarioZ1Count testai-9.3 语义（真实 user 轮计数）。
func scenarioZ1Count(messages []Message) string {
	// Count REAL user turns only: the gateway's merged context snapshot
	// (time/env + skills + policy) rides as an extra user-role
	// <system-reminder> message on every request — skip wrapper content so
	// the reported number is the semantic turn count.
	n := 0
	for _, msg := range messages {
		// BUG-20261225-005（BUG-20261220-018 同族漏迁）：全帧谓词——
		// 含标签子串的真实 user 轮必须计数，纯全帧注入帧跳过。
		if msg.Role == "user" && !isSystemReminderWrapper(msg.Content) {
			n++
		}
	}
	return fmt.Sprintf("Z1_USERS_%d", n)
}
