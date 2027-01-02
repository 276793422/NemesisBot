package models

import (
	"strings"
	"testing"
)

// TestAIGoals 双角色对话机单元测试（goals 桩自身语义钉死，提案式评估闸）。

func goalsMsgs(role, content string) []Message {
	return []Message{{Role: role, Content: content}}
}

// 评估闸判别头与 nemesis-goals::gate::build_proposal_eval_prompt 同源
// （「你是目标评估闸」前缀判别）。
const goalsGateHead = "你是目标评估闸（独立评审）。执行方刚提交了完成申报。"

// gatePrompt 拼 eval prompt 骨架（claim 段判别依赖分段标题）。
func gatePrompt(goalMd, claim string) string {
	return goalsGateHead + "\n\n# 长期目标（goal.md 全文）\n" + goalMd +
		"\n\n# 完成申报（执行方的主张）\n" + claim +
		"\n\n# 工具结果记录（按时间先后，评估证据）\n（本轮无工具调用记录）\n\n# 轮数进度\n第 0 轮 / 上限 256"
}

func TestAIGoalsNameAndDelay(t *testing.T) {
	m := NewTestAIGoals()
	if m.Name() != "testai-goals-1.0" || m.Delay() != 0 {
		t.Fatalf("unexpected name/delay: %s %v", m.Name(), m.Delay())
	}
}

func TestAIGoalsGateAcceptsNonV1Claim(t *testing.T) {
	m := NewTestAIGoals()
	out := m.Process(goalsMsgs("user", gatePrompt("GOALS-BENCH-A 目标一", "GOALS-BENCH-A-CLAIM：验收标准全部满足")))
	if out != `{"verdict":"ACCEPT"}` {
		t.Fatalf("claim 无 -V1 应 ACCEPT: %s", out)
	}
}

func TestAIGoalsGateRejectsV1Claim(t *testing.T) {
	m := NewTestAIGoals()
	out := m.Process(goalsMsgs("user", gatePrompt("GOALS-BENCH-B 目标二", "GOALS-BENCH-B-CLAIM-V1：初步完成")))
	if !strings.Contains(out, `"verdict":"REJECT"`) || !strings.Contains(out, "GOALS-BENCH-B-GAP-ONE") {
		t.Fatalf("claim 含 -V1 应 REJECT 带 gap: %s", out)
	}
}

// claim 段外出现 -V1 不误判：工具记录窗口带历史申报 args 原文（含
// -V1）时，新主张 V2 仍应 ACCEPT——判别只看 claim 段。
func TestAIGoalsGateClaimSectionIsolated(t *testing.T) {
	m := NewTestAIGoals()
	prompt := goalsGateHead + "\n\n# 长期目标（goal.md 全文）\nGOALS-BENCH-B 目标二\n\n# 完成申报（执行方的主张）\nGOALS-BENCH-B-CLAIM-V2：已补证据\n\n# 工具结果记录（按时间先后，评估证据）\n[nb1] goal args={\"action\":\"done\",\"reason\":\"GOALS-BENCH-B-CLAIM-V1：初步完成\"}"
	out := m.Process(goalsMsgs("user", prompt))
	if out != `{"verdict":"ACCEPT"}` {
		t.Fatalf("claim 段 V2（工具记录残留 V1）应 ACCEPT: %s", out)
	}
}

func TestAIGoalsAgentAckAndRoundEcho(t *testing.T) {
	m := NewTestAIGoals()
	ack := m.Process(goalsMsgs("user", "GOALS-BENCH-C: 会话开始"))
	if !strings.Contains(ack, "GOALS-BENCH-C-ACK") {
		t.Fatalf("空转流执行轮应 ACK: %s", ack)
	}
	echo := m.Process(goalsMsgs("user", "<goal_round id=\"G1\" round=\"1\" max=\"256\">\n轮数预算：第 1 轮 / 上限 256（剩 255 轮）。\n继续推进目标。\n</goal_round>"))
	if !strings.Contains(echo, "GOALS-GATE:ROUND-ECHO") {
		t.Fatalf("无缺口注入轮应回声: %s", echo)
	}
}

func TestAIGoalsAgentADeclaresDone(t *testing.T) {
	m := NewTestAIGoals()
	out := m.Process(goalsMsgs("user", "GOALS-BENCH-A: 继续推进"))
	// arguments 是 JSON-in-JSON（\" 转义），按裸词断言动作与工具名。
	if !strings.Contains(out, `"goal"`) || !strings.Contains(out, "done") {
		t.Fatalf("A 流继续推进应组 goal done 申报: %s", out)
	}
}

func TestAIGoalsAgentBFirstClaimThenRedeclare(t *testing.T) {
	m := NewTestAIGoals()
	first := m.Process(goalsMsgs("user", "GOALS-BENCH-B: 初次申报"))
	if !strings.Contains(first, `"goal"`) || !strings.Contains(first, "CLAIM-V1") {
		t.Fatalf("B 流初次申报应组 claim V1 申报: %s", first)
	}
	// 驳回反馈轮（注入带缺口原文）→ write_file 补证据 + claim V2 重新申报。
	reject := m.Process([]Message{
		{Role: "user", Content: "GOALS-BENCH-B: 初次申报"},
		{Role: "user", Content: "<goal_round id=\"G1\" round=\"1\" max=\"256\">\n完成申报被评估闸驳回（证据不足）。评估闸理由：\nGOALS-BENCH-B-GAP-ONE 缺计算机检查节：补写入产物文件后携带新主张重新申报\n</goal_round>"},
	})
	if !strings.Contains(reject, `"write_file"`) || !strings.Contains(reject, "CLAIM-V2") {
		t.Fatalf("B 流驳回轮应补证据+重新申报 V2: %s", reject)
	}
}

func TestAIGoalsToolOkEcho(t *testing.T) {
	m := NewTestAIGoals()
	out := m.Process(goalsMsgs("tool", "目标 G1 的完成申报已提交"))
	if !strings.Contains(out, "GOALS-GATE:TOOL-OK") {
		t.Fatalf("工具回执应固定确认: %s", out)
	}
}
