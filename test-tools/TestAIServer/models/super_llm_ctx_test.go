package models

// super_llm_ctx_test.go —— 上下文形态探针场景的单测（形态判定逻辑钉死）。
// e2e 全链路断言由 scripts/ctx_probe_ws_drive.mjs 驱动（真 gateway WS）。

import (
	"strings"
	"testing"
)

// ctxTypical 构造典型三层拆分序列：[0] 人格头 / [1] 稳定块 / [2..] 历史 /
// [n-2] 动态快照 / [n-1] 最新 user（<CTX_PROBE>）。
func ctxTypical() []Message {
	stable := "# Environment\nplatform: windows\n# File References\n- 工作区内文件：用相对路径引用。\nCTXINSTRUCT-MARKER（指令链）\nTIANGONG.md 存在性声明"
	return []Message{
		{Role: "system", Content: "你是助手 ## Workspace\nC:/ws"},
		{Role: "system", Content: stable},
		{Role: "user", Content: "第一轮问题"},
		{Role: "assistant", Content: "第一轮回答"},
		{Role: "user", Content: "<system-reminder>\n# Current Time / Environment snapshot\n2026-12-14 10:00\n</system-reminder>"},
		{Role: "user", Content: "<CTX_PROBE> 请检查上下文形态"},
	}
}

func ctxField(t *testing.T, marker, key string) string {
	t.Helper()
	for _, seg := range strings.Split(marker, "|") {
		if kv := strings.SplitN(seg, "=", 2); len(kv) == 2 && kv[0] == key {
			return kv[1]
		}
	}
	t.Fatalf("marker 缺字段 %s: %s", key, marker)
	return ""
}

func TestCtxProbeTypicalThreeLayer(t *testing.T) {
	m := scenarioCtxProbe(ctxTypical())
	if !strings.HasPrefix(m, "CTX|") {
		t.Fatalf("marker 前缀: %s", m)
	}
	for key, want := range map[string]string{
		"n": "6", "sys1": "1", "stable": "1", "digest": "1",
		"dpos": "4", "du": "1", "branch": "0", "bpos": "-1",
		"plan": "0", "instruct": "1", "tiangong": "1", "last": "user",
	} {
		if got := ctxField(t, m, key); got != want {
			t.Fatalf("%s = %s, want %s (%s)", key, got, want, m)
		}
	}
	if ctxField(t, m, "sh") == "-" || ctxField(t, m, "sl") == "0" {
		t.Fatalf("stable hash/len 未产出: %s", m)
	}
}

func TestCtxProbeStableHashByteStabilityAnchor(t *testing.T) {
	// 同一 stable 内容跨轮 → sh/sl 恒等（字节稳定锚的核心语义）。
	msgs1 := ctxTypical()
	msgs2 := append(ctxTypical(), Message{Role: "user", Content: "x"})
	m1 := scenarioCtxProbe(msgs1)
	m2 := scenarioCtxProbe(msgs2)
	if ctxField(t, m1, "sh") != ctxField(t, m2, "sh") || ctxField(t, m1, "sl") != ctxField(t, m2, "sl") {
		t.Fatalf("同内容 sh/sl 漂移: %s vs %s", m1, m2)
	}
	// stable 内容变一个字节 → sh 必变。
	msgs3 := ctxTypical()
	msgs3[1].Content += "x"
	if ctxField(t, m1, "sh") == ctxField(t, scenarioCtxProbe(msgs3), "sh") {
		t.Fatalf("stable 内容变更 sh 未变: %s", m1)
	}
}

func TestCtxProbeForkBranchAtTwo(t *testing.T) {
	msgs := ctxTypical()
	msgs[1].Content = strings.Replace(msgs[1].Content, "CTXINSTRUCT-MARKER", "", 1)
	// fork 会话：messages[2] = Branch Context（role=snapshot_role→wire 上 user）。
	fork := append([]Message{}, msgs[:2]...)
	fork = append(fork,
		Message{Role: "user", Content: "# Branch Context（分支前情提要）\n六节摘要内容"},
		Message{Role: "assistant", Content: "已了解前情"},
	)
	fork = append(fork, msgs[2:]...)
	m := scenarioCtxProbe(fork)
	if ctxField(t, m, "branch") != "1" || ctxField(t, m, "bpos") != "2" {
		t.Fatalf("fork branch/bpos: %s", m)
	}
}

