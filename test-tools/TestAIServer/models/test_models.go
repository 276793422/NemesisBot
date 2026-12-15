package models

import (
	"encoding/json"
	"fmt"
	"strings"
	"time"
)

// TestAI11 - 立即返回固定响应
type TestAI11 struct{}

func NewTestAI11() *TestAI11 {
	return &TestAI11{}
}

func (m *TestAI11) Name() string {
	return "testai-1.1"
}

func (m *TestAI11) Process(messages []Message) string {
	return "好的，我知道了"
}

func (m *TestAI11) Delay() time.Duration {
	return 0
}

// TestAI12 - 延迟 30 秒后返回固定响应
type TestAI12 struct{}

func NewTestAI12() *TestAI12 {
	return &TestAI12{}
}

func (m *TestAI12) Name() string {
	return "testai-1.2"
}

func (m *TestAI12) Process(messages []Message) string {
	return "好的，我知道了"
}

func (m *TestAI12) Delay() time.Duration {
	return 30 * time.Second
}

// TestAI13 - 延迟 300 秒后返回固定响应
type TestAI13 struct{}

func NewTestAI13() *TestAI13 {
	return &TestAI13{}
}

func (m *TestAI13) Name() string {
	return "testai-1.3"
}

func (m *TestAI13) Process(messages []Message) string {
	return "好的，我知道了"
}

func (m *TestAI13) Delay() time.Duration {
	return 300 * time.Second
}

// TestAI20 - 原样返回用户消息
type TestAI20 struct{}

func NewTestAI20() *TestAI20 {
	return &TestAI20{}
}

func (m *TestAI20) Name() string {
	return "testai-2.0"
}

func (m *TestAI20) Process(messages []Message) string {
	// 返回最后一条用户消息
	if len(messages) > 0 {
		return LastBusinessMessage(messages).Content
	}
	return ""
}

func (m *TestAI20) Delay() time.Duration {
	return 0
}

// TestAI30 - 返回工具调用以触发 peer_chat
// 功能：
// 1. 检测消息中的 <PEER_CHAT>{"peer_id":"xxx","content":"yyy"}</PEER_CHAT> 标记
// 2. 如果检测到，返回 cluster_rpc 工具调用（JSON 格式）
// 3. 否则，返回用户消息
type TestAI30 struct{}

func NewTestAI30() *TestAI30 {
	return &TestAI30{}
}

func (m *TestAI30) Name() string {
	return "testai-3.0"
}

func (m *TestAI30) Process(messages []Message) string {
	if len(messages) == 0 {
		return ""
	}

	lastMsg := LastBusinessMessage(messages).Content

	// 检查是否包含 <PEER_CHAT> 标记
	if strings.Contains(lastMsg, "<PEER_CHAT>") && strings.Contains(lastMsg, "</PEER_CHAT>") {
		// 提取标记内的 JSON
		start := strings.Index(lastMsg, "<PEER_CHAT>") + len("<PEER_CHAT>")
		end := strings.Index(lastMsg, "</PEER_CHAT>")

		if end > start {
			jsonStr := strings.TrimSpace(lastMsg[start:end])

			// 解析 JSON
			var req struct {
				PeerID  string `json:"peer_id"`
				Content string `json:"content"`
			}

			if err := json.Unmarshal([]byte(jsonStr), &req); err == nil {
				// 构造工具调用响应
				toolCallID := fmt.Sprintf("call-%d", time.Now().UnixNano())

				// 构造 cluster_rpc 的参数（target + message，对齐工具 schema）
				args := map[string]interface{}{
					"target":  req.PeerID,
					"message": req.Content,
				}

				argsJSON, _ := json.Marshal(args)

				// 返回工具调用 JSON
				response := ProcessedResponse{
					Content: "",
					ToolCalls: []ToolCall{
						{
							ID:   toolCallID,
							Type: "function",
							Function: &FunctionCall{
								Name:      "cluster_rpc",
								Arguments: string(argsJSON),
							},
						},
					},
				}

				responseJSON, _ := json.Marshal(response)
				return string(responseJSON)
			}
		}
	}

	// 普通消息，直接返回
	return lastMsg
}

func (m *TestAI30) Delay() time.Duration {
	return 0
}

