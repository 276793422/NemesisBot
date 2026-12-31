package models

import (
	"encoding/json"
	"strings"
	"testing"
)

// TestAITiangong 三角色对话机单元测试（tiangong 桩自身语义钉死）。

func tiangongMsgs(content string) []Message {
	return []Message{{Role: "user", Content: content}}
}

const tiangongInventorySystem = "你是软件项目资产盘点员。输入是一个目录树投影，你对其中每个目录给出资产分类与是否纳入知识库的裁决。"

const tiangongSummarySystem = "你是代码文件摘要员。基于给定文件内容写一份技术摘要，供后续知识库目录综合消费。"

const tiangongRootSystem = "你是软件项目知识总整理员。输入是项目根目录的整理材料与各子目录 TIANGONG.md 的内容。"

const tiangongDirSystem = "你是软件项目知识整理员。输入是一个目录的整理材料：目录内各代码文件的摘要、目录内文档/配置文件的节选、以及子目录的 TIANGONG.md 内容。"

func TestAITiangongNameAndDelay(t *testing.T) {
	m := NewTestAITiangong()
	if m.Name() != "testai-tiangong-1.0" || m.Delay() != 0 {
		t.Fatalf("unexpected name/delay: %s %v", m.Name(), m.Delay())
	}
}

func TestAITiangongInventoryFullInclusion(t *testing.T) {
	m := NewTestAITiangong()
	prompt := tiangongInventorySystem + "\n\n---\n\n请盘点以下项目目录树：\n\nD .\nD src\nD docs\nD vendor\nD target\n\n输出资产盘点 JSON。"
	out := m.Process(tiangongMsgs(prompt))
	var doc struct {
		Dirs []struct {
			Path     string `json:"path"`
			Category string `json:"category"`
			Include  bool   `json:"include"`
		} `json:"dirs"`
	}
	if err := json.Unmarshal([]byte(out), &doc); err != nil {
		t.Fatalf("盘点输出应为合法 JSON: %v\n%s", err, out)
	}
	if len(doc.Dirs) != 5 {
		t.Fatalf("应逐目录全裁决（5 条）: %d\n%s", len(doc.Dirs), out)
	}
	got := map[string]struct {
		Cat string
		Inc bool
	}{}
	for _, d := range doc.Dirs {
		got[d.Path] = struct {
			Cat string
			Inc bool
		}{d.Category, d.Include}
	}
	if g := got["src"]; g.Cat != "code" || !g.Inc {
		t.Fatalf("src 应 code/true: %+v", g)
	}
	if g := got["docs"]; g.Cat != "docs" || !g.Inc {
		t.Fatalf("docs 应 docs/true: %+v", g)
	}
	if g := got["vendor"]; g.Cat != "third-party" || g.Inc {
		t.Fatalf("vendor 应 third-party/false: %+v", g)
	}
	if g := got["target"]; g.Cat != "build-output" || g.Inc {
		t.Fatalf("target 应 build-output/false: %+v", g)
	}
}

func TestAITiangongSummaryExtractsPath(t *testing.T) {
	m := NewTestAITiangong()
	prompt := tiangongSummarySystem + "\n\n---\n\n文件路径：src/a.rs\n\n文件内容：\nfn main() {}"
	out := m.Process(tiangongMsgs(prompt))
	if !strings.Contains(out, "摘要：src/a.rs") || !strings.Contains(out, "桩生成") {
		t.Fatalf("摘要应含路径与桩标记: %s", out)
	}
}

func TestAITiangongSynthesisRootVsDir(t *testing.T) {
	m := NewTestAITiangong()
	root := m.Process(tiangongMsgs(tiangongRootSystem + "\n\n---\n\n以下是一个项目根目录的整理材料：\n\n（材料）\n\n请写项目根的 TIANGONG.md（全局综合 + 子目录指引）。"))
	if !strings.Contains(root, "## 子目录") {
		t.Fatalf("根综合应带「## 子目录」小节: %s", root)
	}
	dir := m.Process(tiangongMsgs(tiangongDirSystem + "\n\n---\n\n目标目录：src\n\n整理材料：\n（材料）\n\n请写该目录的 TIANGONG.md。"))
	if !strings.Contains(dir, "src") || !strings.Contains(dir, "TIANGONG") {
		t.Fatalf("目录综合应带目录名: %s", dir)
	}
}

func TestAITiangongUnknownTurn(t *testing.T) {
	m := NewTestAITiangong()
	if out := m.Process(tiangongMsgs("普通聊天")); !strings.Contains(out, "TIANGONG-STUB:UNKNOWN-TURN") {
		t.Fatalf("非天工轮应诚实 UNKNOWN-TURN: %s", out)
	}
	if out := m.Process([]Message{{Role: "tool", Content: "回执"}}); !strings.Contains(out, "TIANGONG-STUB:IDLE") {
		t.Fatalf("tool 轮应 IDLE: %s", out)
	}
}

// R7015 活体驱动注入面三臂钉死（marker 只在文件内容出现，正常夹具不受扰）。
func TestAITiangongDriveInjectionArms(t *testing.T) {
	m := NewTestAITiangong()
	// 空响应臂。
	if out := m.Process(tiangongMsgs(tiangongSummarySystem + "\n\n---\n\n文件路径：x.rs\n\n文件内容：\nTIANGONG_EMPTY_SUMMARY\n")); out != "" {
		t.Fatalf("空响应臂应返回空串: %q", out)
	}
	// 推脱臂（≥2 命中词 + 短文本 → 引擎 chatter 判定必中）。
	chatter := m.Process(tiangongMsgs(tiangongSummarySystem + "\n\n---\n\n文件路径：y.rs\n\n文件内容：\nTIANGONG_CHATTER_SUMMARY\n"))
	if !strings.Contains(chatter, "若您希望") || !strings.Contains(chatter, "请明确确认") {
		t.Fatalf("推脱臂话术形态不符: %q", chatter)
	}
	// 延迟臂：非法/超限值不延迟（只验不阻塞的解析面）。
	for _, bad := range []string{"TIANGONG_SLEEP_MS=", "TIANGONG_SLEEP_MS=abc", "TIANGONG_SLEEP_MS=999999"} {
		if ms := sleepMsFromMarker("文件内容：\n" + bad + "\n"); ms != 0 {
			t.Fatalf("非法延迟值 %q 应返回 0: %d", bad, ms)
		}
	}
	if ms := sleepMsFromMarker("文件内容：\nTIANGONG_SLEEP_MS=1500\n"); ms != 1500 {
		t.Fatalf("合法延迟值解析错: %d", ms)
	}
}
