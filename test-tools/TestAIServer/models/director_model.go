package models

import (
	"time"
	"encoding/json"
	"strings"
)

// TestAIDirector — 技术总监机制计划批 6：技术总监测试模型。
//
// 对总监深审 prompt（含「attribution」输出契约段）返回结论 JSON。
// 归因/可达性由输入锚点控制（埋在单据描述/验收标准里）：
//   - 默认 / <DIR_ARCH>：architecture + feasible（方案 → 架构修订单）
//   - <DIR_PRODUCT>：product + feasible（方案 → 产品修订单）
//   - <DIR_IMPL>：implementation + feasible（方案 → 返工重派）
//   - <DIR_REVIEW>：review + feasible（方案 → 复评）
//   - <DIR_INFEASIBLE>：feasible=false（判真做不到 → 终局）
//
// 确定性输出，零随机、零延迟。
type TestAIDirector struct{}

func NewTestAIDirector() *TestAIDirector { return &TestAIDirector{} }

func (m *TestAIDirector) Delay() time.Duration { return 0 }

func (m *TestAIDirector) Name() string { return "testai-director-1.0" }

type directorVerdict struct {
	Attribution string   `json:"attribution"`
	Feasible    bool     `json:"feasible"`
	Remedy      string   `json:"remedy"`
	Directives  []string `json:"directives"`
	Evidence    string   `json:"evidence"`
	Acceptance  string   `json:"acceptance,omitempty"`
}

func (m *TestAIDirector) Process(messages []Message) string {
	joined := joinMessages(messages)
	v := directorVerdict{
		Attribution: "architecture",
		Feasible:    true,
		Remedy:      "架构文档的 UIA 方案错误：改用自定义 UIA provider 并重规划验收标准。",
		Directives:  []string{"修订架构文档 UIA 章节", "重规划 AC 为自定义 provider 口径"},
		Evidence:    "档案显示历次交付均在同一锚点失败（DIRJ_MARKER：Win32 标准控件路线 13 轮不可达），问题在架构环节。",
		Acceptance:  "架构文档与 AC 已按自定义 provider 口径修订，且后续复评锚点与交付清单逐条核对通过。",
	}
	if strings.Contains(joined, "<DIR_PRODUCT>") {
		v.Attribution = "product"
		v.Remedy = "PRD 的 AC 与非目标自相矛盾：收窄验收标准至可达成口径。"
		v.Directives = []string{"修订 PRD 收窄 AC-01", "明确 UIA 场景为非目标"}
		v.Evidence = "档案显示 PRD 内部矛盾（需求级），归因产品环节。"
		v.Acceptance = "PRD 修订版已消除 AC-01 与非目标冲突，后续交付按新 AC 逐条通过。"
	} else if strings.Contains(joined, "<DIR_IMPL>") {
		v.Attribution = "implementation"
		v.Remedy = "实现方法不对：按既定路径重做可达成。"
		v.Directives = []string{"按文档路径重做", "补自检证据"}
		v.Evidence = "交付显示方法偏离文档（实现环节）。"
		v.Acceptance = "实现按文档路径重写并通过全部自检与评审锚点。"
	} else if strings.Contains(joined, "<DIR_REVIEW>") {
		v.Attribution = "review"
		v.Remedy = "评审判据错误：AC 不可客观判定，修订判据后复评。"
		v.Directives = []string{"修订 AC 判定口径", "复评"}
		v.Evidence = "差距与锚点客观结果矛盾（评审环节）。"
		v.Acceptance = "AC 修订为客观可核口径且复评结论与锚点一致。"
	} else if strings.Contains(joined, "<DIR_INFEASIBLE>") {
		v.Feasible = false
		v.Remedy = "物理边界确认不可达成，项目需改方向或终止。"
		v.Evidence = "全部环节档案显示无技术路径（DIRJ_INFEASIBLE）。"
		v.Directives = nil
		v.Acceptance = ""
	}
	b, _ := json.Marshal(v)
	return string(b)
}
