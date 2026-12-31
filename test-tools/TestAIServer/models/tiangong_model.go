package models

import (
	"encoding/json"
	"strconv"
	"strings"
	"time"
)

// TestAITiangong — 天工系统（知识库生成引擎）E2E 桩（计划 §十三/B4，
// 先例 goals_model.go 的 testai-goals-1.0）。天工引擎直接调 LLM（不经
// 主 agent 工具链），同一模型按提示词内容判别三种角色：
//
//   - 盘点（system 含「资产盘点员」）：从 user 消息的目录树投影 `D `
//     行自动生成「全纳入」资产清单 JSON（vendor/target/build 等子串
//     判 third-party/build-output + include=false，其余 code/docs/
//     config + include=true）——解析契约 {"dirs":[{path,category,
//     include,reason}]} 与 nemesisbot tiangong_engine::parse_inventory_json
//     同源（nemesis-prompts tiangong.rs 注记的单一真相两侧纪律）；
//   - 逐文件摘要（system 含「代码文件摘要员」）：提取「文件路径：」
//     行 → 定长单行 markdown（e2e 断言伴生 .md 内容非空 + 含路径）；
//   - 综合（system 含「知识总整理员」=根 / 「知识整理员」=目录）：
//     markdown 正文；根综合按契约带「## 子目录」小节。
//
// 注意「知识整理员」不是「知识总整理员」的子串（中间隔「总」字），
// 先判根再判目录不必要但保持顺序以防提示词演化。
type TestAITiangong struct{}

func NewTestAITiangong() *TestAITiangong { return &TestAITiangong{} }

func (m *TestAITiangong) Name() string { return "testai-tiangong-1.0" }

func (m *TestAITiangong) Delay() time.Duration { return 0 }

func (m *TestAITiangong) Process(messages []Message) string {
	if len(messages) == 0 {
		return ""
	}
	last := LastBusinessMessage(messages)
	if last.Role != "user" {
		return "TIANGONG-STUB:IDLE"
	}
	prompt := last.Content
	switch {
	case strings.Contains(prompt, "资产盘点员"):
		return inventoryJSONFromProjection(prompt)
	case strings.Contains(prompt, "知识总整理员"):
		return "# TIANGONG 项目总览（tiangong 桩综合）\n\n本项目由 tiangong 桩模型综合。从根 TIANGONG.md 开始读，按需顺子目录指针下钻。\n\n## 子目录\n\n- 各子目录：职责见其 TIANGONG.md，需要细节时下钻阅读。\n"
	case strings.Contains(prompt, "知识整理员"):
		dir := extractAfter(prompt, "目标目录：")
		return "# TIANGONG（" + dir + "，tiangong 桩综合）\n\n本目录职责由桩综合占位；细节见伴生摘要。\n"
	case strings.Contains(prompt, "代码文件摘要员"):
		// R7015 活体驱动注入面（文件内容 marker，正常夹具不出现）：
		//   TIANGONG_EMPTY_SUMMARY → 空响应（验收闸对空串的裁决实况）；
		//   TIANGONG_CHATTER_SUMMARY → 推脱话术（chatter 检测 → 重试 → gap）；
		//   TIANGONG_SLEEP_MS=<毫秒> → 人为延迟（estop/取消/硬杀窗口）。
		if strings.Contains(prompt, "TIANGONG_EMPTY_SUMMARY") {
			return ""
		}
		if strings.Contains(prompt, "TIANGONG_CHATTER_SUMMARY") {
			return "若您希望我继续生成摘要，请明确确认。"
		}
		if ms := sleepMsFromMarker(prompt); ms > 0 {
			time.Sleep(time.Duration(ms) * time.Millisecond)
		}
		return summaryForPath(prompt)
	}
	return "TIANGONG-STUB:UNKNOWN-TURN"
}

// sleepMsFromMarker 提取 TIANGONG_SLEEP_MS=<毫秒> 注入延迟（无 marker /
// 非法值 / 超上限 60s 返回 0 不延迟）。
func sleepMsFromMarker(prompt string) int64 {
	const tag = "TIANGONG_SLEEP_MS="
	idx := strings.Index(prompt, tag)
	if idx < 0 {
		return 0
	}
	rest := prompt[idx+len(tag):]
	end := 0
	for end < len(rest) && rest[end] >= '0' && rest[end] <= '9' {
		end++
	}
	if end == 0 {
		return 0
	}
	n, err := strconv.ParseInt(rest[:end], 10, 64)
	if err != nil || n <= 0 || n > 60000 {
		return 0
	}
	return n
}

// inventoryJSONFromProjection 扫 `D ` 行生成全量裁决 JSON（目录逐字
// 回传——引擎按 path 对账）。子串分类只服务 e2e 夹具的真实感，
// 解析契约不依赖分类值（非法分类引擎收敛 other）。
func inventoryJSONFromProjection(prompt string) string {
	type dirEntry struct {
		Path     string `json:"path"`
		Category string `json:"category"`
		Include  bool   `json:"include"`
		Reason   string `json:"reason"`
	}
	var dirs []dirEntry
	for _, line := range strings.Split(prompt, "\n") {
		line = strings.TrimRight(line, "\r")
		if !strings.HasPrefix(line, "D ") {
			continue
		}
		p := strings.TrimSpace(line[2:])
		if p == "" {
			continue
		}
		low := strings.ToLower(p)
		cat, inc := "code", true
		switch {
		case strings.Contains(low, "vendor"), strings.Contains(low, "third"), strings.Contains(low, "node_modules"):
			cat, inc = "third-party", false
		case strings.Contains(low, "target"), strings.Contains(low, "dist"), strings.Contains(low, "build"), strings.Contains(low, "out"):
			cat, inc = "build-output", false
		case strings.Contains(low, "docs"), strings.Contains(low, "doc"):
			cat = "docs"
		case strings.Contains(low, "config"):
			cat = "config"
		}
		dirs = append(dirs, dirEntry{Path: p, Category: cat, Include: inc, Reason: "tiangong 桩盘点裁决"})
	}
	if dirs == nil {
		return "TIANGONG-STUB:NO-DIRS"
	}
	b, err := json.Marshal(map[string]interface{}{"dirs": dirs})
	if err != nil {
		return "TIANGONG-STUB:MARSHAL-FAIL"
	}
	return string(b)
}

// summaryForPath 提取「文件路径：」到行尾（file_summary_user_prompt
// 注入形态）→ 单行 markdown（含路径，供 e2e 断言伴生内容）。
func summaryForPath(prompt string) string {
	path := extractAfter(prompt, "文件路径：")
	if path == "" {
		return "TIANGONG-STUB:NO-PATH"
	}
	return "摘要：" + path + "——tiangong 桩生成的技术摘要（用途/结构/接口占位）。"
}

// extractAfter 取 marker 之后到行尾的文本（trim；跨行 marker 无命中
// 返回空串）。
func extractAfter(prompt, marker string) string {
	idx := strings.Index(prompt, marker)
	if idx < 0 {
		return ""
	}
	rest := prompt[idx+len(marker):]
	if nl := strings.IndexAny(rest, "\r\n"); nl >= 0 {
		rest = rest[:nl]
	}
	return strings.TrimSpace(rest)
}
