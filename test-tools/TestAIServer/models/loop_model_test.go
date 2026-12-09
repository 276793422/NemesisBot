package models

import (
	"encoding/json"
	"strings"
	"testing"
	"time"
)

// TestAILoop 四流对话机单元测试（项5 桩自身语义钉死；2026-12-09 起工具
// 统一 `loops` 单工具 action 形态）。
type loopCall struct {
	Name string                 `json:"-"`
	Args map[string]interface{} `json:"-"`
	Raw  string
}

// unwrapLoopCall 从 ProcessedResponse JSON 取单工具调用名+参数。
func unwrapLoopCall(t *testing.T, raw string) (string, map[string]interface{}) {
	t.Helper()
	var outer struct {
		ToolCalls []struct {
			Function struct {
				Name      string `json:"name"`
				Arguments string `json:"arguments"`
			} `json:"function"`
		} `json:"tool_calls"`
	}
	if err := json.Unmarshal([]byte(raw), &outer); err != nil || len(outer.ToolCalls) != 1 {
		t.Fatalf("expect exactly 1 tool call, got: %s", raw)
	}
	var args map[string]interface{}
	if err := json.Unmarshal([]byte(outer.ToolCalls[0].Function.Arguments), &args); err != nil {
		t.Fatalf("arguments should be JSON object, got: %s", outer.ToolCalls[0].Function.Arguments)
	}
	return outer.ToolCalls[0].Function.Name, args
}

// wantAction 断言工具名为 loops 且 action 形态正确，返回完整 args。
func wantAction(t *testing.T, raw string, action string) map[string]interface{} {
	t.Helper()
	name, args := unwrapLoopCall(t, raw)
	if name != "loops" {
		t.Fatalf("should call loops tool, got %s", name)
	}
	if a, _ := args["action"].(string); a != action {
		t.Fatalf("action should be %s, got %v", action, args["action"])
	}
	return args
}

func TestAILoopNameAndDelay(t *testing.T) {
	m := NewTestAILoop()
	if m.Name() != "testai-loop-1.0" {
		t.Fatalf("unexpected model name: %s", m.Name())
	}
	if m.Delay() != 0 {
		t.Fatalf("delay should be 0, got: %s", m.Delay())
	}
}

// 首轮（goal 无唤醒标记）→ loops action=wakeup 6s 一次性排程。
func TestAILoopGoalTurnSchedules(t *testing.T) {
	m := NewTestAILoop()
	for _, goal := range []string{
		"bench loop 目标：LOOPBENCH:FINISH 收尾",
		"bench loop 目标：LOOPBENCH:PARK 续排程",
		"bench loop 目标：LOOPBENCH:ESTOP 急停链",
	} {
		args := wantAction(t, m.Process([]Message{{Role: "user", Content: goal}}), "wakeup")
		if args["delay_secs"].(float64) != 6 {
			t.Fatalf("goal turn delay should be 6, got %v", args["delay_secs"])
		}
		if _, has := args["cron"]; has {
			t.Fatalf("goal turn must not set cron")
		}
	}
}

// SELF 流首轮 → loops action=create（自建带预算，不排程）。
func TestAILoopSelfGoalTurnCreates(t *testing.T) {
	m := NewTestAILoop()
	args := wantAction(t, m.Process([]Message{
		{Role: "user", Content: "bench loop 目标：LOOPBENCH:SELF 自管链验证"},
	}), "create")
	if args["budget_turns"].(float64) != 1 {
		t.Fatalf("self create should carry budget_turns=1 (mandatory budget guard), got %v", args["budget_turns"])
	}
	if _, has := args["delay_secs"]; has {
		t.Fatalf("self create must not schedule (paused loop bypasses driver)")
	}
	if _, has := args["cron"]; has {
		t.Fatalf("self create must not set cron")
	}
}

// FINISH 流唤醒轮 → loops action=finish，summary 带 LOOPBENCH:DONE。
func TestAILoopFinishFlow(t *testing.T) {
	m := NewTestAILoop()
	msgs := []Message{
		{Role: "user", Content: "目标 LOOPBENCH:FINISH"},
		{Role: "tool", Content: "已排程：loop L1 将在 2026-11-16 唤醒本会话（一次性）"},
		{Role: "user", Content: "[循环:L1] 继续你的目标：LOOPBENCH:FINISH"},
	}
	args := wantAction(t, m.Process(msgs), "finish")
	if s, _ := args["summary"].(string); !strings.Contains(s, "LOOPBENCH:DONE") {
		t.Fatalf("finish summary should carry LOOPBENCH:DONE, got %v", args["summary"])
	}
	// 收尾回执 → 终局确认文本。
	out := m.Process(append(msgs, Message{Role: "tool", Content: "loop L1 已收尾（done）。"}))
	if !strings.Contains(out, "LOOPBENCH:FINISHED") {
		t.Fatalf("finish receipt should yield LOOPBENCH:FINISHED, got %s", out)
	}
}

