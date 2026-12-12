package models

import (
	"strings"
	"testing"
)

// TestAINegotiation 冒烟（技术总监机制计划批 6）：worker 陈述步（无
// revision_directives 契约）→ 固定陈述文本；架构师裁决步 → 合法 JSON，
// 锚点控制三值。
func TestNegotiationRouting(t *testing.T) {
	m := NewTestAINegotiation()

	// worker 陈述步：prompt 无契约段。
	worker := m.Process([]Message{{Role: "user", Content: "陈述你的设计问题依据"}})
	if !strings.Contains(worker, "依据") || strings.Contains(worker, "\"verdict\"") {
		t.Errorf("worker 陈述步应输出纯文本依据，实际 %.120s", worker)
	}

	// 架构师裁决步：默认 design_flaw。
	arch := m.Process([]Message{{Role: "user", Content: "审查。输出契约：{\"verdict\":...,\"rationale\":...,\"revision_directives\":[]} 裁决。"}})
	for _, want := range []string{`"verdict":"design_flaw"`, "rationale", "revision_directives"} {
		if !strings.Contains(arch, want) {
			t.Errorf("默认裁决缺 %q，实际 %.160s", want, arch)
		}
	}

	// <NEG_CLARIFY> / <NEG_INFEASIBLE> 分支。
	clarify := m.Process([]Message{{Role: "user", Content: "裁决 <NEG_CLARIFY> 输出契约 revision_directives"}})
	if !strings.Contains(clarify, `"implementation_clarified"`) {
		t.Errorf("NEG_CLARIFY 未生效：%.160s", clarify)
	}
	infeasible := m.Process([]Message{{Role: "user", Content: "裁决 <NEG_INFEASIBLE> 输出契约 revision_directives"}})
	if !strings.Contains(infeasible, `"original_infeasible"`) {
		t.Errorf("NEG_INFEASIBLE 未生效：%.160s", infeasible)
	}
}

// TestAIDirector 冒烟（技术总监机制计划批 6）：默认 architecture+feasible；
// 锚点控制归因与可达性。
func TestDirectorRouting(t *testing.T) {
	m := NewTestAIDirector()

	def := m.Process([]Message{{Role: "user", Content: "你是技术总监。输出契约 {\"attribution\":...,\"feasible\":...}。审视工作链。"}})
	for _, want := range []string{`"attribution":"architecture"`, `"feasible":true`, "remedy", "evidence", `"acceptance":`} {
		if !strings.Contains(def, want) {
			t.Errorf("默认裁决缺 %q，实际 %.200s", want, def)
		}
	}

	prod := m.Process([]Message{{Role: "user", Content: "你是技术总监 <DIR_PRODUCT> attribution 契约"}})
	if !strings.Contains(prod, `"attribution":"product"`) || !strings.Contains(prod, `"acceptance":`) {
		t.Errorf("DIR_PRODUCT 未生效或缺 acceptance：%.200s", prod)
	}

	inf := m.Process([]Message{{Role: "user", Content: "你是技术总监 <DIR_INFEASIBLE> attribution 契约"}})
	if !strings.Contains(inf, `"feasible":false`) {
		t.Errorf("DIR_INFEASIBLE 未生效：%.160s", inf)
	}
}

// TestBoardNegotiationDirectorForward — board 桩路由转发：总监/协商 prompt
// 签名命中 → 转专用桩（默认模型场景）。
func TestBoardNegotiationDirectorForward(t *testing.T) {
	m := NewTestAIBoard()
	d := m.Process([]Message{{Role: "user", Content: "你是技术总监。attribution 输出契约。审视。"}})
	if !strings.Contains(d, `"attribution"`) {
		t.Errorf("board 桩未转发总监签名：%.120s", d)
	}
	n := m.Process([]Message{{Role: "user", Content: "裁决 revision_directives 契约"}})
	if !strings.Contains(n, `"verdict"`) {
		t.Errorf("board 桩未转发协商签名：%.120s", n)
	}
}

// TestBoardReworkContractAdapt — board 桩返工契约适配：prompt 含评估段
// 契约（重派轮必答）→ 交付尾部追加 <REWORK_ASSESSMENT>；marker 控制值；
// 测试结论契约 → <TEST_VERDICT>。
func TestBoardReworkContractAdapt(t *testing.T) {
	m := NewTestAIBoard()

	feasible := m.Process([]Message{{Role: "user", Content: "任务\n## 返工评估（第 2 次派发必答）\n按契约输出"}})
	if !strings.Contains(feasible, "<REWORK_ASSESSMENT>feasible</REWORK_ASSESSMENT>") {
		t.Errorf("重派轮缺评估段：%.200s", feasible)
	}

	flawed := m.Process([]Message{{Role: "user", Content: "<ASSESS_DESIGN_FLAWED> 任务\n## 返工评估（第 2 次派发必答）"}})
	if !strings.Contains(flawed, "<REWORK_ASSESSMENT>design_flawed</REWORK_ASSESSMENT>") {
		t.Errorf("ASSESS_DESIGN_FLAWED 未生效：%.200s", flawed)
	}

	blocked := m.Process([]Message{{Role: "user", Content: "<ASSESS_DEV_BLOCKED> 任务\n## 返工评估（第 3 次派发必答）"}})
	if !strings.Contains(blocked, "<REWORK_ASSESSMENT>dev_blocked</REWORK_ASSESSMENT>") {
		t.Errorf("ASSESS_DEV_BLOCKED 未生效：%.200s", blocked)
	}

	tv := m.Process([]Message{{Role: "user", Content: "测试任务\n## 测试结论（必答）\n输出"}})
	if !strings.Contains(tv, "<TEST_VERDICT>PASS</TEST_VERDICT>") {
		t.Errorf("测试结论契约未生效：%.200s", tv)
	}
	tvf := m.Process([]Message{{Role: "user", Content: "<TEST_FAIL> 测试任务\n## 测试结论（必答）"}})
	if !strings.Contains(tvf, "<TEST_VERDICT>FAIL</TEST_VERDICT>") || !strings.Contains(tvf, "AC-01") {
		t.Errorf("TEST_FAIL 未生效：%.200s", tvf)
	}

	// 首派（无评估段契约）不追加——prompt 字节与历史一致。
	first := m.Process([]Message{{Role: "user", Content: "首派任务无契约段"}})
	if strings.Contains(first, "<REWORK_ASSESSMENT>") {
		t.Errorf("首派不应带评估段：%.120s", first)
	}
}
