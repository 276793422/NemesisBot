package models

// testai-compact-1.0 —— 压缩摘要活体测试模型（2026-12-18 全量优先+级联降级
// 改造 E2E 驱动）。配合 scripts/compact_e2e_drive.mjs 四场景：
//
//	场景 A 正常压缩：压缩线触发自动摘要 → 全量单请求 → 摘要回显 marker
//	           清单 → 压缩后对话请求含摘要文本 → SUMMARY_SEEN。
//	场景 D 内层重试恢复：<COMPACT_FAIL_ONCE> 首次 500 第二次放行 →
//	           attempt+retry 两调用后压缩成功。
//	场景 B 级联降级：<COMPACT_OVERFLOW_BIG> 按判别（字面量+filler 特征+
//	           无「压缩验证摘要」preamble 特征）恒仅全量请求命中 → 400
//	           "maximum context length exceeded"（命中网关
//	           is_context_overflow 词表）→ 对半级联两次成功。
//	场景 C 非超限失败：<COMPACT_FAIL> 恒 500（网关内层重试一次后放弃，
//	           不降级级联）。
//
// 判别特征与 nemesis-prompts aux_prompts 字节级对齐：
//	首次全量摘要指令含「生成结构化简明摘要」；
//	UPDATE/级联摘要指令含「迭代式摘要更新（UPDATE）」。
// 摘要回显按七节 schema 输出（Goal/Constraints/Progress/Decisions/Files/
// Key Results/Next Steps），Goal 节以「压缩验证摘要：」开头并回显正文
// EARLY-MARKER-<n> 去重升序清单——全量与级联第二次=全部 marker；级联
// 第一次（纯 filler 前半）=空清单，供驱动脚本断言 wire 形态。

import (
	"fmt"
	"regexp"
	"sort"
	"strings"
	"sync/atomic"
	"time"
)

const (
	compactSummaryFirstMarker  = "生成结构化简明摘要"
	compactSummaryUpdateMarker = "迭代式摘要更新（UPDATE）"
	// 本模型摘要回复固定前缀——压缩后上下文里它随摘要文本存留，是「已压缩」
	// 请求（SUMMARY_SEEN 臂）与级联第二次 preamble 的唯一判别特征。
	compactPreambleMarker = "压缩验证摘要"
)

var compactMarkerRe = regexp.MustCompile(`EARLY-MARKER-\d+`)

// HardErrorer：按消息内容短路返回 HTTP 状态码错误的模型接口（压缩活体
// 测试用）。命中时 handler 直接回 JSON 错误载荷，不进入 Process。
type HardErrorer interface {
	HardErrorFor(messages []Message) (status int, payload string, hit bool)
}

type TestAICompact struct {
	failOnce atomic.Int32
}

func NewTestAICompact() *TestAICompact { return &TestAICompact{} }

func (m *TestAICompact) Name() string       { return "testai-compact-1.0" }
func (m *TestAICompact) Delay() time.Duration { return 0 }

// HardErrorer：按消息内容短路返回 HTTP 状态码错误（handler 在 Process 之前
// 消费，非流式/流式请求都生效）。
//
// overflow 臂判别（恒仅「全量请求」命中）：
//  1. 含 <COMPACT_OVERFLOW_BIG> 字面量（仅 marker 轮携带 → 摘要 wire 含
//     任一 marker 轮即命中——全量 wire 含全部轮必命中；级联第一次
//     （纯 filler 前半）无字面量天然不命中）；
//  2. 含 filler 区特征（FILLER-ZONE- 前缀）；
//  3. 不含「压缩验证摘要」（本模型摘要回复固定前缀 = 级联第二次 preamble
//     唯一特征）——排除级联第二次（preamble + 后半原文同样含全部 marker
//     与 filler 尾巴，前两条不可区分）。
// 触发轮数 M 是动态的（逼近精度不控制触发轮），故 marker 计数条件降为
// 存在性（≥1）——判别力由字面量 + preamble 排除承担。
func (m *TestAICompact) HardErrorFor(messages []Message) (int, string, bool) {
	joined := concatMessageContent(messages)
	isSummary := strings.Contains(joined, compactSummaryFirstMarker) ||
		strings.Contains(joined, compactSummaryUpdateMarker)
	if !isSummary {
		return 0, "", false // 非摘要调用不注入错误
	}
	if strings.Contains(joined, "<COMPACT_OVERFLOW_BIG>") &&
		len(compactCollectMarkers(joined)) >= 1 &&
		strings.Contains(joined, "FILLER-ZONE-") &&
		!strings.Contains(joined, compactPreambleMarker) {
		return 400, "request too large: maximum context length exceeded (testai-compact overflow arm)", true
	}
	if strings.Contains(joined, "<COMPACT_FAIL>") {
		return 500, "upstream exploded (compact fail marker)", true
	}
	if strings.Contains(joined, "<COMPACT_FAIL_ONCE>") {
		if m.failOnce.CompareAndSwap(0, 1) {
			return 500, "transient upstream failure (compact fail-once first attempt)", true
		}
		// 第二次放行，走 Process 正常摘要
	}
	return 0, "", false
}

func (m *TestAICompact) Process(messages []Message) string {
	joined := concatMessageContent(messages)
	if strings.Contains(joined, compactSummaryFirstMarker) ||
		strings.Contains(joined, compactSummaryUpdateMarker) {
		markers := compactCollectMarkers(joined)
		return fmt.Sprintf(
			"## Goal\n压缩验证摘要：覆盖 %d 条请求消息；已见标记 %s。\n\n## Constraints\n（无）\n\n## Progress\n（无）\n\n## Decisions\n（无）\n\n## Files\n（无）\n\n## Key Results\n（无）\n\n## Next Steps\n（无）",
			len(messages), strings.Join(markers, ","),
		)
	}
	if strings.Contains(joined, compactPreambleMarker) {
		markers := compactCollectMarkers(joined)
		return "SUMMARY_SEEN markers=" + strings.Join(markers, ",")
	}
	return "COMPACT-DRIVE-OK"
}

func compactCollectMarkers(joined string) []string {
	seen := map[string]bool{}
	var out []string
	for _, name := range compactMarkerRe.FindAllString(joined, -1) {
		if !seen[name] {
			seen[name] = true
			out = append(out, name)
		}
	}
	sort.Strings(out)
	return out
}
