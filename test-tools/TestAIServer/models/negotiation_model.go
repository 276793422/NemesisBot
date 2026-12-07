package models

import (
	"time"
	"encoding/json"
	"strings"
)

// TestAINegotiation — 技术总监机制计划批 6：协商器测试模型。
//
// 协商器双角色 prompt（worker 陈述 / 架构师裁决）都路由到本模型——
// 两步共用输出契约：架构师裁决 JSON。worker 陈述步只要纯文本（自由
// 陈述无 schema），本模型对 worker prompt（不含「输出契约」段）返回
// 固定陈述文本；对架构师 prompt（含「verdict」契约段）返回裁决 JSON。
//
// 裁决值由输入锚点控制（埋在单据描述/验收标准里，随 prompt 原样进
// 协商上下文）：
//   - 默认 / <NEG_FLAW>：design_flaw（主张成立 → 修订单通道）
//   - <NEG_CLARIFY>：implementation_clarified（主张不成立 → 带澄清重做）
//   - <NEG_INFEASIBLE>：original_infeasible（确认不可行 → 上溯产品）
//
// 确定性输出，零随机、零延迟。
type TestAINegotiation struct{}

func NewTestAINegotiation() *TestAINegotiation { return &TestAINegotiation{} }

func (m *TestAINegotiation) Delay() time.Duration { return 0 }

func (m *TestAINegotiation) Name() string { return "testai-negotiation-1.0" }

type negotiationVerdict struct {
	Verdict            string   `json:"verdict"`
	Rationale          string   `json:"rationale"`
	RevisionDirectives []string `json:"revision_directives"`
}

func (m *TestAINegotiation) Process(messages []Message) string {
	joined := joinMessages(messages)
	// worker 陈述步：prompt 无 JSON 输出契约段 → 固定陈述文本。
	if !strings.Contains(joined, "revision_directives") {
		var sb strings.Builder
		sb.WriteString("我主张按当前任务定义无法达成，依据如下：\n")
		if strings.Contains(joined, "<NEG_WORKER_ACK>") {
			sb.WriteString("架构师指出的路径我复核后确实可行，我承认可行并按澄清执行。")
		} else {
			sb.WriteString("复现实验表明：按当前架构（Win32 标准控件）无法让真实 UIA 客户端获得规定的 AutomationId（NEG_MARKER 依据在场）；我已穷尽文档内方法。")
		}
		return sb.String()
	}
	// 架构师裁决步。
	v := "design_flaw"
	rationale := "执行方依据充分：按当前设计该点确实无法达成，需要修订设计并重规划验收标准。"
	directives := []string{"修订架构文档对应章节", "重规划验收标准为可达成口径"}
	if strings.Contains(joined, "<NEG_CLARIFY>") {
		v = "implementation_clarified"
		rationale = "设计本身可行，执行方未尝试既定路径 X；按澄清要点重做可通过。"
		directives = []string{"按架构文档既定路径 X 重做", "复测后重新交付"}
	} else if strings.Contains(joined, "<NEG_INFEASIBLE>") {
		v = "original_infeasible"
		rationale = "双方确认原设计在物理边界上无法达成，需求本身需要修订——上溯产品。"
		directives = []string{"收窄 AC 至可达成口径", "明确该场景为非目标"}
	}
	out := negotiationVerdict{
		Verdict:            v,
		Rationale:          rationale,
		RevisionDirectives: directives,
	}
	b, _ := json.Marshal(out)
	return string(b)
}

// joinMessages 拼接全部消息文本（协商上下文跨 system/user 多段）。
func joinMessages(messages []Message) string {
	var sb strings.Builder
	for _, m := range messages {
		sb.WriteString(m.Content)
		sb.WriteString("\n")
	}
	return sb.String()
}