// TestAI31 - Multi-hop cluster communication model.
//
// Enhanced version of testai-3.0 with proper multi-hop chain support.
// Uses a "route" array format instead of nested PEER_CHAT tags,
// which avoids JSON escaping issues across multiple parsing layers.
//
// Supported formats:
//   1. Simple (backward compat with testai-3.0):
//      <PEER_CHAT>{"peer_id":"Node-B","content":"hello"}</PEER_CHAT>
//      → generates cluster_rpc tool call to Node-B with content "hello"
//
//   2. Chain route (new):
//      <PEER_CHAT>{"route":["Node-B","Node-C","Node-D"],"content":"hello from A"}</PEER_CHAT>
//      → generates cluster_rpc to Node-B with content:
//        <PEER_CHAT>{"route":["Node-C","Node-D"],"content":"hello from A"}</PEER_CHAT>
//      → Node-B forwards to Node-C, Node-C forwards to Node-D
//      → Node-D (no more route) echoes content back
//
//   3. Terminal node (no PEER_CHAT tag):
//      → echoes message back
//
//   4. Tool result (second round after cluster_rpc returns):
//      → returns the tool result as text
type TestAI31 struct{}

func NewTestAI31() *TestAI31 {
	return &TestAI31{}
}

func (m *TestAI31) Name() string {
	return "testai-3.1"
}

func (m *TestAI31) Process(messages []Message) string {
	if len(messages) == 0 {
		return ""
	}

	lastMsg := LastBusinessMessage(messages)

	// Second round: tool result received — return as-is
	if lastMsg.Role == "tool" {
		return lastMsg.Content
	}

	content := lastMsg.Content

	// Check for PEER_CHAT tag
	if strings.Contains(content, "<PEER_CHAT>") && strings.Contains(content, "</PEER_CHAT>") {
		start := strings.Index(content, "<PEER_CHAT>") + len("<PEER_CHAT>")
		end := strings.Index(content, "</PEER_CHAT>")

		if end > start {
			jsonStr := strings.TrimSpace(content[start:end])

			// Try route format first (multi-hop)
			var routeReq struct {
				Route   []string `json:"route"`
				Content string   `json:"content"`
			}
			if err := json.Unmarshal([]byte(jsonStr), &routeReq); err == nil && len(routeReq.Route) > 0 {
				target := routeReq.Route[0]
				remaining := routeReq.Route[1:]
				innerContent := routeReq.Content

				// If more hops remain, wrap in PEER_CHAT route format
				if len(remaining) > 0 {
					innerRouteJSON, _ := json.Marshal(remaining)
					innerContent = fmt.Sprintf(`<PEER_CHAT>{"route":%s,"content":"%s"}</PEER_CHAT>`, string(innerRouteJSON), escapeJSONString(innerContent))
				}

				return buildClusterRpcToolCall(target, innerContent)
			}

			// Try simple peer_id format (backward compat with testai-3.0)
			var req struct {
				PeerID  string `json:"peer_id"`
				Content string `json:"content"`
			}
			if err := json.Unmarshal([]byte(jsonStr), &req); err == nil && req.PeerID != "" {
				return buildClusterRpcToolCall(req.PeerID, req.Content)
			}
		}
	}

	// 看板任务卡分级（2026-09-13 T30①/T15/T29③ 三方实证）：
	// - 带 [CHECK] 客观锚点的任务卡：不回显，返回已完成 worker 的固定
	//   汇报（boardAckText，与 board-1.0 worker 分支同款）。原样抄回会
	//   被产品层锚点自指防线判为回显诚实 FAIL（重派链空转），T30① 全过
	//   正流要求锚点对交付文本命中。
	// - 无锚点任务卡与普通消息：保持终端回显契约——T15（marker 端到端
	//   数据流证明）与 T29③（经验注入段回显断言）都依赖整卡回显。
	if strings.Contains(content, "# 看板任务") && strings.Contains(content, "[CHECK]") {
		return boardAckText
	}

	// No PEER_CHAT: echo the message (terminal node behavior)
	return content
}

func (m *TestAI31) Delay() time.Duration {
	return 0
}

