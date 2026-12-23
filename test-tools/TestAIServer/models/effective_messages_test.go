package models

import "testing"

// BUG-20261215-002：EffectiveMessages 剥尾随 <system-reminder> user 帧
// （网关提示词稳定前缀拆分后快照帧追加在任务文本之后——marker 桩按
// 「最后一条消息」路由必须先剥再判）。

func TestEffectiveMessagesStripsTrailingReminderFrames(t *testing.T) {
	msgs := []Message{
		{Role: "system", Content: "sys"},
		{Role: "user", Content: "STORE: 记住探针"},
		{Role: "user", Content: "<system-reminder>\n# Current Time / Environment snapshot\n2026-12-15 00:17 (Monday)\n</system-reminder>"},
	}
	got := EffectiveMessages(msgs)
	if len(got) != 2 {
		t.Fatalf("expect 2 msgs after strip, got %d", len(got))
	}
	if got[len(got)-1].Content != "STORE: 记住探针" {
		t.Fatalf("last effective msg should be the task text, got %q", got[len(got)-1].Content)
	}
}

func TestEffectiveMessagesStripsMultipleTrailingReminderFrames(t *testing.T) {
	msgs := []Message{
		{Role: "user", Content: "任务文本"},
		{Role: "user", Content: "<system-reminder>\n# Runtime Mode\nmode: build\n</system-reminder>"},
		{Role: "user", Content: "<system-reminder>\n# Current Time / Environment snapshot\n2026-12-15\n</system-reminder>"},
	}
	got := EffectiveMessages(msgs)
	if len(got) != 1 || got[0].Content != "任务文本" {
		t.Fatalf("expect single task msg, got %d: %v", len(got), got)
	}
}

// BUG-20261220-007：snapshot_role=system（agents.defaults.snapshot_role
// 合法配置，set_snapshot_role 显式接受）时尾随快照帧是 system 角色且包
// 帧——剥帧谓词不得按角色门控，否则 24 模型族的 handler 单点保护在该
// 配置下失效（002 修复的复活面）。
func TestEffectiveMessagesStripsSystemRoleTrailingReminderFrame(t *testing.T) {
	msgs := []Message{
		{Role: "user", Content: "ECHO-BIZ-7Q2"},
		{Role: "system", Content: "<system-reminder>\n# Current Time / Environment snapshot\n2026-12-20\n</system-reminder>"},
	}
	got := EffectiveMessages(msgs)
	if len(got) != 1 || got[0].Content != "ECHO-BIZ-7Q2" {
		t.Fatalf("system-role trailing reminder frame must be stripped, got %d msgs: %v", len(got), got)
	}
}

func TestEffectiveMessagesKeepsToolResultAsLast(t *testing.T) {
	// 第二轮回灌：tool result 之后可能跟 reminder 帧——剥帧后最后一条
	// 必须是 tool（Role=="tool" 判定恢复）。
	msgs := []Message{
		{Role: "user", Content: "STORE: x"},
		{Role: "assistant", Content: ""},
		{Role: "tool", Content: "stored ok"},
		{Role: "user", Content: "<system-reminder>\n# Current Time\n</system-reminder>"},
	}
	got := EffectiveMessages(msgs)
	if len(got) != 3 || got[len(got)-1].Role != "tool" {
		t.Fatalf("expect last effective = tool role, got %d msgs", len(got))
	}
}

func TestEffectiveMessagesKeepsNonReminderTrailing(t *testing.T) {
	// 非 reminder 尾帧（普通 user 消息 / assistant 回复）不得误剥。
	msgs := []Message{
		{Role: "user", Content: "普通消息"},
		{Role: "assistant", Content: "回复"},
	}
	got := EffectiveMessages(msgs)
	if len(got) != 2 {
		t.Fatalf("expect 2 msgs untouched, got %d", len(got))
	}
}

func TestEffectiveMessagesKeepsReminderInMiddle(t *testing.T) {
	// 中段 reminder 帧（非尾随）不动——只剥尾部连续帧。
	msgs := []Message{
		{Role: "user", Content: "<system-reminder>\n# Runtime Mode\n</system-reminder>"},
		{Role: "user", Content: "任务"},
	}
	got := EffectiveMessages(msgs)
	if len(got) != 2 {
		t.Fatalf("mid-frame must survive, got %d", len(got))
	}
}

func TestEffectiveMessagesEmpty(t *testing.T) {
	if got := EffectiveMessages(nil); len(got) != 0 {
		t.Fatalf("empty in empty out, got %d", len(got))
	}
}

// BUG-20261220-018：剥帧谓词必须是**全帧匹配**（前缀+后缀字节锚）——
// 包含性匹配把引用标签字面量的业务/tool 尾消息整条误剥（多步工具链
// 读入含标签的文件内容是生产可达形态：误剥后桩路由看到更早消息、
// 回显桩吐错内容）。含标签子串的非帧消息必须原样保留。
func TestEffectiveMessagesKeepsTrailingToolResultContainingTagSubstring(t *testing.T) {
	msgs := []Message{
		{Role: "user", Content: "read the mock source"},
		{Role: "assistant", Content: ""},
		{Role: "tool", Content: "165:  const msgs = ... .startsWith('<system-reminder>') ..."},
	}
	got := EffectiveMessages(msgs)
	if len(got) != 3 || got[len(got)-1].Role != "tool" {
		t.Fatalf("tool message quoting the tag must survive, got %d msgs: %v", len(got), got)
	}
}

func TestEffectiveMessagesKeepsBusinessUserQuotingTag(t *testing.T) {
	msgs := []Message{
		{Role: "user", Content: "help me write a <system-reminder> style injected prompt"},
	}
	got := EffectiveMessages(msgs)
	if len(got) != 1 {
		t.Fatalf("business message quoting the tag must not be stripped, got %d: %v", len(got), got)
	}
}
