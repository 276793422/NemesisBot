package models

import (
	"strings"
	"time"
)

// TestAIReqDev — 看板 requirement-dev 定制编排模板真机演示组合测试模型。
//
// 单模型喂全链路（master 与 worker 节点共用同一默认模型）：按输入特征词
// 分流到对应专用桩 / 固定对话机，与 TestAIBoard 的组合思路同源：
//   - 含「任务拆解规划器（planner）」→ TestAIPlanner（默认 3 子任务计划，
//     全 worker 角色无职能，任意在线 worker 可承接）
//   - 含「验收 agent（reviewer）」  → TestAIReview（默认 PASS）
//   - 含技术总监 / 协商器签名        → 专用桩转发（同 board_model 装配）
//   - 含「方案设计起草」（reqdev 起草单任务卡）→ 固定 JSON 技术方案代码块
//     （含 package_script：Windows cmd 形态，产出 dist/app.txt 并回显
//     ARTIFACT: 声明行——与出包节点的 ARTIFACT 契约对齐）
//   - 含「你是集成验证执行者」（reqdev 验证单任务卡）→ 固定验证报告 +
//     <TEST_VERDICT>PASS</TEST_VERDICT> 结构化结论行（rework.rs
//     parse_test_verdict 消费的单行标记形态）
//   - 兜底：职能契约回显（「执行职能：…（slug）」）→ 「收到。职能=<slug>。」
//     + 固定 ack；无职能 → 固定 ack
//
// 特征词锚点与 nemesisbot/src/board/orchestration/requirement_dev/ 的
// build_draft_issue_description / build_verify_description 产出严格对应。
// 确定性输出，零随机、零延迟。
type TestAIReqDev struct {
	planner *TestAIPlanner
	review  *TestAIReview
}

func NewTestAIReqDev() *TestAIReqDev {
	return &TestAIReqDev{planner: NewTestAIPlanner(), review: NewTestAIReview()}
}

func (m *TestAIReqDev) Name() string { return "testai-reqdev-1.0" }

func (m *TestAIReqDev) Process(messages []Message) string {
	var buf strings.Builder
	for _, msg := range messages {
		buf.WriteString(msg.Content)
		buf.WriteString("\n")
	}
	input := buf.String()

	switch {
	case strings.Contains(input, "任务拆解规划器（planner）"):
		return m.planner.Process(messages)
	case strings.Contains(input, "验收 agent（reviewer）"):
		return m.review.Process(messages)
	case strings.Contains(input, "你是技术总监") && strings.Contains(input, "attribution"):
		return negotiationOrDirector(messages)
	case strings.Contains(input, "revision_directives") && strings.Contains(input, "裁决"):
		return negotiationOrDirector(messages)
	case strings.Contains(input, "你是集成验证执行者"):
		return reqDevVerifyReport
	case strings.Contains(input, "方案设计起草"):
		return reqDevDraftReply()
	}
	if slug := extractProfessionSlug(input); slug != "" {
		return "收到。职能=" + slug + "。" + boardAckText
	}
	return boardAckText
}

func (m *TestAIReqDev) Delay() time.Duration { return 0 }

// reqDevDraftPlanJSON 起草单固定技术方案（DraftPlanDoc 形态，字段名与
// build_draft_issue_description 的 JSON 模板一一对应）。package_script 为
// Windows cmd 形态（出包节点在 master 侧项目目录以 cmd /C 执行）：
// 建 dist 目录 → 写交付物 dist\app.txt → 回显 ARTIFACT: 声明行（出包节点
// 从 stdout 抓 ARTIFACT 契约）。JSON 内 `dist\\app.txt` 是 JSON 转义，
// 解析后为单反斜杠路径。
const reqDevDraftPlanJSON = `{
  "summary": "单模块命令行交付物生成器：一个打包脚本产出 dist/app.txt 作为项目交付物，零外部依赖，可重复执行。",
  "goals": [
    "提供可直接在项目根目录执行的一键打包脚本",
    "产出物 dist/app.txt 内容稳定可校验（存在且非空）"
  ],
  "architecture": "纯脚本架构：项目根目录即打包单元，无第三方依赖。执行链 = 打包脚本（cmd）→ 创建 dist/ 目录 → 写入交付物 app.txt（内容为项目标识行）→ 回显 ARTIFACT 声明供出包节点登记。目录划分：dist/（构建产物，进交付树）；docs/（方案与清单）。",
  "modules": [
    "打包模块：负责创建 dist/ 目录并生成 app.txt 交付物（build 产物出口，唯一执行面）",
    "文档模块：docs/plan.md 技术方案与 docs/package_manifest.json 打包清单（出包节点自动生成）"
  ],
  "acceptance_criteria": [
    "运行打包脚本后 dist/app.txt 存在且内容非空",
    "脚本重复执行幂等（二次执行不报错、产物内容一致）"
  ],
  "package_script": "if not exist dist mkdir dist & echo nb-reqdev-demo-payload>dist\\app.txt & echo ARTIFACT: dist/app.txt",
  "risks": [
    "打包脚本按 Windows cmd 语法编写，跨平台复跑需换 sh 形态（当前演示环境单平台，可接受）"
  ]
}`

// reqDevDraftReply 起草单固定交付回复：简短导语 + ```json 代码块
// （on_draft_delivered 的 extract_json_object 先找 ```json 围栏）。
func reqDevDraftReply() string {
	return "方案设计起草完成。技术方案如下：\n\n```json\n" + reqDevDraftPlanJSON + "\n```\n"
}

// reqDevVerifyReport 验证单固定交付回复：逐条证据 + 结构化结论行
// （<TEST_VERDICT>PASS</TEST_VERDICT> 单行形态，parse_test_verdict 消费）。
const reqDevVerifyReport = "集成验证执行完毕。\n\n" +
	"## 逐条验证证据\n\n" +
	"1. 冻结验收标准「运行打包脚本后 dist/app.txt 存在且内容非空」：已读取打包清单" +
	"（docs/package_manifest.json），交付物 dist/app.txt 在场且非空，清单记录的 " +
	"SHA-256 与实际文件一致，验证命令 exit code 0。\n" +
	"2. 幂等复跑：二次执行打包脚本无报错，产物内容一致。\n" +
	"3. 封存提交：清单 commit_sha 在场，出包产物已登记进 workspace/board/assets。\n\n" +
	"<TEST_VERDICT>PASS</TEST_VERDICT>\n"