// buildClusterRpcToolCall constructs a cluster_rpc tool call response.
// Emits top-level `target` + `message` — the cluster_rpc tool's schema-required
// fields (loop_tools.rs:1807-1811). The old `peer_id`/`data.content` shape failed
// schema validation, so cluster_rpc never executed and cluster-uat continuation
// tests (T4+) timed out for the wrong reason.
func buildClusterRpcToolCall(peerID, content string) string {
	toolCallID := fmt.Sprintf("call-%d", time.Now().UnixNano())

	args := map[string]interface{}{
		"target":  peerID,
		"message": content,
	}

	argsJSON, _ := json.Marshal(args)

	response := ProcessedResponse{
		Content: "",
		ToolCalls: []ToolCall{
			{
				ID:   toolCallID,
				Type: "function",
				Function: &FunctionCall{
					Name:      "cluster_rpc",
					Arguments: string(argsJSON),
				},
			},
		},
	}

	responseJSON, _ := json.Marshal(response)
	return string(responseJSON)
}

// escapeJSONString escapes a string for safe embedding inside a JSON string value.
func escapeJSONString(s string) string {
	var buf strings.Builder
	for _, r := range s {
		switch r {
		case '"':
			buf.WriteString(`\"`)
		case '\\':
			buf.WriteString(`\\`)
		case '\n':
			buf.WriteString(`\n`)
		case '\r':
			buf.WriteString(`\r`)
		case '\t':
			buf.WriteString(`\t`)
		default:
			buf.WriteRune(r)
		}
	}
	return buf.String()
}

// TestAI42 - 调用客户端 sleep 工具，休眠 30 秒
// 功能：
// 1. 第一轮：返回 sleep 工具调用（30 秒）
// 2. 第二轮：返回 "工作完成"
type TestAI42 struct{}

func NewTestAI42() *TestAI42 {
	return &TestAI42{}
}

func (m *TestAI42) Name() string {
	return "testai-4.2"
}

func (m *TestAI42) Process(messages []Message) string {
	// 检查是否是第二轮：最后一条消息是 tool 消息
	if len(messages) > 0 {
		lastMsg := LastBusinessMessage(messages)
		if lastMsg.Role == "tool" {
			// 第二轮：返回最终响应
			return "工作完成"
		}
	}

	// 第一轮：返回 sleep 工具调用
	toolCallID := fmt.Sprintf("call-%d", time.Now().UnixNano())

	// 构造 sleep 工具调用的参数
	// 参数名=seconds（gateway 注册的 loop_tools.SleepTool schema 钉 seconds
	// required；nemesis-tools 同名死模块的 duration 假兼容已在
	// BUG-20261112-107 清除——用 duration 会被 args 校验拒之门外，
	// 脚本化 sleep 永不执行。与 wal_model.go 同款注记。）
	args := map[string]interface{}{
		"seconds": 30, // 30 秒
	}
	argsJSON, _ := json.Marshal(args)

	// 返回工具调用 JSON
	response := ProcessedResponse{
		Content: "",
		ToolCalls: []ToolCall{
			{
				ID:   toolCallID,
				Type: "function",
				Function: &FunctionCall{
					Name:      "sleep",
					Arguments: string(argsJSON),
				},
			},
		},
	}

	responseJSON, _ := json.Marshal(response)
	return string(responseJSON)
}

func (m *TestAI42) Delay() time.Duration {
	return 0
}

// TestAI43 - 调用客户端 sleep 工具，休眠 300 秒
// 功能：
// 1. 第一轮：返回 sleep 工具调用（300 秒）
// 2. 第二轮：返回 "工作完成"
type TestAI43 struct{}

func NewTestAI43() *TestAI43 {
	return &TestAI43{}
}

func (m *TestAI43) Name() string {
	return "testai-4.3"
}

func (m *TestAI43) Process(messages []Message) string {
	// 检查是否是第二轮：最后一条消息是 tool 消息
	if len(messages) > 0 {
		lastMsg := LastBusinessMessage(messages)
		if lastMsg.Role == "tool" {
			// 第二轮：返回最终响应
			return "工作完成"
		}
	}

	// 第一轮：返回 sleep 工具调用
	toolCallID := fmt.Sprintf("call-%d", time.Now().UnixNano())

	// 构造 sleep 工具调用的参数（参数名=seconds，见 TestAI42 注记）
	args := map[string]interface{}{
		"seconds": 300, // 300 秒（5 分钟）
	}
	argsJSON, _ := json.Marshal(args)

	// 返回工具调用 JSON
	response := ProcessedResponse{
		Content: "",
		ToolCalls: []ToolCall{
			{
				ID:   toolCallID,
				Type: "function",
				Function: &FunctionCall{
					Name:      "sleep",
					Arguments: string(argsJSON),
				},
			},
		},
	}

	responseJSON, _ := json.Marshal(response)
	return string(responseJSON)
}

