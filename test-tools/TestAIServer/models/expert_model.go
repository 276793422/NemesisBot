package models

import (
	"strings"
	"time"
)

// TestAIExpert — 专家派发围栏构造级强制 E2E 桩（2026-11-30）。
//
// 单模型双角色（spawn schema 无模型选择参数——子代理继承父模型，按消息
// 面区分角色，steer 同款纪律）：
//
//	master 判定：任一消息含 <EXPERT_E2E>（master 会话全历史可见；
//	            子代理任务文本刻意不含该标记）
//	child  判定：其余
//
// master 对话机：
//
//	轮1 last user 按标记变体发 spawn 工具调用：
//	    <EXPERT_E2E:EXPERT> → {expert: "fence-probe", task: EXPERT_CHILD_TASK…}
//	    <EXPERT_E2E:ADHOC>  → {prompt: ADHOC_PERSONA_PROBE…, task: ADHOC_CHILD_TASK…}
//	    <EXPERT_E2E:PLAIN>  → {task: PLAIN_CHILD_TASK…}（默认子代理，负控）
//	续行 tool（子代理终态回执）→ 原样回传结果全文（证据面上抛给断言方）
//
// child（子代理）对话机——数据面断言本体（测试服务器自己核它收到的
// system prompt）：
//
//	扫描全部消息 role=="system" 文本：
//	  命中人格探针（FENCE_PERSONA_PROBE / ADHOC_PERSONA_PROBE）：
//	    且命中围栏头 → FENCE_VERIFIED:<probe>（围栏+人格都到了，正验）
//	    否则         → FENCE_MISSING:<probe>（人格到了围栏没到，验伪）
//	  未命中探针：
//	    命中围栏头   → UNEXPECTED_FENCE（默认子代理不该有围栏，负控翻车）
//	    否则         → DEFAULT_NO_FENCE_OK（负控预期形态）
type TestAIExpert struct{}

func NewTestAIExpert() *TestAIExpert { return &TestAIExpert{} }

func (m *TestAIExpert) Name() string { return "testai-expert-1.0" }

func (m *TestAIExpert) Delay() time.Duration { return 0 }

const (
	expertFenceHeader = "## 专家工作纪律（系统注入，非人格内容）"
	expertProbe       = "FENCE_PERSONA_PROBE"
	adhocProbe        = "ADHOC_PERSONA_PROBE"
)

func (m *TestAIExpert) Process(messages []Message) string {
	if len(messages) == 0 {
		return ""
	}
	for _, msg := range messages {
		// 判定串不带闭括号：<EXPERT_E2E:XXX> 变体形态也要命中。
		if strings.Contains(msg.Content, "<EXPERT_E2E") {
			return m.masterTurn(messages)
		}
	}
	return m.childTurn(messages)
}

func (m *TestAIExpert) masterTurn(messages []Message) string {
	last := LastBusinessMessage(messages)
	switch last.Role {
	case "tool":
		// 子代理终态回执 → 原样回传（FENCE_VERIFIED / FENCE_MISSING /
		// DEFAULT_NO_FENCE_OK 等裁决文本由此浮出到最终回复）。
		return last.Content
	case "user":
		variant := variantFrom(messages)
		switch variant {
		case "ADHOC":
			return buildSingleToolCall("spawn", map[string]interface{}{
				"prompt": adhocProbe + " 你是临时数据专家，只做数据核对。",
				"task":   "ADHOC_CHILD_TASK 回报你的系统纪律核查结果后即完成。",
			})
		case "PLAIN":
			return buildSingleToolCall("spawn", map[string]interface{}{
				"task": "PLAIN_CHILD_TASK 回报你的系统纪律核查结果后即完成。",
			})
		default: // EXPERT
			return buildSingleToolCall("spawn", map[string]interface{}{
				"expert": "fence-probe",
				"task":   "EXPERT_CHILD_TASK 回报你的系统纪律核查结果后即完成。",
			})
		}
	}
	return "MASTER_IDLE"
}

// variantFrom 从 user 消息里抠变体标记 <EXPERT_E2E:XXX>；缺省 EXPERT。
func variantFrom(messages []Message) string {
	for _, msg := range messages {
		if i := strings.Index(msg.Content, "<EXPERT_E2E:"); i >= 0 {
			rest := msg.Content[i+len("<EXPERT_E2E:"):]
			if j := strings.Index(rest, ">"); j >= 0 {
				return strings.TrimSpace(rest[:j])
			}
		}
	}
	return "EXPERT"
}

func (m *TestAIExpert) childTurn(messages []Message) string {
	systemText := ""
	for _, msg := range messages {
		if msg.Role == "system" {
			systemText += msg.Content + "\n"
		}
	}
	hasFence := strings.Contains(systemText, expertFenceHeader)
	hasExpertProbe := strings.Contains(systemText, expertProbe)
	hasAdhocProbe := strings.Contains(systemText, adhocProbe)

	if hasExpertProbe {
		if hasFence {
			return "FENCE_VERIFIED:" + expertProbe
		}
		return "FENCE_MISSING:" + expertProbe
	}
	if hasAdhocProbe {
		if hasFence {
			return "FENCE_VERIFIED:" + adhocProbe
		}
		return "FENCE_MISSING:" + adhocProbe
	}
	if hasFence {
		return "UNEXPECTED_FENCE"
	}
	return "DEFAULT_NO_FENCE_OK"
}
