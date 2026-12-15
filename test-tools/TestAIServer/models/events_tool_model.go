package models

import (
	"encoding/json"
	"fmt"
	"regexp"
	"strings"
	"time"
)

// TestAIEventsTool — events 会话自管工具全链 E2E 桩（agent-bench
// events_tool_chain 场景，2026-12-09 批 B/C 活体验收）。
//
// 无状态对话机（全部状态从消息历史推导：自建规则 id 取自 add 回执、注入
// 消息的记录路径取自最近带「完整载荷:」的 user 消息），按 user 消息内嵌
// marker 分三条流（工具统一 `events` 单工具 action 形态）：
//
//	EVTBENCH:ADD      建规则轮：action=add（fs，监视 tmp/evtool_watch，
//	                  glob *.txt，冷却 30s / 合并窗 0 / 每小时 10；注入模板
//	                  自带 EVTBENCH:WATCH marker 保持续路由）→ 回执
//	                  「已创建 fs 事件规则 agent-xxxxxxxx」→
//	                  EVTBENCH:RULE_OK rule=<id>
//	EVTBENCH:WATCH    事件注入轮（泵投递「[事件:<id>] …\n完整载荷: <路径>」）：
//	                  read_file 记录全量 → 校验 gate_result=delivered /
//	                  count=1 / full_payload 含 ev_a.txt / rule_id=自建 →
//	                  action=history 账本回查 → 记录路径与注入消息逐字节
//	                  一致 → EVTBENCH:CHAIN_OK …
//	EVTBENCH:CLEANUP  收尾轮：action=delete 点名用户规则 bench-user-rule
//	                  → 回执「由用户创建」拒绝（创建者二分负向链）→
//	                  action=delete 自建规则 → 回执「已删除」→ action=list
//	                  → 空清单 → EVTBENCH:CLEANED refused=… remaining=0
//
// 工具回执分派：结构面优先（read_file 记录 / history / list 的 JSON 按
// 顶层键 full_payload / records / rules 识别），其余走文本回执词链（成功
// 回执与 `Tool error: ` 前缀的拒绝回执都是纯文本）。
type TestAIEventsTool struct{}

func NewTestAIEventsTool() *TestAIEventsTool { return &TestAIEventsTool{} }

func (m *TestAIEventsTool) Name() string { return "testai-events-tool-1.0" }

func (m *TestAIEventsTool) Delay() time.Duration { return 0 }

// 三流 marker（super-llm S2 注册表复用同一常量；命名纪律：互不为子串）。
const (
	evtMarkerAdd     = "EVTBENCH:ADD"
	evtMarkerWatch   = "EVTBENCH:WATCH"
	evtMarkerCleanup = "EVTBENCH:CLEANUP"
	// 用户规则 id（收尾轮负向链的删除目标——管理面创建，agent 不可删）。
	evtUserRuleID = "bench-user-rule"
)

var (
	// 交付消息尾行的记录路径（deliver.rs compose_content_with_record）。
	evtRecordPathRe = regexp.MustCompile(`完整载荷: ([^\r\n]+)`)
	// add 回执中的自建规则 id（events_tool.rs action_add 成功臂）。
	evtOwnRuleRe = regexp.MustCompile(`已创建 fs 事件规则 (agent-[0-9a-f]{8})`)
)

func (m *TestAIEventsTool) Process(messages []Message) string {
	if len(messages) == 0 {
		return ""
	}
	last := LastBusinessMessage(messages)
	switch last.Role {
	case "tool":
		return m.toolTurn(messages, last.Content)
	case "user":
		return m.userTurn(last.Content)
	default:
		return "EVTBENCH:IDLE"
	}
}

// userTurn 按**最后一条 user 消息**分派（注入消息同时含「[事件:」与
// EVTBENCH:WATCH marker——「[事件:」判定在前，注入轮优先于普通 marker 流）。
func (m *TestAIEventsTool) userTurn(content string) string {
	if strings.Contains(content, "[事件:") {
		path := evtRecordPathFromMessage(content)
		if path == "" {
			return "EVTBENCH:NO_RECORD_PATH"
		}
		return buildSingleToolCall("read_file", map[string]interface{}{"path": path})
	}
	switch {
	case strings.Contains(content, evtMarkerAdd):
		return buildSingleToolCall("events", map[string]interface{}{
			"action":            "add",
			"kind":              "fs",
			"path":              "tmp/evtool_watch",
			"glob":              "*.txt",
			"prompt":            evtMarkerWatch + " 文件变化事件：{paths}（共 {count} 个）",
			"cooldown_secs":     30,
			"merge_window_secs": 0,
			"max_per_hour":      10,
		})
	case strings.Contains(content, evtMarkerCleanup):
		return buildSingleToolCall("events", map[string]interface{}{
			"action":  "delete",
			"rule_id": evtUserRuleID,
		})
	default:
		return "EVTBENCH:IDLE"
	}
}