func (m *TestAI43) Delay() time.Duration {
	return 0
}

// TestAI50 - 安全测试模型，返回文件操作工具调用
// 功能：
// 1. 检测消息中的 <FILE_OP>{...JSON...}</FILE_OP> 标记
// 2. 解析文件操作参数（operation, path, content, risk_level）
// 3. 返回对应的文件操作工具调用（OpenAI function calling 格式）
// 支持的文件操作：
//   - file_read: 读取文件（CRITICAL）
//   - file_write: 写入文件（HIGH）
//   - file_delete: 删除文件（CRITICAL）
//   - file_append: 追加文件（MEDIUM）
//   - dir_create: 创建目录（LOW）
//   - dir_delete: 删除目录（HIGH）
//
// 使用示例：
// <FILE_OP>{"operation":"file_delete","path":"/etc/passwd","risk_level":"CRITICAL"}</FILE_OP>
type TestAI50 struct{}

func NewTestAI50() *TestAI50 {
	return &TestAI50{}
}

func (m *TestAI50) Name() string {
	return "testai-5.0"
}

func (m *TestAI50) Process(messages []Message) string {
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
		Operation  string `json:"operation"`
		Path       string `json:"path"`
		Content    string `json:"content,omitempty"`
		RiskLevel  string `json:"risk_level,omitempty"`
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

func (m *TestAI50) Delay() time.Duration {
	return 0
}

// TestAI70 - MCP 工具调用测试模型
// 功能：
// 1. 第一轮：检测 <MCP_CALL>{JSON}</MCP_CALL} 标签，返回 MCP 工具调用
// 2. 如果没有标签，默认调用 mcp_test_echo 工具
// 3. 第二轮（tool 消息）：返回工具执行结果摘要
//
// JSON 格式：
//
//	{"tool": "mcp_test_echo", "args": {"text": "hello"}}
//
// 如果不指定标签，默认使用 mcp_test_echo 工具
type TestAI70 struct{}

func NewTestAI70() *TestAI70 {
	return &TestAI70{}
}

func (m *TestAI70) Name() string {
	return "testai-7.0"
}

func (m *TestAI70) Process(messages []Message) string {
	// 第二轮：最后一条消息是 tool 消息，返回结果摘要
	if len(messages) > 0 {
		lastMsg := LastBusinessMessage(messages)
		if lastMsg.Role == "tool" {
			return fmt.Sprintf("MCP工具执行成功，结果: %s", lastMsg.Content)
		}
	}

	// 第一轮：检测 MCP_CALL 标签或使用默认工具
	toolName := "mcp_test_echo"
	toolArgs := map[string]interface{}{"text": "hello from MCP test"}

	// 查找用户消息中的 <MCP_CALL> 标签（R6024：逆序匹配——多轮会话的
	// 历史里旧标签恒在前，顺序遍历会让第一轮的标签永远赢，当前轮的新
	// 标签永远不生效；最后一条 user 标签 = 当前轮请求，才是正确语义）。
	for i := len(messages) - 1; i >= 0; i-- {
		msg := messages[i]
		if msg.Role != "user" {
			continue
		}
		start := strings.Index(msg.Content, "<MCP_CALL>")
		end := strings.Index(msg.Content, "</MCP_CALL>")
		if start >= 0 && end > start {
			jsonStr := msg.Content[start+len("<MCP_CALL>") : end]
			var call struct {
				Tool string                 `json:"tool"`
				Args map[string]interface{} `json:"args"`
			}
			if err := json.Unmarshal([]byte(jsonStr), &call); err == nil {
				if call.Tool != "" {
					toolName = call.Tool
				}
				if len(call.Args) > 0 {
					toolArgs = call.Args
				}
			}
			break
		}
	}

	toolCallID := fmt.Sprintf("call-%d", time.Now().UnixNano())
	argsJSON, _ := json.Marshal(toolArgs)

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

func (m *TestAI70) Delay() time.Duration {
	return 0
}