func TestCtxProbePlanModeAndMemoryInDigest(t *testing.T) {
	msgs := ctxTypical()
	msgs[4].Content = "<system-reminder>\n# Current Time / Environment snapshot\n2026-12-14 10:00\n# Memory Context\n- 记忆条目\nplan（PLAN mode: do not modify files.）\n</system-reminder>"
	m := scenarioCtxProbe(msgs)
	if ctxField(t, m, "plan") != "1" {
		t.Fatalf("plan: %s", m)
	}
	if ctxField(t, m, "mem") != "1" {
		t.Fatalf("mem 动态区: %s", m)
	}
}

func TestCtxProbeLegacyShapeNoStable(t *testing.T) {
	// 老形态（无稳定块）：stable=0、sh=-，instruct/tiangong 跟随 stable。
	msgs := []Message{
		{Role: "system", Content: "你是助手 ## Workspace\nC:/ws"},
		{Role: "user", Content: "<CTX_PROBE> 检查"},
	}
	m := scenarioCtxProbe(msgs)
	if ctxField(t, m, "stable") != "0" || ctxField(t, m, "sh") != "-" {
		t.Fatalf("legacy stable: %s", m)
	}
	if ctxField(t, m, "digest") != "0" || ctxField(t, m, "du") != "0" {
		t.Fatalf("legacy digest: %s", m)
	}
}

func TestCtxProbeRealUserTurnQuotingFrame(t *testing.T) {
	// BUG-20261225-005 回归钉（BUG-20261220-018 同族）：含 <system-reminder>
	// 子串的真实 user 轮不被误跳——lastUser 停在最新真实轮，digest 在它
	// 之前（du=1）。包含性旧形态会把该轮误跳、lastUser 退回 idx2、du=0。
	msgs := ctxTypical()
	msgs[5].Content = "<CTX_PROBE> 检查（帧形如 <system-reminder> 的普通文本）"
	m := scenarioCtxProbe(msgs)
	if ctxField(t, m, "du") != "1" {
		t.Fatalf("真实 user 轮被误跳会破坏 du: %s", m)
	}
	if ctxField(t, m, "dpos") != "4" {
		t.Fatalf("digest 位置: %s", m)
	}
}

func TestCtxProbeLeadingTagUserTurnIsNotDigestFrame(t *testing.T) {
	// BUG-20261225-005 回归钉（digest 帧判定）：以 <system-reminder> 开头的
	// 真实 user 轮（半帧形态：无收尾标签、带业务尾文）不得被当成动态快照——
	// 纯前缀旧形态会让 digestPos 被该轮覆盖（dpos 假后移、du 假 0）。
	msgs := ctxTypical()
	msgs[5].Content = "<system-reminder> 检查这行 # Current Time 的含义 <CTX_PROBE>"
	m := scenarioCtxProbe(msgs)
	if ctxField(t, m, "dpos") != "4" {
		t.Fatalf("半帧真实轮被误判为 digest 帧: %s", m)
	}
	if ctxField(t, m, "du") != "1" {
		t.Fatalf("digest 注入点 du: %s", m)
	}
}

func TestCtxProbeLeadingTagUserTurnIsNotMemoryFrame(t *testing.T) {
	// BUG-20261225-005 回归钉（mem 帧判定）：以 <system-reminder> 开头的真实
	// user 轮含 "# Memory Context" 字样不得报 mem=1（纯前缀旧形态假阳性）。
	msgs := ctxTypical()
	msgs[5].Content = "<system-reminder> 这段 # Memory Context 是用户引用 <CTX_PROBE>"
	m := scenarioCtxProbe(msgs)
	if ctxField(t, m, "mem") != "0" {
		t.Fatalf("半帧真实轮被误判为记忆帧: %s", m)
	}
}
