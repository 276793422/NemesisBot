package models

import (
	"encoding/json"
	"fmt"
	"strings"
	"time"
)

// TestAIGoals — 目标系统（goals）E2E 桩（agent-bench goal_gate 场景，
// 提案式评估闸形态 2027-01-01）。
//
// 单模型双角色对话机：同一模型既当执行 agent 又当目标评估闸（goals 无
// eval_model 配置时评估走主模型），按最后一条 business 消息判别角色：
//
//   - 评估闸：内容含「你是目标评估闸」（build_proposal_eval_prompt 判别头，
//     nemesis-goals::gate 同源）→ 提案评审：claim 段（「# 完成申报」到
//     「# 工具结果记录」之间）含 "-V1"（初步主张）→ REJECT + 固定缺口；
//     否则 ACCEPT。空转/预算流（C/D）走 default_continuation 零 LLM，
//     评估闸根本不调模型，不进本角色。
//   - goal_round 注入轮：内容含「<goal_round」→ B 流带缺口（REJECT reason
//     原文注入）→ write_file 补证据 + 重新申报 claim V2；其余流回声缺口
//     （效果面：注入真实到达 agent）。
//   - 普通执行轮：按流 marker 分流——A「继续推进」组 goal done 申报
//     （claim 无 -V1 → ACCEPT）；B「初次申报」组 goal done claim V1
//     （→ REJECT）；C/D 恒 ACK（空转/预算流无工具调用）。
//
// 四条流（goal.md 内容即流 marker；语义 = 提案式评估闸四景）：
//
//	GOALS-BENCH-A  申报→accept→done（rounds_used=0，台账恰 1 条 done）
//	GOALS-BENCH-B  申报→reject→补证据→再申报→accept（台账 [reject(gap), done]）
//	GOALS-BENCH-C  空转三轮→idle-pause（零 LLM，台账恰 1 条 idle-pause）
//	GOALS-BENCH-D  max_rounds=1 预算墙→round-limit（零 LLM，台账 0 条）
//
// 工具回执轮：固定确认（TOOL-OK 回声）。
type TestAIGoals struct{}

func NewTestAIGoals() *TestAIGoals { return &TestAIGoals{} }

func (m *TestAIGoals) Name() string { return "testai-goals-1.0" }

func (m *TestAIGoals) Delay() time.Duration { return 0 }

func (m *TestAIGoals) Process(messages []Message) string {
	if len(messages) == 0 {
		return ""
	}
	last := LastBusinessMessage(messages)
	switch last.Role {
	case "tool":
		return m.toolTurn(last.Content)
	case "user":
		if strings.Contains(last.Content, "你是目标评估闸") {
			return m.gateTurn(last.Content)
		}
		return m.agentTurn(messages, last.Content)
	}
	return "GOALS-GATE:IDLE"
}

// gateTurn 提案评审：claim 段判别（只看「# 完成申报」到「# 工具结果记录」
// 之间——工具记录窗口会带历史申报 args 原文（含 -V1），扫全文会误判）。
func (m *TestAIGoals) gateTurn(prompt string) string {
	claim := prompt
	if start := strings.Index(prompt, "# 完成申报"); start >= 0 {
		rest := prompt[start:]
		if end := strings.Index(rest, "# 工具结果记录"); end >= 0 {
			claim = rest[:end]
		} else {
			claim = rest
		}
	}
	if strings.Contains(claim, "-V1") {
		return `{"verdict":"REJECT","reason":"GOALS-BENCH-B-GAP-ONE 缺计算机检查节：补写入产物文件后携带新主张重新申报"}`
	}
	return `{"verdict":"ACCEPT"}`
}

// goalsFlow 扫全历史 user 消息取流 marker（goal_round 注入不含流名，
// 流身份只在首轮 chat 文本里）。
func goalsFlow(messages []Message) string {
	for _, msg := range messages {
		if msg.Role != "user" {
			continue
		}
		for _, f := range []string{"GOALS-BENCH-A", "GOALS-BENCH-B", "GOALS-BENCH-C", "GOALS-BENCH-D"} {
			if strings.Contains(msg.Content, f) {
				return f
			}
		}
	}
	return ""
}

// agentTurn 执行轮：A 流「继续推进」→ goal done 申报；B 流「初次申报」→
// claim V1 申报、驳回反馈轮（注入带缺口）→ write_file 补证据 + claim V2
// 重新申报；注入轮其余 → 回声缺口；C/D → ACK（空转/预算流无工具调用）。
func (m *TestAIGoals) agentTurn(messages []Message, content string) string {
	inRound := strings.Contains(content, "<goal_round")
	flow := goalsFlow(messages)
	switch flow {
	case "GOALS-BENCH-A":
		if strings.Contains(content, "继续推进") {
			return buildSingleToolCall("goal", map[string]interface{}{
				"action": "done",
				"reason": "GOALS-BENCH-A-CLAIM：验收标准全部满足——产出文件已写入并验证。",
			})
		}
	case "GOALS-BENCH-B":
		if inRound && strings.Contains(content, "GOALS-BENCH-B-GAP-ONE") {
			// 驳回反馈轮：按缺口补证据（write_file）+ 新主张重新申报
			// （done 幂等覆盖旧申报——评估闸只看最新主张）。
			return buildTwoToolCalls(
				"write_file",
				map[string]interface{}{
					"path":    "docs/goals-evidence.md",
					"content": "GOALS-BENCH-B-EVIDENCE 计算机检查节：全部通过。",
				},
				"goal",
				map[string]interface{}{
					"action": "done",
					"reason": "GOALS-BENCH-B-CLAIM-V2：已补写入 docs/goals-evidence.md（工具记录可见），验收标准全部满足。",
				},
			)
		}
		if strings.Contains(content, "初次申报") {
			return buildSingleToolCall("goal", map[string]interface{}{
				"action": "done",
				"reason": "GOALS-BENCH-B-CLAIM-V1：初步完成（缺计算机检查节，等待评估反馈）。",
			})
		}
	}
	if inRound {
		echo := content
		if len(echo) > 200 {
			echo = echo[:200]
		}
		return "GOALS-GATE:ROUND-ECHO " + echo
	}
	if flow != "" {
		return flow + "-ACK 已开始推进目标"
	}
	return "GOALS-GATE:UNKNOWN-TURN"
}

// toolTurn 工具回执轮：固定确认（回声前 80 rune）。
func (m *TestAIGoals) toolTurn(content string) string {
	return fmt.Sprintf("GOALS-GATE:TOOL-OK %s", firstRunes(content, 80))
}

// buildTwoToolCalls 一次响应携带两个不同工具的调用（B 流驳回反馈轮：
// write_file 补证据 + goal 重新申报）。
func buildTwoToolCalls(name1 string, args1 map[string]interface{}, name2 string, args2 map[string]interface{}) string {
	mk := func(name string, args map[string]interface{}, i int) ToolCall {
		argsJSON, _ := json.Marshal(args)
		return ToolCall{
			ID:   fmt.Sprintf("call-%d-%d", time.Now().UnixNano(), i),
			Type: "function",
			Function: &FunctionCall{
				Name:      name,
				Arguments: string(argsJSON),
			},
		}
	}
	responseJSON, _ := json.Marshal(ProcessedResponse{ToolCalls: []ToolCall{mk(name1, args1, 0), mk(name2, args2, 1)}})
	return string(responseJSON)
}

// firstRunes 取前 n 个 rune（错误回执截断回声，防超长）。
func firstRunes(s string, n int) string {
	r := []rune(s)
	if len(r) <= n {
		return s
	}
	return string(r[:n])
}