// PARK 流唤醒轮 → 再排程 4s + note（预算闸在 bench 侧——模型只管续跑）。
func TestAILoopParkFlowReschedules(t *testing.T) {
	m := NewTestAILoop()
	msgs := []Message{
		{Role: "user", Content: "目标 LOOPBENCH:PARK"},
		{Role: "user", Content: "[循环:L1] 继续你的目标：LOOPBENCH:PARK"},
	}
	args := wantAction(t, m.Process(msgs), "wakeup")
	if args["delay_secs"].(float64) != 4 {
		t.Fatalf("PARK wake delay should be 4, got %v", args["delay_secs"])
	}
	note, _ := args["note"].(string)
	if !strings.Contains(note, "LOOPBENCH:PROGRESS") {
		t.Fatalf("PARK wake should append progress note, got %q", note)
	}
}

// ESTOP 流：唤醒#1 → 15s 长排程（给 bench estop 窗口）；唤醒#2 → 收尾。
func TestAILoopEstopFlow(t *testing.T) {
	m := NewTestAILoop()
	base := []Message{
		{Role: "user", Content: "目标 LOOPBENCH:ESTOP"},
		{Role: "user", Content: "[循环:L1] 继续你的目标：LOOPBENCH:ESTOP"},
	}
	args := wantAction(t, m.Process(base), "wakeup")
	if args["delay_secs"].(float64) != 15 {
		t.Fatalf("ESTOP wake#1 delay should be 15 (long, bench estop window), got %v", args["delay_secs"])
	}
	// 唤醒#2（历史两条 [循环:）→ loops action=finish ESTOP-DONE。
	wake2 := append(base, Message{Role: "user", Content: "[循环:L1] 继续你的目标：LOOPBENCH:ESTOP"})
	args = wantAction(t, m.Process(wake2), "finish")
	if s, _ := args["summary"].(string); !strings.Contains(s, "LOOPBENCH:ESTOP-DONE") {
		t.Fatalf("ESTOP finish summary should carry LOOPBENCH:ESTOP-DONE, got %v", args["summary"])
	}
}

// SELF 流单 turn 自管链：create 回执 → pause → pause 回执 → delete →
// delete 回执 → 终局 LOOPBENCH:SELFMANAGED。
func TestAILoopSelfChain(t *testing.T) {
	m := NewTestAILoop()
	msgs := []Message{
		{Role: "user", Content: "bench loop 目标：LOOPBENCH:SELF 自管链验证"},
	}
	// create 成功回执（工具词形与 loops_tool.rs action_create 一致）→ pause。
	msgs = append(msgs, Message{Role: "tool", Content: "已创建 loop L2（created_by=agent）绑定本会话。目标：LOOPBENCH:SELF 自管链验证（自建→暂停→删除）。首次唤醒：未排程（等 wakeup 自配速）。预算 turns<=1 墙钟<=0s tokens<=0。"})
	args := wantAction(t, m.Process(msgs), "pause")
	if note, _ := args["note"].(string); !strings.Contains(note, "LOOPBENCH:SELF") {
		t.Fatalf("self pause should carry marker note, got %q", note)
	}
	// pause 成功回执 → delete。
	msgs = append(msgs, Message{Role: "tool", Content: "loop L2 已暂停。resume 不在 agent 工具面——请告知用户经 CLI `loop resume` / WSAPI loops.resume / Dashboard 解除。"})
	wantAction(t, m.Process(msgs), "delete")
	// delete 成功回执 → 终局确认。
	msgs = append(msgs, Message{Role: "tool", Content: "loop L2 已删除（agent 自建自清）。状态文件已移除，驱动器不再扫描。"})
	out := m.Process(msgs)
	if !strings.Contains(out, "LOOPBENCH:SELFMANAGED") {
		t.Fatalf("delete receipt should yield LOOPBENCH:SELFMANAGED, got %s", out)
	}
}

// 未绑定（bench loops.create 竞态窗口）→ loops action=wakeup 原参重试。
func TestAILoopRetriesWhenUnbound(t *testing.T) {
	m := NewTestAILoop()
	out := m.Process([]Message{
		{Role: "user", Content: "目标 LOOPBENCH:FINISH"},
		{Role: "tool", Content: "本会话未绑定任何 loop（可 loops(action=create) 自建，或由人经 CLI/WSAPI 创建并绑定）"},
	})
	args := wantAction(t, out, "wakeup")
	if args["delay_secs"].(float64) != 6 {
		t.Fatalf("retry should keep delay 6, got %v", args["delay_secs"])
	}
}

// 排程成功回执 → LOOPBENCH:SCHEDULED 终局文本。
func TestAILoopScheduledReceipt(t *testing.T) {
	m := NewTestAILoop()
	out := m.Process([]Message{
		{Role: "user", Content: "目标 LOOPBENCH:FINISH"},
		{Role: "tool", Content: "已排程：loop L1 将在 2026-11-16 唤醒本会话（一次性）"},
	})
	if !strings.Contains(out, "LOOPBENCH:SCHEDULED") {
		t.Fatalf("schedule receipt should yield LOOPBENCH:SCHEDULED, got %s", out)
	}
}

// 接口形状锚定（Name/Delay/Process 三方法齐备，编译期即红）。
var _ interface {
	Name() string
	Delay() time.Duration
	Process([]Message) string
} = NewTestAILoop()