// toolTurn 结构面优先：read_file 落盘记录（顶层 full_payload）→ 记录校验；
// history（records）→ 账本对账；list（rules）→ 收尾裁决；都不是才落文本
// 回执词链。
func (m *TestAIEventsTool) toolTurn(messages []Message, content string) string {
	if obj, ok := evtLeadingObject(content); ok {
		if _, has := obj["full_payload"]; has {
			return m.recordTurn(messages, obj)
		}
		if _, has := obj["records"]; has {
			return m.historyTurn(messages, obj)
		}
		if _, has := obj["rules"]; has {
			return m.listTurn(messages, obj)
		}
	}
	switch {
	case strings.Contains(content, "已创建 fs 事件规则 agent-"):
		own := evtOwnRuleID(messages)
		if own == "" {
			return "EVTBENCH:RULE_BAD"
		}
		return "EVTBENCH:RULE_OK rule=" + own
	case strings.Contains(content, "由用户创建"):
		own := evtOwnRuleID(messages)
		if own == "" {
			return "EVTBENCH:NO_OWN_RULE"
		}
		return buildSingleToolCall("events", map[string]interface{}{
			"action":  "delete",
			"rule_id": own,
		})
	case strings.Contains(content, "已删除"):
		return buildSingleToolCall("events", map[string]interface{}{"action": "list"})
	case strings.Contains(content, "急停（estop）已触发"):
		return "EVTBENCH:ESTOP-FROZEN"
	default:
		return "EVTBENCH:TOOL-UNEXPECTED " + evtHead(content, 200)
	}
}

// recordTurn 校验 read_file 读回的落盘记录（批 C 账本）：闸=delivered、
// count=1、载荷含目标文件、rule_id=自建——全过则回查 history。
func (m *TestAIEventsTool) recordTurn(messages []Message, obj map[string]interface{}) string {
	own := evtOwnRuleID(messages)
	gate, _ := obj["gate_result"].(string)
	count, countOK := obj["count"].(float64)
	payload, _ := obj["full_payload"].(string)
	ruleID, _ := obj["rule_id"].(string)
	payloadOK := strings.Contains(payload, "ev_a.txt")
	if gate == "delivered" && countOK && count == 1 && payloadOK && own != "" && ruleID == own {
		return buildSingleToolCall("events", map[string]interface{}{
			"action":  "history",
			"rule_id": own,
		})
	}
	return fmt.Sprintf("EVTBENCH:RECORD_BAD gate=%s count=%v payload_ok=%t rule=%s own=%s",
		gate, obj["count"], payloadOK, ruleID, own)
}

// historyTurn 对账 history 账本：恰好一条 delivered 记录、record_path 与
// 注入消息给出的路径逐字节一致；非 delivered 记录只容忍 dropped_cooldown
// （迟到的重复写入被冷却闸丢弃——正常风暴闸形态）。
func (m *TestAIEventsTool) historyTurn(messages []Message, obj map[string]interface{}) string {
	own := evtOwnRuleID(messages)
	wantPath := evtRecordPathFromNewestUser(messages)
	raw, _ := obj["records"].([]interface{})
	delivered := 0
	badGate := ""
	gateOK := true
	path := ""
	for _, it := range raw {
		rec, ok := it.(map[string]interface{})
		if !ok {
			continue
		}
		gate, _ := rec["gate_result"].(string)
		id, _ := rec["rule_id"].(string)
		switch {
		case gate == "delivered" && id == own && own != "":
			delivered++
			if p, ok := rec["record_path"].(string); ok {
				path = p
			}
		case gate == "dropped_cooldown":
			// 迟到重复写入被冷却闸丢——账本留底，容忍。
		default:
			gateOK = false
			badGate = gate
		}
	}
	pathOK := wantPath != "" && strings.TrimSpace(path) == wantPath
	if delivered == 1 && gateOK && pathOK && evtPayloadSeen(messages) {
		return fmt.Sprintf("EVTBENCH:CHAIN_OK delivered=1 records=%d rule_ok=true gate_ok=true payload_ok=true path_ok=true", len(raw))
	}
	return fmt.Sprintf("EVTBENCH:HISTORY_BAD delivered=%d records=%d bad_gate=%s path_ok=%t",
		delivered, len(raw), badGate, pathOK)
}

