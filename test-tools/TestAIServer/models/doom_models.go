package models

import (
	"encoding/json"
	"time"
)

// ---------------------------------------------------------------- testai-doom-1.0

// TestAIDoom：doom-loop 循环干预阶梯实机驱动桩（R6368 BUG-HUNT 引入）。
// 对同一 read_file 调用（路径指向工作区内不存在的文件）逐轮重发**完全相同
// 参数**的调用——(tool, error) 签名在 turn 内逐次累计，喂 turn_guard 干预
// 阶梯（3-5 通用 nudge → 6-11 换方法 → 12-17 换路径 → 18-23 绕过 → ≥24
// escalation 终级卡）。脚本无「响应 nudge」语义（无视 tool 结果内容、只数
// 条数），达到 cap 后收手终答（驱动器正常应在终级卡选停止提前结束，cap 只
// 是失控兜底）。触发标签 <DOOM>{"path":...}</DOOM>。
type TestAIDoom struct{}

// doomToolCallCap：重发上限（tool 结果条数）。阶梯硬停 24 + 批准续跑重臂
// 窗口 6 + 二次硬停 24 = 54 已覆盖完整「批准→再停」剧本；200 留足裕量。
const doomToolCallCap = 200

func NewTestAIDoom() *TestAIDoom { return &TestAIDoom{} }

func (m *TestAIDoom) Name() string { return "testai-doom-1.0" }
func (m *TestAIDoom) Delay() time.Duration {
	return 0
}

func (m *TestAIDoom) Process(messages []Message) string {
	if len(messages) == 0 {
		return ""
	}
	if countToolMessages(messages) >= doomToolCallCap {
		// 失控兜底：驱动器应在终级卡停止；抵达此处 = 干预链未生效。
		return "DOOM_BUDGET_DONE"
	}
	// 向后找最后一条带 tag 的 user 消息，重发同参 read_file 调用。
	for i := len(messages) - 1; i >= 0; i-- {
		if messages[i].Role != "user" {
			continue
		}
		if payload := extractTag(messages[i].Content, "DOOM"); payload != "" {
			var args map[string]interface{}
			if err := json.Unmarshal([]byte(payload), &args); err != nil {
				return "DOOM_TAG_MALFORMED"
			}
			return buildSingleToolCall("read_file", args)
		}
		return "DOOM_IDLE"
	}
	return "DOOM_IDLE"
}