// listTurn 收尾裁决：非空 = 有规则漏删（诚实上报 remaining）；空清单回查
// 拒绝留痕——有「由用户创建」回执 = 用户规则被拒属预期（创建者二分成立），
// 无留痕 = 会话里的用户规则凭空消失（可疑形态，独立 marker 响亮暴露）。
func (m *TestAIEventsTool) listTurn(messages []Message, obj map[string]interface{}) string {
	raw, _ := obj["rules"].([]interface{})
	if len(raw) > 0 {
		return fmt.Sprintf("EVTBENCH:CLEANED refused=none remaining=%d", len(raw))
	}
	own := evtOwnRuleID(messages)
	if own == "" {
		return "EVTBENCH:NO_OWN_RULE"
	}
	if evtSawRefusal(messages) {
		return "EVTBENCH:CLEANED refused=user_rule_protected remaining=0"
	}
	return "EVTBENCH:CLEANED refused=USER_RULE_DELETED remaining=0"
}

// ── 消息历史推导辅助 ──────────────────────────────────────────────

// evtOwnRuleID 自建规则 id：从工具回执消息（新→旧）里取 add 成功回执的
// 捕获组。
func evtOwnRuleID(messages []Message) string {
	for i := len(messages) - 1; i >= 0; i-- {
		if messages[i].Role != "tool" {
			continue
		}
		if sub := evtOwnRuleRe.FindStringSubmatch(messages[i].Content); sub != nil {
			return sub[1]
		}
	}
	return ""
}

// evtRecordPathFromMessage 从注入消息取记录路径（行尾截断，trim 兜底）。
func evtRecordPathFromMessage(content string) string {
	sub := evtRecordPathRe.FindStringSubmatch(content)
	if sub == nil {
		return ""
	}
	return strings.TrimSpace(sub[1])
}

// evtRecordPathFromNewestUser 最新带「完整载荷:」的 user 消息里的记录路径
// （普通 user 轮无此标记，天然跳过）。
func evtRecordPathFromNewestUser(messages []Message) string {
	for i := len(messages) - 1; i >= 0; i-- {
		if messages[i].Role != "user" {
			continue
		}
		if p := evtRecordPathFromMessage(messages[i].Content); p != "" {
			return p
		}
	}
	return ""
}

// evtLeadingObject 取内容开头的首个 JSON 对象（read_file 记录 / history /
// list 回执；纯文本回执与 `Tool error: ` 前缀报错都解析失败 → false）。
func evtLeadingObject(content string) (map[string]interface{}, bool) {
	var obj map[string]interface{}
	if err := json.NewDecoder(strings.NewReader(content)).Decode(&obj); err != nil {
		return nil, false
	}
	return obj, true
}

// evtPayloadSeen 全历史工具回执里找过含 ev_a.txt 的落盘记录（CHAIN_OK 的
// payload_ok 由真实回执推导，不自挂自证）。
func evtPayloadSeen(messages []Message) bool {
	for i := len(messages) - 1; i >= 0; i-- {
		if messages[i].Role != "tool" {
			continue
		}
		obj, ok := evtLeadingObject(messages[i].Content)
		if !ok {
			continue
		}
		if p, has := obj["full_payload"]; has {
			if s, ok := p.(string); ok && strings.Contains(s, "ev_a.txt") {
				return true
			}
		}
	}
	return false
}

// evtSawRefusal 历史工具回执里有没有「由用户创建」拒绝留痕。
func evtSawRefusal(messages []Message) bool {
	for i := len(messages) - 1; i >= 0; i-- {
		if messages[i].Role == "tool" && strings.Contains(messages[i].Content, "由用户创建") {
			return true
		}
	}
	return false
}

// evtHead rune 安全截断（中文回执头部透传，防切半个字符）。
func evtHead(content string, n int) string {
	r := []rune(content)
	if len(r) > n {
		return string(r[:n]) + "…"
	}
	return content
}
